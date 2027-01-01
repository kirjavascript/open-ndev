use super::{
    control::{Action, Build, Control},
    *,
};
use std::sync::{mpsc, Arc};
use std::thread::{self, JoinHandle};

struct Prepared {
    build: Build,
    disc: Disc,
    stamp: (u64, u64, i64, i64),
}

enum Outcome {
    Launch(Box<Prepared>),
    Verified(bool),
}
struct Worker {
    stop: Arc<AtomicBool>,
    progress: mpsc::Receiver<image::Progress>,
    handle: Option<JoinHandle<ndev::Result<Outcome>>>,
}

impl Worker {
    fn start(build: Build, verify_only: bool, ios: Option<[u8; 32]>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let cancel = stop.clone();
        let (send, progress) = mpsc::sync_channel(16);
        let handle = thread::spawn(move || {
            let mut update = |stage| {
                let _ = send.try_send(stage);
            };
            if verify_only {
                return verify::manual(&build.path, &cancel, &mut update).map(Outcome::Verified);
            }
            let disc = prepare(&build.path, build.gc, ios.as_ref(), &cancel, &mut update)?;
            let stamp = verify::stamp(&disc.file.dlf_path)?;
            Ok(Outcome::Launch(Box::new(Prepared { build, disc, stamp })))
        });
        Self {
            stop,
            progress,
            handle: Some(handle),
        }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            self.stop.store(true, Ordering::Relaxed);
            let _ = handle.join();
        }
    }
}

#[derive(Default)]
struct Menu {
    last: Option<(u32, u32)>,
    heartbeat: Option<Instant>,
    session: u32,
    frame: u32,
    held: u32,
    repeat_at: Option<u32>,
    selected: usize,
    first: usize,
    parked: Option<(u16, u16)>,
    dirty: bool,
    footer: Option<String>,
    progress: Option<image::Progress>,
    tick: u16,
}
impl Menu {
    fn pressed(&mut self, buttons: u32, ticks: u32, browsing: bool) -> u32 {
        const MOVEMENT: u32 = 0x0f | 0x60;
        const TICKS_PER_MS: u32 = 60_750;
        let pressed = buttons & !self.held;
        let movement = buttons & MOVEMENT;
        let changed = movement != (self.held & MOVEMENT);
        self.held = buttons;
        if !browsing || movement == 0 {
            self.repeat_at = None;
        } else if changed {
            self.repeat_at = Some(ticks.wrapping_add(400 * TICKS_PER_MS));
        } else if pressed == 0
            && self
                .repeat_at
                .is_some_and(|at| ticks.wrapping_sub(at) as i32 >= 0)
        {
            self.repeat_at = Some(ticks.wrapping_add(100 * TICKS_PER_MS));
            return movement;
        }
        pressed
    }

    fn footer(&mut self, s: &str) {
        self.footer = Some(s.into());
        self.dirty = true;
        self.progress = None;
    }
    fn read(
        &mut self,
        exi: &ExiDevice,
        ctl: &mut Control,
        lib: &Library,
        slots: &mut Option<[u8; 32]>,
    ) -> ndev::Result<Option<Action>> {
        let Some(input) = report(&exi.read_shared_memory(0, 32)?) else {
            return Ok(None);
        };
        // RAM survives HRESET. A stale A press must never relaunch a title.
        let prev = self.last.replace((input.session, input.ticks));
        if !matches!(prev,Some((s,t)) if s==input.session && t!=input.ticks) {
            return Ok(None);
        }
        self.heartbeat = Some(Instant::now());
        if self.session != input.session {
            if self.session != 0
                && matches!(ctl.status.state, "preparing" | "awaiting_confirmation")
            {
                return Err(io::Error::other("Menu restarted during launch").into());
            }
            self.session = input.session;
            self.frame = input.displayed;
            self.dirty = true;
            *slots = if input.have_ios {
                Some(
                    exi.read_shared_memory(0x1fe0, 32)?
                        .try_into()
                        .map_err(|_| io::Error::other("Short IOS inventory"))?,
                )
            } else {
                None
            };
            let hw = &mut ctl.status.hardware;
            hw.menu_connected = true;
            hw.ios = slots
                .as_ref()
                .map(|map| {
                    (3..=255)
                        .filter(|i| verify::missing(Some(*i), Some(map)).is_none())
                        .collect()
                })
                .unwrap_or_default();
            hw.battery = input.battery;
            eprintln!("EXI: menu connected ({:08x})", self.session);
            eprintln!("Installed IOS: {:?}", hw.ios);
            ctl.library(lib, slots.as_ref(), false);
            ctl.milestone("menu connected", control::now());
            ctl.finish("launcher", None);
            self.held = input.buttons;
            self.repeat_at = None;
            return Ok(None);
        }
        if input.displayed != self.frame {
            return Ok(None);
        }
        if input.battery != ctl.status.hardware.battery {
            ctl.status.hardware.battery = input.battery;
            ctl.publish();
            self.dirty = true;
        }
        let browsing = ctl.status.state == "launcher" && !lib.entries.is_empty();
        let pressed = self.pressed(input.buttons, input.ticks, browsing);
        if ctl.status.state == "awaiting_confirmation" {
            return Ok(if pressed & 0x200 != 0 {
                Some(Action::Cancel)
            } else if pressed & 0x100 != 0 {
                Some(Action::Confirm)
            } else {
                None
            });
        }
        if !browsing {
            return Ok(None);
        }
        let count = lib.entries.len();
        // Ignore IR jitter after a jump until the player moves the pointer.
        if !matches!((self.parked, input.pointer), (Some((x, y)), Some((a, b)))
            if x.abs_diff(a) <= 16 && y.abs_diff(b) <= 16)
        {
            self.parked = None;
        }
        let pointer = input.pointer.filter(|_| self.parked.is_none());
        let next = match (ui::jump(self.selected, count, pressed), pointer) {
            (Some(i), _) => {
                self.parked = input.pointer;
                let row = self.selected.saturating_sub(self.first);
                self.first = i.saturating_sub(row);
                i
            }
            (None, Some(point)) => match ui::hit(self.first, count, point) {
                Some(i) => i,
                None => return Ok(None),
            },
            (None, None) => ui::navigate(self.selected, count, pressed),
        };
        if next != self.selected {
            self.selected = next;
            self.footer = None;
            self.dirty = true;
        }
        if pressed & 0x100 != 0 {
            ctl.begin("preparing");
            return Ok(Some(Action::Run(Build::library(&lib.entries[next]))));
        }
        Ok(None)
    }
    fn draw(
        &mut self,
        exi: &ExiDevice,
        ctl: &Control,
        lib: &Library,
        slots: Option<&[u8; 32]>,
        verbose: bool,
    ) -> ndev::Result<()> {
        if !ctl.status.hardware.menu_connected {
            return Ok(());
        }
        if !self.dirty && self.progress.is_none() {
            return Ok(());
        }
        if !report(&exi.read_shared_memory(0, 32)?)
            .is_some_and(|r| r.session == self.session && r.displayed == self.frame)
        {
            return Ok(());
        }
        let commands = if self.dirty {
            self.dirty = false;
            self.first = ui::scroll(self.first, self.selected, lib.entries.len());
            ui::draw(
                &lib.entries,
                self.selected,
                self.first,
                self.footer.as_deref(),
                ctl.status.hardware.battery,
                slots,
            )
        } else {
            self.tick = self.tick.wrapping_add(1);
            ui::progress(self.progress.take().unwrap(), self.tick)
        };
        self.frame = self.frame.wrapping_add(1);
        if verbose {
            eprintln!(
                "EXI: frame {}, {} bytes, {}",
                self.frame,
                commands.len(),
                lib.entries.get(self.selected).map_or("empty", |e| &e.label)
            );
        }
        present(exi, self.session, self.frame, commands)
    }
}

struct MenuReturn {
    reads: u64,
    last_progress: Duration,
}

impl MenuReturn {
    fn stalled(&mut self, elapsed: Duration, reads: u64) -> bool {
        // IOS can still be loading the launcher six seconds after the ID read.
        if reads != self.reads {
            self.reads = reads;
            self.last_progress = elapsed;
        }
        elapsed - self.last_progress >= Duration::from_secs(6) || elapsed >= Duration::from_secs(20)
    }
}

pub struct Device<'a> {
    pub kit: connection::Kit,
    pub cold_boot: bool,
    pub exi: &'a ExiDevice,
    pub reset: &'a ExiDevice,
    pub menu_path: &'a Path,
    pub stop: &'a AtomicBool,
    pub back: &'a AtomicBool,
    pub verbose: bool,
}

impl Device<'_> {
    pub fn drive(
        &self,
        mut emu: Option<odem::Odem>,
        lib: &mut Library,
        ctl: &mut Control,
    ) -> ndev::Result<()> {
        let mut menu = Menu::default();
        let mut waiting = Instant::now();
        let mut retry_boot = self.cold_boot;
        let mut next_usb = Instant::now() + Duration::from_secs(1);
        let mut slots = None;
        let mut worker: Option<Worker> = None;
        let mut pending: Option<Prepared> = None;
        let mut active = None;
        let mut next_progress = Instant::now();
        let mut last_progress = None;
        let mut return_after_cancel = false;
        let mut handoff: Option<MenuReturn> = None;
        self.back.store(false, Ordering::Relaxed);
        eprintln!("Serving menu. Press Ctrl+C to stop.");
        while !self.stop.load(Ordering::Relaxed) {
            let playing = ctl.status.run_id.is_some();
            if Instant::now() >= next_usb {
                // A game can go minutes without EXI traffic. Check the USB devices, not game activity.
                if connection::Kit::detect()? != Some(self.kit) {
                    return Err(ndev::NdevError::NotFound);
                }
                next_usb = Instant::now() + Duration::from_secs(1);
            }
            if let (Some(progress), Some(device)) = (&mut handoff, &emu) {
                if menu.heartbeat.is_some() {
                    handoff = None;
                } else if progress.stalled(waiting.elapsed(), device.metrics().reads) {
                    ctl.log(
                        "DI",
                        "warn",
                        "Wii Menu did not connect; resetting to launcher",
                    );
                    let file = dlffile::open(self.menu_path)?;
                    drop(emu.take());
                    emu = Some(switch(
                        file,
                        odem::Insertion::Launcher,
                        self.reset,
                        self.verbose,
                        self.stop,
                    )?);
                    handoff = None;
                    waiting = Instant::now();
                    ctl.milestone("fallback reset", control::now());
                    ctl.publish();
                }
            }
            if !playing && menu.heartbeat.unwrap_or(waiting).elapsed() > Duration::from_secs(30) {
                return Err(io::Error::other("No launcher heartbeat").into());
            }
            sleep(Duration::from_millis(if playing { 40 } else { 8 }));
            let mut back = self.back.swap(false, Ordering::Relaxed) && playing;
            if let Some(device) = &emu {
                if !device.is_running() {
                    return Err(io::Error::other("Disc emulator disconnected").into());
                }
                // A cold kit can miss disc insertion. Never reset a warm kit or a title that has started reading.
                if retry_boot {
                    if playing || menu.heartbeat.is_some() || device.metrics().commands != 0 {
                        retry_boot = false;
                    } else if waiting.elapsed() >= Duration::from_secs(15) {
                        retry_boot = false;
                        eprintln!("No disc commands after cold boot. Retrying launcher reset.");
                        ctl.log(
                            "DI",
                            "warn",
                            "No disc commands after cold boot. Retrying launcher reset.",
                        );
                        self.reset.console_reset()?;
                        waiting = Instant::now();
                    }
                }
                if playing {
                    ctl.sample(device);
                    let reason = if device.eject_requested() {
                        Some("Disc ejected")
                    } else if device.wii_rebooted() {
                        Some("Wii disc reboot detected")
                    } else if back {
                        Some("SIGUSR1")
                    } else {
                        None
                    };
                    if let Some(reason) = reason.filter(|_| !return_after_cancel) {
                        eprintln!("{reason}. Returning to menu.");
                        ctl.log("DI", "info", reason);
                        back = true;
                    }
                }
            }
            if worker.is_none() && pending.is_none() && lib.poll(&mut menu.selected) {
                ctl.library(lib, slots.as_ref(), true);
                menu.footer = None;
                menu.dirty = true;
            }
            let action = if back && !return_after_cancel {
                if worker.is_some() || pending.is_some() {
                    ctl.finish("cancelled", None);
                }
                ctl.begin("returning");
                Some(Action::Return)
            } else if let Some(action) = ctl.poll(lib) {
                Some(action)
            } else if !playing {
                menu.read(self.exi, ctl, lib, &mut slots)?
            } else {
                None
            };
            match action {
                Some(Action::Verify(build)) => {
                    ctl.log("verify", "info", &format!("Verifying {}", build.name));
                    menu.footer("VERIFYING IMAGE");
                    last_progress = None;
                    worker = Some(Worker::start(build, true, slots));
                }
                Some(Action::Run(build)) => {
                    if let Some(i) = lib.entries.iter().position(|e| e.path == build.path) {
                        menu.selected = i;
                    }
                    eprintln!("Preparing {}", build.name);
                    ctl.log("launcher", "info", &format!("Preparing {}", build.name));
                    if let Some(upload) = &build.upload {
                        ctl.status.timeline.push(
                            serde_json::json!({"label":"upload duration","ms":upload.upload_ms}),
                        );
                    }
                    ctl.milestone("packaging", control::now());
                    menu.footer("PREPARING IMAGE");
                    last_progress = None;
                    worker = Some(Worker::start(build, false, slots));
                }
                Some(Action::Return | Action::Cancel) => {
                    return_after_cancel = matches!(action, Some(Action::Return));
                    pending = None;
                    if let Some(w) = &worker {
                        w.stop.store(true, Ordering::Relaxed);
                        menu.footer("CANCELLING");
                    } else if !return_after_cancel {
                        ctl.cancelled();
                        menu.footer("CANCELLED");
                    }
                }
                Some(Action::Confirm) => {
                    ctl.phase("switching");
                }
                _ => (),
            }
            if let Some(w) = &mut worker {
                if Instant::now() >= next_progress {
                    if let Some(stage) = w
                        .progress
                        .try_iter()
                        .last()
                        .filter(|_| !w.stop.load(Ordering::Relaxed))
                    {
                        if last_progress != Some(stage)
                            || matches!(
                                stage,
                                image::Progress::Reading | image::Progress::Finalising
                            )
                        {
                            ctl.progress(stage);
                            menu.progress = Some(stage);
                            last_progress = Some(stage);
                        }
                        next_progress = Instant::now() + Duration::from_millis(150);
                    }
                }
                if w.handle.as_ref().unwrap().is_finished() {
                    let cancelled = w.stop.load(Ordering::Relaxed);
                    let result = w
                        .handle
                        .take()
                        .unwrap()
                        .join()
                        .map_err(|_| io::Error::other("Preparation worker failed"))?;
                    worker = None;
                    menu.progress = None;
                    ctl.library(lib, slots.as_ref(), false);
                    let state = if playing { "serving" } else { "launcher" };
                    if cancelled {
                        if !return_after_cancel {
                            ctl.cancelled();
                            menu.footer("CANCELLED");
                        }
                    } else {
                        match result {
                            Ok(Outcome::Verified(passed)) => {
                                let message = if passed {
                                    "VERIFIED"
                                } else {
                                    "VERIFICATION FAILED"
                                };
                                menu.footer(message);
                                ctl.log("verify", if passed { "info" } else { "warn" }, message);
                                ctl.finish(
                                    state,
                                    (!passed).then(|| "Disc verification failed".into()),
                                );
                            }
                            Ok(Outcome::Launch(prepared)) => {
                                ctl.milestone("image ready", control::now());
                                if let Some(warning) = &prepared.disc.warning {
                                    menu.footer(&format!("{warning}  A GO  B BACK"));
                                    ctl.log("verify", "warn", warning);
                                    ctl.status.job.as_mut().unwrap().warning =
                                        Some(warning.clone());
                                    ctl.phase("awaiting_confirmation");
                                } else {
                                    ctl.phase("switching");
                                }
                                pending = Some(*prepared);
                            }
                            Err(e) => {
                                eprintln!("Launch failed: {e}");
                                ctl.finish(state, Some(e.to_string()));
                                menu.footer("CHECK FAILED - SEE HOST");
                            }
                        }
                    }
                }
            }
            if return_after_cancel && worker.is_none() {
                return_after_cancel = false;
                if !playing {
                    ctl.finish("launcher", None);
                    menu.footer = None;
                    menu.dirty = true;
                    continue;
                }
                handoff = emu
                    .as_ref()
                    .filter(|device| device.serving_launcher())
                    .map(|device| MenuReturn {
                        reads: device.metrics().reads,
                        last_progress: Duration::ZERO,
                    });
                if handoff.is_none() {
                    let file = dlffile::open(self.menu_path)?;
                    drop(emu.take());
                    emu = Some(switch(
                        file,
                        odem::Insertion::Launcher,
                        self.reset,
                        self.verbose,
                        self.stop,
                    )?);
                }
                active = None;
                ctl.clear_run();
                ctl.reject_queued();
                menu = Menu::default();
                waiting = Instant::now();
                ctl.milestone(
                    if handoff.is_some() {
                        "Wii Menu restart"
                    } else {
                        "reset"
                    },
                    control::now(),
                );
                ctl.publish();
                continue;
            }
            if ctl.status.state == "switching" {
                let Prepared { build, disc, stamp } = pending.take().unwrap();
                if verify::stamp(&disc.file.dlf_path).ok() != Some(stamp) {
                    ctl.finish(
                        if playing { "serving" } else { "launcher" },
                        Some("Image changed after preparation".into()),
                    );
                    menu.footer("IMAGE CHANGED - RETRY");
                    continue;
                }
                menu.footer("STARTING");
                menu.draw(self.exi, ctl, lib, slots.as_ref(), self.verbose)?;
                let mut header = [0; 32];
                disc.file.read(0, &mut header)?;
                let gc = header[28..32] == nod::GCN_MAGIC;
                drop(emu.take());
                let launcher = if gc {
                    None
                } else {
                    Some(dlffile::open(self.menu_path)?)
                };
                let game = switch(
                    disc.file,
                    odem::Insertion::Game,
                    self.reset,
                    self.verbose,
                    self.stop,
                )?;
                if let Some(file) = launcher {
                    game.set_wii_launcher(file);
                }
                emu = Some(game);
                active = Some((disc._image, build.upload));
                ctl.reject_queued();
                ctl.started(build.name, gc);
                eprintln!("Return to menu: kill -USR1 {}", std::process::id());
                continue;
            }
            if !playing {
                menu.draw(self.exi, ctl, lib, slots.as_ref(), self.verbose)?;
            }
        }
        drop(emu);
        drop(active);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::{Menu, MenuReturn};
    use std::time::Duration;

    #[test]
    fn movement_repeats_across_tick_wrap_but_actions_do_not() {
        let mut menu = Menu::default();
        let at = |ms: u32| (u32::MAX - 100).wrapping_add(ms * 60_750);
        assert_eq!(menu.pressed(4, at(0), true), 4);
        assert_eq!(menu.pressed(4, at(399), true), 0);
        assert_eq!(menu.pressed(4, at(400), true), 4);
        assert_eq!(menu.pressed(4, at(499), true), 0);
        assert_eq!(menu.pressed(4, at(500), true), 4);
        assert_eq!(menu.pressed(8, at(510), true), 8);
        assert_eq!(menu.pressed(8, at(600), true), 0);
        assert_eq!(menu.pressed(0, at(610), true), 0);
        assert_eq!(menu.pressed(0x120, at(620), true), 0x120);
        assert_eq!(menu.pressed(0x120, at(1020), true), 0x20);
        assert_eq!(menu.pressed(0x220, at(1120), false), 0x200);
        assert_eq!(menu.pressed(0x220, at(1600), true), 0);
    }

    #[test]
    fn menu_return_waits_for_reads_but_bounds_retries() {
        let mut progress = MenuReturn {
            reads: 100,
            last_progress: Duration::ZERO,
        };
        assert!(!progress.stalled(Duration::from_secs(5), 124));
        assert!(!progress.stalled(Duration::from_secs(6), 124));
        assert!(!progress.stalled(Duration::from_secs(8), 132));
        assert!(progress.stalled(Duration::from_secs(14), 132));
        assert!(progress.stalled(Duration::from_secs(20), 150));
    }
}
