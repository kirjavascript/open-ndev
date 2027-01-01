#[path = "ndev_run/package.rs"]
mod package;

use ndev::dlffile;
use ndev::firmware;
use ndev::odem;
use ndev::usb;
use std::env;
use std::path::{Path, PathBuf};
use std::process::{self, ExitCode};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::Duration;

fn usage(prog: &str) {
    eprintln!(
        "Usage: {} [options] <disc-image|program.dol|program.elf>",
        prog
    );
    eprintln!("\nOptions:");
    eprintln!("  -d <index>   DI device index (default: 0)");
    eprintln!("  -f <dir>     Firmware directory");
    eprintln!("  --gc         Run a native GameCube DOL");
    eprintln!("  --no-fw      Skip automatic firmware upload");
    eprintln!("  --stock-fw   Upload FX2 firmware unchanged");
    eprintln!("  -en          Enable (start emulation) [default]");
    eprintln!("  -enfw        Enable with firmware upload [default when -f not given]");
    eprintln!("  -v           Verbose output");
    eprintln!("  -h           Show this help");
    eprintln!("\nWii DOL/ELF and retail Wii discs: install rvthtool on PATH.");
}

fn main() -> ExitCode {
    env_logger::init();
    let args: Vec<String> = env::args().collect();

    let mut device_index = 0usize;
    let mut verbose = false;
    let mut disc_path: Option<String> = None;
    let mut firmware_dir: Option<PathBuf> = None;
    let mut gc = false;
    let mut skip_firmware = false;

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "-d" => {
                i += 1;
                if let Some(s) = args.get(i) {
                    device_index = s.parse().unwrap_or(0);
                }
            }
            "-f" => {
                i += 1;
                firmware_dir = args.get(i).map(PathBuf::from);
            }
            "--gc" => gc = true,
            "--no-fw" => skip_firmware = true,
            "--stock-fw" => firmware::use_stock_firmware(),
            "-en" | "-enfw" => {}
            "-v" => verbose = true,
            "-h" | "--help" => {
                usage(&args[0]);
                return ExitCode::SUCCESS;
            }
            other if !other.starts_with('-') => {
                disc_path = Some(other.to_string());
            }
            other => {
                eprintln!("Unknown option: {}", other);
                usage(&args[0]);
                process::exit(1);
            }
        }
        i += 1;
    }

    let disc_path = disc_path.unwrap_or_else(|| {
        eprintln!("Error: no disc image or executable specified");
        usage(&args[0]);
        process::exit(1);
    });

    match run(
        Path::new(&disc_path),
        gc,
        device_index,
        firmware_dir.as_deref(),
        skip_firmware,
        verbose,
    ) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("ndev-run: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(
    input: &Path,
    gc: bool,
    device_index: usize,
    firmware_dir: Option<&Path>,
    skip_firmware: bool,
    verbose: bool,
) -> ndev::Result<()> {
    let stop = ndev::image::stop_flag()?;
    let image = package::build(input, gc, &stop)?;
    let path = match &image {
        Some(image) => image.path.clone(),
        None => ndev::image::convert(input, &stop)?,
    };
    if stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    let disc = dlffile::open(&path)?;
    usb::init()?;

    let di = if skip_firmware {
        ndev::ditousb::open(device_index)?
    } else {
        let _exi = firmware::ensure_all_exi_ready(firmware_dir, verbose).unwrap_or_else(|e| {
            if verbose {
                eprintln!("Warning: EXI init: {}", e);
            }
            Vec::new()
        });
        firmware::ensure_di_ready(device_index, firmware_dir, verbose)?
    };

    if verbose {
        eprintln!("Starting emulation: {}", input.display());
    }
    disc.print_disc_info();

    let mut emu = odem::create_with_start(di, disc, verbose)?;

    eprintln!("Running. Press Ctrl+C to stop.");
    while emu.is_running() && !stop.load(Ordering::SeqCst) {
        thread::sleep(Duration::from_millis(2));
    }

    emu.stop();
    Ok(())
}
