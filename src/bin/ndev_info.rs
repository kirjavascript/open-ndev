use ndev::usb;
use ndev::{NDEV_DI_PID, NDEV_EXI_PID, NDEV_VID};

fn main() {
    env_logger::init();

    println!("NDEV Device Info Tool");
    println!("=====================\n");

    if let Err(e) = usb::init() {
        eprintln!("Failed to initialize USB: {}", e);
        std::process::exit(1);
    }

    println!("Scanning for NDEV devices...\n");

    let mut di_count = 0usize;
    let mut exi_count = 0usize;

    println!("DI devices (VID:{:04X} PID:{:04X}):", NDEV_VID, NDEV_DI_PID);
    match usb::enumerate(NDEV_VID, NDEV_DI_PID, Some(|path: &str| -> bool {
        println!("  [{}] {}", di_count, path);
        di_count += 1;
        false
    })) {
        Ok(n) => {
            di_count = n;
            if n == 0 {
                println!("  (none found)");
            }
        }
        Err(_) => println!("  (enumeration failed)"),
    }

    println!("\nEXI devices (VID:{:04X} PID:{:04X}):", NDEV_VID, NDEV_EXI_PID);
    match usb::enumerate(NDEV_VID, NDEV_EXI_PID, Some(|path: &str| -> bool {
        println!("  [{}] {}", exi_count, path);
        exi_count += 1;
        false
    })) {
        Ok(n) => {
            exi_count = n;
            if n == 0 {
                println!("  (none found)");
            }
        }
        Err(_) => println!("  (enumeration failed)"),
    }

    for i in 0..di_count {
        println!("\nOpening DI device {}...", i);
        match ndev::ditousb::open(i) {
            Ok(di) => {
                println!("  Handle: valid");
                println!("  Total endpoints: {}", di.usb.num_endpoints);
                print!("  Endpoint addresses:");
                for j in 0..di.usb.num_endpoints as usize {
                    print!(" 0x{:02X}", di.usb.ep_addrs[j]);
                }
                println!();
                println!(
                    "  bcdDevice: 0x{:04X}",
                    di.usb.bcd_device
                );

                let fx2_programmed = !di.usb.needs_fx2_firmware();
                println!(
                    "  FX2 programmed: {}",
                    if fx2_programmed { "yes" } else { "no" }
                );

                if fx2_programmed {
                    match di.usb.check_fpga_programmed() {
                        Ok(fpga) => println!(
                            "  FPGA programmed: {}",
                            if fpga { "yes" } else { "no" }
                        ),
                        Err(e) => println!("  FPGA programmed: (check failed: {})", e),
                    }

                    match di.get_status() {
                        Ok(status) => println!("  DI Status: 0x{:04X}", status),
                        Err(e) => println!("  DI Status: (read failed: {})", e),
                    }
                    if let Ok(ctrl) = di.get_control() {
                        println!("  DI Control: 0x{:04X}", ctrl);
                    }
                    if let Ok(data) = di.read_register(0x1E, 1) {
                        let ver = u16::from_le_bytes([data[0], data[1]]);
                        println!("  FPGA version: 0x{:04X}", ver);
                    }
                } else {
                    println!("  FPGA programmed: (skipped, FX2 not loaded)");
                    println!("  DI Status: (skipped, FX2 not loaded)");
                }
            }
            Err(e) => println!("  Failed to open: {}", e),
        }
    }

    for i in 0..exi_count {
        println!("\nOpening EXI device {}...", i);
        match ndev::exitousb::open(i) {
            Ok(exi) => {
                println!("  Handle: valid");
                println!("  Total endpoints: {}", exi.usb.num_endpoints);
                print!("  Endpoint addresses:");
                for j in 0..exi.usb.num_endpoints as usize {
                    print!(" 0x{:02X}", exi.usb.ep_addrs[j]);
                }
                println!();
                println!(
                    "  bcdDevice: 0x{:04X}",
                    exi.usb.bcd_device
                );

                let fx2_programmed = !exi.usb.needs_fx2_firmware();
                println!(
                    "  FX2 programmed: {}",
                    if fx2_programmed { "yes" } else { "no" }
                );

                if fx2_programmed {
                    match exi.usb.check_fpga_programmed() {
                        Ok(fpga) => println!(
                            "  FPGA programmed: {}",
                            if fpga { "yes" } else { "no" }
                        ),
                        Err(e) => println!("  FPGA programmed: (check failed: {})", e),
                    }

                    match exi.get_status() {
                        Ok(s) => println!("  EXI Status: 0x{:08X}", s),
                        Err(e) => println!("  EXI Status: (read failed: {})", e),
                    }
                    if let Ok(dt) = exi.get_device_type() {
                        println!("  Device type: 0x{:04X}", dt);
                    }
                    if let Ok(sv) = exi.get_system_version() {
                        println!("  System version: 0x{:04X}", sv);
                    }
                } else {
                    println!("  FPGA programmed: (skipped, FX2 not loaded)");
                    println!("  EXI Status: (skipped, FX2 not loaded)");
                }
            }
            Err(e) => println!("  Failed to open: {}", e),
        }
    }

    println!("\nDone.");
}
