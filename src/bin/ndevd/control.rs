use super::{
    http,
    library::{Entry, Library},
    telemetry, verify,
};
use ndev::{image::Progress, odem::Metrics};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    io,
    net::SocketAddr,
    path::PathBuf,
    sync::{atomic::AtomicBool, Arc},
    time::{Instant, SystemTime, UNIX_EPOCH},
};

pub fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[derive(Serialize, Default)]
pub struct Hardware {
    pub ios: Vec<u8>,
    pub battery: Option<(u8, u8)>,
    pub bridges: Vec<String>,
    pub menu_connected: bool,
}
#[derive(Serialize, Default)]
pub struct Job {
    pub id: u64,
    pub phase: &'static str,
    pub progress: Option<u8>,
    pub warning: Option<String>,
    pub error: Option<String>,
    pub done: bool,
    pub run_id: Option<u64>,
}
#[derive(Serialize, Default)]
pub struct Status {
    pub state: &'static str,
    pub run_id: Option<u64>,
    pub title: Option<String>,
    pub target: Option<&'static str>,
    pub started_ms: Option<u64>,
    pub hardware: Hardware,
    pub last_error: Option<String>,
    pub job: Option<Job>,
    pub timeline: Vec<Value>,
    pub target_metrics: BTreeMap<String, f64>,
}

pub struct Build {
    pub path: PathBuf,
    pub name: String,
    pub gc: bool,
    pub telemetry: bool,
    pub upload: Option<Arc<http::Upload>>,
}
impl Build {
    pub fn library(entry: &Entry) -> Self {
        Self {
            path: entry.path.clone(),
            name: entry.label.clone(),
            gc: entry.gc,
            telemetry: false,
            upload: None,
        }
    }
}

pub enum Action {
    Run(Build),
    Verify(Build),
    Return,
    Cancel,
    Confirm,
    Reconnect,
    Idle,
}

pub struct Control {
    http: Option<http::Server>,
    pub status: Status,
    ids: Vec<String>,
    serial: u64,
    start: u64,
    last: Instant,
    counters: Metrics,
    trace: bool,
}

pub type Failure = (u16, String, String);
pub fn conflict(reason: &str) -> Failure {
    (409, "conflict".into(), reason.into())
}
fn unknown() -> Failure {
    (
        404,
        "not_found".into(),
        "Unknown build or library entry".into(),
    )
}

impl Control {
    pub fn new(
        addr: Option<SocketAddr>,
        origin: Option<String>,
        stop: Arc<AtomicBool>,
        trace: bool,
    ) -> io::Result<Self> {
        let http = addr
            .map(|a| http::Hub::start(a, origin, stop))
            .transpose()?;
        Ok(Self {
            http,
            status: Status {
                state: "starting",
                ..Default::default()
            },
            ids: Vec::new(),
            serial: 0,
            start: now(),
            last: Instant::now(),
            counters: Metrics::default(),
            trace,
        })
    }
    pub fn enabled(&self) -> bool {
        self.http.is_some()
    }
    pub fn request(&self) -> Option<http::Request> {
        let rx = &self.http.as_ref()?.rx;
        rx.try_iter().find(|r| !r.reply.is_closed())
    }
    pub fn reject_queued(&self) {
        while let Some(r) = self.request() {
            let _ = r
                .reply
                .send(Err(conflict("Device state changed; refresh and retry")));
        }
    }
    pub fn publish(&self) {
        if let Some(server) = &self.http {
            let h = &server.hub;
            h.publish("status", json!(self.status));
        }
    }
    pub fn log(&self, source: &str, level: &str, message: &str) {
        if let Some(server) = &self.http {
            let h = &server.hub;
            h.publish("log",json!({"at":now(),"source":source,"message":message,"level":level,"run_id":self.status.run_id}));
        }
    }
    fn next(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }
    pub fn library(&mut self, lib: &Library, slots: Option<&[u8; 32]>, refresh: bool) {
        if !self.enabled() {
            return;
        }
        if refresh || self.ids.len() != lib.entries.len() {
            self.ids = (0..lib.entries.len())
                .map(|_| format!("disc-{}", self.next()))
                .collect();
        }
        let items = lib
            .entries
            .iter()
            .zip(&self.ids)
            .map(|(e, id)| {
                let status = e.can_verify().then(|| verify::status(&e.path));
                json!({
                    "id": id, "name": e.label, "kind": e.kind, "ios": e.ios,
                    "missing": verify::missing(e.ios, slots).is_some(),
                    "verified": status == Some("verified"), "verification": status
                })
            })
            .collect();
        if let Some(server) = &self.http {
            let h = &server.hub;
            h.publish("library", Value::Array(items));
        }
    }
    fn entry<'a>(&self, body: &Value, lib: &'a Library) -> Result<&'a Entry, Failure> {
        let index = self
            .ids
            .iter()
            .position(|id| body["library_id"] == *id)
            .ok_or_else(unknown)?;
        lib.entries.get(index).ok_or_else(unknown)
    }
    pub fn resolve(&self, body: &Value, lib: &Library) -> Result<Build, Failure> {
        if body["replace_run_id"].as_u64() != self.status.run_id {
            return Err(conflict(
                "Explicit replacement of the current run is required",
            ));
        }
        let mut build = if let Some(id) = body["upload_id"].as_str() {
            let upload = self
                .http
                .as_ref()
                .and_then(|server| server.hub.upload(id))
                .ok_or_else(unknown)?;
            Build {
                path: upload.path.clone(),
                name: upload.name.clone(),
                gc: upload.target == "gc",
                upload: Some(upload),
                telemetry: false,
            }
        } else {
            Build::library(self.entry(body, lib)?)
        };
        build.telemetry = body["telemetry"] == true;
        if build.telemetry
            && (build.gc
                || !build.path.extension().is_some_and(|s| {
                    s.eq_ignore_ascii_case("dol") || s.eq_ignore_ascii_case("elf")
                }))
        {
            return Err((
                400,
                "invalid_target".into(),
                "Telemetry requires an instrumented Wii executable".into(),
            ));
        }
        Ok(build)
    }
    fn action(&self, req: &http::Request, lib: &Library) -> Result<Action, Failure> {
        let state = self.status.state;
        match (req.action.as_str(), state) {
            ("reconnect", "disconnected") => Ok(Action::Reconnect),
            ("verify", "launcher" | "serving") => {
                let entry = self.entry(&req.body, lib)?;
                if !entry.can_verify() {
                    return Err((400, "invalid_target".into(), "Expected a disc image".into()));
                }
                Ok(Action::Verify(Build::library(entry)))
            }
            ("run", "launcher" | "serving") => self.resolve(&req.body, lib).map(Action::Run),
            ("launcher", "launcher") => Ok(Action::Idle),
            ("launcher", "preparing" | "awaiting_confirmation" | "serving") => Ok(Action::Return),
            ("cancel" | "confirm", "preparing" | "awaiting_confirmation") => {
                if req.body["id"].as_u64() != self.status.job.as_ref().map(|j| j.id) {
                    return Err(conflict("Stale job"));
                }
                if req.action == "cancel" {
                    Ok(Action::Cancel)
                } else if state == "awaiting_confirmation" {
                    Ok(Action::Confirm)
                } else {
                    Err(conflict("No warning to confirm"))
                }
            }
            _ => Err(conflict("Device busy or unavailable")),
        }
    }
    pub fn poll(&mut self, lib: &Library) -> Option<Action> {
        while let Some(req) = self.request() {
            match self.action(&req, lib) {
                Err(e) => {
                    let _ = req.reply.send(Err(e));
                }
                Ok(a) => {
                    let id = match a {
                        Action::Cancel | Action::Confirm => self.status.job.as_ref().unwrap().id,
                        _ => self.serial + 1,
                    };
                    if req.reply.is_closed() {
                        continue;
                    }
                    match a {
                        Action::Idle => {
                            self.begin("launcher");
                            self.finish("launcher", None);
                        }
                        Action::Reconnect => {
                            self.begin("starting");
                        }
                        Action::Run(_) | Action::Verify(_) => {
                            self.begin("preparing");
                        }
                        Action::Return => {
                            if self.status.job.as_ref().is_some_and(|j| !j.done) {
                                self.finish("cancelled", None);
                            }
                            self.begin("returning");
                        }
                        _ => (),
                    }
                    let _ = req.reply.send(Ok(id));
                    return Some(a);
                }
            }
        }
        None
    }
    pub fn begin(&mut self, phase: &'static str) -> u64 {
        let id = self.next();
        self.start = now();
        self.status.timeline.clear();
        self.status.last_error = None;
        self.status.job = Some(Job {
            id,
            phase,
            ..Default::default()
        });
        self.phase(phase);
        id
    }
    pub fn phase(&mut self, phase: &'static str) {
        self.status.state = phase;
        if let Some(j) = self.status.job.as_mut() {
            j.phase = phase;
            j.progress = None;
        }
        self.milestone(phase, now());
        self.publish();
    }
    pub fn milestone(&mut self, label: &str, when: u64) {
        if self.enabled() {
            self.status
                .timeline
                .push(json!({"label":label,"ms":when.saturating_sub(self.start)}));
            self.log("daemon", "info", label);
        }
    }
    pub fn progress(&mut self, progress: Progress) {
        let (phase, n) = match progress {
            Progress::Reading => ("reading", None),
            Progress::Joining(n) => ("joining", Some(n)),
            Progress::Expanding(n) => ("expanding", Some(n)),
            Progress::Converting(n) => ("converting", Some(n)),
            Progress::Verifying(n) => ("verifying", Some(n)),
            Progress::Finalising => ("finalising", None),
        };
        if self.status.job.as_ref().is_some_and(|j| j.phase != phase) {
            self.milestone(phase, now());
        }
        if let Some(j) = &mut self.status.job {
            j.phase = phase;
            j.progress = n;
        }
        self.publish();
    }
    pub fn finish(&mut self, state: &'static str, error: Option<String>) {
        if let Some(msg) = &error {
            self.log("daemon", "error", msg);
            self.status.last_error = Some(format!(
                "{}: {msg}",
                self.status
                    .job
                    .as_ref()
                    .filter(|j| !j.done)
                    .map_or(self.status.state, |j| j.phase)
            ));
        }
        self.status.state = state;
        if let Some(j) = &mut self.status.job {
            if !j.done {
                j.done = true;
                j.error = error;
                j.run_id = self.status.run_id;
                j.phase = if j.error.is_some() { "failed" } else { state };
                j.warning = None;
                j.progress = None;
            }
        }
        self.publish();
    }
    pub fn cancelled(&mut self) {
        self.finish("cancelled", None);
        self.status.state = if self.status.run_id.is_some() {
            "serving"
        } else {
            "launcher"
        };
        self.log("launcher", "info", "Launch cancelled");
        self.publish();
    }
    pub fn clear_run(&mut self) {
        self.status.run_id = None;
        self.status.title = None;
        self.status.target = None;
        self.status.started_ms = None;
        self.status.target_metrics.clear();
        self.status.hardware.menu_connected = false;
        self.counters = Metrics::default();
        self.last = Instant::now();
    }
    pub fn started(&mut self, name: String, gc: bool) {
        self.clear_run();
        self.status.title = Some(name);
        self.status.target = Some(if gc { "gc" } else { "wii" });
        self.status.run_id = self.status.job.as_ref().map(|j| j.id);
        self.status.started_ms = Some(now());
        self.milestone("reset", now());
        self.finish("serving", None);
    }
    pub fn target(&mut self, events: Vec<telemetry::Event>) {
        use telemetry::Event::*;
        if events.is_empty() {
            return;
        }
        for event in events {
            match event {
                Log(s) => self.log("homebrew", "info", &s),
                Dropped(n) => self.log("homebrew", "warn", &format!("Dropped {n} events")),
                Heartbeat => {
                    self.status
                        .target_metrics
                        .insert("heartbeat_ms".into(), now() as f64);
                }
                Metric(name, value) => {
                    let map = &mut self.status.target_metrics;
                    if map.len() < 64 || map.contains_key(&name) {
                        map.insert(name, value);
                    }
                }
            }
        }
        self.publish();
    }
    pub fn sample(&mut self, emu: &ndev::odem::Odem) {
        if !self.enabled() || self.last.elapsed().as_millis() < 250 {
            return;
        }
        let m = emu.metrics();
        let old = self.counters;
        let dt = self.last.elapsed().as_secs_f64();
        self.last = Instant::now();
        self.counters = m;
        if let Some(at) = m
            .first_command_ms
            .filter(|_| old.first_command_ms.is_none())
        {
            self.milestone("first command", at);
            self.publish();
        }
        if let Some(at) = m.first_read_ms.filter(|_| old.first_read_ms.is_none()) {
            self.milestone("first read", at);
            self.publish();
        }
        if m.errors != old.errors {
            self.log(
                "DI",
                "error",
                &format!("Drive error {:08x}", m.last_error.unwrap_or_default()),
            );
        }
        if m.resets != old.resets {
            self.log("DI", "info", "Drive reset");
        }
        if self.trace && m.commands != old.commands {
            self.log(
                "DI",
                "trace",
                &format!(
                    "{} commands, last opcode {:02x}",
                    m.commands - old.commands,
                    m.last_command.unwrap_or_default()
                ),
            );
        }
        let reads = m.reads - old.reads;
        if let Some(server) = &self.http {
            let h = &server.hub;
            h.publish("metric",json!({
                "at":now(), "run_id":self.status.run_id,
                "mib_s":(m.bytes-old.bytes) as f64/dt/1048576.,
                "commands_s":(m.commands-old.commands) as f64/dt,
                "latency_ms":(m.read_micros-old.read_micros) as f64/reads.max(1) as f64/1000.,
                "reads":m.reads,"errors":m.errors,"resets":m.resets,"bytes":m.bytes,"commands":m.commands
            }));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fake() -> (ndev::image::Image, Library, Control) {
        let tmp = ndev::image::Image::new().unwrap();
        std::fs::write(tmp.dir().join("test.gc.dol"), [0; 32]).unwrap();
        let lib = Library::new(tmp.dir().to_owned(), None).unwrap();
        let mut c = Control::new(None, None, Arc::new(AtomicBool::new(false)), false).unwrap();
        c.ids.push("disc-1".into());
        (tmp, lib, c)
    }

    fn request(action: &str, body: Value) -> http::Request {
        http::Request {
            action: action.into(),
            body,
            reply: tokio::sync::oneshot::channel().0,
        }
    }

    #[test]
    fn verify_is_not_a_run_or_replacement() {
        let (_dir, mut lib, mut c) = fake();
        let req = request("verify", json!({"library_id":"disc-1"}));
        c.begin("switching");
        c.started("running".into(), true);
        assert!(c.action(&req, &lib).is_err());
        lib.entries[0].kind = "GC";
        lib.entries[0].path = "game.iso".into();
        assert!(matches!(c.action(&req, &lib), Ok(Action::Verify(_))));
        c.begin("preparing");
        assert!(c.action(&req, &lib).is_err());
        assert_eq!(c.status.title.as_deref(), Some("running"));
    }

    #[test]
    fn disconnected_owner_never_replays_a_run() {
        let (_dir, lib, mut c) = fake();
        let run = request("run", json!({"library_id":"disc-1"}));
        c.begin("preparing");
        c.clear_run();
        c.finish("disconnected", Some("USB disconnected".into()));
        assert!(c.status.job.as_ref().unwrap().done);
        assert!(c.action(&run, &lib).is_err());
        assert!(matches!(
            c.action(&request("reconnect", json!({})), &lib),
            Ok(Action::Reconnect)
        ));
        c.begin("starting");
        assert!(c.action(&run, &lib).is_err());
        c.finish("launcher", None);
        assert!(matches!(
            c.action(&request("launcher", json!({})), &lib),
            Ok(Action::Idle)
        ));
        assert!(matches!(c.action(&run, &lib), Ok(Action::Run(_))));
    }

    #[test]
    fn replacement_requires_matching_run_and_preserves_old_title_on_cancel() {
        let (_dir, lib, mut c) = fake();
        let id = c.begin("switching");
        c.started("original".into(), false);
        let body = json!({"library_id":"disc-1","replace_run_id":id});
        assert!(c.resolve(&json!({"library_id":"disc-1"}), &lib).is_err());
        assert!(c
            .resolve(&json!({"library_id":"disc-1","replace_run_id":id+1}), &lib)
            .is_err());
        assert!(c.resolve(&body, &lib).unwrap().gc);
        let next = c.begin("preparing");
        assert!(c.action(&request("run", body), &lib).is_err());
        let confirm = request("confirm", json!({"id":next}));
        assert!(c.action(&confirm, &lib).is_err());
        c.phase("awaiting_confirmation");
        assert!(c
            .action(&request("confirm", json!({"id":id})), &lib)
            .is_err());
        assert!(matches!(c.action(&confirm, &lib), Ok(Action::Confirm)));
        c.cancelled();
        assert!(c.action(&confirm, &lib).is_err());
        assert_eq!(c.status.run_id, Some(id));
        assert_eq!(c.status.state, "serving");
        assert_eq!(c.status.job.unwrap().phase, "cancelled");
    }
}
