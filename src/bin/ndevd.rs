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

const MENU: &[u8] = include_bytes!("../../launcher/menu.elf");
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

fn prepare(
    input: &Path,
    gc: bool,
    cache: &mut verify::Cache,
    installed: Option<&[u8; 32]>,
    stop: &AtomicBool,
    update: &mut dyn FnMut(image::Progress),
) -> ndev::Result<Disc> {
    let image = package::build(input, gc, stop)?;
    let path = match &image {
        Some(file) => file.path.clone(),
        None => image::convert_with_progress(input, stop, Some(update))?,
    };
    if dlffile::detect_type(&path) != dlffile::DiscType::Dlf
        && path.metadata()?.len() < dlffile::SDK_HEADER_SIZE
    {
        return Err(io::Error::other("Truncated disc image").into());
    }
    let file = dlffile::open(&path)?;
    let warning = if image.is_some() || file.disc_type == dlffile::DiscType::Dlf {
        None
    } else {
        cache.check(&file, installed, stop, update)?
    };
    Ok(Disc {
        file,
        warning,
        _image: image,
    })
}

fn serve(
    exi: &ExiDevice,
    library: &mut Library,
    cache: &mut verify::Cache,
    stop: &AtomicBool,
    verbose: bool,
) -> ndev::Result<Option<Disc>> {
    let mut last = None;
    let mut selected = 0;
    let mut held = 0;
    let mut session = 0;
    let mut frame = 0;
    let mut prepared: Option<ndev::Result<Disc>> = None;
    let mut preparing = false;
    let mut ready = None;
    let mut confirm: Option<Disc> = None;
    let mut installed = None;
    let mut battery = None;
    while !stop.load(Ordering::Relaxed) {
        sleep(Duration::from_millis(8));
        let Some(input) = report(&exi.read_shared_memory(0, 32)?) else {
            continue;
        };
        // EXI RAM survives a console reset. Wait for two live samples, not a stale button.
        let prev = last.replace((input.session, input.ticks));
        if !matches!(prev, Some((s,t)) if s == input.session && t != input.ticks) {
            continue;
        }
        let mut status = None;
        let pressed = input.buttons & !held;
        let message;
        if session != input.session {
            session = input.session;
            frame = input.displayed;
            preparing = false;
            prepared = None;
            ready = None;
            confirm = None;
            installed = if input.have_ios {
                let slots: [u8; 32] = exi
                    .read_shared_memory(0x1fe0, 32)?
                    .try_into()
                    .map_err(|_| io::Error::other("Short IOS inventory"))?;
                eprintln!(
                    "Installed IOS: {:?}",
                    (3..=255u8)
                        .filter(|n| verify::missing(Some(*n), Some(&slots)).is_none())
                        .collect::<Vec<_>>()
                );
                Some(slots)
            } else {
                eprintln!("IOS inventory unavailable");
                None
            };
            eprintln!("EXI: menu connected ({session:08x})");
        } else if input.displayed != frame {
            continue;
        } else if ready.is_some() {
            return Ok(ready);
        } else if confirm.is_some() {
            held = input.buttons;
            if pressed & 0x200 != 0 {
                confirm = None;
            } else if pressed & 0x100 != 0 {
                ready = confirm.take();
                status = Some("STARTING");
            } else {
                continue;
            }
        } else if let Some(result) = prepared.take() {
            match result {
                Ok(disc) => {
                    if let Some(warning) = &disc.warning {
                        eprintln!("Launch warning: {warning}");
                        message = format!("{warning}  A GO  B BACK");
                        status = Some(message.as_str());
                        confirm = Some(disc);
                    } else {
                        ready = Some(disc);
                        status = Some("STARTING");
                    }
                }
                Err(e) => {
                    eprintln!("Launch failed: {e}");
                    status = Some("CHECK FAILED - SEE HOST");
                }
            }
        } else if preparing {
            preparing = false;
            let entry = &library.entries[selected];
            eprintln!("EXI: launching {}", entry.path.display());
            let mut next = Instant::now();
            let mut last_stage = None;
            let mut tick = 0u16;
            let mut error = None;
            prepared = Some(prepare(
                &entry.path,
                entry.gc,
                cache,
                installed.as_ref(),
                stop,
                &mut |stage| {
                    if error.is_some() || Instant::now() < next {
                        return;
                    }
                    next = Instant::now() + Duration::from_millis(150);
                    if last_stage == Some(stage)
                        && !matches!(
                            stage,
                            image::Progress::Reading | image::Progress::Finalising
                        )
                    {
                        return;
                    }
                    match exi.read_shared_memory(0, 32) {
                        Ok(data)
                            if report(&data)
                                .is_some_and(|r| r.session == session && r.displayed == frame) =>
                        {
                            frame = frame.wrapping_add(1);
                            error = present(exi, session, frame, ui::progress(stage, tick)).err();
                            tick = tick.wrapping_add(1);
                            last_stage = Some(stage);
                        }
                        Ok(_) => (),
                        Err(e) => error = Some(e),
                    }
                },
            ));
            if let Some(e) = error {
                return Err(e);
            }
            continue;
        } else if library.poll(&mut selected) {
            eprintln!("Library updated: {} entries", library.entries.len());
        } else if library.entries.is_empty() {
            if battery == input.battery {
                continue;
            }
        } else {
            held = input.buttons;
            let count = library.entries.len();
            let next = match (ui::turn_page(selected, count, pressed), input.pointer) {
                (Some(i), _) => i,
                (None, Some(point)) => match ui::hit(selected, count, point) {
                    Some(i) => i,
                    None if battery != input.battery && pressed == 0 => selected,
                    None => continue,
                },
                (None, None) => ui::navigate(selected, count, pressed),
            };
            if pressed & 0x100 != 0 {
                preparing = true;
                status = Some("PREPARING IMAGE");
            } else if next == selected && battery == input.battery {
                continue;
            }
            selected = next;
        }
        held = input.buttons;
        frame = frame.wrapping_add(1);
        if battery != input.battery && verbose {
            eprintln!("Remote battery: {:?}", input.battery);
        }
        battery = input.battery;
        let commands = ui::draw(
            &library.entries,
            selected,
            status,
            battery,
            installed.as_ref(),
        );
        if verbose {
            eprintln!(
                "EXI: frame {frame}, {} bytes, {}",
                commands.len(),
                library
                    .entries
                    .get(selected)
                    .map_or("empty", |entry| entry.label.as_str())
            );
        }
        present(exi, session, frame, commands)?;
    }
    Ok(None)
}

fn switch(
    file: dlffile::DiscFile,
    reset: &ExiDevice,
    verbose: bool,
    stop: &AtomicBool,
) -> ndev::Result<odem::Odem> {
    file.print_disc_info();
    let emu = odem::create_with_start(ditousb::open(0)?, file, verbose)?;
    // ODEM holds the cover open for two seconds during insertion.
    sleep(Duration::from_millis(2100));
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

fn main() -> ndev::Result<()> {
    let mut args = env::args_os().skip(1);
    let mut dir = None;
    let mut fw = None;
    let mut hbc = None;
    let mut verbose = false;
    let mut attach = false;
    let mut preview = None;
    let usage = "Usage: ndevd [--attach | --preview <tile>] [-v] [-f firmware] [--hbc hbc-launch.dol] <folder>";
    while let Some(arg) = args.next() {
        let mut path = || {
            args.next()
                .map(PathBuf::from)
                .ok_or_else(|| io::Error::other(usage))
        };
        match arg.to_str() {
            Some("-v") => verbose = true,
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
    let dir = dir.ok_or_else(|| io::Error::other(usage))?.canonicalize()?;
    let mut library = Library::new(dir.clone(), hbc)?;
    let entries = &library.entries;
    eprintln!("{} entries in {}", entries.len(), dir.display());
    if let Some(tile) = preview {
        if tile >= entries.len() || std::io::IsTerminal::is_terminal(&io::stdout()) {
            return Err(io::Error::other(
                "Pipe --preview to the preview renderer and specify a zero-based tile index",
            )
            .into());
        }
        io::Write::write_all(
            &mut io::stdout(),
            &ui::draw(entries, tile, None, None, None),
        )?;
        return Ok(());
    }
    let stop = image::stop_flag()?;
    let back = std::sync::Arc::new(AtomicBool::new(false));
    signal_hook::flag::register(signal_hook::consts::SIGUSR1, back.clone())?;
    let menu = package::package(package::executable::elf_to_dol(MENU)?, "menu", false, &stop)?;
    if stop.load(Ordering::Relaxed) {
        return Ok(());
    }
    ndev::usb::init()?;
    let mut emu = if attach {
        None
    } else {
        // EXI2 can disconnect on the final firmware write before returning a handle.
        drop(firmware::ensure_all_exi_ready(fw.as_deref(), verbose)?);
        let di = firmware::ensure_di_ready(0, fw.as_deref(), verbose)?;
        Some(odem::create_with_start(
            di,
            dlffile::open(&menu.path)?,
            verbose,
        )?)
    };
    let count = ndev::usb::enumerate::<fn(&str) -> bool>(ndev::NDEV_VID, ndev::NDEV_EXI_PID, None)?;
    if count != 2 {
        return Err(io::Error::other(format!("Expected two EXI bridges, found {count}")).into());
    }
    let bridges = [ndev::exitousb::open(0)?, ndev::exitousb::open(1)?];
    let (menu_port, reset_port) = bridge_order(bridges.each_ref().map(|dev| dev.usb.bcd_device))?;
    if verbose {
        eprintln!("MrEXI: device {menu_port}, EXI2 reset: device {reset_port}");
    }
    let exi = &bridges[menu_port];
    let reset = &bridges[reset_port];
    let mut cache = verify::Cache::default();
    loop {
        eprintln!("Serving menu. Press Ctrl+C to stop.");
        let Some(game) = serve(exi, &mut library, &mut cache, &stop, verbose)? else {
            break;
        };
        if stop.load(Ordering::Relaxed) {
            break;
        }
        back.store(false, Ordering::Relaxed);
        drop(emu.take());
        let mut playing = switch(game.file, reset, verbose, &stop)?;
        eprintln!("Return to menu: kill -USR1 {}", std::process::id());
        while playing.is_running() && !stop.load(Ordering::Relaxed) && !back.load(Ordering::Relaxed)
        {
            if playing.eject_requested() {
                eprintln!("Disc ejected. Returning to menu.");
                break;
            }
            if playing.wii_rebooted() {
                eprintln!("Wii disc reboot detected. Returning to menu.");
                break;
            }
            sleep(Duration::from_millis(50));
        }
        if stop.load(Ordering::Relaxed) || !playing.is_running() {
            break;
        }
        let file = dlffile::open(&menu.path)?;
        playing.stop();
        emu = Some(switch(file, reset, verbose, &stop)?);
    }
    Ok(())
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
    fn pointer_is_checked_and_only_hits_populated_tiles_on_the_current_page() {
        let mut data = header(REPORT, 1, 0x100, 3, 1, 0x80e60056, 0);
        let point = report(&data).unwrap().pointer.unwrap();
        assert_eq!(point, (230, 86));
        assert_eq!(ui::hit(0, 8, point), Some(1));
        assert_eq!(ui::hit(6, 8, point), Some(7));
        assert_eq!(ui::hit(6, 7, point), None);
        assert_eq!(ui::hit(0, 8, (216, 86)), None);
        assert_eq!(ui::hit(0, 8, (36, 222)), None);
        assert_eq!(ui::hit(0, 8, (603, 373)), Some(5));
        data[21] ^= 1;
        assert!(report(&data).is_none());
        for bad in [1, 0x82800000, 0x800001e0] {
            assert!(report(&header(REPORT, 1, 0, 3, 1, bad, 0)).is_none());
        }
    }

    #[test]
    fn page_turns_wrap_and_clamp_on_a_partial_page() {
        assert_eq!(ui::turn_page(2, 16, 0x20), Some(8));
        assert_eq!(ui::turn_page(8, 16, 0x40), Some(2));
        assert_eq!(ui::turn_page(5, 16, 0x40), Some(15));
        assert_eq!(ui::turn_page(15, 16, 0x20), Some(3));
        assert_eq!(ui::turn_page(11, 16, 0x20), Some(15));
        assert_eq!(ui::turn_page(3, 6, 0x20), None);
        assert_eq!(ui::turn_page(3, 12, 0x60), None);
        assert_eq!(ui::turn_page(3, 12, 0), None);
    }

    #[test]
    fn navigation_wraps_and_keeps_partial_pages_in_bounds() {
        assert_eq!(ui::navigate(0, 11, 1), 10);
        assert_eq!(ui::navigate(10, 11, 2), 0);
        assert_eq!(ui::navigate(8, 11, 4), 8);
        assert_eq!(ui::navigate(7, 11, 4), 10);
        assert_eq!(ui::navigate(6, 11, 8), 3);
        assert_eq!(ui::navigate(0, 1, 1), 0);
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
    fn longest_executable_page_fits_the_client() {
        let entries: Vec<_> = (0..6)
            .map(|_| Entry {
                path: PathBuf::new(),
                gc: false,
                ios: None,
                kind: "WII ELF",
                label: "X".repeat(39),
            })
            .collect();
        let data = ui::draw(&entries, 0, Some("FAILED - CHECK HOST"), Some((1, 4)), None);
        assert!(data.len().next_multiple_of(32) <= MAX_FRAME);
        assert_eq!(data.len() % 4, 0);
    }

    #[test]
    fn bundled_menu_is_a_loadable_dol() {
        let mut dol = package::executable::elf_to_dol(MENU).unwrap();
        package::executable::prepare_dol(&mut dol).unwrap();
    }
}
