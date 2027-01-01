use crate::usb::{self, UsbDevice};
use crate::{DeviceInfo, NdevError, Result, FPGA_BREQ_REGISTER, FPGA_BREQ_REGISTER2, NDEV_DI_PID, NDEV_VID};
use std::cell::Cell;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc,
};

pub const DI_CTRL_DEINTCB: u16 = 0x04;
pub const DI_CTRL_COVER: u16 = 0x08;
pub const DI_CTRL_EJECT: u16 = 0x10;
pub const DI_CTRL_BUSY: u16 = 0x80;

fn build_reg_header(addr: u32, count: u32) -> [u8; 8] {
    [
        (addr >> 16) as u8,
        (addr >> 24) as u8,
        addr as u8,
        (addr >> 8) as u8,
        (count >> 16) as u8,
        (count >> 24) as u8,
        count as u8,
        (count >> 8) as u8,
    ]
}

pub struct StatusPoll {
    running: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl StatusPoll {
    pub fn stop(&mut self) {
        self.running.store(false, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for StatusPoll {
    fn drop(&mut self) {
        self.stop();
    }
}

pub struct DiDevice {
    pub usb: UsbDevice,
    pub ep_cmd_out: u8,
    pub ep_cmd_in: u8,
    pub ep_fifo_out: u8,
    pub ep_ai_fifo_out: u8,
    ctrl_shadow: Cell<u16>,
}

pub fn enumerate<F>(mut callback: Option<F>) -> Result<usize>
where
    F: FnMut(usize, &str) -> bool,
{
    let count = usb::enumerate::<fn(&str) -> bool>(NDEV_VID, NDEV_DI_PID, None)?;
    if let Some(ref mut cb) = callback {
        for i in 0..count {
            let path = format!("NDEV-DI-{}", i);
            if cb(i, &path) {
                break;
            }
        }
    }
    Ok(count)
}

pub fn open(index: usize) -> Result<DiDevice> {
    let usb = usb::open(NDEV_VID, NDEV_DI_PID, index)?;
    Ok(DiDevice::from_usb(usb))
}

impl DiDevice {
    pub fn from_usb(usb: UsbDevice) -> Self {
        let ep_cmd_out = usb.find_ep_out(2).unwrap_or(usb.ep_bulk_out);
        let ep_cmd_in = usb.find_ep_in(4).unwrap_or(usb.ep_bulk_in);
        let ep_fifo_out = usb.find_ep_out(6).unwrap_or(usb.ep_bulk_out);
        let ep_ai_fifo_out = usb.find_ep_out(8).unwrap_or(ep_fifo_out);
        DiDevice { usb, ep_cmd_out, ep_cmd_in, ep_fifo_out, ep_ai_fifo_out, ctrl_shadow: Cell::new(0) }
    }

    pub fn valid(&self) -> bool {
        true
    }

    pub fn read_register_vendor(&self, offset: u16, count: u16) -> Result<Vec<u8>> {
        let len = (count as usize) * 2;
        let mut buf = vec![0u8; len];
        self.usb.vendor_request(FPGA_BREQ_REGISTER, offset, 0, &mut buf, false)?;
        Ok(buf)
    }

    pub fn write_register_vendor(&self, offset: u16, data: &[u8]) -> Result<()> {
        let mut buf = data.to_vec();
        self.usb.vendor_request(FPGA_BREQ_REGISTER, offset, 0, &mut buf, true)?;
        Ok(())
    }

    /// fire-and-forget register write using bRequest=0x1B (FPGA_BREQ_REGISTER2)
    pub fn write_register_vendor2(&self, offset: u16, data: &[u8]) -> Result<()> {
        let mut buf = data.to_vec();
        self.usb.vendor_request(FPGA_BREQ_REGISTER2, offset, 0, &mut buf, true)?;
        Ok(())
    }

    pub fn read_register(&self, offset: u32, count: u32) -> Result<Vec<u8>> {
        if count == 0 {
            return Err(NdevError::InvalidParam);
        }

        let header = build_reg_header(offset & 0x7FFF_FFFF, count);
        let mut cmd = [0u8; 10];
        cmd[..8].copy_from_slice(&header);
        cmd[8] = 0xEF;
        cmd[9] = 0xBE;

        let resp_size = (count as usize) * 2 + 10;
        let mut resp = vec![0u8; resp_size];

        self.usb.bulk_write(self.ep_cmd_out, &cmd)?;
        self.usb.bulk_read(self.ep_cmd_in, &mut resp)?;

        Ok(resp[8..8 + (count as usize) * 2].to_vec())
    }

    pub fn write_register(&self, offset: u32, count: u32, data: &[u8]) -> Result<()> {
        if count == 0 || data.is_empty() {
            return Err(NdevError::InvalidParam);
        }

        let data_bytes = (count as usize) * 2;
        let buf_size = 8 + data_bytes + 2;
        let mut buf = vec![0u8; buf_size];

        let header = build_reg_header(offset | 0x8000_0000, count);
        buf[..8].copy_from_slice(&header);
        buf[8..8 + data_bytes].copy_from_slice(&data[..data_bytes]);
        buf[8 + data_bytes] = 0xEF;
        buf[8 + data_bytes + 1] = 0xBE;

        self.usb.bulk_write(self.ep_cmd_out, &buf)?;
        Ok(())
    }

    pub fn get_status(&self) -> Result<u16> {
        let data = self.read_register(0x0C, 1)?;
        Ok(u16::from_le_bytes([data[0], data[1]]))
    }

    pub fn set_status(&self, status: u16) -> Result<()> {
        self.write_register(0x0C, 1, &status.to_le_bytes())
    }

    pub fn get_control(&self) -> Result<u16> {
        let data = self.read_register(0x0E, 1)?;
        Ok(u16::from_le_bytes([data[0], data[1]]))
    }

    pub fn set_control(&self, control: u16) -> Result<()> {
        self.ctrl_shadow.set(control);
        self.write_register(0x0E, 1, &control.to_le_bytes())
    }

    pub fn get_command(&self) -> Result<[u8; 12]> {
        let data = self.read_register(0x00, 6)?;
        let mut cmd = [0u8; 12];
        cmd[..12].copy_from_slice(&data[..12]);
        Ok(cmd)
    }

    pub fn set_control_ex(&self, set_bits: u16, clear_bits: u16) -> Result<()> {
        if clear_bits == 0 {
            let ctrl = self.ctrl_shadow.get() | set_bits;
            return self.set_control(ctrl);
        }
        let mut ctrl = self.get_control()?;
        ctrl |= set_bits;
        ctrl &= !clear_bits;
        self.set_control(ctrl)
    }

    // acknowledge a newly-detected DI command
    // capture shows: read reg 0x000C, write 0x0080 to status; read reg 0x000E,
    // write back with BUSY (bit 7) cleared - clearing BUSY tells the FPGA the
    // command has been seen so it stops asserting it as "new"
    pub fn ack_command(&self) -> Result<()> {
        let _ = self.read_register(0x0C, 1)?;
        self.write_register(0x0C, 1, &0x0080u16.to_le_bytes())?;
        let data = self.read_register(0x0E, 1)?;
        let val = u16::from_le_bytes([data[0], data[1]]) & !0x0080;
        self.write_register(0x0E, 1, &val.to_le_bytes())
    }

    pub fn command_response_end(&self) -> Result<()> {
        let data = self.read_register(0x10, 1)?;
        let mut val = u16::from_le_bytes([data[0], data[1]]);
        val &= !0x0C;
        self.write_register(0x10, 1, &val.to_le_bytes())?;
        val |= 0x0C;
        self.write_register(0x10, 1, &val.to_le_bytes())?;
        self.write_register(0x0C, 1, &0x0020u16.to_le_bytes())?;
        let data = self.read_register(0x0E, 1)?;
        let mut ctrl = u16::from_le_bytes([data[0], data[1]]);
        ctrl &= !0x80;
        self.write_register(0x0E, 1, &ctrl.to_le_bytes())
    }

    pub fn fifo_enable(&self, enable: bool) -> Result<()> {
        let data = self.read_register(0x10, 1)?;
        let mut val = u16::from_le_bytes([data[0], data[1]]);
        if enable {
            val &= !0x01;
        } else {
            val |= 0x01;
        }
        self.write_register(0x10, 1, &val.to_le_bytes())
    }

    pub fn fifo_clear(&self) -> Result<()> {
        let data = self.read_register(0x10, 1)?;
        let mut val = u16::from_le_bytes([data[0], data[1]]);
        val &= !0x0C;
        self.write_register(0x10, 1, &val.to_le_bytes())?;
        val |= 0x0C;
        self.write_register(0x10, 1, &val.to_le_bytes())?;
        self.write_register(0x0C, 1, &0x0020u16.to_le_bytes())?;
        let data = self.read_register(0x0E, 1)?;
        let mut ctrl = u16::from_le_bytes([data[0], data[1]]);
        ctrl &= !0x80;
        self.write_register(0x0E, 1, &ctrl.to_le_bytes())
    }

    pub fn write_fifo(&self, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Err(NdevError::InvalidParam);
        }

        self.usb.bulk_write(self.ep_fifo_out, data)?;
        Ok(())
    }

    pub fn ai_fifo_enable(&self, enable: bool) -> Result<()> {
        let data = self.read_register(0x12, 1)?;
        let mut val = u16::from_le_bytes([data[0], data[1]]);
        if enable {
            val &= !0x01;
        } else {
            val |= 0x01;
        }
        self.write_register(0x12, 1, &val.to_le_bytes())
    }

    pub fn ai_fifo_clear(&self) -> Result<()> {
        let data = self.read_register(0x12, 1)?;
        let mut val = u16::from_le_bytes([data[0], data[1]]);
        val &= !0x04;
        self.write_register(0x12, 1, &val.to_le_bytes())?;
        val |= 0x04;
        self.write_register(0x12, 1, &val.to_le_bytes())
    }

    pub fn write_ai_fifo(&self, data: &[u8]) -> Result<()> {
        if data.is_empty() {
            return Err(NdevError::InvalidParam);
        }
        self.usb.bulk_write(self.ep_ai_fifo_out, data)?;
        Ok(())
    }

    pub fn get_ai_fifo_count(&self) -> Result<u32> {
        let data = self.read_register(0x12, 2)?;
        let lo = u16::from_le_bytes([data[0], data[1]]);
        let hi = u16::from_le_bytes([data[2], data[3]]);
        Ok(((hi as u32) << 16) | (lo as u32))
    }

    pub fn bulk_write(&self, pipe: u8, data: &[u8]) -> Result<usize> {
        let ep = if (pipe as usize) < self.usb.num_endpoints as usize {
            self.usb.ep_addrs[pipe as usize] & 0x7F
        } else {
            self.usb.ep_bulk_out
        };
        self.usb.bulk_write(ep, data)
    }

    pub fn bulk_read(&self, pipe: u8, buf: &mut [u8]) -> Result<usize> {
        let ep = if (pipe as usize) < self.usb.num_endpoints as usize {
            self.usb.ep_addrs[pipe as usize] | 0x80
        } else {
            self.usb.ep_bulk_in
        };
        self.usb.bulk_read(ep, buf)
    }

    pub fn download_firmware(&mut self, firmware: &[u8]) -> Result<()> {
        self.usb.download_fx2_firmware(firmware)
    }

    pub fn reset_fpga(&self) -> Result<()> {
        let data = self.read_register(0x10, 1)?;
        let mut val = u16::from_le_bytes([data[0], data[1]]);
        val |= 0x80;
        self.write_register(0x10, 1, &val.to_le_bytes())?;
        val &= !0x80;
        self.write_register(0x10, 1, &val.to_le_bytes())?;

        let data = self.read_register(0x0E, 1)?;
        let mut val = u16::from_le_bytes([data[0], data[1]]);
        val &= !0x80;
        self.write_register(0x0E, 1, &val.to_le_bytes())
    }

    pub fn read_eeprom(
        &self,
        i2c_addr: u8,
        offset: u8,
        length: usize,
        flags: u32,
    ) -> Result<Vec<u8>> {
        if length == 0 {
            return Err(NdevError::InvalidParam);
        }

        let wvalue = (i2c_addr as u16) | if flags != 0 { 0x100 } else { 0 };
        let mut out = vec![0u8; length];
        let mut remaining = length;
        let mut cur_offset = offset as u16;
        let mut pos = 0;

        while remaining > 0 {
            let chunk = remaining.min(16);
            self.usb.vendor_request(
                0x02,
                wvalue,
                cur_offset,
                &mut out[pos..pos + chunk],
                false,
            )?;
            remaining -= chunk;
            cur_offset += chunk as u16;
            pos += chunk;
        }
        Ok(out)
    }

    pub fn write_eeprom(
        &self,
        i2c_addr: u8,
        offset: u8,
        data: &[u8],
        flags: u32,
    ) -> Result<()> {
        if data.is_empty() {
            return Err(NdevError::InvalidParam);
        }

        let wvalue = (i2c_addr as u16) | if flags != 0 { 0x100 } else { 0 };
        let mut remaining = data.len();
        let mut cur_offset = offset as u16;
        let mut pos = 0;

        while remaining > 0 {
            let chunk = remaining.min(16);
            let mut buf = data[pos..pos + chunk].to_vec();
            self.usb
                .vendor_request(0x03, wvalue, cur_offset, &mut buf, true)?;
            remaining -= chunk;
            cur_offset += chunk as u16;
            pos += chunk;
        }
        Ok(())
    }

    pub fn read_write_response(&self, size: u32) -> Result<Vec<u8>> {
        self.write_register(0x18, 1, &0u16.to_le_bytes())?;

        let data = self.read_register(0x10, 1)?;
        let mut ctrl = u16::from_le_bytes([data[0], data[1]]);
        ctrl = (ctrl & 0xFFFD) | 0x01;
        self.write_register(0x10, 1, &ctrl.to_le_bytes())?;

        let data = self.read_register(0x0E, 1)?;
        let mut ctrl = u16::from_le_bytes([data[0], data[1]]);
        ctrl &= 0xFF7F;
        self.write_register(0x0E, 1, &ctrl.to_le_bytes())?;

        let word_count = (size & 0xFFFF_FFE0) >> 1;
        self.read_register(0x1000_0000, word_count)
    }

    pub fn get_version(&self) -> Result<DeviceInfo> {
        Ok(self.usb.get_device_info())
    }

    pub fn start_status_poll<F>(&self, interval_ms: u64, callback: F) -> Result<StatusPoll>
    where
        F: Fn(u16) + Send + 'static,
    {
        let vid = self.usb.vid;
        let pid = self.usb.pid;
        let bus = self.usb.bus_number;
        let port_path = self.usb.port_path.clone();

        let running = Arc::new(AtomicBool::new(true));
        let running_clone = running.clone();

        let thread = std::thread::spawn(move || {
            let dev = match usb::open_by_port_path(vid, pid, bus, &port_path) {
                Ok(d) => d,
                Err(e) => {
                    eprintln!("StatusPoll: failed to open device: {}", e);
                    return;
                }
            };
            let di = DiDevice::from_usb(dev);
            let mut last_status: u16 = 0xFFFF;
            while running_clone.load(Ordering::SeqCst) {
                match di.get_status() {
                    Ok(status) => {
                        if status != last_status {
                            callback(status);
                            last_status = status;
                        }
                    }
                    Err(_) => break,
                }
                std::thread::sleep(std::time::Duration::from_millis(interval_ms));
            }
        });

        Ok(StatusPoll { running, thread: Some(thread) })
    }

    pub fn get_serial(&self) -> Result<u32> {
        let data = self.read_eeprom(0xA2, 0, 12, 0)?;
        Ok(u32::from_le_bytes([data[0], data[1], data[2], data[3]]))
    }

    pub fn set_cover_open(&self, open: bool) -> Result<()> {
        if open {
            self.set_control_ex(DI_CTRL_COVER, 0)
        } else {
            self.set_control_ex(0, DI_CTRL_COVER)
        }
    }

    pub fn set_eject(&self, eject: bool) -> Result<()> {
        if eject {
            self.set_control_ex(DI_CTRL_EJECT, 0)
        } else {
            self.set_control_ex(0, DI_CTRL_EJECT)
        }
    }

    pub fn simulate_disc_insert(&self) -> Result<()> {
        self.set_cover_open(true)?;
        std::thread::sleep(std::time::Duration::from_millis(500));
        self.set_cover_open(false)
    }

    pub fn simulate_disc_eject(&self) -> Result<()> {
        self.set_eject(true)?;
        std::thread::sleep(std::time::Duration::from_millis(500));
        self.set_eject(false)
    }
}
