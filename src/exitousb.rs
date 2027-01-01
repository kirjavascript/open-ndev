use crate::usb::{self, UsbDevice};
use crate::{DeviceInfo, NdevError, Result, NDEV_EXI_PID, NDEV_VID};

const STATUS: u32 = 0x00;
const RXD: u32 = 0x04;
const TXD: u32 = 0x08;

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

pub struct ExiDevice {
    pub usb: UsbDevice,
    ep_cmd_out: u8,
    ep_cmd_in: u8,
    pub open_flags: i32,
}

pub fn enumerate<F>(mut callback: Option<F>) -> Result<usize>
where
    F: FnMut(usize, &str) -> bool,
{
    let count = usb::enumerate::<fn(&str) -> bool>(NDEV_VID, NDEV_EXI_PID, None)?;
    if let Some(ref mut cb) = callback {
        for i in 0..count {
            let path = format!("NDEV-EXI-{}", i);
            if cb(i, &path) {
                break;
            }
        }
    }
    Ok(count)
}

pub fn open(index: usize) -> Result<ExiDevice> {
    open_ex(index, 0)
}

pub fn open_ex(index: usize, flags: i32) -> Result<ExiDevice> {
    let usb = usb::open(NDEV_VID, NDEV_EXI_PID, index)?;
    let mut dev = ExiDevice::from_usb(usb);
    dev.open_flags = flags;
    Ok(dev)
}

impl ExiDevice {
    pub fn from_usb(usb: UsbDevice) -> Self {
        let ep_cmd_out = usb.find_ep_out(2).unwrap_or(usb.ep_bulk_out);
        let ep_cmd_in = usb.find_ep_in(4).unwrap_or(usb.ep_bulk_in);
        ExiDevice { usb, ep_cmd_out, ep_cmd_in, open_flags: 0 }
    }

    pub fn valid(&self) -> bool {
        true
    }

    fn read_reg(&self, offset: u32, count: u32) -> Result<Vec<u8>> {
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

    fn write_reg(&self, offset: u32, count: u32, data: &[u8]) -> Result<()> {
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

    pub fn read_register(&self, offset: u32, count: u32) -> Result<Vec<u8>> {
        self.read_reg(offset, count)
    }

    pub fn write_register(&self, offset: u32, count: u32, data: &[u8]) -> Result<()> {
        self.write_reg(offset, count, data)
    }

    pub fn read_memory(&self, address: u32, size: u32) -> Result<Vec<u8>> {
        self.read_reg(address, size / 2)
    }

    pub fn write_memory(&self, address: u32, size: u32, data: &[u8]) -> Result<()> {
        self.write_reg(address, size / 2, data)
    }

    pub fn read_shared_memory(&self, address: u32, size: u32) -> Result<Vec<u8>> {
        self.read_reg(address.wrapping_add(0x10000), size / 2)
    }

    pub fn write_shared_memory(&self, address: u32, size: u32, data: &[u8]) -> Result<()> {
        self.write_reg(address.wrapping_add(0x10000), size / 2, data)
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

    pub fn read_flash(&self, address: u32, size: u32) -> Result<Vec<u8>> {
        self.read_reg(address, size / 2)
    }

    pub fn write_flash(&self, address: u32, size: u32, data: &[u8]) -> Result<()> {
        self.write_reg(address, size / 2, data)
    }

    pub fn erase_flash(&self, address: u32, size: u32) -> Result<()> {
        if size == 0 {
            return Ok(());
        }
        // bRequest 0x04 = erase flash, wValue = address low word, wIndex = address high word
        // the device erases `size` bytes starting at `address`
        let sector_count = ((size + 0xFFFF) / 0x10000) as u16;
        let mut buf = [sector_count as u8, (sector_count >> 8) as u8];
        self.usb.vendor_request(
            0x04,
            address as u16,
            (address >> 16) as u16,
            &mut buf,
            true,
        )?;
        Ok(())
    }

    pub fn download_firmware(&mut self, firmware: &[u8]) -> Result<()> {
        self.usb.download_fx2_firmware(firmware)
    }

    pub fn set_bridge_mode(&self, mode: u16) -> Result<()> {
        self.write_reg(0x10, 1, &mode.to_le_bytes())
    }

    pub fn console_reset(&self) -> Result<()> {
        let data = self.read_reg(0x00, 1)?;
        let val = u16::from_le_bytes([data[0], data[1]]);
        let asserted = val & !0x80;
        let deasserted = val | 0x80;
        self.write_reg(0x00, 1, &asserted.to_le_bytes())?;
        self.write_reg(0x00, 1, &deasserted.to_le_bytes())
    }

    pub fn set_reset_pin(&self, mask: u16, value: u16) -> Result<()> {
        let data = self.read_reg(0x00, 1)?;
        let val = u16::from_le_bytes([data[0], data[1]]);
        let new_val = (val & !mask) | value;
        self.write_reg(0x00, 1, &new_val.to_le_bytes())
    }

    pub fn get_status(&self) -> Result<u32> {
        let data = self.read_reg(STATUS, 1)?;
        let val = u16::from_le_bytes([data[0], data[1]]);
        Ok(val as u32)
    }

    pub fn set_status(&self, status: u32) -> Result<()> {
        let val = status as u16;
        self.write_reg(STATUS, 1, &val.to_le_bytes())
    }

    pub fn get_device_type(&self) -> Result<u32> {
        let data = self.read_reg(0x14, 1)?;
        let val = u16::from_le_bytes([data[0], data[1]]);
        Ok(val as u32)
    }

    pub fn get_system_version(&self) -> Result<u32> {
        let data = self.read_reg(0x16, 1)?;
        let val = u16::from_le_bytes([data[0], data[1]]);
        Ok(val as u32)
    }

    pub fn get_rxd(&self) -> Result<u32> {
        let data = self.read_reg(RXD, 2)?;
        Ok(u32::from_le_bytes(data.try_into().unwrap()))
    }

    pub fn try_read_rxd(&self) -> Result<Option<u32>> {
        // RXD retains the last word. Status bit 2 goes low for each new write.
        if self.get_status()? & 0x04 != 0 {
            return Ok(None);
        }
        self.get_rxd().map(Some)
    }

    pub fn set_txd(&self, data: u32) -> Result<()> {
        self.write_reg(TXD, 2, &data.to_le_bytes())
    }

    pub fn get_version(&self) -> Result<DeviceInfo> {
        Ok(self.usb.get_device_info())
    }

    /// vendor request 0x01 — confirmed in debug-dump.pcap EXI init sequence
    /// called after EEPROM read and before FPGA CHECK. Returns 4 bytes (e.g. 0x22000000)
    /// return value is the device class/type code; ignored by us but required by Windows
    pub fn get_device_class(&self) -> Result<[u8; 4]> {
        let mut buf = [0u8; 4];
        self.usb.vendor_request(0x01, 0, 0, &mut buf, false)?;
        Ok(buf)
    }

    pub fn get_serial(&self) -> Result<u32> {
        // read 6 words (12 bytes) from I2C EEPROM at address 0xA2, offset 0
        let data = self.read_eeprom(0xA2, 0, 12, 0)?;
        Ok(u32::from_le_bytes([data[0], data[1], data[2], data[3]]))
    }
}
