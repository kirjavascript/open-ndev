use std::fs;
use std::io;
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub path: PathBuf,
    pub gc: bool,
    pub ios: Option<u8>,
    pub label: String,
    pub kind: &'static str,
}

impl Entry {
    pub fn can_verify(&self) -> bool {
        matches!(self.kind, "WII" | "GC" | "DISC")
            && !self
                .path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("dlf"))
    }
}

fn disc_title(path: &Path, ext: &str) -> Option<(&'static str, String, Option<u8>)> {
    let (kind, title, ios) = if matches!(ext, "iso" | "gcm" | "rvm") {
        let file = fs::File::open(path).ok()?;
        let mut header = [0; 96];
        file.read_exact_at(&mut header, 0).ok()?;
        let mut base = 0;
        if header[..4] == ndev::dlffile::SDK_HEADER_MAGIC {
            base = ndev::dlffile::SDK_HEADER_SIZE;
            file.read_exact_at(&mut header, ndev::dlffile::SDK_HEADER_SIZE)
                .ok()?;
        }
        let kind = if header[24..28] == nod::WII_MAGIC {
            "WII"
        } else if header[28..32] == nod::GCN_MAGIC {
            "GC"
        } else {
            "DISC"
        };
        (
            kind,
            std::str::from_utf8(header[32..].split(|&b| b == 0).next()?)
                .ok()?
                .to_owned(),
            if kind == "WII" {
                super::verify::ios(&file, base).ok()
            } else {
                None
            },
        )
    } else if matches!(ext, "rvz" | "gcz" | "wia" | "tgc" | "ciso") {
        let mut disc = nod::Disc::new(path).ok()?;
        let header = disc.header();
        (
            if header.is_gamecube() { "GC" } else { "WII" },
            header.game_title_str().to_owned(),
            super::verify::compressed_ios(&mut disc),
        )
    } else {
        return None;
    };
    let title = title.trim();
    if title.is_empty() || title == "[invalid]" || !title.is_ascii() {
        return None;
    }
    Some((kind, title.replace("(TM)", ""), ios))
}

fn entry(path: PathBuf) -> Option<Entry> {
    let name = path.file_name()?.to_str()?.to_ascii_lowercase();
    let ext = path.extension()?.to_str()?.to_ascii_lowercase();
    let gc = name.ends_with(".gc.dol");
    let kind = match ext.as_str() {
        "dol" if gc => "GC DOL",
        "dol" => "WII DOL",
        "elf" => "WII ELF",
        "nfs" if name != "hif_000000.nfs" => return None,
        "iso" | "gcm" | "dlf" | "rvm" | "rpf" | "wbfs" | "rvz" | "gcz" | "wia" | "ciso" | "tgc"
        | "nfs" => "DISC",
        _ => return None,
    };
    let stem = path.file_stem()?.to_str()?;
    let label = if gc { &stem[..stem.len() - 3] } else { stem }.replace(['_', '-'], " ");
    let (kind, label, ios) = if kind == "DISC" {
        disc_title(&path, &ext).unwrap_or((kind, label, None))
    } else {
        (kind, label, None)
    };
    Some(Entry {
        path,
        label,
        ios,
        kind,
        gc,
    })
}

fn scan(dir: &Path, hbc: Option<&Path>) -> io::Result<Vec<Entry>> {
    let mut entries = Vec::new();
    for file in fs::read_dir(dir)? {
        let file = file?;
        let path = file.path();
        if !file.file_type()?.is_file()
            || path
                .file_name()
                .unwrap()
                .as_encoded_bytes()
                .starts_with(b".")
        {
            continue;
        }
        if path
            .extension()
            .is_some_and(|s| s.eq_ignore_ascii_case("gcm"))
        {
            if let Some(source) = xattr::get(&path, "user.ndev.source")? {
                let source: &std::ffi::OsStr = std::os::unix::ffi::OsStrExt::from_bytes(&source);
                if dir.join(source).is_file() {
                    continue;
                }
            }
        }
        if let Some(item) = entry(path) {
            entries.push(item);
        }
    }
    entries.sort_by_cached_key(|item| item.label.to_ascii_lowercase());
    if let Some(path) = hbc {
        let path = path.canonicalize()?;
        if !path.is_file()
            || !path
                .extension()
                .is_some_and(|s| s.eq_ignore_ascii_case("dol"))
        {
            return Err(io::Error::other("--hbc requires a standalone Wii DOL"));
        }
        entries.retain(|item| item.path != path);
        entries.insert(
            0,
            Entry {
                path,
                gc: false,
                ios: None,
                label: "Homebrew Channel".into(),
                kind: "HBC",
            },
        );
    }
    Ok(entries)
}

#[derive(PartialEq)]
struct FileState {
    path: PathBuf,
    size: u64,
    modified: std::time::SystemTime,
    changed: (i64, i64),
}

fn snapshot(dir: &Path) -> io::Result<Vec<FileState>> {
    let mut files = Vec::new();
    for item in fs::read_dir(dir)? {
        let item = item?;
        if item.file_name().as_encoded_bytes().starts_with(b".") || !item.file_type()?.is_file() {
            continue;
        }
        let meta = item.metadata()?;
        files.push(FileState {
            path: item.path(),
            size: meta.len(),
            modified: meta.modified()?,
            changed: (meta.ctime(), meta.ctime_nsec()),
        });
    }
    files.sort_unstable_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

pub struct Library {
    pub entries: Vec<Entry>,
    dir: PathBuf,
    hbc: Option<PathBuf>,
    files: Vec<FileState>,
    pending: bool,
    next_scan: Instant,
}

impl Library {
    pub fn new(dir: PathBuf, hbc: Option<PathBuf>) -> io::Result<Self> {
        let files = snapshot(&dir)?;
        let entries = scan(&dir, hbc.as_deref())?;
        Ok(Self {
            entries,
            dir,
            hbc,
            files,
            pending: false,
            next_scan: Instant::now(),
        })
    }

    pub fn poll(&mut self, selected: &mut usize) -> bool {
        if Instant::now() < self.next_scan {
            return false;
        }
        self.next_scan = Instant::now() + Duration::from_millis(500);
        self.refresh(selected).unwrap_or_else(|e| {
            eprintln!("Library refresh failed: {e}");
            false
        })
    }

    fn refresh(&mut self, selected: &mut usize) -> io::Result<bool> {
        let files = snapshot(&self.dir)?;
        // Wait for a stable sample rather than indexing a disc during a copy.
        if self.files != files {
            self.pending = true;
            self.files = files;
            return Ok(false);
        }
        if !self.pending {
            return Ok(false);
        }
        let entries = scan(&self.dir, self.hbc.as_deref())?;
        self.pending = false;
        // A replaced disc may keep its title but invalidate its verification result.

        *selected = self
            .entries
            .get(*selected)
            .and_then(|old| entries.iter().position(|e| e.path == old.path))
            .unwrap_or_else(|| (*selected).min(entries.len().saturating_sub(1)));
        self.entries = entries;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refresh_handles_empty_copy_rename_and_removal() -> io::Result<()> {
        let dir = std::env::temp_dir().join(format!("ndev-watch-{}", std::process::id()));
        fs::create_dir(&dir)?;
        let mut lib = Library::new(dir.clone(), None)?;
        let mut selected = 0;
        let mut update = |expected: &str| -> io::Result<()> {
            assert!(!lib.refresh(&mut selected)?);
            assert!(lib.refresh(&mut selected)?);
            assert_eq!(
                lib.entries.get(selected).map_or("", |e| e.label.as_str()),
                expected
            );
            Ok(())
        };
        fs::write(dir.join("b.dol"), b"b")?;
        update("b")?;
        fs::write(dir.join("a.dol"), b"a")?;
        update("b")?;
        fs::rename(dir.join("b.dol"), dir.join("c.dol"))?;
        update("c")?;
        fs::remove_file(dir.join("c.dol"))?;
        update("a")?;
        fs::remove_file(dir.join("a.dol"))?;
        update("")?;
        fs::remove_dir(dir)
    }

    #[test]
    fn targets_and_labels() {
        assert!(entry("installer.wad".into()).is_none());
        assert!(entry("game.wbf1".into()).is_none());
        let entries = [
            entry("Swiss.GC.DOL".into()).unwrap(),
            entry("my_app.elf".into()).unwrap(),
        ];
        assert!(entries[0].gc && !entries[1].gc);
        assert_eq!(entries[0].label, "Swiss");
        assert_eq!(entries[1].label, "my app");
    }
}
