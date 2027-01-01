use ndev::{
    dlffile,
    image::{self, Progress},
};
use serde::{Deserialize, Serialize};
use std::fs;
use std::fs::File;
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom};
use std::os::unix::fs::{FileExt, MetadataExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};

fn word(data: &[u8], offset: usize) -> u64 {
    u32::from_be_bytes(data[offset..offset + 4].try_into().unwrap()) as u64
}

pub fn ios(file: &File, base: u64) -> io::Result<u8> {
    let part = image::game_partition(file, base)?
        .ok_or_else(|| io::Error::other("Missing game partition"))?;
    let mut info = [0; 28];
    file.read_exact_at(&mut info, part + 0x2a4)?;
    let tmd = word(&info, 4) * 4;
    let data = word(&info, 20) * 4;
    let size = word(&info, 24) * 4;
    if word(&info, 0) < 0x18c
        || tmd < 0x2c0
        || tmd + word(&info, 0) > data
        || size == 0
        || part + data + size > file.metadata()?.len()
    {
        return Err(io::Error::other("Invalid or truncated Wii partition"));
    }
    let mut id = [0; 8];
    file.read_exact_at(&mut id, part + tmd + 0x184)?;
    ios_slot(id)
}

fn ios_slot(id: [u8; 8]) -> io::Result<u8> {
    match id {
        [0, 0, 0, 1, 0, 0, 0, slot @ 3..=255] => Ok(slot),
        _ => Err(io::Error::other("Invalid IOS title ID")),
    }
}

pub fn compressed_ios(disc: &mut nod::Disc) -> Option<u8> {
    let part = disc
        .partitions()
        .iter()
        .find(|p| p.kind == nod::PartitionKind::Data)?;
    if part.header.tmd_size() < 0x18c {
        return None;
    }
    let offset = u64::from(part.start_sector) * 0x8000 + part.header.tmd_off() + 0x184;
    let mut id = [0; 8];
    disc.seek(SeekFrom::Start(offset)).ok()?;
    disc.read_exact(&mut id).ok()?;
    ios_slot(id).ok()
}

pub fn missing(slot: Option<u8>, installed: Option<&[u8; 32]>) -> Option<u8> {
    let id = slot?;
    (installed?[id as usize / 8] & (1 << (id % 8)) == 0).then_some(id)
}

fn gamecube(file: &File, base: u64, len: u64) -> io::Result<()> {
    let mut boot = [0; 0x2460];
    file.read_exact_at(&mut boot, base)?;
    let dol = word(&boot, 0x420);
    let fst = word(&boot, 0x424);
    let size = word(&boot, 0x428);
    if 0x2460 + word(&boot, 0x2454) + word(&boot, 0x2458) > len
        || dol < 0x2460
        || dol + 256 > len
        || fst < 0x2460
        || fst + size > len
        || !(12..=0x1800000).contains(&size)
    {
        return Err(io::Error::other("Invalid GameCube boot layout"));
    }
    let mut header = [0; 256];
    file.read_exact_at(&mut header, base + dol)?;
    let mut text = false;
    for i in (0..72).step_by(4) {
        let size = word(&header, i + 0x90);
        if size == 0 {
            continue;
        }
        text |= i < 28;
        if word(&header, i) < 256 || dol + word(&header, i) + size > len {
            return Err(io::Error::other("Truncated GameCube executable"));
        }
    }
    if !text {
        return Err(io::Error::other("No GameCube executable text"));
    }
    let mut table = vec![0; size as usize];
    file.read_exact_at(&mut table, base + fst)?;
    let count = word(&table, 8) as usize;
    if table[0] != 1 || count == 0 || count > table.len() / 12 {
        return Err(io::Error::other("Invalid GameCube file table"));
    }
    for entry in table[..count * 12].chunks_exact(12).skip(1) {
        if entry[0] == 0 && word(entry, 4) + word(entry, 8) > len {
            return Err(io::Error::other("Truncated GameCube file"));
        }
    }
    Ok(())
}

fn percent(line: &str) -> Option<u8> {
    let (_, sizes) = line.strip_prefix("Partition ")?.split_once(':')?;
    let (done, total) = sizes.split_once("MiB /")?;
    let done = done.trim().parse::<u64>().ok()?;
    let total = total.split_whitespace().next()?.parse::<u64>().ok()?;
    Some((done.saturating_mul(100) / total.max(1)).min(100) as u8)
}

fn hashes(path: &Path, stop: &AtomicBool, update: &mut dyn FnMut(Progress)) -> io::Result<bool> {
    update(Progress::Verifying(0));
    let mut child = Command::new("rvthtool")
        .arg("verify")
        .arg(path.canonicalize()?)
        .env("LC_ALL", "C")
        .stdout(Stdio::piped())
        .spawn()?;
    let mut verified = false;
    let mut reader = BufReader::new(child.stdout.take().unwrap());
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.read_until(b'\r', &mut line) {
            Ok(0) => break,
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(e);
            }
            _ => (),
        }
        let text = String::from_utf8_lossy(&line);
        // Scrubbed images can produce millions of hash errors. Stop at the first one.
        if stop.load(Ordering::Relaxed) || text.contains("*** ERROR") {
            let _ = child.kill();
            child.wait()?;
            return Ok(false);
        }
        if let Some(n) = percent(&text) {
            update(Progress::Verifying(n));
        }
        verified |= text
            .lines()
            .any(|l| l.trim() == "Disc image verified with 0 errors.");
    }
    let status = child.wait()?;
    if !status.success() || !verified {
        return Err(io::Error::other(format!(
            "rvthtool verification incomplete: {status}"
        )));
    }
    Ok(true)
}

type Stamp = (u64, u64, i64, i64);

pub fn stamp(path: &Path) -> io::Result<Stamp> {
    let m = path.metadata()?;
    Ok((m.dev(), m.ino(), m.ctime(), m.ctime_nsec()))
}

pub fn inspect(disc: &dlffile::DiscFile) -> io::Result<Option<u8>> {
    let base = disc.sdk_header_offset;
    let file = File::open(&disc.dlf_path)?;
    let mut header = [0; 32];
    file.read_exact_at(&mut header, base)?;
    if header[28..32] == nod::GCN_MAGIC {
        gamecube(&file, base, disc.get_size())?;
        return Ok(None);
    }
    if header[24..28] != nod::WII_MAGIC {
        return Err(io::Error::other("Unknown disc header"));
    }
    ios(&file, base).map(Some)
}

#[derive(Serialize, Deserialize)]
struct Record {
    sources: Vec<Stamp>,
    converted: Option<Stamp>,
    passed: bool,
}

fn sources(path: &Path) -> io::Result<Vec<Stamp>> {
    image::parts(path)?.iter().map(|p| stamp(p)).collect()
}

fn record_path(dir: &Path, path: &Path) -> io::Result<PathBuf> {
    let (dev, ino, ..) = stamp(path)?;
    Ok(dir.join(format!("{dev}-{ino}.json")))
}

impl Record {
    fn current(&self, path: &Path) -> bool {
        self.converted
            .is_none_or(|s| stamp(&image::converted_path(path)).ok() == Some(s))
            && sources(path).ok().as_ref() == Some(&self.sources)
    }
    fn save(&self, dir: &Path, path: &Path) -> io::Result<()> {
        fs::create_dir_all(dir)?;
        let file = record_path(dir, path)?;
        let tmp = file.with_extension(format!("{}.tmp", std::process::id()));
        fs::write(&tmp, serde_json::to_vec(self)?)?;
        fs::rename(tmp, file)
    }
    fn load(dir: &Path, path: &Path) -> Option<Self> {
        let data = fs::read(record_path(dir, path).ok()?).ok()?;
        let result: Self = serde_json::from_slice(&data).ok()?;
        result.current(path).then_some(result)
    }
}

pub fn status(path: &Path) -> &'static str {
    let result = image::cache_dir()
        .ok()
        .and_then(|dir| Record::load(&dir.join("verification"), path));
    match result {
        Some(r) if r.passed => "verified",
        Some(_) => "failed",
        None => "unchecked",
    }
}

pub fn manual(
    input: &Path,
    stop: &AtomicBool,
    update: &mut dyn FnMut(Progress),
) -> ndev::Result<bool> {
    let before = sources(input)?;
    let path = image::convert_with_progress(input, stop, Some(update))?;
    let converted = if path != input {
        Some(stamp(&path)?)
    } else {
        None
    };
    let passed = match super::open_disc(&path).and_then(|disc| Ok(inspect(&disc)?)) {
        Ok(Some(_)) => hashes(&path, stop, update)?,
        Ok(None) => true,
        Err(e) => {
            eprintln!("Disc layout check failed: {e}");
            false
        }
    };
    let result = Record {
        sources: before,
        converted,
        passed,
    };
    if stop.load(Ordering::Relaxed) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "Verification cancelled").into());
    }
    if !result.current(input) {
        return Err(io::Error::other("Image changed during verification").into());
    }
    result.save(&image::cache_dir()?.join("verification"), input)?;
    Ok(passed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn game_ios_skips_update_and_sdk_header() -> ndev::Result<()> {
        let mut dir = image::Image::new()?;
        dir.path.set_extension("gcm");
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&dir.path)?;
        let base = dlffile::SDK_HEADER_SIZE;
        let part = base + 0x50000;
        file.set_len(part + 0x28000)?;
        file.write_all_at(&dlffile::SDK_HEADER_MAGIC, 0)?;
        file.write_all_at(&nod::WII_MAGIC, base + 24)?;
        for (i, v) in [2u32, 0x10008, 0x13000, 1, 0x14000, 0]
            .into_iter()
            .enumerate()
        {
            let offset = if i < 2 { 0x40000 } else { 0x40018 };
            file.write_all_at(&v.to_be_bytes(), base + offset + i as u64 * 4)?;
        }
        for (offset, value) in [
            (0x2a4, 0x208u32),
            (0x2a8, 0xb0),
            (0x2b8, 0x8000),
            (0x2bc, 0x2000),
        ] {
            file.write_all_at(&value.to_be_bytes(), part + offset)?;
        }
        file.write_all_at(&0x100000024u64.to_be_bytes(), part + 0x2c0 + 0x184)?;
        let slot = Some(ios(&file, base)?);
        assert_eq!(slot, Some(36));
        let mut slots = [0; 32];
        assert_eq!(missing(slot, None), None);
        assert_eq!(missing(slot, Some(&slots)), Some(36));
        let disc = crate::prepare(
            &dir.path,
            false,
            Some(&slots),
            &AtomicBool::new(false),
            &mut |_| panic!("unexpected verification on launch"),
        )?;
        assert_eq!(disc.warning.as_deref(), Some("IOS36 MISSING"));
        slots[4] = 16;
        assert_eq!(missing(slot, Some(&slots)), None);
        file.set_len(part + 0x27fff)?;
        assert!(ios(&file, base).is_err());
        Ok(())
    }

    #[test]
    fn gc_files_must_fit_disc() -> io::Result<()> {
        let dir = image::Image::new()?;
        let file = File::options()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&dir.path)?;
        file.set_len(0x4000)?;
        for (offset, value) in [
            (0x420, 0x3000u32),
            (0x424, 0x3200),
            (0x428, 32),
            (0x3000, 256),
            (0x3090, 32),
            (0x3200, 0x01000000),
            (0x3208, 2),
            (0x3210, 0x3800),
            (0x3214, 0x800),
        ] {
            file.write_all_at(&value.to_be_bytes(), offset)?;
        }
        gamecube(&file, 0, 0x4000)?;
        assert!(gamecube(&file, 0, 0x3fff).is_err());
        file.write_all_at(&u32::MAX.to_be_bytes(), 0x3208)?;
        assert!(gamecube(&file, 0, 0x4000).is_err());
        Ok(())
    }

    #[test]
    fn both_results_survive_reload_only_while_inputs_match() -> io::Result<()> {
        let tmp = image::Image::new()?;
        let input = tmp.dir().join("game.wbfs");
        let part = input.with_extension("wbf1");
        let disc = image::converted_path(&input);
        for path in [&input, &part, &disc] {
            fs::write(path, b"disc")?;
        }
        for passed in [true, false] {
            let record = Record {
                sources: sources(&input)?,
                converted: Some(stamp(&disc)?),
                passed,
            };
            record.save(tmp.dir(), &input)?;
            assert_eq!(Record::load(tmp.dir(), &input).unwrap().passed, passed);
        }
        for path in [&input, &part, &disc] {
            Record {
                sources: sources(&input)?,
                converted: Some(stamp(&disc)?),
                passed: true,
            }
            .save(tmp.dir(), &input)?;
            let replacement = tmp.dir().join("new");
            fs::write(&replacement, b"edit")?;
            fs::rename(replacement, path)?;
            assert!(Record::load(tmp.dir(), &input).is_none());
        }
        Ok(())
    }

    #[test]
    fn verification_progress() {
        assert_eq!(
            percent("Partition 1/1 (game): 2110 MiB / 4220 MiB checked..."),
            Some(50)
        );
        assert_eq!(percent("Disc image verified with 0 errors."), None);
    }
}
