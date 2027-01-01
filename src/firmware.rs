use crate::ditousb::DiDevice;
use crate::usb;
use crate::{NdevError, Result, NDEV_DI_PID, NDEV_EXI_PID, NDEV_VID};
use log::info;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::Duration;

const DI_FX2_FIRMWARE: &str = "DITOUSB_fx2.bin";
const DI_FPGA_FIRMWARE: &str = "DITOUSB_fpga.bin";
const EXI_FX2_FIRMWARE: &str = "EXITOUSB_fx2.bin";
const EXI_FX2_FIRMWARE_V2: &str = "MREXI_fx2.bin";
const EXI_FPGA_FIRMWARE: &str = "EXITOUSB_fpga.bin";

const FX2_REENUM_POLL_INTERVAL: Duration = Duration::from_millis(50);
const FX2_REENUM_TIMEOUT: Duration = Duration::from_secs(10);

pub fn find_firmware_dir(explicit: Option<&Path>) -> Result<PathBuf> {
    if let Some(dir) = explicit {
        if dir.is_dir() {
            return Ok(dir.to_path_buf());
        }
        return Err(NdevError::Other(format!(
            "firmware directory not found: {}",
            dir.display()
        )));
    }

    let candidates = [
        PathBuf::from("./firmware"),
        PathBuf::from("/usr/share/ndev/firmware"),
        PathBuf::from("/usr/local/share/ndev/firmware"),
    ];

    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let sibling = parent.join("firmware");
            if sibling.is_dir() {
                return Ok(sibling);
            }
        }
    }

    for dir in &candidates {
        if dir.is_dir() {
            return Ok(dir.clone());
        }
    }

    Err(NdevError::Other(
        "firmware directory not found; use --firmware-dir or place firmware in ./firmware".into(),
    ))
}

fn load_firmware_file(dir: &Path, name: &str) -> Result<Vec<u8>> {
    let path = dir.join(name);
    std::fs::read(&path).map_err(|e| {
        NdevError::Other(format!("failed to read {}: {}", path.display(), e))
    })
}

fn load_fx2(mut dev: usb::UsbDevice, data: &[u8]) -> Result<usb::UsbDevice> {
    let (vid, pid, bus) = (dev.vid, dev.pid, dev.bus_number);
    let port = dev.port_path.clone();
    let revision = dev.bcd_device >> 8;
    // EXI2 can disconnect before acknowledging the final CPU reset release.
    match dev.download_fx2_firmware(data) {
        Ok(()) | Err(NdevError::Usb(rusb::Error::NoDevice)) => {}
        Err(e) => return Err(e),
    }
    drop(dev);

    let start = std::time::Instant::now();
    while start.elapsed() < FX2_REENUM_TIMEOUT {
        thread::sleep(FX2_REENUM_POLL_INTERVAL);
        if let Ok(ready) = usb::open_by_port_path(vid, pid, bus, &port) {
            // The bootloader can still be visible before USB re-enumeration.
            if ready.bcd_device >> 8 == revision && !ready.needs_fx2_firmware() {
                return Ok(ready);
            }
        }
    }
    Err(NdevError::Other(
        "device did not re-enumerate after FX2 firmware upload".into(),
    ))
}

fn exi_hw_version(bcd_device: u16) -> u8 {
    if (bcd_device & 0xFF00) == 0x0200 { 2 } else { 1 }
}

pub fn ensure_di_ready(
    index: usize,
    firmware_dir: Option<&Path>,
    verbose: bool,
) -> Result<DiDevice> {
    usb::init()?;

    let fw_dir = find_firmware_dir(firmware_dir)?;
    if verbose {
        eprintln!("Firmware directory: {}", fw_dir.display());
    }

    let mut dev = usb::open(NDEV_VID, NDEV_DI_PID, index)?;

    if dev.needs_fx2_firmware() {
        info!("FX2 has no firmware (bcdDevice=0x{:04X}), uploading...", dev.bcd_device);
        if verbose {
            eprintln!("FX2 needs firmware (bcdDevice=0x{:04X})", dev.bcd_device);
        }

        let fx2_data = load_firmware_file(&fw_dir, DI_FX2_FIRMWARE)?;
        dev = load_fx2(dev, &fx2_data)?;
        if verbose {
            eprintln!("Device re-enumerated (bcdDevice=0x{:04X})", dev.bcd_device);
        }
    } else if verbose {
        eprintln!("FX2 firmware present (bcdDevice=0x{:04X})", dev.bcd_device);
    }

    let fpga_done = dev.check_fpga_programmed()?;
    if !fpga_done {
        info!("FPGA not programmed, uploading bitstream...");
        if verbose {
            eprintln!("FPGA not programmed, uploading bitstream...");
        }

        let fpga_data = load_firmware_file(&fw_dir, DI_FPGA_FIRMWARE)?;
        dev.program_fpga(&fpga_data)?;

        if verbose {
            eprintln!("FPGA programmed ({} bytes)", fpga_data.len());
        }
    } else if verbose {
        eprintln!("FPGA already programmed");
    }

    Ok(DiDevice::from_usb(dev))
}

pub fn ensure_exi_ready(
    index: usize,
    firmware_dir: Option<&Path>,
    verbose: bool,
) -> Result<crate::exitousb::ExiDevice> {
    usb::init()?;

    let fw_dir = find_firmware_dir(firmware_dir)?;
    if verbose {
        eprintln!("Firmware directory: {}", fw_dir.display());
    }

    let dev = usb::open(NDEV_VID, NDEV_EXI_PID, index)?;
    init_exi(dev, &fw_dir, verbose)
}

pub fn init_exi(
    mut dev: usb::UsbDevice,
    fw_dir: &Path,
    verbose: bool,
) -> Result<crate::exitousb::ExiDevice> {
    let hw_ver = exi_hw_version(dev.bcd_device);

    if dev.needs_fx2_firmware() {
        let fx2_name = if hw_ver == 2 { EXI_FX2_FIRMWARE_V2 } else { EXI_FX2_FIRMWARE };
        info!("EXI FX2 has no firmware (bcdDevice=0x{:04X}, hw_v{}), uploading {}...",
              dev.bcd_device, hw_ver, fx2_name);
        if verbose {
            eprintln!("EXI FX2 needs firmware (bcdDevice=0x{:04X}, hw_v{}) -> {}",
                      dev.bcd_device, hw_ver, fx2_name);
        }

        let fx2_data = load_firmware_file(fw_dir, fx2_name)?;
        dev = load_fx2(dev, &fx2_data)?;
        if verbose {
            eprintln!("EXI device re-enumerated (bcdDevice=0x{:04X})", dev.bcd_device);
        }
    } else if verbose {
        eprintln!("EXI FX2 firmware present (bcdDevice=0x{:04X}, hw_v{})", dev.bcd_device, hw_ver);
    }

    if hw_ver == 2 {
        // debug-dump.pcap shows bReq=0x01 query happens before FPGA CHECK
        let mut class_buf = [0u8; 4];
        if let Ok(_) = dev.vendor_request(0x01, 0, 0, &mut class_buf, false) {
            if verbose {
                eprintln!("EXI device class: 0x{:08x}", u32::from_le_bytes(class_buf));
            }
        }

        let fpga_done = dev.check_fpga_programmed()?;
        if !fpga_done {
            info!("EXI FPGA not programmed, uploading bitstream...");
            if verbose {
                eprintln!("EXI FPGA not programmed, uploading bitstream...");
            }

            let fpga_data = load_firmware_file(fw_dir, EXI_FPGA_FIRMWARE)?;
            dev.program_fpga(&fpga_data)?;

            if verbose {
                eprintln!("EXI FPGA programmed ({} bytes)", fpga_data.len());
            }
        } else if verbose {
            eprintln!("EXI FPGA already programmed");
        }
    } else if verbose {
        eprintln!("EXI hw_v1: FPGA programming not required");
    }

    Ok(crate::exitousb::ExiDevice::from_usb(dev))
}

pub fn ensure_all_exi_ready(
    firmware_dir: Option<&Path>,
    verbose: bool,
) -> Result<Vec<crate::exitousb::ExiDevice>> {
    usb::init()?;

    let count = usb::enumerate::<fn(&str) -> bool>(NDEV_VID, NDEV_EXI_PID, None)?;
    if verbose {
        eprintln!("Found {} EXI device(s)", count);
    }

    let fw_dir = find_firmware_dir(firmware_dir)?;
    // Uploading the first bridge can change the USB index of the second.
    let bridges: Vec<_> = (0..count)
        .map(|i| usb::open(NDEV_VID, NDEV_EXI_PID, i))
        .collect();
    let mut devices = Vec::new();
    for (i, bridge) in bridges.into_iter().enumerate() {
        match bridge.and_then(|dev| init_exi(dev, &fw_dir, verbose)) {
            Ok(dev) => devices.push(dev),
            Err(e) => {
                if verbose {
                    eprintln!("EXI device {} init failed: {} (continuing)", i, e);
                }
            }
        }
    }

    Ok(devices)
}
