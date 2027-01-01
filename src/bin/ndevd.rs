#[path = "ndevd/connection.rs"]
mod connection;
#[path = "ndevd/control.rs"]
mod control;
#[path = "ndevd/drive.rs"]
mod drive;
#[path = "ndevd/http.rs"]
mod http;
#[path = "ndevd/library.rs"]
mod library;
#[path = "ndev_run/package.rs"]
mod package;
#[path = "ndevd/ui.rs"]
mod ui;
#[path = "ndevd/verify.rs"]
mod verify;

use library::Library;
use ndev::{ditousb, dlffile, exitousb::ExiDevice, firmware, image, odem};
use std::env;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::sleep;
use std::time::{Duration, Instant};

const MENU: &[u8] = include_bytes!("../../launcher/menu.bin");
const REPORT: u32 = u32::from_be_bytes(*b"NDV2");
const FRAME: u32 = u32::from_be_bytes(*b"HOS2");
const MAX_FRAME: usize = 6144;

fn header(magic: u32, session: u32, a: u32, b: u32, c: u32, pointer: u32, state: u32) -> [u8; 32] {
    let mut data = [0; 32];
    let mut check = !0;
    for (chunk, value) in data
        .chunks_exact_mut(4)
        .zip([magic, session, a, b, c, pointer, state])
    {
        chunk.copy_from_slice(&value.to_be_bytes());
        check ^= value;
    }
    data[28..].copy_from_slice(&check.to_be_bytes());
    data
}

#[derive(Debug, PartialEq)]
struct Report {
    session: u32,
    buttons: u32,
    displayed: u32,
    ticks: u32,
    pointer: Option<(u16, u16)>,
    battery: Option<(u8, u8)>,
    have_ios: bool,
}

fn report(data: &[u8]) -> Option<Report> {
    if data.len() != 32 {
        return None;
    }
    let word = |i: usize| u32::from_be_bytes(data[i..i + 4].try_into().unwrap());
    let (session, buttons, displayed, ticks) = (word(4), word(8), word(12), word(16));
    let pos = word(20);
    let pointer = match ((pos >> 16) as u16, pos as u16) {
        (0, 0) => None,
        (x @ 0x8000..=0x827f, y @ 0..=479) => Some((x & 0x7fff, y)),
        _ => return None,
    };
    let state = word(24);
    let battery = match (state & 0x7fffffff) >> 8 {
        0 if state as u8 == 0 => None,
        n @ 1..=4 => Some((n as u8, (state as u8).div_ceil(48).min(4))),
        _ => return None,
    };
    if session == 0 || data != header(REPORT, session, buttons, displayed, ticks, pos, state) {
        return None;
    }
    Some(Report {
        session,
        buttons,
        displayed,
        ticks,
        pointer,
        battery,
        have_ios: state >> 31 != 0,
    })
}

fn present(exi: &ExiDevice, session: u32, id: u32, mut data: Vec<u8>) -> ndev::Result<()> {
    let len = data.len();
    if len > MAX_FRAME {
        return Err(io::Error::other("Menu exceeds EXI frame buffer").into());
    }
    let digest = data
        .iter()
        .fold(0u32, |v, &b| v.wrapping_mul(31).wrapping_add(u32::from(b)));
    data.resize(len.next_multiple_of(32), 0);
    // The client polls the header, so publish it only after the complete payload.
    for (i, chunk) in data.chunks(256).enumerate() {
        exi.write_shared_memory(64 + i as u32 * 256, chunk.len() as u32, chunk)?;
    }
    exi.write_shared_memory(
        32,
        32,
        &header(FRAME, session, id, len as u32, digest, 0, 0),
    )
}

struct Disc {
    file: dlffile::DiscFile,
    _image: Option<image::Image>,
    warning: Option<String>,
}

fn open_disc(path: &Path) -> ndev::Result<dlffile::DiscFile> {
    if dlffile::detect_type(path) != dlffile::DiscType::Dlf
        && path.metadata()?.len() < dlffile::SDK_HEADER_SIZE
    {
        return Err(io::Error::other("Truncated disc image").into());
    }
    dlffile::open(path)
}

fn prepare(
    input: &Path,
    gc: bool,
    installed: Option<&[u8; 32]>,
    stop: &AtomicBool,
    update: &mut dyn FnMut(image::Progress),
) -> ndev::Result<Disc> {
    let image = package::build(input, gc, stop)?;
    let path = match &image {
        Some(file) => file.path.clone(),
        None => image::convert_with_progress(input, stop, Some(update))?,
    };
    let file = open_disc(&path)?;
    let warning = if image.is_some() || file.disc_type == dlffile::DiscType::Dlf {
        None
    } else {
        verify::missing(verify::inspect(&file)?, installed).map(|slot| format!("IOS{slot} MISSING"))
    };
    Ok(Disc {
        file,
        warning,
        _image: image,
    })
}

fn switch(
    file: dlffile::DiscFile,
    insertion: odem::Insertion,
    reset: &ExiDevice,
    verbose: bool,
    stop: &AtomicBool,
) -> ndev::Result<odem::Odem> {
    file.print_disc_info();
    let emu = odem::create_with_insertion(ditousb::open(0)?, file, verbose, insertion)?;
    sleep(insertion.duration() + Duration::from_millis(100));
    if !stop.load(Ordering::Relaxed) {
        reset.console_reset()?;
        eprintln!("Reset sent. Serving selected image.");
    }
    Ok(emu)
}

// MrEXI carries shared RAM, but only the EXI2 bridge drives HRESET.
fn bridge_order(versions: [u16; 2]) -> io::Result<(usize, usize)> {
    match versions {
        [0x0201, 0x0101] => Ok((0, 1)),
        [0x0101, 0x0201] => Ok((1, 0)),
        _ => Err(io::Error::other(format!(
            "Expected MrEXI and EXI2, got {versions:04x?}"
        ))),
    }
}

fn launcher_image() -> io::Result<image::Image> {
    use std::io::Write;

    let menu = image::Image::new()?;
    let mut file = std::fs::File::create_new(&menu.path)?;
    file.write_all(MENU)?;
    file.set_len(package::DISC_SIZE)?;
    Ok(menu)
}

fn main() -> ndev::Result<()> {
    let mut args = env::args_os().skip(1);
    let mut dir = None;
    let mut fw = None;
    let mut hbc = None;
    let mut verbose = false;
    let mut attach = false;
    let mut preview = None;
    let mut http = None;
    let mut origin = None;
    let usage = "Usage: ndevd [--attach | --preview <index>] [--http 127.0.0.1:8080 [--origin https://host]] [-v] [--stock-fw] [-f firmware] [--hbc hbc-launch.dol] <folder>";
    while let Some(arg) = args.next() {
        let mut path = || {
            args.next()
                .map(PathBuf::from)
                .ok_or_else(|| io::Error::other(usage))
        };
        match arg.to_str() {
            Some("-v") => verbose = true,
            Some("--stock-fw") => firmware::use_stock_firmware(),
            Some("--http") => {
                http = Some(
                    path()?
                        .to_string_lossy()
                        .parse()
                        .map_err(|_| io::Error::other("Expected --http IP:port"))?,
                )
            }
            Some("--origin") => origin = Some(path()?.to_string_lossy().into_owned()),
            Some("--attach") if preview.is_none() => attach = true,
            Some("--preview") if !attach => {
                preview = Some(
                    args.next()
                        .and_then(|s| s.to_str()?.parse::<usize>().ok())
                        .ok_or_else(|| io::Error::other(usage))?,
                );
            }
            Some("-f") => fw = Some(path()?),
            Some("--hbc") => hbc = Some(path()?),
            Some("-h" | "--help") => {
                eprintln!("{usage}");
                return Ok(());
            }
            _ if dir.is_none() && !arg.as_encoded_bytes().starts_with(b"-") => {
                dir = Some(PathBuf::from(arg))
            }
            _ => return Err(io::Error::other(usage).into()),
        }
    }
    if origin.is_some() && http.is_none() || preview.is_some() && http.is_some() {
        return Err(io::Error::other(usage).into());
    }
    let dir = dir.ok_or_else(|| io::Error::other(usage))?.canonicalize()?;
    let mut library = Library::new(dir.clone(), hbc)?;
    let entries = &library.entries;
    eprintln!("{} entries in {}", entries.len(), dir.display());
    if let Some(index) = preview {
        if index >= entries.len() || std::io::IsTerminal::is_terminal(&io::stdout()) {
            return Err(io::Error::other(
                "Pipe --preview to the preview renderer and specify a zero-based entry index",
            )
            .into());
        }
        io::Write::write_all(
            &mut io::stdout(),
            &ui::draw(
                entries,
                index,
                ui::scroll(0, index, entries.len()),
                None,
                None,
                None,
            ),
        )?;
        return Ok(());
    }
    let stop = image::stop_flag()?;
    let back = std::sync::Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGUSR1, back.clone())?;
    let menu = launcher_image()?;
    if stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    let mut ctl = control::Control::new(http, origin, stop.clone(), verbose)?;
    ctl.library(&library, None, true);
    ndev::usb::init()?;
    let mut retry = connection::Retry::default();
    let mut cold_boot = false;
    let mut selected = 0;
    ctl.finish("disconnected", None);
    eprintln!("Waiting for NDEV USB connections...");
    while !stop.load(Ordering::Relaxed) {
        if library.poll(&mut selected) {
            ctl.library(&library, None, true);
        }
        let manual = matches!(ctl.poll(&library), Some(control::Action::Reconnect));
        let kit = match connection::Kit::detect() {
            Ok(kit) => kit,
            Err(e) => {
                let message = e.to_string();
                if manual || ctl.status.last_error.is_none() {
                    eprintln!("USB discovery failed: {message}");
                    ctl.finish("disconnected", Some(message));
                }
                sleep(Duration::from_millis(500));
                continue;
            }
        };
        if !retry.ready(kit, Instant::now()) && !manual {
            sleep(Duration::from_millis(50));
            continue;
        }
        let Some(kit) = kit else {
            ctl.finish(
                "disconnected",
                Some("Waiting for all three NDEV USB connections".into()),
            );
            continue;
        };
        if !manual {
            ctl.begin("starting");
        }
        eprintln!("Connecting to NDEV...");
        ctl.log("daemon", "info", "Connecting to NDEV");
        if kit.cold {
            cold_boot = true;
        }
        let device = Session {
            cold_boot: &mut cold_boot,
            fw: fw.as_deref(),
            attach: attach && kit.ready,
            verbose,
            stop: &stop,
            back: &back,
            menu: &menu,
        };
        let Err(e) = device.run(&mut ctl, &mut library) else {
            break;
        };
        if stop.load(Ordering::Relaxed) {
            break;
        }
        let connected = ctl.status.hardware.menu_connected || ctl.status.run_id.is_some();
        if connected || !kit.ready {
            attach = false;
        }
        retry.failed(connected);
        eprintln!("NDEV disconnected: {e}. Waiting to reconnect...");
        ctl.clear_run();
        ctl.status.hardware = control::Hardware::default();
        ctl.finish("disconnected", Some(e.to_string()));
        ctl.reject_queued();
        ctl.library(&library, None, false);
    }
    stop.store(true, Ordering::Relaxed);
    Ok(())
}

struct Session<'a> {
    cold_boot: &'a mut bool,
    fw: Option<&'a Path>,
    attach: bool,
    verbose: bool,
    stop: &'a AtomicBool,
    back: &'a AtomicBool,
    menu: &'a image::Image,
}
impl Session<'_> {
    fn run(self, ctl: &mut control::Control, library: &mut Library) -> ndev::Result<()> {
        let Self {
            cold_boot,
            fw,
            attach,
            verbose,
            stop,
            back,
            menu,
        } = self;
        let describe = |di: &ditousb::DiDevice| {
            let mut label = format!("DI {:04x}", di.usb.bcd_device);
            if let Ok(bytes) = di.read_register(0x1e, 1) {
                label.push_str(&format!(
                    " FPGA {}",
                    u16::from_le_bytes([bytes[0], bytes[1]])
                ));
            }
            label
        };
        let (emu, bridges) = if attach {
            if ctl.enabled() {
                let di = ditousb::open(0)?;
                ctl.status.hardware.bridges.push(describe(&di));
            }
            (None, [ndev::exitousb::open(0)?, ndev::exitousb::open(1)?])
        } else {
            let dir = firmware::find_firmware_dir(fw)?;
            // Claim both EXI ports before either firmware upload changes their USB indices.
            let open = |i| ndev::usb::open(ndev::NDEV_VID, ndev::NDEV_EXI_PID, i);
            let (a, b) = (open(0)?, open(1)?);
            let init =
                |dev| firmware::init_exi(dev, &dir, verbose).map(|bridge| (bridge, control::now()));
            let (emu, bridges, mut times) = std::thread::scope(|scope| -> ndev::Result<_> {
                let first = scope.spawn(|| init(a));
                let second = scope.spawn(|| init(b));
                let di = firmware::ensure_di_ready(0, Some(&dir), verbose)?;
                let ready = control::now();
                if ctl.enabled() {
                    ctl.status.hardware.bridges.push(describe(&di));
                }
                // The cover animation only needs DI, not the EXI bridges.
                let emu = odem::create_with_insertion(
                    di,
                    dlffile::open(&menu.path)?,
                    verbose,
                    odem::Insertion::Launcher,
                )?;
                let started = control::now();
                let (a, ta) = first.join().expect("EXI setup thread panicked")?;
                let (b, tb) = second.join().expect("EXI setup thread panicked")?;
                let label = |dev: &ExiDevice| {
                    if dev.usb.bcd_device == 0x0201 {
                        "MrEXI ready"
                    } else {
                        "EXI2 ready"
                    }
                };
                let times = [
                    (ready, "DI ready"),
                    (started, "disc emulation started"),
                    (ta, label(&a)),
                    (tb, label(&b)),
                ];
                Ok((emu, [a, b], times))
            })?;
            times.sort_unstable();
            for (at, label) in times {
                ctl.milestone(label, at);
            }
            (Some(emu), bridges)
        };
        // Firmware upload changes USB addresses, so monitor only the final set.
        let kit = connection::Kit::detect()?
            .filter(|kit| kit.ready)
            .ok_or(ndev::NdevError::NotFound)?;
        let (menu_port, reset_port) =
            bridge_order(bridges.each_ref().map(|dev| dev.usb.bcd_device))?;
        if verbose {
            eprintln!("MrEXI: device {menu_port}, EXI2 reset: device {reset_port}");
        }
        let exi = &bridges[menu_port];
        let reset = &bridges[reset_port];

        ctl.status.hardware.bridges.extend([
            format!("MrEXI {:04x}", exi.usb.bcd_device),
            format!("EXI2 {:04x}", reset.usb.bcd_device),
        ]);
        ctl.publish();
        drive::Device {
            cold_boot: std::mem::take(cold_boot),
            kit,
            exi,
            reset,
            menu_path: &menu.path,
            stop,
            back,
            verbose,
        }
        .drive(emu, library, ctl)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use library::Entry;

    #[test]
    fn reset_uses_exi2_in_either_usb_order() {
        assert_eq!(bridge_order([0x0201, 0x0101]).unwrap(), (0, 1));
        assert_eq!(bridge_order([0x0101, 0x0201]).unwrap(), (1, 0));
        assert!(bridge_order([0x0201, 0x0201]).is_err());
        assert!(bridge_order([0x0201, 0x0100]).is_err());
    }

    #[test]
    fn rejects_incomplete_or_incompatible_reports() {
        let mut bytes = header(REPORT, 3, 0x100, 7, 10, 0, 0);
        assert_eq!(
            report(&bytes),
            Some(Report {
                session: 3,
                buttons: 0x100,
                displayed: 7,
                ticks: 10,
                pointer: None,
                battery: None,
                have_ios: false,
            })
        );
        assert!(report(&bytes[..31]).is_none());
        assert!(report(&header(REPORT - 1, 3, 0, 7, 10, 0, 0)).is_none());
        bytes[29] ^= 1;
        assert!(report(&bytes).is_none());
    }

    #[test]
    fn remote_charge_and_inventory_are_covered_by_the_report_checksum() {
        let mut data = header(REPORT, 1, 0, 0, 1, 0, 0x800004c8);
        let input = report(&data).unwrap();
        assert_eq!(input.battery, Some((4, 4)));
        assert!(input.have_ios);
        data[27] ^= 1;
        assert!(report(&data).is_none());
        assert_eq!(
            report(&header(REPORT, 1, 0, 0, 1, 0, 0x0110))
                .unwrap()
                .battery,
            Some((1, 1))
        );
        assert!(report(&header(REPORT, 1, 0, 0, 1, 0, 0x0501)).is_none());
    }

    #[test]
    fn pointer_only_hits_visible_rows() {
        let mut data = header(REPORT, 1, 0x100, 3, 1, 0x80e60056, 0);
        let point = report(&data).unwrap().pointer.unwrap();
        assert_eq!(point, (230, 86));
        assert_eq!(ui::hit(0, 8, point), Some(0));
        assert_eq!(ui::hit(6, 18, point), Some(6));
        assert_eq!(ui::hit(0, 7, (36, 294)), None);
        assert_eq!(ui::hit(0, 20, (602, 124)), None);
        assert_eq!(ui::hit(0, 20, (36, 83)), None);
        assert_eq!(ui::hit(6, 20, (591, 383)), Some(15));
        assert_eq!(ui::hit(6, 20, (591, 384)), None);
        data[21] ^= 1;
        assert!(report(&data).is_none());
        for bad in [1, 0x82800000, 0x800001e0] {
            assert!(report(&header(REPORT, 1, 0, 3, 1, bad, 0)).is_none());
        }
    }

    #[test]
    fn jumps_move_ten_rows_and_stop_at_the_ends_before_wrapping() {
        assert_eq!(ui::jump(2, 16, 0x20), Some(12));
        assert_eq!(ui::jump(12, 16, 0x40), Some(2));
        assert_eq!(ui::jump(0, 16, 0x40), Some(15));
        assert_eq!(ui::jump(15, 16, 0x20), Some(0));
        assert_eq!(ui::jump(11, 16, 0x20), Some(15));
        assert_eq!(ui::jump(3, 16, 0x40), Some(0));
        assert_eq!(ui::jump(3, 10, 0x20), None);
        assert_eq!(ui::jump(3, 12, 0x60), None);
    }

    #[test]
    fn scrolling_keeps_the_selection_visible_after_wrap_and_rescan() {
        assert_eq!(ui::navigate(0, 11, 8), 10);
        assert_eq!(ui::navigate(10, 11, 4), 0);
        assert_eq!(ui::navigate(7, 11, 4), 8);
        assert_eq!(ui::navigate(6, 11, 8), 5);
        assert_eq!(ui::scroll(0, 10, 21), 1);
        assert_eq!(ui::scroll(1, 9, 21), 1);
        assert_eq!(ui::scroll(11, 0, 21), 0);
        assert_eq!(ui::scroll(11, 5, 6), 0);
        assert_eq!(ui::scroll(11, 0, 0), 0);
    }

    #[test]
    fn progress_only_updates_the_footer() {
        for stage in [
            image::Progress::Reading,
            image::Progress::Joining(5),
            image::Progress::Expanding(100),
            image::Progress::Converting(47),
            image::Progress::Verifying(42),
            image::Progress::Finalising,
        ] {
            let bytes = ui::progress(stage, 3);
            assert!(bytes.len() < 512);
            assert_eq!(bytes.len() % 4, 0);
            assert_eq!(u16::from_be_bytes(bytes[6..8].try_into().unwrap()), 400);
        }
        assert_ne!(
            ui::progress(image::Progress::Reading, 0),
            ui::progress(image::Progress::Reading, 1)
        );
    }

    #[test]
    fn longest_list_fits_the_client() {
        let entries: Vec<_> = (0..20)
            .map(|_| Entry {
                path: PathBuf::new(),
                gc: false,
                ios: None,
                kind: "WII ELF",
                label: "X".repeat(39),
            })
            .collect();
        let data = ui::draw(
            &entries,
            0,
            0,
            Some("FAILED - CHECK HOST"),
            Some((1, 4)),
            None,
        );
        assert!(data.len().next_multiple_of(32) <= MAX_FRAME);
        assert_eq!(data.len() % 4, 0);
    }

    #[test]
    fn bundled_disc_contains_the_current_launcher() -> Result<(), Box<dyn std::error::Error>> {
        let menu = launcher_image()?;
        let file = std::fs::File::open(&menu.path)?;
        assert_eq!(file.metadata()?.len(), package::DISC_SIZE);
        assert_eq!(verify::ios(&file, 0)?, 33);
        let options = nod::OpenOptions {
            validate_hashes: true,
            ..Default::default()
        };
        let disc = nod::Disc::new_with_options(&menu.path, &options)?;
        let mut partition = disc.open_partition_kind(nod::PartitionKind::Data)?;
        let meta = partition.meta()?;
        let app = include_bytes!("ndev_run/apploader.img");
        assert_eq!(&meta.raw_apploader[..10], &app[..10]);
        let banner = b"open-ndev for Linux";
        let start = app.windows(banner.len()).position(|s| s == banner).unwrap();
        assert_eq!(
            &meta.raw_apploader[start..start + 84],
            &app[start..start + 84]
        );
        let mut dol = package::executable::elf_to_dol(include_bytes!("../../launcher/menu.elf"))?;
        package::executable::prepare_dol(&mut dol)?;
        assert!(
            dol.starts_with(&meta.raw_dol) && dol[meta.raw_dol.len()..].iter().all(|&b| b == 0)
        );
        Ok(())
    }
}
