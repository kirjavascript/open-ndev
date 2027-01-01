use crate::ditousb::DiDevice;
use crate::usb;
use crate::{NdevError, Result, NDEV_DI_PID, NDEV_EXI_PID, NDEV_VID};
use log::info;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::Duration;

const DI_FX2_FIRMWARE: &str = "DITOUSB_fx2.bin";
const DI_FPGA_FIRMWARE: &str = "DITOUSB_fpga.bin";
const EXI_FX2_FIRMWARE: &str = "EXITOUSB_fx2.bin";
const EXI_FX2_FIRMWARE_V2: &str = "MREXI_fx2.bin";
const EXI_FPGA_FIRMWARE: &str = "EXITOUSB_fpga.bin";

static STOCK_FW: AtomicBool = AtomicBool::new(false);

/// Opt out before starting any USB workers. Applies to all automatic uploads in this process.
pub fn use_stock_firmware() {
    STOCK_FW.store(true, Ordering::Relaxed);
}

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

fn prepare_fx2(data: &mut [u8], stock: bool) -> Duration {
    if stock {
        Duration::from_millis(50)
    } else {
        optimise_fx2(data);
        Duration::from_millis(10)
    }
}

fn optimise_fx2(data: &mut [u8]) {
    use sha1::{Digest, Sha1};

    // The relative jump returns to the byte counter in these two FX2 builds only.
    let digest = format!("{:x}", Sha1::digest(&*data));
    let (usb_delay, fpga_init, offset, fpga_done) = match digest.as_str() {
        "885f9b9ca4b11cc3c778886bc690af4a87475841" => {
            (0x361, [0x1067, 0x1072, 0x107d], 0x10f4, 0x1129) // DI
        }
        "1a46e8e12d6d9c7347bd40d750c18f40d6c3c039" => {
            (0x53d, [0x126e, 0x1279, 0x1284], 0x12fb, 0x1330) // MrEXI
        }
        _ => return,
    };
    // Shorten only the fixed waits, not the FPGA readiness checks or verification.
    data[usb_delay..usb_delay + 2].copy_from_slice(&500u16.to_be_bytes());
    for delay in fpga_init {
        data[delay] = 20;
    }
    data[fpga_done] = 20;

    // AUTODAT1 advances on read. Shift two bits per iteration from A, LSB first.
    let code = &mut data[offset..offset + 32];
    code.fill(0);
    code[..20].copy_from_slice(&[
        0x7d, 0x04, // MOV R5,#4
        0x13, 0x92, 0xa5, 0xc2, 0xa4, 0xd2, 0xa4, // RRC A; MOV DATA,C; CLR CLK; SETB CLK
        0x13, 0x92, 0xa5, 0xc2, 0xa4, 0xd2, 0xa4, // RRC A; MOV DATA,C; CLR CLK; SETB CLK
        0xdd, 0xf0, // DJNZ R5,-16
        0x80, 0xd1, // SJMP -47
    ]);
}

fn load_fx2(mut dev: usb::UsbDevice, mut data: Vec<u8>) -> Result<usb::UsbDevice> {
    let poll = prepare_fx2(&mut data, STOCK_FW.load(Ordering::Relaxed));
    let (vid, pid, bus) = (dev.vid, dev.pid, dev.bus_number);
    let port = dev.port_path.clone();
    let revision = dev.bcd_device >> 8;
    // EXI2 can disconnect before acknowledging the final CPU reset release.
    match dev.download_fx2_firmware(&data) {
        Ok(()) | Err(NdevError::Usb(rusb::Error::NoDevice)) => {}
        Err(e) => return Err(e),
    }
    drop(dev);

    let start = std::time::Instant::now();
    while start.elapsed() < FX2_REENUM_TIMEOUT {
        thread::sleep(poll);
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
        dev = load_fx2(dev, fx2_data)?;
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
        dev = load_fx2(dev, fx2_data)?;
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

#[cfg(test)]
mod tests {
    use super::*;
    use sha1::{Digest, Sha1};

    #[test]
    fn matches_tested_fx2_images() {
        for (stock, expected) in [
            (
                include_bytes!("../firmware/DITOUSB_fx2.bin").as_slice(),
                "8392720839fb167ecb23a9145cac4788916256a1",
            ),
            (
                include_bytes!("../firmware/MREXI_fx2.bin").as_slice(),
                "a958422eaf7a270d54f96db96113d2742df63a33",
            ),
        ] {
            let mut data = stock.to_vec();
            assert_eq!(prepare_fx2(&mut data, true), Duration::from_millis(50));
            assert_eq!(data, stock);
            assert_eq!(prepare_fx2(&mut data, false), Duration::from_millis(10));
            assert_eq!(format!("{:x}", Sha1::digest(&data)), expected);
        }
    }

    #[test]
    fn leaves_exi2_and_custom_firmware_alone() {
        let mut custom = *include_bytes!("../firmware/DITOUSB_fx2.bin");
        custom[0] ^= 1;
        for original in [&custom, include_bytes!("../firmware/EXITOUSB_fx2.bin")] {
            let mut data = *original;
            optimise_fx2(&mut data);
            assert_eq!(&data, original);
        }
    }
}
