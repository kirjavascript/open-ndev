use crate::{
    DeviceInfo, NdevError, Result, BULK_MAX_CHUNK, FPGA_BREQ_PROGRAM, FPGA_CMD_CHECK,
    FPGA_CMD_DATA, FPGA_CMD_DONE, FPGA_CMD_INIT, FPGA_CMD_VERIFY, FPGA_FW_CHUNK_SIZE,
    FX2_CPUCS_ADDR, FX2_FW_CHUNK_SIZE, FX2_VENDOR_REQ,
};
use log::error;
use rusb::{Context, DeviceHandle, Direction, RequestType, UsbContext};
use std::sync::OnceLock;
use std::time::Duration;
use std::thread;

const TIMEOUT: Duration = Duration::from_secs(5);
const USB_RETRY_COUNT: usize = 50;
const USB_RETRY_DELAY: Duration = Duration::from_millis(100);

pub struct UsbDevice {
    pub handle: DeviceHandle<Context>,
    pub vid: u16,
    pub pid: u16,
    pub bcd_device: u16,
    pub interface_num: u8,
    pub ep_bulk_out: u8,
    pub ep_bulk_in: u8,
    pub active_out_pipe: u8,
    pub active_in_pipe: u8,
    pub num_endpoints: u8,
    pub ep_addrs: [u8; 16],
    pub fpga_programmed: bool,
    pub fx2_programmed: bool,
    pub bus_number: u8,
    pub port_path: Vec<u8>,
}

static USB_CTX: OnceLock<Context> = OnceLock::new();

pub fn init() -> Result<()> {
    if USB_CTX.get().is_some() {
        return Ok(());
    }
    let ctx = Context::new().map_err(NdevError::Usb)?;
    let _ = USB_CTX.set(ctx);
    Ok(())
}

fn ctx() -> &'static Context {
    USB_CTX.get().expect("USB not initialized; call ndev::usb::init() first")
}

pub fn enumerate<F>(vid: u16, pid: u16, mut callback: Option<F>) -> Result<usize>
where
    F: FnMut(&str) -> bool,
{
    let devices = ctx().devices()?;
    let mut found = 0usize;
    for device in devices.iter() {
        let desc = device.device_descriptor()?;
        if desc.vendor_id() == vid && desc.product_id() == pid {
            found += 1;
            if let Some(ref mut cb) = callback {
                let path = format!("{}-{}", device.bus_number(), device.address());
                if cb(&path) {
                    return Ok(found);
                }
            }
        }
    }
    Ok(found)
}

pub fn device_port_path(device: &rusb::Device<Context>) -> Vec<u8> {
    device.port_numbers().unwrap_or_default()
}

pub fn device_location(device: &rusb::Device<Context>) -> String {
    let bus = device.bus_number();
    let ports = device_port_path(device);
    if ports.is_empty() {
        format!("{}-{}", bus, device.address())
    } else {
        let port_str: Vec<String> = ports.iter().map(|p| p.to_string()).collect();
        format!("{}-{}", bus, port_str.join("."))
    }
}

pub fn open(vid: u16, pid: u16, index: usize) -> Result<UsbDevice> {
    let devices = ctx().devices()?;
    let mut found = 0usize;
    let mut target = None;

    for device in devices.iter() {
        let desc = device.device_descriptor()?;
        if desc.vendor_id() == vid && desc.product_id() == pid {
            if found == index {
                target = Some(device);
                break;
            }
            found += 1;
        }
    }

    let device = target.ok_or(NdevError::NotFound)?;
    open_device(device, vid, pid)
}

pub fn open_by_port_path(vid: u16, pid: u16, bus: u8, port_path: &[u8]) -> Result<UsbDevice> {
    let devices = ctx().devices()?;
    let mut target = None;

    for device in devices.iter() {
        let desc = device.device_descriptor()?;
        if desc.vendor_id() == vid && desc.product_id() == pid
            && device.bus_number() == bus
            && device_port_path(&device) == port_path
        {
            target = Some(device);
            break;
        }
    }

    let device = target.ok_or(NdevError::NotFound)?;
    open_device(device, vid, pid)
}

fn open_device(device: rusb::Device<Context>, vid: u16, pid: u16) -> Result<UsbDevice> {
    let bus_number = device.bus_number();
    let port_path = device_port_path(&device);
    let ver = device.device_descriptor()?.device_version();
    let bcd_device = ((ver.major() as u16) << 8) | ((ver.minor() as u16) << 4) | (ver.sub_minor() as u16);
    let handle = device.open()?;

    let _ = handle.set_auto_detach_kernel_driver(true);

    let config = device.active_config_descriptor()?;
    let iface = config
        .interfaces()
        .next()
        .ok_or_else(|| NdevError::Other("no interfaces".into()))?;
    let alt = iface
        .descriptors()
        .next()
        .ok_or_else(|| NdevError::Other("no alt settings".into()))?;

    let interface_num = alt.interface_number();
    let mut ep_bulk_out = 0u8;
    let mut ep_bulk_in = 0u8;
    let mut ep_addrs = [0u8; 16];
    let mut num_endpoints = 0u8;

    for ep in alt.endpoint_descriptors() {
        if (num_endpoints as usize) < 16 {
            ep_addrs[num_endpoints as usize] = ep.address();
            num_endpoints += 1;
        }
        if ep.transfer_type() == rusb::TransferType::Bulk {
            if ep.direction() == Direction::In && ep_bulk_in == 0 {
                ep_bulk_in = ep.address();
            } else if ep.direction() == Direction::Out && ep_bulk_out == 0 {
                ep_bulk_out = ep.address();
            }
        }
    }

    handle.claim_interface(interface_num)?;

    Ok(UsbDevice {
        handle,
        vid,
        pid,
        bcd_device,
        interface_num,
        ep_bulk_out,
        ep_bulk_in,
        active_out_pipe: 0,
        active_in_pipe: 0,
        num_endpoints,
        ep_addrs,
        fpga_programmed: false,
        fx2_programmed: false,
        bus_number,
        port_path,
    })
}

impl UsbDevice {
    pub fn vendor_request(
        &self,
        request: u8,
        value: u16,
        index: u16,
        data: &mut [u8],
        direction_out: bool,
    ) -> Result<usize> {
        let rc = if direction_out {
            self.handle.write_control(
                rusb::request_type(Direction::Out, RequestType::Vendor, rusb::Recipient::Device),
                request,
                value,
                index,
                data,
                TIMEOUT,
            )
        } else {
            self.handle.read_control(
                rusb::request_type(Direction::In, RequestType::Vendor, rusb::Recipient::Device),
                request,
                value,
                index,
                data,
                TIMEOUT,
            )
        };

        rc.map_err(|e| {
            error!(
                "vendor_request failed: {} (req=0x{:02x} val=0x{:04x} idx=0x{:04x})",
                e, request, value, index
            );
            NdevError::Usb(e)
        })
    }

    pub fn bulk_write(&self, endpoint: u8, data: &[u8]) -> Result<usize> {
        let ep = endpoint & 0x7F;
        let mut total = 0usize;
        let mut remaining = data;

        while !remaining.is_empty() {
            let chunk_size = remaining.len().min(BULK_MAX_CHUNK);
            let chunk = &remaining[..chunk_size];

            let mut xfer = 0;
            let mut last_error = None;
            for retry in 0..USB_RETRY_COUNT {
                match self.handle.write_bulk(ep, chunk, TIMEOUT) {
                    Ok(n) => {
                        xfer = n;
                        break;
                    }
                    Err(e @ rusb::Error::NoDevice) => return Err(e.into()),
                    Err(e) => {
                        last_error = Some(e);
                        if retry + 1 < USB_RETRY_COUNT {
                            thread::sleep(USB_RETRY_DELAY);
                        }
                    }
                }
            }

            if xfer == 0 {
                if let Some(e) = last_error {
                    if e == rusb::Error::Timeout {
                        return Err(NdevError::Timeout);
                    }
                    error!("bulk_write failed after {} retries: {}", USB_RETRY_COUNT, e);
                    return Err(NdevError::Usb(e));
                }
                break;
            }

            total += xfer;
            remaining = &remaining[xfer..];
        }
        Ok(total)
    }

    pub fn bulk_read(&self, endpoint: u8, buf: &mut [u8]) -> Result<usize> {
        let ep = endpoint | 0x80;
        let mut total = 0usize;
        let len = buf.len();

        while total < len {
            let chunk_size = (len - total).min(BULK_MAX_CHUNK);

            let mut xfer = 0;
            let mut last_error = None;
            for retry in 0..USB_RETRY_COUNT {
                match self.handle.read_bulk(ep, &mut buf[total..total + chunk_size], TIMEOUT) {
                    Ok(n) => {
                        xfer = n;
                        break;
                    }
                    Err(e @ rusb::Error::NoDevice) => return Err(e.into()),
                    Err(e) => {
                        last_error = Some(e);
                        if retry + 1 < USB_RETRY_COUNT {
                            thread::sleep(USB_RETRY_DELAY);
                        }
                    }
                }
            }

            if xfer == 0 {
                if let Some(e) = last_error {
                    if e == rusb::Error::Timeout {
                        return Err(NdevError::Timeout);
                    }
                    error!("bulk_read failed after {} retries: {}", USB_RETRY_COUNT, e);
                    return Err(NdevError::Usb(e));
                }
                break;
            }

            total += xfer;
        }
        Ok(total)
    }

    pub fn download_fx2_firmware(&mut self, firmware: &[u8]) -> Result<()> {
        if firmware.is_empty() {
            return Err(NdevError::InvalidParam);
        }

        let mut reset = [1u8];
        self.vendor_request(FX2_VENDOR_REQ, FX2_CPUCS_ADDR, 0, &mut reset, true)?;

        let mut addr: u16 = 0;
        for chunk in firmware.chunks(FX2_FW_CHUNK_SIZE) {
            let mut buf = chunk.to_vec();
            self.vendor_request(FX2_VENDOR_REQ, addr, 0, &mut buf, true)?;
            addr = addr.wrapping_add(chunk.len() as u16);
        }

        let mut release = [0u8];
        self.vendor_request(FX2_VENDOR_REQ, FX2_CPUCS_ADDR, 0, &mut release, true)?;

        self.fx2_programmed = true;
        Ok(())
    }

    pub fn program_fpga(&mut self, bitstream: &[u8]) -> Result<()> {
        if bitstream.is_empty() {
            return Err(NdevError::InvalidParam);
        }

        let mut status = [0u8];
        self.vendor_request(FPGA_BREQ_PROGRAM, FPGA_CMD_CHECK, 0, &mut status, false)?;
        if status[0] != 0 {
            self.fpga_programmed = true;
            return Ok(());
        }

        self.vendor_request(FPGA_BREQ_PROGRAM, FPGA_CMD_INIT, 0, &mut status, false)?;
        if status[0] == 0 {
            return Err(NdevError::Firmware);
        }

        for chunk in bitstream.chunks(FPGA_FW_CHUNK_SIZE) {
            let mut buf = chunk.to_vec();
            self.vendor_request(FPGA_BREQ_PROGRAM, FPGA_CMD_DATA, 0, &mut buf, true)?;
        }

        self.vendor_request(FPGA_BREQ_PROGRAM, FPGA_CMD_DONE, 0, &mut status, false)?;
        if status[0] == 0 {
            return Err(NdevError::Firmware);
        }

        // USB capture shows two VERIFY (0x05) calls after DONE to confirm FPGA is running
        self.vendor_request(FPGA_BREQ_PROGRAM, FPGA_CMD_VERIFY, 0, &mut status, false)?;
        self.vendor_request(FPGA_BREQ_PROGRAM, FPGA_CMD_VERIFY, 0, &mut status, false)?;
        self.fpga_programmed = status[0] != 0;

        if self.fpga_programmed {
            Ok(())
        } else {
            Err(NdevError::Firmware)
        }
    }

    pub fn check_fpga_programmed(&self) -> Result<bool> {
        let mut status = [0u8];
        self.vendor_request(FPGA_BREQ_PROGRAM, FPGA_CMD_CHECK, 0, &mut status, false)?;
        Ok(status[0] != 0)
    }

    pub fn needs_fx2_firmware(&self) -> bool {
        (self.bcd_device & 0xFF) == 0
    }

    pub fn find_ep_in(&self, ep_num: u8) -> Option<u8> {
        let target = ep_num & 0x0F;
        for i in 0..self.num_endpoints as usize {
            let addr = self.ep_addrs[i];
            if (addr & 0x0F) == target && (addr & 0x80) != 0 {
                return Some(addr);
            }
        }
        None
    }

    pub fn find_ep_out(&self, ep_num: u8) -> Option<u8> {
        let target = ep_num & 0x0F;
        for i in 0..self.num_endpoints as usize {
            let addr = self.ep_addrs[i];
            if (addr & 0x0F) == target && (addr & 0x80) == 0 {
                return Some(addr);
            }
        }
        None
    }

    pub fn get_device_info(&self) -> DeviceInfo {
        DeviceInfo {
            fpga_programmed: self.fpga_programmed,
            fx2_programmed: self.fx2_programmed,
            ..Default::default()
        }
    }
}

impl Drop for UsbDevice {
    fn drop(&mut self) {
        let _ = self.handle.release_interface(self.interface_num);
    }
}
