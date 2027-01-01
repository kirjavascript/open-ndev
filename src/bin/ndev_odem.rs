use ndev::dlffile;
use ndev::firmware;
use ndev::odem;
use ndev::usb;
use std::env;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

fn usage(prog: &str) {
    eprintln!("Usage: {} [options] <disc-image>", prog);
    eprintln!("\nOptions:");
    eprintln!("  -d <index>         DI device index (default: 0)");
    eprintln!("  -f <dir>           Firmware directory");
    eprintln!("  --no-fw            Skip automatic firmware upload");
    eprintln!("  --stock-fw         Upload FX2 firmware unchanged");
    eprintln!("  --ndev-offset      Apply 32KB offset for NDEV disc images (auto-detect)");
    eprintln!("  -v                 Verbose output");
    eprintln!("  -h                 Show this help");
    eprintln!("\nSupported formats: .dlf, .gcm, .iso, .rvm, .rpf, .rvz, .wbfs, .wia, .gcz, .ciso, .tgc, .nfs");
    eprintln!("\nNDEV disc images:");
    eprintln!("  Wii devkit discs have a 32KB (0x8000) header. This is auto-detected");
    eprintln!("  if the file starts with FF FF 00 00. Use --ndev-offset to force.");
    eprintln!("\nFirmware search order:");
    eprintln!("  1. Path from -f option");
    eprintln!("  2. <executable-dir>/firmware/");
    eprintln!("  3. ./firmware/");
    eprintln!("  4. /usr/share/ndev/firmware/");
    eprintln!("  5. /usr/local/share/ndev/firmware/");
}

fn main() {
    env_logger::init();
    let args: Vec<String> = env::args().collect();

    let mut device_index = 0usize;
    let mut verbose = false;
    let mut disc_path: Option<String> = None;
    let mut firmware_dir: Option<PathBuf> = None;
    let mut skip_firmware = false;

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
                return;
            }
            other => {
                if other.starts_with('-') {
                    eprintln!("Unknown option: {}", other);
                    usage(&args[0]);
                    process::exit(1);
                }
                disc_path = Some(other.to_string());
            }
        }
        i += 1;
    }

    let disc_path = disc_path.unwrap_or_else(|| {
        eprintln!("Error: no disc image specified");
        usage(&args[0]);
        process::exit(1);
    });

    if let Err(e) = run(
        Path::new(&disc_path),
        device_index,
        firmware_dir.as_deref(),
        skip_firmware,
        verbose,
    ) {
        eprintln!("ndev-odem: {disc_path}: {e}");
        process::exit(1);
    }
}

fn run(
    input: &Path,
    device_index: usize,
    firmware_dir: Option<&Path>,
    skip_firmware: bool,
    verbose: bool,
) -> ndev::Result<()> {
    let stop = ndev::image::stop_flag()?;
    let path = ndev::image::convert(input, &stop)?;
    if stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    let disc = dlffile::open(&path)?;
    usb::init()?;

    let di = if skip_firmware {
        ndev::ditousb::open(device_index)?
    } else {
        if verbose {
            eprintln!("Initializing EXI devices...");
        }
        let _exi_devices =
            firmware::ensure_all_exi_ready(firmware_dir, verbose).unwrap_or_else(|e| {
                eprintln!("Warning: EXI init failed: {}", e);
                Vec::new()
            });

        firmware::ensure_di_ready(device_index, firmware_dir, verbose)?
    };
    eprintln!("DI device ready (index {})", device_index);

    let disc_size = disc.get_size();
    eprintln!(
        "Disc image: {} ({} bytes, {} entries)",
        input.display(),
        disc_size,
        disc.num_entries()
    );
    disc.print_disc_info();

    let mut emu = odem::create_with_start(di, disc, verbose)?;

    eprintln!("Emulation running. Press Ctrl+C to stop.");

    while emu.is_running() && !stop.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(2));
    }

    eprintln!("\nStopping emulator...");
    emu.stop();
    eprintln!("Done.");
    Ok(())
}
