use ndev::usb;
use ndev::{NDEV_DI_PID, NDEV_EXI_PID, NDEV_VID};
use std::env;
use std::fs;
use std::process;

fn usage(prog: &str) {
    eprintln!(
        "Usage: {} <command> [options]\n\n\
         Commands:\n  \
           fx2 <di|exi> <index> <firmware.bin>   Load FX2 firmware\n  \
           fpga <di|exi> <index> <bitstream.bin>  Program FPGA\n\n\
         Examples:\n  \
           {} fx2 di 0 DITOUSB_fx2.bin\n  \
           {} fpga di 0 DITOUSB_fpga.bin",
        prog, prog, prog
    );
}

fn main() {
    env_logger::init();
    let args: Vec<String> = env::args().collect();

    if args.len() < 5 {
        usage(&args[0]);
        process::exit(1);
    }

    let command = &args[1];
    let devtype = &args[2];
    let index: usize = args[3].parse().unwrap_or_else(|_| {
        eprintln!("Invalid device index: {}", args[3]);
        process::exit(1);
    });
    let fw_path = &args[4];

    let pid = match devtype.as_str() {
        "di" => NDEV_DI_PID,
        "exi" => NDEV_EXI_PID,
        _ => {
            eprintln!("Unknown device type: {} (use 'di' or 'exi')", devtype);
            process::exit(1);
        }
    };

    if let Err(e) = usb::init() {
        eprintln!("Failed to initialize USB: {}", e);
        process::exit(1);
    }

    let fw_data = fs::read(fw_path).unwrap_or_else(|e| {
        eprintln!("Failed to load firmware: {}: {}", fw_path, e);
        process::exit(1);
    });

    println!("Loaded {} ({} bytes)", fw_path, fw_data.len());

    let mut dev = usb::open(NDEV_VID, pid, index).unwrap_or_else(|e| {
        eprintln!("Failed to open {} device {}: {}", devtype, index, e);
        process::exit(1);
    });

    println!(
        "Opened {} device {} (endpoints: OUT=0x{:02X} IN=0x{:02X})",
        devtype, index, dev.ep_bulk_out, dev.ep_bulk_in
    );

    let result = match command.as_str() {
        "fx2" => {
            println!("Downloading FX2 firmware ({} bytes)...", fw_data.len());
            dev.download_fx2_firmware(&fw_data)
        }
        "fpga" => {
            println!("Programming FPGA ({} bytes)...", fw_data.len());
            dev.program_fpga(&fw_data)
        }
        _ => {
            eprintln!("Unknown command: {}", command);
            process::exit(1);
        }
    };

    match result {
        Ok(()) => println!("{} complete.", command),
        Err(e) => {
            eprintln!("{} failed: {}", command, e);
            process::exit(1);
        }
    }
}
