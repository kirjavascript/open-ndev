use crate::{NdevError, Result};
use std::cell::RefCell;
use std::fs::{self, File};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};

pub const DLF_MAX_ENTRIES: usize = 4096;
pub const DLF_SECTOR_SIZE: u64 = 0x8000;
pub const SDK_HEADER_SIZE: u64 = 0x8000;
pub const SDK_HEADER_MAGIC: [u8; 4] = [0xFF, 0xFF, 0x00, 0x00];

const READ_CACHE_SIZE: usize = 512 * 1024;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DiscType {
    Unknown,
    Dlf,
    Rpf,
    Gcm,
    Iso,
    Rvm,
}

#[derive(Debug, Clone)]
pub struct DlfEntry {
    pub disc_offset: u64,
    pub file_size: u64,
    pub filename: String,
    pub fullpath: PathBuf,
}

#[derive(Debug)]
struct ReadCache {
    data: Vec<u8>,
    disc_offset: u64,
    valid_bytes: usize,
    entry_path: PathBuf,
}

#[derive(Debug)]
pub struct DiscFile {
    pub disc_type: DiscType,
    pub base_dir: PathBuf,
    pub dlf_path: PathBuf,
    pub error_msg: String,
    pub entries: Vec<DlfEntry>,
    pub config_file: PathBuf,
    pub config_offset: u64,
    pub config_size: u64,
    pub has_config: bool,
    pub version: String,
    pub total_size: u64,
    pub sdk_header_offset: u64,
    file_cache: RefCell<Option<(PathBuf, File)>>,
    read_cache: RefCell<Option<ReadCache>>,
}

pub fn detect_type(path: &Path) -> DiscType {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.to_ascii_lowercase())
        .as_deref()
    {
        Some("dlf") => DiscType::Dlf,
        Some("rpf") => DiscType::Rpf,
        Some("gcm") => DiscType::Gcm,
        Some("iso") => DiscType::Iso,
        Some("rvm") => DiscType::Rvm,
        _ => DiscType::Unknown,
    }
}

fn resolve_path(base_dir: &Path, filename: &str) -> PathBuf {
    let normalized: String = filename.replace('\\', "/");
    let p = Path::new(&normalized);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        base_dir.join(p)
    }
}

fn parse_dlf_line(disc: &mut DiscFile, line: &str) -> std::result::Result<(), String> {
    let trimmed = line.trim();
    if trimmed.is_empty() || trimmed.starts_with(';') {
        return Ok(());
    }

    if trimmed.starts_with('V') || trimmed.starts_with('v') {
        let rest = &trimmed[1..];
        if rest.starts_with(|c: char| c.is_ascii_digit()) {
            disc.version = rest.trim().to_string();
        }
        return Ok(());
    }

    if trimmed.to_ascii_uppercase().starts_with("RVL_CONFIG_FILE") {
        if let Some(start) = trimmed.find('"') {
            let after = &trimmed[start + 1..];
            if let Some(end) = after.find('"') {
                let filename = &after[..end];
                disc.config_file = resolve_path(&disc.base_dir, filename);
                if let Ok(meta) = fs::metadata(&disc.config_file) {
                    disc.config_size = meta.len();
                    disc.has_config = true;
                }
            }
        }
        return Ok(());
    }

    if trimmed.starts_with("0x") || trimmed.starts_with("0X") {
        let end_of_hex = trimmed
            .find(|c: char| !c.is_ascii_hexdigit() && c != 'x' && c != 'X')
            .unwrap_or(trimmed.len());
        let hex_str = &trimmed[..end_of_hex];
        let offset = u64::from_str_radix(hex_str.trim_start_matches("0x").trim_start_matches("0X"), 16)
            .map_err(|e| format!("bad offset: {}", e))?;

        let rest = &trimmed[end_of_hex..];
        let rest = rest.trim_start_matches(|c: char| c.is_whitespace() || c == ',');
        if !rest.starts_with('"') {
            return Err(format!("Expected '\"' after offset 0x{:x}", offset));
        }
        let rest = &rest[1..];
        let fname_end = rest
            .find('"')
            .ok_or_else(|| format!("Unterminated filename at offset 0x{:x}", offset))?;
        let filename = &rest[..fname_end];

        // NdevMakeDlf uses an empty filename to mark the end of the layout.
        if filename.is_empty() {
            disc.total_size = disc.total_size.max(offset);
            return Ok(());
        }

        if disc.entries.len() >= DLF_MAX_ENTRIES {
            return Err("Too many DLF entries".into());
        }

        let fullpath = resolve_path(&disc.base_dir, filename);
        let file_size = fs::metadata(&fullpath).map(|m| m.len()).unwrap_or(0);

        let entry_end = offset + file_size;
        if entry_end > disc.total_size {
            disc.total_size = entry_end;
        }

        disc.entries.push(DlfEntry {
            disc_offset: offset,
            file_size,
            filename: filename.to_string(),
            fullpath,
        });

        return Ok(());
    }

    Ok(())
}

fn load_dlf(disc: &mut DiscFile, path: &Path) -> std::result::Result<(), String> {
    let f = File::open(path).map_err(|e| format!("Cannot open: {}", e))?;
    let reader = BufReader::new(f);

    for (lineno, line_result) in reader.lines().enumerate() {
        let line = line_result.map_err(|e| format!("Read error: {}", e))?;
        parse_dlf_line(disc, &line)
            .map_err(|e| format!("Line {}: {}", lineno + 1, e))?;
    }

    disc.entries
        .sort_by(|a, b| a.disc_offset.cmp(&b.disc_offset));

    if disc.has_config && disc.config_size > 0 {
        let config_end = disc.config_offset + disc.config_size;
        if config_end > disc.total_size {
            disc.total_size = config_end;
        }
    }

    Ok(())
}

pub fn open(path: &Path) -> Result<DiscFile> {
    let disc_type = detect_type(path);
    let base_dir = path.parent().unwrap_or_else(|| Path::new(".")).to_path_buf();

    let mut disc = DiscFile {
        disc_type,
        base_dir,
        dlf_path: path.to_path_buf(),
        error_msg: String::new(),
        entries: Vec::new(),
        config_file: PathBuf::new(),
        config_offset: 0,
        config_size: 0,
        has_config: false,
        version: String::new(),
        total_size: 0,
        sdk_header_offset: 0,
        file_cache: RefCell::new(None),
        read_cache: RefCell::new(None),
    };

    match disc_type {
        DiscType::Dlf => {
            load_dlf(&mut disc, path).map_err(|e| {
                disc.error_msg = e.clone();
                NdevError::Other(e)
            })?;
        }
        DiscType::Gcm | DiscType::Iso | DiscType::Rvm | DiscType::Rpf => {
            let meta = fs::metadata(path)?;
            let file_size = meta.len();

            let mut sdk_offset: u64 = SDK_HEADER_SIZE;

            if disc_type == DiscType::Iso {
                sdk_offset = 0;
            } else if let Ok(mut f) = File::open(path) {
                let mut magic = [0u8; 4];
                if f.read_exact(&mut magic).is_ok() {
                    if magic == SDK_HEADER_MAGIC {
                        eprintln!("NDEV SDK header detected (32KB offset applied), magic: {:02X} {:02X} {:02X} {:02X}",
                            magic[0], magic[1], magic[2], magic[3]);
                    } else {
                        // check if there's a valid game ID at offset 0 (non-NDEV disc)
                        // if first byte is alphanumeric, it's likely a retail disc at offset 0
                        if magic[0].is_ascii_alphanumeric() {
                            eprintln!("Warning: File doesn't start with SDK header but has game ID at 0");
                            eprintln!("         Assuming retail/non-NDEV disc, removing 32KB offset");
                            sdk_offset = 0;
                        }
                    }
                }
            }

            disc.entries.push(DlfEntry {
                disc_offset: 0,
                file_size: file_size - sdk_offset,
                filename: path.to_string_lossy().into_owned(),
                fullpath: path.to_path_buf(),
            });
            disc.total_size = file_size - sdk_offset;
            disc.sdk_header_offset = sdk_offset;
        }
        DiscType::Unknown => {
            disc.error_msg = "Unknown file type".into();
            return Err(NdevError::Other(disc.error_msg.clone()));
        }
    }

    Ok(disc)
}

impl DiscFile {
    fn find_entry(&self, offset: u64) -> Option<usize> {
        if self.entries.is_empty() {
            return None;
        }
        let mut result = None;
        let mut lo = 0usize;
        let mut hi = self.entries.len() - 1;

        while lo <= hi {
            let mid = lo + (hi - lo) / 2;
            if self.entries[mid].disc_offset <= offset {
                result = Some(mid);
                if mid == hi {
                    break;
                }
                lo = mid + 1;
            } else {
                if mid == 0 {
                    break;
                }
                hi = mid - 1;
            }
        }
        result
    }

    pub fn read(&self, offset: u64, buf: &mut [u8]) -> Result<usize> {
        let size = buf.len();
        let mut total_read = 0usize;
        let mut remaining = size;

        while remaining > 0 {
            let cur_offset = offset + total_read as u64;

            match self.find_entry(cur_offset) {
                None => {
                    let zero_bytes = if !self.entries.is_empty()
                        && cur_offset < self.entries[0].disc_offset
                    {
                        let gap = self.entries[0].disc_offset - cur_offset;
                        remaining.min(gap as usize)
                    } else {
                        remaining
                    };
                    buf[total_read..total_read + zero_bytes].fill(0);
                    total_read += zero_bytes;
                    remaining -= zero_bytes;
                }
                Some(idx) => {
                    let entry = &self.entries[idx];
                    let entry_end = entry.disc_offset + entry.file_size;

                    if cur_offset >= entry_end {
                        let next_idx = idx + 1;
                        let zero_bytes = if next_idx < self.entries.len() {
                            let gap = self.entries[next_idx].disc_offset - cur_offset;
                            remaining.min(gap as usize)
                        } else {
                            remaining
                        };
                        buf[total_read..total_read + zero_bytes].fill(0);
                        total_read += zero_bytes;
                        remaining -= zero_bytes;
                        continue;
                    }

                    let offset_in_entry = cur_offset - entry.disc_offset;
                    let file_offset = offset_in_entry + if self.disc_type == DiscType::Gcm || self.disc_type == DiscType::Rvm || self.disc_type == DiscType::Rpf { self.sdk_header_offset } else { 0 };
                    let avail = entry.file_size - offset_in_entry;
                    let to_read = remaining.min(avail as usize);

                    // check read-ahead cache for a hit
                    {
                        let rd_cache = self.read_cache.borrow();
                        if let Some(ref c) = *rd_cache {
                            if c.entry_path == entry.fullpath
                                && cur_offset >= c.disc_offset
                                && cur_offset < c.disc_offset + c.valid_bytes as u64
                            {
                                let pos = (cur_offset - c.disc_offset) as usize;
                                let available = c.valid_bytes - pos;
                                if available >= to_read {
                                    buf[total_read..total_read + to_read]
                                        .copy_from_slice(&c.data[pos..pos + to_read]);
                                    total_read += to_read;
                                    remaining -= to_read;
                                    continue;
                                }
                            }
                        }
                    }

                    // cache miss: open/reuse the file and fill a large read-ahead buffer
                    {
                        let mut file_cache = self.file_cache.borrow_mut();
                        let is_file_cached = file_cache
                            .as_ref()
                            .map(|(p, _)| p == &entry.fullpath)
                            .unwrap_or(false);
                        if !is_file_cached {
                            let new_file = File::open(&entry.fullpath).map_err(|e| {
                                NdevError::Other(format!(
                                    "Cannot open: {}: {}",
                                    entry.fullpath.display(),
                                    e
                                ))
                            })?;
                            *file_cache = Some((entry.fullpath.clone(), new_file));
                        }
                        let (_, f) = file_cache.as_mut().unwrap();
                        f.seek(SeekFrom::Start(file_offset))?;

                        let fill_size = READ_CACHE_SIZE.min(avail as usize);
                        let mut cache_data = vec![0u8; fill_size];
                        let mut filled = 0;
                        while filled < fill_size {
                            match f.read(&mut cache_data[filled..]) {
                                Ok(0) => break,
                                Ok(n) => filled += n,
                                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                                Err(e) => return Err(NdevError::Io(e)),
                            }
                        }

                        let mut rd_cache = self.read_cache.borrow_mut();
                        *rd_cache = Some(ReadCache {
                            data: cache_data,
                            disc_offset: cur_offset,
                            valid_bytes: filled,
                            entry_path: entry.fullpath.clone(),
                        });
                    }

                    // serve to_read bytes from the now-filled cache
                    {
                        let rd_cache = self.read_cache.borrow();
                        let c = rd_cache.as_ref().unwrap();
                        let from_cache = to_read.min(c.valid_bytes);
                        buf[total_read..total_read + from_cache]
                            .copy_from_slice(&c.data[..from_cache]);
                        if from_cache < to_read {
                            buf[total_read + from_cache..total_read + to_read].fill(0);
                        }
                    }

                    total_read += to_read;
                    remaining -= to_read;
                }
            }
        }

        Ok(total_read)
    }

    pub fn get_size(&self) -> u64 {
        self.total_size
    }

    pub fn get_error(&self) -> &str {
        &self.error_msg
    }

    pub fn print_disc_info(&self) {
        let mut header = [0u8; 0x60];
        if self.read(0, &mut header).is_err() {
            eprintln!("Disc info: (could not read header)");
            return;
        }

        let game_id = std::str::from_utf8(&header[0..6]).unwrap_or("??????");

        let console = match header[0] {
            b'G' => "GameCube",
            b'R' => "Wii",
            b'0' => "Diagnostic",
            _ => "Unknown",
        };

        let title_bytes = &header[0x20..0x60];
        let title_end = title_bytes.iter().position(|&b| b == 0).unwrap_or(title_bytes.len());
        let title = std::str::from_utf8(&title_bytes[..title_end])
            .unwrap_or("(invalid UTF-8)")
            .trim();

        let wii_magic = u32::from_be_bytes([header[0x18], header[0x19], header[0x1A], header[0x1B]]);
        let gcn_magic = u32::from_be_bytes([header[0x1C], header[0x1D], header[0x1E], header[0x1F]]);
        let disc_type = if wii_magic == 0x5D1C9EA3 {
            "Wii disc"
        } else if gcn_magic == 0xC2339F3D {
            "GameCube disc"
        } else {
            "unknown format"
        };

        eprintln!("  Title:    {}", title);
        eprintln!("  Game ID:  {} ({})", game_id, console);
        eprintln!("  Format:   {}", disc_type);
        eprintln!("  Disc:     {} / Version {}", header[6], header[7]);
    }

    pub fn num_entries(&self) -> usize {
        self.entries.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gc_layout_end_marker_is_not_a_file() {
        let dir = std::env::temp_dir().join(format!("ndev-dlf-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let layout = dir.join("test.dlf");
        let data = dir.join("test.dsf");
        fs::write(&data, b"GDXE").unwrap();
        fs::write(&layout, "v1.00\n0x00000000,\"test.dsf\"\n0x00000020,\"\"\n").unwrap();
        let disc = open(&layout).unwrap();
        let mut buf = [0xff; 64];
        let result = disc.read(0, &mut buf);
        fs::remove_file(layout).unwrap();
        fs::remove_file(data).unwrap();
        fs::remove_dir(dir).unwrap();

        assert_eq!(disc.get_size(), 32);
        assert_eq!(disc.num_entries(), 1);
        assert_eq!(result.unwrap(), buf.len());
        assert_eq!(&buf[..4], b"GDXE");
        assert_eq!(&buf[4..], &[0; 60]);
    }
}
