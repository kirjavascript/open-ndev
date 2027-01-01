use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, FileExt};
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

pub struct Image {
    pub path: PathBuf,
    dir: PathBuf,
}

fn cache_dir() -> io::Result<PathBuf> {
    env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".cache")))
        .map(|path| path.join("ndev"))
        .ok_or_else(|| io::Error::other("Neither XDG_CACHE_HOME nor HOME is set"))
}

impl Image {
    pub fn new() -> io::Result<Self> {
        let scratch = cache_dir()?;
        fs::create_dir_all(&scratch)?;
        Self::new_in(&scratch)
    }

    fn new_in(parent: &Path) -> io::Result<Self> {
        let dir = parent.join(format!(".ndev-run-{}", process::id()));
        fs::DirBuilder::new().mode(0o700).create(&dir)?;
        Ok(Self {
            path: dir.join("boot.iso"),
            dir,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }
}

impl Drop for Image {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn retail_wii(file: &File) -> io::Result<bool> {
    let mut header = [0; 32];
    file.read_exact_at(&mut header, 0)?;
    if header[0x18..0x1c] != 0x5d1c9ea3u32.to_be_bytes() {
        return Ok(false);
    }
    // Update partitions can precede the game. Inspect the game ticket's issuer.
    let mut table = [0; 8];
    file.read_exact_at(&mut table, 0x40000)?;
    let word = |buf: &[u8]| u32::from_be_bytes(buf[..4].try_into().unwrap()) as u64;
    let count = word(&table);
    let offset = word(&table[4..]) * 4;
    if count > 0x8000 / 8 {
        return Err(io::Error::other("Invalid Wii partition count"));
    }
    for i in 0..count {
        let mut entry = [0; 8];
        file.read_exact_at(&mut entry, offset + i * 8)?;
        if word(&entry[4..]) == 0 {
            let mut issuer = [0; 15];
            file.read_exact_at(&mut issuer, word(&entry) * 4 + 0x140)?;
            return Ok(&issuer == b"Root-CA00000001");
        }
    }
    Ok(false)
}

pub fn stop_flag() -> io::Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [signal_hook::consts::SIGINT, signal_hook::consts::SIGTERM] {
        signal_hook::flag::register(signal, stop.clone())?;
    }
    Ok(stop)
}

fn check(stop: &AtomicBool) -> io::Result<()> {
    if stop.load(Ordering::Relaxed) {
        return Err(io::Error::new(
            io::ErrorKind::Interrupted,
            "Conversion cancelled",
        ));
    }
    Ok(())
}

pub fn master(source: &Path, target: &Path, stop: &AtomicBool) -> io::Result<()> {
    check(stop)?;
    let mut cmd = Command::new("rvthtool");
    cmd.arg("extract");
    if target.extension().is_some_and(|ext| ext == "gcm") {
        cmd.arg("--ndev");
    }
    let mut child = cmd
        .arg("--recrypt=debug")
        .arg(source.canonicalize()?)
        .arg(target)
        .spawn()
        .map_err(|e| io::Error::new(e.kind(), format!("rvthtool: {e}")))?;
    loop {
        if let Err(e) = check(stop) {
            let _ = child.kill();
            child.wait()?;
            return Err(e);
        }
        if let Some(status) = child.try_wait()? {
            if !status.success() {
                return Err(io::Error::other(format!("rvthtool failed: {status}")));
            }
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn parts(input: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = vec![input.to_owned()];
    if input
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("wbfs"))
    {
        for i in 1.. {
            let mut part = input.with_extension(format!("wbf{i}"));
            if !part.try_exists()? {
                part = input.with_extension(format!("WBF{i}"));
                if !part.try_exists()? {
                    break;
                }
            }
            paths.push(part);
        }
    }
    if input
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("nfs"))
    {
        let first = input.canonicalize()?;
        if first.file_name() != Some("hif_000000.nfs".as_ref()) {
            return Err(io::Error::other("Open hif_000000.nfs for an NFS set"));
        }
        for i in 1.. {
            let part = first.with_file_name(format!("hif_{i:06}.nfs"));
            if !part.try_exists()? {
                break;
            }
            paths.push(part);
        }
        let key = first.with_file_name("../code/htk.bin");
        paths.push(if key.try_exists()? {
            key
        } else {
            first.with_file_name("htk.bin")
        });
    }
    Ok(paths)
}

fn converted_path(input: &Path) -> PathBuf {
    if input
        .extension()
        .is_some_and(|ext| ext.eq_ignore_ascii_case("gcm"))
    {
        input.with_extension("ndev.gcm")
    } else {
        input.with_extension("gcm")
    }
}

fn modified(paths: &[PathBuf]) -> io::Result<Vec<SystemTime>> {
    paths
        .iter()
        .map(|path| path.metadata()?.modified())
        .collect()
}

// Only refresh files we created for this source, never a user's same-stem GCM.
const SOURCE: &str = "user.ndev.source";

fn cached_time(path: &Path, source: &[u8]) -> io::Result<Option<SystemTime>> {
    let meta = match path.symlink_metadata() {
        Ok(meta) => meta,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    if !meta.is_file() || xattr::get(path, SOURCE)?.as_deref() != Some(source) {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "{} already exists and is not a conversion of this source",
                path.display()
            ),
        ));
    }
    Ok(Some(meta.modified()?))
}

fn copy(mut source: impl Read, output: &mut File, stop: &AtomicBool) -> io::Result<()> {
    let mut buf = vec![0; 1024 * 1024];
    loop {
        check(stop)?;
        let n = source.read(&mut buf)?;
        if n == 0 {
            return Ok(());
        }
        output.write_all(&buf[..n])?;
    }
}

fn expand(input: &Path, iso: &Path, stop: &AtomicBool) -> io::Result<()> {
    let options = nod::OpenOptions {
        rebuild_encryption: true,
        ..Default::default()
    };
    // Opening an RVZ can scan the whole disc before the first read.
    let input = input.to_owned();
    let reader = std::thread::spawn(move || nod::Disc::new_with_options(input, &options));
    while !reader.is_finished() {
        check(stop)?;
        std::thread::sleep(Duration::from_millis(50));
    }
    let disc = reader
        .join()
        .map_err(|_| io::Error::other("Disc reader failed"))?
        .map_err(io::Error::other)?;
    let size = disc.disc_size();
    let mut output = File::create_new(iso)?;
    copy(disc.take(size), &mut output, stop)?;
    if output.metadata()?.len() != size {
        return Err(io::Error::other("Incomplete disc image"));
    }
    Ok(())
}

pub fn convert(input: &Path, stop: &AtomicBool) -> io::Result<PathBuf> {
    let ext = input
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    match ext.as_str() {
        "rvz" | "wia" | "gcz" | "ciso" | "tgc" | "nfs" | "wbfs" => (),
        "iso" | "gcm" if retail_wii(&File::open(input)?)? => (),
        _ => return Ok(input.to_owned()),
    }
    let paths = parts(input)?;
    let times = modified(&paths)?;
    let cached = converted_path(input);
    let owner = input.file_name().unwrap().as_encoded_bytes();
    let previous = cached_time(&cached, owner)?;
    if previous.is_some_and(|time| times.iter().all(|&t| t <= time)) {
        eprintln!("Using cached image: {}", cached.display());
        return Ok(cached);
    }
    let mut image = Image::new_in(cached.parent().unwrap())?;
    image.path.set_extension("gcm");
    let source = match ext.as_str() {
        "wbfs" if paths.len() > 1 => {
            let path = image.dir.join("source.wbfs");
            let mut output = File::create_new(&path)?;
            for part in &paths {
                copy(File::open(part)?, &mut output, stop)?;
            }
            path
        }
        "iso" | "gcm" | "wbfs" => input.to_owned(),
        _ => {
            let iso = image.dir.join("source.iso");
            eprintln!("Expanding {} to ISO...", input.display());
            expand(input, &iso, stop)?;
            iso
        }
    };
    if matches!(ext.as_str(), "wbfs" | "iso" | "gcm") || retail_wii(&File::open(&source)?)? {
        eprintln!("Converting Wii disc for NDEV...");
        master(&source, &image.path, stop)?;
    } else {
        fs::rename(source, &image.path)?;
    }
    check(stop)?;
    if parts(input)? != paths || modified(&paths)? != times {
        return Err(io::Error::other("Disc changed during conversion"));
    }
    xattr::set(&image.path, SOURCE, owner)?;
    if previous.is_some() {
        if cached_time(&cached, owner)? != previous {
            return Err(io::Error::other("GCM changed during conversion"));
        }
        fs::rename(&image.path, &cached)?;
    } else {
        fs::hard_link(&image.path, &cached)?;
    }
    eprintln!("Cached image: {}", cached.display());
    Ok(cached)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sibling_gcm_never_replaces_the_input() {
        for name in ["game.rvz", "game.iso", "game.wbfs"] {
            assert_eq!(converted_path(Path::new(name)), Path::new("game.gcm"));
        }
        assert_eq!(
            converted_path(Path::new("game.GCM")),
            Path::new("game.ndev.gcm")
        );
    }

    #[test]
    fn reuse_only_our_current_conversion() -> io::Result<()> {
        let dir = env::temp_dir().join(format!("ndev-reuse-{}", process::id()));
        fs::create_dir(&dir)?;
        let input = dir.join("game.rvz");
        let output = dir.join("game.gcm");
        let stop = AtomicBool::new(false);
        fs::write(&input, b"invalid")?;
        fs::write(&output, b"original")?;
        assert_eq!(
            convert(&input, &stop).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        xattr::set(&output, SOURCE, b"game.iso")?;
        assert_eq!(
            convert(&input, &stop).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        xattr::set(&output, SOURCE, b"game.rvz")?;
        assert_eq!(convert(&input, &stop)?, output);
        File::open(&output)?.set_modified(SystemTime::UNIX_EPOCH)?;
        assert!(convert(&input, &stop).is_err());
        assert_eq!(fs::read(&output)?, b"original");
        fs::remove_dir_all(dir)
    }

    #[test]
    fn cancelled_copy_removes_partial_image() -> io::Result<()> {
        let path = {
            let image = Image::new()?;
            let mut output = File::create_new(&image.path)?;
            let err = copy(&b"test"[..], &mut output, &AtomicBool::new(true)).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::Interrupted);
            image.path.clone()
        };
        assert!(!path.exists());
        Ok(())
    }

    #[test]
    fn nfs_uses_the_whole_set() -> io::Result<()> {
        let dir = env::temp_dir().join(format!("ndev-nfs-{}", process::id()));
        fs::create_dir(&dir)?;
        let first = dir.join("hif_000000.nfs");
        let second = dir.join("hif_000001.nfs");
        let key = dir.join("htk.bin");
        for path in [&first, &second, &key] {
            File::create_new(path)?;
        }
        assert!(parts(&second).is_err());
        let paths = parts(&first)?;
        assert_eq!(paths, [first, second, key]);
        let times = modified(&paths)?;
        File::open(&paths[1])?.set_modified(SystemTime::UNIX_EPOCH)?;
        assert_ne!(modified(&paths)?, times);
        fs::remove_dir_all(dir)
    }

    #[test]
    fn split_wbfs_parts_invalidate_cache() -> io::Result<()> {
        let dir = env::temp_dir().join(format!("ndev-wbfs-{}", process::id()));
        fs::create_dir(&dir)?;
        let input = dir.join("game.wbfs");
        fs::write(&input, b"WBFS")?;
        assert_eq!(parts(&input)?, std::slice::from_ref(&input));
        fs::write(input.with_extension("wbf1"), b"one")?;
        fs::write(input.with_extension("wbf2"), b"two")?;
        let paths = parts(&input)?;
        assert_eq!(
            paths,
            [
                input.clone(),
                input.with_extension("wbf1"),
                input.with_extension("wbf2")
            ]
        );
        let times = modified(&paths)?;
        File::open(&paths[2])?.set_modified(SystemTime::UNIX_EPOCH)?;
        assert_ne!(modified(&paths)?, times);
        assert_eq!(fs::read(input)?, b"WBFS");
        fs::remove_dir_all(dir)
    }

    #[test]
    fn route_by_game_partition_not_update_partition() -> io::Result<()> {
        let path = env::temp_dir().join(format!("ndev-disc-{}.ISO", process::id()));
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&path)?;
        file.write_all_at(&[0; 32], 0)?;
        file.write_all_at(&0xc2339f3du32.to_be_bytes(), 0x1c)?;
        assert_eq!(convert(&path, &AtomicBool::new(false))?, path);
        file.write_all_at(&0x5d1c9ea3u32.to_be_bytes(), 0x18)?;
        for (i, value) in [2u32, 0x10008, 0x14000, 1, 0x18000, 0]
            .into_iter()
            .enumerate()
        {
            let pos = if i < 2 { 0x40000 } else { 0x40018 };
            file.write_all_at(&value.to_be_bytes(), pos + i as u64 * 4)?;
        }
        file.write_all_at(b"Root-CA00000001", 0x50140)?;
        assert!(retail_wii(&file).is_err());
        file.write_all_at(b"Root-CA00000002", 0x60140)?;
        assert_eq!(convert(&path, &AtomicBool::new(false))?, path);
        file.write_all_at(b"Root-CA00000001", 0x60140)?;
        assert!(retail_wii(&file)?);
        fs::remove_file(path)
    }
}
