#[path = "http/auth.rs"]
mod auth;
#[path = "http/feed.rs"]
mod feed;
#[path = "http/uploads.rs"]
mod uploads;

use axum::extract::{DefaultBodyLimit, Path, State};
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{middleware, Json, Router};
use serde_json::{json, Value};
use std::io::{self, Read};
use std::net::{SocketAddr, TcpListener};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;
use tokio::sync::{oneshot, Semaphore};

pub use uploads::Upload;

pub struct Request {
    pub action: String,
    pub body: Value,
    pub reply: oneshot::Sender<Result<u64, (u16, String, String)>>,
}

#[derive(Clone)]
pub struct Hub {
    requests: mpsc::SyncSender<Request>,
    feed: Arc<Mutex<feed::Feed>>,
    uploading: Arc<Semaphore>,
}

fn random() -> io::Result<String> {
    let mut bytes = [0; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

pub struct Server {
    pub hub: Hub,
    pub rx: mpsc::Receiver<Request>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    _session: Option<ndev::image::Image>,
}

impl Drop for Server {
    fn drop(&mut self) {
        // Wait for Axum to release outstanding upload pins before process exit.
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Hub {
    fn new() -> (Self, mpsc::Receiver<Request>) {
        let (requests, rx) = mpsc::sync_channel(8);
        (
            Self {
                requests,
                feed: Arc::new(Mutex::new(feed::Feed::new())),
                uploading: Arc::new(Semaphore::new(1)),
            },
            rx,
        )
    }

    pub fn start(
        addr: SocketAddr,
        origin: Option<String>,
        stop: Arc<AtomicBool>,
    ) -> io::Result<Server> {
        if !addr.ip().is_loopback() {
            return Err(io::Error::other("HTTP requires a loopback address"));
        }
        let listener = TcpListener::bind(addr)?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        let (access, generated) = auth::Access::new(addr, origin)?;
        let (hub, rx) = Self::new();
        let app = hub.clone().router(access);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let listener = {
            let _guard = runtime.enter();
            tokio::net::TcpListener::from_std(listener)?
        };
        let session = if let Some(token) = generated {
            let dir = ndev::image::Image::new()?;
            let path = dir.dir().join("token");
            std::fs::write(&path, token)?;
            eprintln!("Dashboard login token: cat {}", path.display());
            Some(dir)
        } else {
            None
        };
        eprintln!("ndevd HTTP listening on {addr}");
        let shutdown = stop.clone();
        let thread = std::thread::Builder::new()
            .name("ndev-http".into())
            .spawn(move || {
                runtime.block_on(async {
                    // Long-lived event streams must not keep the daemon alive on shutdown.
                    tokio::select! {
                        _ = axum::serve(listener, app) => (),
                        _ = async {
                            while !shutdown.load(Ordering::Relaxed) {
                                tokio::time::sleep(Duration::from_millis(100)).await;
                            }
                        } => (),
                    }
                });
            })?;
        Ok(Server {
            hub,
            rx,
            stop,
            thread: Some(thread),
            _session: session,
        })
    }

    fn router(self, access: auth::Access) -> Router {
        let mut router = Router::new();
        if access.requires_login() {
            let cookie = access.cookie();
            router = router.route(
                "/api/v1/session",
                post(move || async move { ([(header::SET_COOKIE, cookie)], Json(json!({}))) }),
            );
        }
        router
            .route("/", get(async || Html(include_str!("web/index.html"))))
            .route(
                "/app.js",
                get(async || {
                    (
                        [(header::CONTENT_TYPE, "text/javascript; charset=utf-8")],
                        include_str!("web/app.js"),
                    )
                }),
            )
            .route(
                "/style.css",
                get(async || {
                    (
                        [(header::CONTENT_TYPE, "text/css; charset=utf-8")],
                        include_str!("web/style.css"),
                    )
                }),
            )
            .route("/api/v1/status", get(feed::status))
            .route("/api/v1/library", get(feed::library))
            .route(
                "/api/v1/uploads",
                get(feed::uploads)
                    .post(uploads::receive)
                    .layer(DefaultBodyLimit::max(uploads::MAX_SIZE + 16384)),
            )
            .route("/api/v1/runs", post(run))
            .route("/api/v1/library/{id}/verify", post(verify))
            .route("/api/v1/launcher", post(launcher))
            .route("/api/v1/reconnect", post(reconnect))
            .route("/api/v1/jobs/{id}", get(feed::job))
            .route("/api/v1/jobs/{id}/confirm", post(confirm))
            .route("/api/v1/jobs/{id}/cancel", post(cancel))
            .route("/api/v1/logs", get(feed::logs))
            .route("/api/v1/metrics", get(feed::metrics))
            .route("/api/v1/events", get(feed::events))
            .layer(DefaultBodyLimit::max(4096))
            .layer(middleware::from_fn_with_state(
                Arc::new(access),
                auth::check,
            ))
            .with_state(self)
    }

    async fn submit(&self, action: &str, body: Value) -> Result<Response, Error> {
        let (reply, result) = oneshot::channel();
        let offline = Error(
            StatusCode::SERVICE_UNAVAILABLE,
            "offline",
            "Daemon unavailable",
        );
        self.requests
            .try_send(Request {
                action: action.into(),
                body,
                reply,
            })
            .map_err(|err| match err {
                mpsc::TrySendError::Full(_) => Error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "busy",
                    "Request queue full",
                ),
                mpsc::TrySendError::Disconnected(_) => offline,
            })?;
        match tokio::time::timeout(Duration::from_secs(10), result).await {
            Ok(Ok(Ok(id))) => Ok((StatusCode::ACCEPTED, Json(json!({"id": id}))).into_response()),
            Ok(Ok(Err((status, code, message)))) => Ok((
                StatusCode::from_u16(status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
                Json(json!({"code": code, "message": message})),
            )
                .into_response()),
            Ok(Err(_)) => Err(offline),
            Err(_) => Err(Error(
                StatusCode::GATEWAY_TIMEOUT,
                "timeout",
                "Daemon did not respond",
            )),
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Error(StatusCode, &'static str, &'static str);

impl IntoResponse for Error {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"code": self.1, "message": self.2}))).into_response()
    }
}

fn bad(message: &'static str) -> Error {
    Error(StatusCode::BAD_REQUEST, "invalid_request", message)
}

async fn run(State(hub): State<Hub>, Json(body): Json<Value>) -> Result<Response, Error> {
    let invalid =
        bad("Expected one upload_id or library_id, optional replace_run_id and telemetry");
    let fields = body.as_object().ok_or(invalid)?;
    if fields.contains_key("upload_id") == fields.contains_key("library_id")
        || !fields.iter().all(|(key, v)| match key.as_str() {
            "library_id" | "upload_id" => v.as_str().is_some_and(|s| !s.trim().is_empty()),
            "replace_run_id" => v.is_u64(),
            "telemetry" => v.is_boolean(),
            _ => false,
        })
    {
        return Err(invalid);
    }
    // Keep the file available until the daemon has acquired its own pin.
    let _pin = match body["upload_id"].as_str() {
        Some(id) => Some(hub.upload(id).ok_or(Error(
            StatusCode::NOT_FOUND,
            "not_found",
            "Unknown upload",
        ))?),
        None => None,
    };
    hub.submit("run", body).await
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Empty {}

async fn verify(
    State(hub): State<Hub>,
    Path(id): Path<String>,
    _: Json<Empty>,
) -> Result<Response, Error> {
    hub.submit("verify", json!({"library_id":id})).await
}

async fn launcher(State(hub): State<Hub>, _: Json<Empty>) -> Result<Response, Error> {
    hub.submit("launcher", json!({})).await
}

async fn reconnect(State(hub): State<Hub>, _: Json<Empty>) -> Result<Response, Error> {
    hub.submit("reconnect", json!({})).await
}

async fn confirm(
    State(hub): State<Hub>,
    Path(id): Path<u64>,
    _: Json<Empty>,
) -> Result<Response, Error> {
    hub.submit("confirm", json!({"id": id})).await
}

async fn cancel(
    State(hub): State<Hub>,
    Path(id): Path<u64>,
    _: Json<Empty>,
) -> Result<Response, Error> {
    hub.submit("cancel", json!({"id": id})).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_non_loopback() {
        assert!(Hub::start(
            "0.0.0.0:0".parse().unwrap(),
            None,
            Arc::new(AtomicBool::new(false))
        )
        .is_err());
    }

    #[tokio::test]
    async fn accepts_only_one_run_source() {
        let (hub, rx) = Hub::new();
        for body in [
            json!({}),
            json!({"upload_id":"a","library_id":"b"}),
            json!({"library_id":"b", "path":"x"}),
            json!({"library_id":"b", "replace_run_id":-1}),
        ] {
            assert_eq!(
                run(State(hub.clone()), Json(body)).await.unwrap_err().0,
                StatusCode::BAD_REQUEST
            );
        }
        assert!(rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn daemon_assigns_job_and_sees_abandoned_requests() {
        let (hub, rx) = Hub::new();
        let (response, ()) = tokio::join!(
            confirm(State(hub.clone()), Path(7), Json(Empty {})),
            async {
                tokio::task::yield_now().await;
                let req = rx.try_recv().unwrap();
                assert_eq!(req.action, "confirm");
                assert_eq!(req.body, json!({"id":7}));
                req.reply.send(Ok(43)).unwrap();
            }
        );
        let response = response.unwrap();
        assert_eq!(response.status(), StatusCode::ACCEPTED);
        let body = axum::body::to_bytes(response.into_body(), 128)
            .await
            .unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&body).unwrap(),
            json!({"id":43})
        );
        let submit = hub.submit("launcher", json!({}));
        assert!(tokio::time::timeout(Duration::ZERO, submit).await.is_err());
        assert!(rx.try_recv().unwrap().reply.is_closed());
        drop(rx);
        assert_eq!(
            hub.submit("launcher", json!({})).await.unwrap_err().0,
            StatusCode::SERVICE_UNAVAILABLE
        );
    }
}
