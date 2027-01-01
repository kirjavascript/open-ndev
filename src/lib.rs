pub mod usb;
pub mod ditousb;
pub mod exitousb;
pub mod dlffile;
pub mod firmware;
pub mod odem;
pub mod image;

pub const NDEV_VID: u16 = 0x057E;
pub const NDEV_DI_PID: u16 = 0x0302;
pub const NDEV_EXI_PID: u16 = 0x0301;

pub const FX2_VENDOR_REQ: u8 = 0xA0;
pub const FX2_CPUCS_ADDR: u16 = 0xE600;

pub const FPGA_BREQ_PROGRAM: u8 = 0x05;
pub const FPGA_BREQ_REGISTER: u8 = 0x18;
pub const FPGA_BREQ_REGISTER2: u8 = 0x1B;
pub const FPGA_BREQ_FW_DL: u8 = 0x17;

pub const FPGA_CMD_CHECK: u16 = 0x04;
pub const FPGA_CMD_INIT: u16 = 0x01;
pub const FPGA_CMD_DONE: u16 = 0x02;
pub const FPGA_CMD_DATA: u16 = 0x03;
pub const FPGA_CMD_VERIFY: u16 = 0x05;

pub const FX2_FW_CHUNK_SIZE: usize = 0x0800;
pub const FPGA_FW_CHUNK_SIZE: usize = 0x40;

pub const BULK_MAX_CHUNK: usize = 0x100000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct DeviceInfo {
    pub driver_version: u32,
    pub firmware_version: u32,
    pub fpga_programmed: bool,
    pub fx2_programmed: bool,
    pub hw_rev: u16,
    pub fw_rev: u16,
    pub fpga_rev: u16,
}

use thiserror::Error;

#[derive(Error, Debug)]
pub enum NdevError {
    #[error("device not found")]
    NotFound,
    #[error("invalid handle")]
    InvalidHandle,
    #[error("invalid parameter")]
    InvalidParam,
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("timeout")]
    Timeout,
    #[error("out of memory")]
    NoMem,
    #[error("USB error: {0}")]
    Usb(#[from] rusb::Error),
    #[error("firmware error")]
    Firmware,
    #[error("{0}")]
    Other(String),
}

pub type Result<T> = std::result::Result<T, NdevError>;
