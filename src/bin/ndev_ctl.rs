use ndev::usb;
use ndev::{ditousb, exitousb, firmware};
use ndev::{NDEV_DI_PID, NDEV_EXI_PID, NDEV_VID};
use std::env;
use std::path::PathBuf;
use std::process;

fn usage(prog: &str) {
    eprintln!("Usage: {} <command> [options]", prog);
    eprintln!();
    eprintln!("Commands:");
    eprintln!("  reset [-d <idx>]                Reset the console (via EXI HRESET)");
    eprintln!("  eject [-d <idx>]                Simulate disc eject");
    eprintln!("  insert [-d <idx>]               Simulate disc insert");
    eprintln!("  cover-open [-d <idx>]            Open disc cover");
    eprintln!("  cover-close [-d <idx>]           Close disc cover");
    eprintln!("  status [-d <idx>]                Read DI/EXI status registers");
    eprintln!();
    eprintln!("Options:");
    eprintln!("  -d <index>         Device index (default: 0)");
    eprintln!("  -f <dir>           Firmware directory (for auto-init)");
    eprintln!("  --no-fw            Skip automatic firmware upload");
    eprintln!("  --stock-fw         Upload FX2 firmware unchanged");
    eprintln!("  -v                 Verbose output");
}

struct Opts {
    command: String,
    device_index: usize,
    firmware_dir: Option<PathBuf>,
    skip_firmware: bool,
    verbose: bool,
}

fn parse_args() -> Opts {
    let args: Vec<String> = env::args().collect();

    if args.len() < 2 {
        usage(&args[0]);
        process::exit(1);
    }

    let mut device_index = 0usize;
    let mut firmware_dir: Option<PathBuf> = None;
    let mut skip_firmware = false;
    let mut verbose = false;
    let mut command: Option<String> = None;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-d" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: -d requires an argument");
                    process::exit(1);
                }
                device_index = args[i].parse().unwrap_or_else(|_| {
                    eprintln!("Invalid device index: {}", args[i]);
                    process::exit(1);
                });
            }
            "-f" | "--firmware-dir" => {
                i += 1;
                if i >= args.len() {
                    eprintln!("Error: -f requires an argument");
                    process::exit(1);
                }
                firmware_dir = Some(PathBuf::from(&args[i]));
            }
            "--no-fw" => skip_firmware = true,
            "--stock-fw" => firmware::use_stock_firmware(),
            "-v" => verbose = true,
            "-h" | "--help" => {
                usage(&args[0]);
                process::exit(0);
            }
            other => {
                if other.starts_with('-') {
                    eprintln!("Unknown option: {}", other);
                    usage(&args[0]);
                    process::exit(1);
                }
                if command.is_none() {
                    command = Some(other.to_string());
                } else {
                    eprintln!("Unexpected argument: {}", other);
                    process::exit(1);
                }
            }
        }
        i += 1;
    }

    let command = command.unwrap_or_else(|| {
        eprintln!("Error: no command specified");
        usage(&args[0]);
        process::exit(1);
    });

    Opts {
        command,
        device_index,
        firmware_dir,
        skip_firmware,
        verbose,
    }
}

fn open_exi(opts: &Opts) -> exitousb::ExiDevice {
    if opts.skip_firmware {
        exitousb::open(opts.device_index).unwrap_or_else(|e| {
            eprintln!("Failed to open EXI device {}: {}", opts.device_index, e);
            process::exit(1);
        })
    } else {
        firmware::ensure_exi_ready(
            opts.device_index,
            opts.firmware_dir.as_deref(),
            opts.verbose,
        )
        .unwrap_or_else(|e| {
            eprintln!("Failed to initialize EXI device {}: {}", opts.device_index, e);
            process::exit(1);
        })
    }
}

fn open_di(opts: &Opts) -> ditousb::DiDevice {
    if opts.skip_firmware {
        ditousb::open(opts.device_index).unwrap_or_else(|e| {
            eprintln!("Failed to open DI device {}: {}", opts.device_index, e);
            process::exit(1);
        })
    } else {
        firmware::ensure_di_ready(
            opts.device_index,
            opts.firmware_dir.as_deref(),
            opts.verbose,
        )
        .unwrap_or_else(|e| {
            eprintln!("Failed to initialize DI device {}: {}", opts.device_index, e);
            process::exit(1);
        })
    }
}

fn cmd_reset(opts: &Opts) {
    let exi = open_exi(opts);
    exi.console_reset().unwrap_or_else(|e| {
        eprintln!("Reset failed: {}", e);
        process::exit(1);
    });
    eprintln!("Console reset sent.");
}

fn cmd_eject(opts: &Opts) {
    let di = open_di(opts);
    di.simulate_disc_eject().unwrap_or_else(|e| {
        eprintln!("Eject failed: {}", e);
        process::exit(1);
    });
    eprintln!("Disc eject simulated.");
}

fn cmd_insert(opts: &Opts) {
    let di = open_di(opts);
    di.simulate_disc_insert().unwrap_or_else(|e| {
        eprintln!("Insert failed: {}", e);
        process::exit(1);
    });
    eprintln!("Disc insert simulated.");
}

fn cmd_cover_open(opts: &Opts) {
    let di = open_di(opts);
    di.set_cover_open(true).unwrap_or_else(|e| {
        eprintln!("Cover open failed: {}", e);
        process::exit(1);
    });
    eprintln!("Cover opened.");
}

fn cmd_cover_close(opts: &Opts) {
    let di = open_di(opts);
    di.set_cover_open(false).unwrap_or_else(|e| {
        eprintln!("Cover close failed: {}", e);
        process::exit(1);
    });
    eprintln!("Cover closed.");
}

fn cmd_status(opts: &Opts) {
    let di_count = usb::enumerate::<fn(&str) -> bool>(NDEV_VID, NDEV_DI_PID, None)
        .unwrap_or(0);
    let exi_count = usb::enumerate::<fn(&str) -> bool>(NDEV_VID, NDEV_EXI_PID, None)
        .unwrap_or(0);

    eprintln!("DI devices:  {}", di_count);
    eprintln!("EXI devices: {}", exi_count);

    if di_count > opts.device_index {
        match ditousb::open(opts.device_index) {
            Ok(di) => {
                match di.get_status() {
                    Ok(s) => eprintln!("DI  status:  0x{:04X}", s),
                    Err(e) => eprintln!("DI  status:  error ({})", e),
                }
                match di.get_control() {
                    Ok(c) => {
                        let cover = if c & 0x08 != 0 { "closed" } else { "open" };
                        let eject = if c & 0x10 != 0 { "active" } else { "inactive" };
                        let busy = if c & 0x80 != 0 { "yes" } else { "no" };
                        eprintln!("DI  control: 0x{:04X} (cover={}, eject={}, busy={})", c, cover, eject, busy);
                    }
                    Err(e) => eprintln!("DI  control: error ({})", e),
                }
                match di.read_register(0x1E, 1) {
                    Ok(data) => {
                        let ver = u16::from_le_bytes([data[0], data[1]]);
                        eprintln!("DI  FPGA:    0x{:04X}", ver);
                    }
                    Err(e) => eprintln!("DI  FPGA:    error ({})", e),
                }
            }
            Err(e) => eprintln!("DI  open:    error ({})", e),
        }
    }

    if exi_count > opts.device_index {
        match exitousb::open(opts.device_index) {
            Ok(exi) => {
                match exi.get_status() {
                    Ok(s) => eprintln!("EXI status:  0x{:08X}", s),
                    Err(e) => eprintln!("EXI status:  error ({})", e),
                }
                match exi.read_register(0x00, 1) {
                    Ok(data) => {
                        let val = u16::from_le_bytes([data[0], data[1]]);
                        let hreset = if val & 0x80 != 0 { "deasserted" } else { "asserted" };
                        eprintln!("EXI reg0:    0x{:04X} (HRESET={})", val, hreset);
                    }
                    Err(e) => eprintln!("EXI reg0:    error ({})", e),
                }
                match exi.get_system_version() {
                    Ok(v) => eprintln!("EXI sysver:  0x{:04X}", v),
                    Err(e) => eprintln!("EXI sysver:  error ({})", e),
                }
            }
            Err(e) => eprintln!("EXI open:    error ({})", e),
        }
    }
}

fn main() {
    env_logger::init();

    let opts = parse_args();

    if let Err(e) = usb::init() {
        eprintln!("Failed to initialize USB: {}", e);
        process::exit(1);
    }

    match opts.command.as_str() {
        "reset" => cmd_reset(&opts),
        "eject" => cmd_eject(&opts),
        "insert" => cmd_insert(&opts),
        "cover-open" => cmd_cover_open(&opts),
        "cover-close" => cmd_cover_close(&opts),
        "status" => cmd_status(&opts),
        other => {
            eprintln!("Unknown command: {}", other);
            usage(&env::args().next().unwrap_or_default());
            process::exit(1);
        }
    }
}
