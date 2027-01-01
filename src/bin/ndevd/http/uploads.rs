use super::{bad, random, Error, Hub};
use crate::package::executable::{elf_to_dol, prepare_dol};
use axum::body::Bytes;
use axum::extract::{multipart::MultipartError, Multipart, Query, State};
use axum::http::StatusCode;
use axum::Json;
use serde_json::{json, Value};
use std::fs::File;
use std::io::{self, Read, Seek, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::mpsc;

pub(super) const MAX_SIZE: usize = 64 << 20;
const RECENT: usize = 5;
const TOO_LARGE: Error = Error(
    StatusCode::PAYLOAD_TOO_LARGE,
    "too_large",
    "Executable exceeds 64 MiB",
);
const INVALID: Error = Error(
    StatusCode::UNPROCESSABLE_ENTITY,
    "invalid_executable",
    "Expected a valid DOL or PowerPC ELF",
);
const STORAGE: Error = Error(
    StatusCode::INTERNAL_SERVER_ERROR,
    "storage",
    "Cannot stage upload",
);

#[derive(serde::Serialize)]
pub struct Upload {
    #[serde(skip)]
    pub path: PathBuf,
    #[serde(skip)]
    _dir: ndev::image::Image,
    pub name: String,
    pub target: String,
    id: String,
    size: usize,
    pub upload_ms: u64,
}

impl Hub {
    pub fn upload(&self, id: &str) -> Option<Arc<Upload>> {
        self.feed
            .lock()
            .unwrap()
            .files
            .iter()
            .find(|u| u.id == id)
            .cloned()
    }

    fn store(&self, upload: Upload) -> Result<Json<Value>, Error> {
        let mut feed = self.feed.lock().unwrap();
        if feed.files.len() == RECENT {
            let index = feed
                .files
                .iter()
                .rposition(|u| Arc::strong_count(u) == 1)
                .ok_or(Error(
                    StatusCode::CONFLICT,
                    "pinned",
                    "All uploads are in use",
                ))?;
            feed.files.remove(index);
        }
        let result = json!(upload);
        feed.files.push_front(Arc::new(upload));
        let uploads = Value::Array(feed.files.iter().map(|u| json!(**u)).collect());
        feed.publish("uploads", uploads);
        Ok(Json(result))
    }
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Options {
    target: String,
}

fn create(name: String, target: String) -> io::Result<(Upload, File)> {
    let id = random()?;
    let dir = ndev::image::Image::new()?;
    let path = dir.dir().join("upload.dol");
    let file = File::options()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)?;
    Ok((
        Upload {
            path,
            _dir: dir,
            name,
            target,
            id,
            size: 0,
            upload_ms: 0,
        },
        file,
    ))
}

fn validate(file: &mut File, size: usize, elf: bool) -> Result<(), Error> {
    let mut data = Vec::with_capacity(size);
    file.rewind()
        .and_then(|_| file.read_to_end(&mut data))
        .map_err(|_| STORAGE)?;
    if elf {
        // Multiple PT_LOAD segments can reuse the same input bytes. Bound conversion before it allocates.
        let word = |s: &[u8]| u32::from_be_bytes(s.try_into().unwrap()) as usize;
        let header = data.get(..52).ok_or(INVALID)?;
        let count = u16::from_be_bytes([header[44], header[45]]) as usize;
        let table = data
            .get(word(&header[28..32])..)
            .and_then(|s| s.get(..count * 32))
            .ok_or(INVALID)?;
        let mut bytes = 256u64;
        for segment in table.chunks_exact(32) {
            if word(&segment[..4]) == 1 {
                bytes = bytes.next_multiple_of(32) + word(&segment[16..20]) as u64;
                if bytes > MAX_SIZE as u64 {
                    return Err(TOO_LARGE);
                }
            }
        }
        data = elf_to_dol(&data).map_err(|_| INVALID)?;
    }
    prepare_dol(&mut data).map_err(|_| INVALID)?;
    if elf {
        // The GameCube packager accepts only DOL inputs.
        file.rewind()
            .and_then(|_| file.write_all(&data))
            .and_then(|_| file.set_len(data.len() as u64))
            .map_err(|_| STORAGE)?;
    }
    Ok(())
}

fn multipart_error(error: MultipartError) -> Error {
    if error.status() == StatusCode::PAYLOAD_TOO_LARGE {
        TOO_LARGE
    } else {
        bad("Invalid multipart upload")
    }
}

pub(super) async fn receive(
    State(hub): State<Hub>,
    Query(options): Query<Options>,
    mut form: Multipart,
) -> Result<Json<Value>, Error> {
    if !matches!(options.target.as_str(), "wii" | "gc") {
        return Err(bad("Expected target=wii or gc"));
    }
    let started = std::time::Instant::now();
    let permit = hub.uploading.clone().try_acquire_owned().map_err(|_| {
        Error(
            StatusCode::TOO_MANY_REQUESTS,
            "busy",
            "Upload already in progress",
        )
    })?;
    let invalid = bad("Expected one file field with a .dol or .elf filename");
    let mut field = form
        .next_field()
        .await
        .map_err(multipart_error)?
        .ok_or(invalid)?;
    let name = field.file_name().ok_or(invalid)?;
    if field.name() != Some("file")
        || name.len() > 255
        || name.contains(['/', '\\'])
        || name.chars().any(char::is_control)
    {
        return Err(invalid);
    }
    let ext = Path::new(name)
        .extension()
        .and_then(|s| s.to_str())
        .ok_or(invalid)?;
    let elf = ext.eq_ignore_ascii_case("elf");
    if !elf && !ext.eq_ignore_ascii_case("dol") {
        return Err(invalid);
    }
    if elf && options.target == "gc" {
        return Err(bad("GameCube requires a DOL"));
    }
    let name = name.to_owned();
    let (tx, mut rx) = mpsc::channel::<Option<Bytes>>(4);
    let worker = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let (mut upload, mut file) = create(name, options.target).map_err(|_| STORAGE)?;
        while let Some(chunk) = rx.blocking_recv().ok_or(invalid)? {
            upload.size += chunk.len();
            if upload.size > MAX_SIZE {
                return Err(TOO_LARGE);
            }
            file.write_all(&chunk).map_err(|_| STORAGE)?;
        }
        validate(&mut file, upload.size, elf)?;
        upload.upload_ms = started.elapsed().as_millis() as u64;
        Ok(upload)
    });
    while let Some(chunk) = field.chunk().await.map_err(multipart_error)? {
        if tx.send(Some(chunk)).await.is_err() {
            break;
        }
    }
    drop(field);
    if !tx.is_closed() {
        if form.next_field().await.map_err(multipart_error)?.is_some() {
            return Err(invalid);
        }
        let _ = tx.send(None).await;
    }
    hub.store(worker.await.map_err(|_| STORAGE)??)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::body::Body;
    use axum::extract::FromRequest;
    use std::fs;

    async fn post(hub: &Hub, name: &str, bytes: &[u8]) -> Result<Value, Error> {
        let mut body = format!(
            "--ndev\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(bytes);
        body.extend_from_slice(b"\r\n--ndev--\r\n");
        let request = axum::http::Request::post("/")
            .header("content-type", "multipart/form-data; boundary=ndev")
            .body(Body::from(body))
            .unwrap();
        let form = Multipart::from_request(request, &()).await.unwrap();
        let options = Options {
            target: "gc".into(),
        };
        Ok(receive(State(hub.clone()), Query(options), form).await?.0)
    }

    #[tokio::test]
    async fn valid_files_only_and_oldest_unpinned_evicted() {
        let (hub, _) = Hub::new();
        let mut dol = [0; 260];
        for (offset, value) in [
            (0, 256u32),
            (0x48, 0x80004000),
            (0x90, 4),
            (0xe0, 0x80004000),
        ] {
            dol[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
        }
        assert!(post(&hub, "../bad.dol", &dol).await.is_err());
        assert!(post(&hub, "bad.elf", &dol).await.is_err());
        assert!(post(&hub, "bad.dol", &dol[..256]).await.is_err());
        assert!(hub.feed.lock().unwrap().files.is_empty());
        let first = post(&hub, "first.dol", &dol).await.unwrap();
        assert!(first.get("path").is_none());
        let id = first["id"].as_str().unwrap();
        let pin = hub.upload(id).unwrap();
        assert_eq!(fs::read(&pin.path).unwrap(), dol);
        let second = post(&hub, "second.dol", &dol).await.unwrap();
        for _ in 1..RECENT {
            post(&hub, "more.dol", &dol).await.unwrap();
        }
        assert!(hub.upload(id).is_some());
        assert!(hub.upload(second["id"].as_str().unwrap()).is_none());
        let path = pin.path.clone();
        drop(pin);
        post(&hub, "last.dol", &dol).await.unwrap();
        assert!(!path.exists());
    }
}
