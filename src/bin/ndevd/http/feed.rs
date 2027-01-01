use super::{Error, Hub, Upload};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::IntoResponse;
use axum::Json;
use serde_json::{json, Value};
use std::collections::VecDeque;
use std::convert::Infallible;
use std::sync::Arc;
use tokio::sync::watch;

const HISTORY: usize = 512;
const LOGS: usize = 2000;
const METRICS: usize = 480;
const JOBS: usize = 64;

pub(super) struct Feed {
    status: Value,
    library: Value,
    uploads: Value,
    pub(super) files: VecDeque<Arc<Upload>>,
    jobs: VecDeque<Value>,
    logs: VecDeque<Value>,
    metrics: VecDeque<Value>,
    history: VecDeque<Event>,
    sequence: u64,
    changed: watch::Sender<()>,
}

impl Hub {
    pub fn publish(&self, kind: &str, data: Value) {
        self.feed.lock().unwrap().publish(kind, data);
    }
}

fn push<T>(items: &mut VecDeque<T>, item: T, limit: usize) {
    if items.len() == limit {
        items.pop_front();
    }
    items.push_back(item);
}

fn event(id: u64, kind: &str, data: &Value) -> Event {
    Event::default()
        .id(id.to_string())
        .json_data(json!({"type":kind, "data":data}))
        .unwrap()
}

impl Feed {
    pub(super) fn new() -> Self {
        Self {
            status: json!({
                "state":"disconnected", "run_id":null, "title":null, "target":null, "started_ms":null,
                "hardware":{"ios":[],"battery":null,"bridges":[],"menu_connected":false},
                "last_error":null, "job":null, "timeline":[], "target_metrics":{}
            }),
            library: json!([]),
            uploads: json!([]),
            files: VecDeque::new(),
            jobs: VecDeque::new(),
            logs: VecDeque::new(),
            metrics: VecDeque::new(),
            history: VecDeque::new(),
            sequence: 0,
            changed: watch::channel(()).0,
        }
    }

    fn remember(&mut self, job: &Value) {
        if let Some(id) = job["id"].as_u64() {
            self.jobs.retain(|j| j["id"] != id);
            push(&mut self.jobs, job.clone(), JOBS);
        }
    }

    pub(super) fn publish(&mut self, kind: &str, data: Value) {
        let (kind, payload) = match kind {
            "status" => {
                self.remember(&data["job"]);
                self.status = data;
                (kind, &self.status)
            }
            "job" => {
                self.remember(&data);
                self.status["job"] = data;
                ("status", &self.status)
            }
            "library" => {
                self.library = data;
                (kind, &self.library)
            }
            "uploads" => {
                self.uploads = data;
                (kind, &self.uploads)
            }
            "log" => {
                push(&mut self.logs, data, LOGS);
                (kind, self.logs.back().unwrap())
            }
            "metric" => {
                push(&mut self.metrics, data, METRICS);
                (kind, self.metrics.back().unwrap())
            }
            _ => return,
        };
        self.sequence += 1;
        push(
            &mut self.history,
            event(self.sequence, kind, payload),
            HISTORY,
        );
        self.changed.send_replace(());
    }

    fn next(&self, cursor: &mut Option<u64>) -> Option<Event> {
        let item = match *cursor {
            None => event(self.sequence, "snapshot", &Value::Null),
            Some(id) if id == self.sequence => return None,
            Some(id)
                if (self.sequence - self.history.len() as u64..self.sequence).contains(&id) =>
            {
                let index = self.history.len() - (self.sequence - id) as usize;
                *cursor = Some(id + 1);
                return Some(self.history[index].clone());
            }
            Some(_) => event(self.sequence, "gap", &Value::Null),
        };
        *cursor = Some(self.sequence);
        Some(item)
    }
}

pub(super) async fn events(State(hub): State<Hub>, headers: HeaderMap) -> impl IntoResponse {
    let mut cursor = headers
        .get("last-event-id")
        .and_then(|s| s.to_str().ok()?.parse::<u64>().ok());
    let mut changed = hub.feed.lock().unwrap().changed.subscribe();
    let stream = async_stream::stream! {
        loop {
            let item = hub.feed.lock().unwrap().next(&mut cursor);
            if let Some(event) = item {
                yield Ok::<_, Infallible>(event);
            } else if changed.changed().await.is_err() {
                break;
            }
        }
    };
    Sse::new(stream).keep_alive(KeepAlive::default())
}

pub(super) async fn status(State(hub): State<Hub>) -> Json<Value> {
    Json(hub.feed.lock().unwrap().status.clone())
}

pub(super) async fn library(State(hub): State<Hub>) -> Json<Value> {
    Json(hub.feed.lock().unwrap().library.clone())
}

pub(super) async fn uploads(State(hub): State<Hub>) -> Json<Value> {
    Json(hub.feed.lock().unwrap().uploads.clone())
}

pub(super) async fn job(State(hub): State<Hub>, Path(id): Path<u64>) -> Result<Json<Value>, Error> {
    hub.feed
        .lock()
        .unwrap()
        .jobs
        .iter()
        .find(|j| j["id"] == id)
        .cloned()
        .map(Json)
        .ok_or(Error(StatusCode::NOT_FOUND, "not_found", "Unknown job"))
}

pub(super) async fn metrics(State(hub): State<Hub>) -> Json<VecDeque<Value>> {
    Json(hub.feed.lock().unwrap().metrics.clone())
}

#[derive(Default, serde::Deserialize)]
pub(super) struct Filter {
    source: Option<String>,
    level: Option<String>,
    run_id: Option<u64>,
    q: Option<String>,
    limit: Option<usize>,
}

pub(super) async fn logs(State(hub): State<Hub>, Query(filter): Query<Filter>) -> Json<Vec<Value>> {
    let q = filter.q.map(|s| s.to_lowercase());
    let mut rows: Vec<_> = hub
        .feed
        .lock()
        .unwrap()
        .logs
        .iter()
        .rev()
        .filter(|row| {
            filter.run_id.is_none_or(|id| row["run_id"] == id)
                && filter.source.as_deref().is_none_or(|s| row["source"] == s)
                && filter.level.as_deref().is_none_or(|s| row["level"] == s)
                && q.as_deref().is_none_or(|s| {
                    row["message"]
                        .as_str()
                        .is_some_and(|m| m.to_lowercase().contains(s))
                })
        })
        .take(filter.limit.unwrap_or(LOGS))
        .cloned()
        .collect();
    rows.reverse();
    Json(rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn payload(event: Event) -> Value {
        let stream = async_stream::stream! {yield Ok::<_,Infallible>(event);};
        let body = Sse::new(stream).into_response().into_body();
        let bytes = axum::body::to_bytes(body, 4096).await.unwrap();
        let data = std::str::from_utf8(&bytes)
            .unwrap()
            .lines()
            .find_map(|line| line.strip_prefix("data:"))
            .unwrap();
        serde_json::from_str(data).unwrap()
    }

    #[tokio::test]
    async fn snapshot_replay_and_gap() {
        let mut feed = Feed::new();
        let mut cursor = None;
        assert_eq!(
            payload(feed.next(&mut cursor).unwrap()).await["type"],
            "snapshot"
        );
        assert!(feed.next(&mut cursor).is_none());
        for n in 0..=HISTORY {
            feed.publish("metric", json!({"at":n}));
        }
        assert_eq!(feed.metrics.len(), METRICS);
        assert_eq!(feed.metrics[0]["at"], HISTORY + 1 - METRICS);
        assert_eq!(
            payload(feed.next(&mut cursor).unwrap()).await["type"],
            "gap"
        );
        assert!(feed.next(&mut cursor).is_none());
        cursor = Some(1);
        assert_eq!(
            payload(feed.next(&mut cursor).unwrap()).await,
            json!({"type":"metric","data":{"at":1}})
        );
        assert_eq!(cursor, Some(2));
        cursor = Some(u64::MAX);
        assert_eq!(
            payload(feed.next(&mut cursor).unwrap()).await["type"],
            "gap"
        );
    }

    #[tokio::test]
    async fn filtered_logs_and_job_snapshots() {
        let (hub, _) = Hub::new();
        for id in [1, 2, 1] {
            hub.publish("log", json!({"run_id":id, "message":"Ready"}));
        }
        let filter = Filter {
            run_id: Some(1),
            q: Some("ready".into()),
            ..Filter::default()
        };
        assert_eq!(logs(State(hub.clone()), Query(filter)).await.0.len(), 2);
        hub.publish("job", json!({"id":9,"done":false}));
        assert_eq!(status(State(hub.clone())).await.0["job"]["id"], 9);
        hub.publish("job", json!({"id":9,"done":true}));
        assert_eq!(job(State(hub), Path(9)).await.unwrap().0["done"], true);
    }
}
