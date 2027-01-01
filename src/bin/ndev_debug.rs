use ndev::exitousb;
use ndev::firmware;
use ndev::usb;
use std::env;
use std::io::{self, Write};
use std::path::PathBuf;
use std::process;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::Duration;

fn usage(prog: &str) {
    eprintln!("Usage: {} [options]", prog);
    eprintln!("\nOptions:");
    eprintln!("  -d <index>         EXI device index (default: 0)");
    eprintln!("  -f <dir>           Firmware directory");
    eprintln!("  --no-fw            Skip automatic firmware upload");
    eprintln!("  --stock-fw         Upload FX2 firmware unchanged");
    eprintln!("  --words            Print each EXI mailbox word in hex");
    eprintln!("  --no-timestamps    Don't print timestamps");
    eprintln!("  -h                 Show this help");
    eprintln!("\nReads debug output from GameCube/Wii console via EXI channel.");
}

fn append_word(buffer: &mut String, word: u32, mut emit: impl FnMut(&str)) {
    for byte in word.to_be_bytes() {
        match byte {
            b'\n' => {
                emit(buffer);
                buffer.clear();
            }
            b'\t' | b' '..=b'~' => buffer.push(byte as char),
            _ => {}
        }
    }
}

fn main() {
    env_logger::init();
    let args: Vec<String> = env::args().collect();

    let mut device_index = 0usize;
    let mut firmware_dir: Option<PathBuf> = None;
    let mut skip_firmware = false;
    let mut timestamps = true;
    let mut words = false;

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
            "--words" => words = true,
            "--no-timestamps" => timestamps = false,
            "-h" | "--help" => {
                usage(&args[0]);
                return;
            }
            other => {
                eprintln!("Unknown option: {}", other);
                usage(&args[0]);
                process::exit(1);
            }
        }
        i += 1;
    }

    if let Err(e) = usb::init() {
        eprintln!("Failed to initialize USB: {}", e);
        process::exit(1);
    }

    let exi = if skip_firmware {
        exitousb::open(device_index).unwrap_or_else(|e| {
            eprintln!("Failed to open EXI device {}: {}", device_index, e);
            process::exit(1);
        })
    } else {
        let devices = firmware::ensure_all_exi_ready(firmware_dir.as_deref(), false)
            .unwrap_or_else(|e| {
                eprintln!("Failed to initialize EXI devices: {}", e);
                process::exit(1);
            });

        if device_index >= devices.len() {
            eprintln!(
                "Error: device index {} out of range (found {} devices)",
                device_index,
                devices.len()
            );
            process::exit(1);
        }

        devices.into_iter().nth(device_index).unwrap()
    };

    eprintln!("EXI device {} ready", device_index);
    eprintln!("Reading debug output (Ctrl+C to stop)...\n");

    let stop = Arc::new(AtomicBool::new(false));
    let stop_clone = stop.clone();
    signal_hook::flag::register(signal_hook::consts::SIGINT, stop_clone).ok();
    let stop_clone2 = stop.clone();
    signal_hook::flag::register(signal_hook::consts::SIGTERM, stop_clone2).ok();

    let stdout = io::stdout();
    let mut handle = stdout.lock();
    let mut buffer = String::new();
    let start_time = std::time::Instant::now();

    let mut print_line = |line: &str| {
        if timestamps {
            write!(handle, "[{:8.3}] ", start_time.elapsed().as_secs_f64()).ok();
        }
        writeln!(handle, "{line}").ok();
        handle.flush().ok();
    };

    while !stop.load(Ordering::SeqCst) {
        match exi.try_read_rxd() {
            Ok(Some(word)) if words => print_line(&format!("0x{word:08X}")),
            Ok(Some(word)) => append_word(&mut buffer, word, &mut print_line),
            Ok(None) => thread::sleep(Duration::from_micros(100)),
            Err(e) => {
                eprintln!("\nFailed to read EXI mailbox: {e}");
                break;
            }
        }
    }

    if !buffer.is_empty() {
        print_line(&buffer);
    }

    eprintln!("\nStopped.");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_console_order_across_mailbox_words() {
        let mut buffer = String::new();
        let mut lines = Vec::new();
        for word in [0x42433031, 0x0a420a43, 0xff000044, 0x0a] {
            append_word(&mut buffer, word, |line| lines.push(line.to_owned()));
        }
        assert_eq!(lines, ["BC01", "B", "CD"]);
        assert!(buffer.is_empty());
    }
}
