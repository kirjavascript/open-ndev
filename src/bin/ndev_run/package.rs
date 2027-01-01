#[path = "executable.rs"]
pub(super) mod executable;
#[path = "gamecube.rs"]
mod gamecube;

use ndev::image::{self, Image};
use std::env;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::os::unix::fs::FileExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;

const PART: usize = 0x50000;
const DATA: usize = PART + 0x8000;
const GROUP: usize = 64 * 0x7c00;
pub(super) const DISC_SIZE: u64 = 4_699_979_776;

fn apploader() -> io::Result<Vec<u8>> {
    let path = env::var_os("NDEV_APPLOADER")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("src/bin/ndev_run/apploader.img")
        });
    let mut app = fs::read(&path).map_err(|err| {
        io::Error::new(
            err.kind(),
            format!("{}: {err}; set NDEV_APPLOADER", path.display()),
        )
    })?;
    // RVL/boot/makefile: select IOS 33.4.16 installed on the NDEV.
    let pattern = 0x3c000038_3c608000_6000151d_90033188u128.to_be_bytes();
    let mut hits = app.windows(16).enumerate().filter(|(_, w)| *w == pattern);
    let (Some((pos, _)), None) = (hits.next(), hits.next()) else {
        return Err(io::Error::other("Unexpected SDK apploader"));
    };
    app[pos..pos + 16].copy_from_slice(&0x3c000021_3c608000_60000410_90033188u128.to_be_bytes());
    Ok(app)
}

fn word(buf: &mut [u8], pos: usize, value: u32) {
    buf[pos..pos + 4].copy_from_slice(&value.to_be_bytes());
}

// RVT-H development image, one game partition, no system update.
fn header(title: &str) -> io::Result<Vec<u8>> {
    let mut disc = vec![0; DATA];
    disc[..6].copy_from_slice(b"RDXEZZ");
    word(&mut disc, 0x18, 0x5d1c9ea3);
    disc[0x20..0x20 + title.len()].copy_from_slice(title.as_bytes());
    disc[0x60..0x62].fill(1);
    word(&mut disc, 0x40000, 1);
    word(&mut disc, 0x40004, 0x40020 / 4);
    word(&mut disc, 0x40020, PART as u32 / 4);
    word(&mut disc, 0x4e000, 1);

    let part = &mut disc[PART..];
    let title_id = 0x00010000_52445845u64.to_be_bytes();
    word(part, 0, 0x10001);
    part[0x140..0x15a].copy_from_slice(b"Root-CA00000002-XS00000006");
    // Fresh wrapped title key and ticket ID per build. rvthtool signs the final metadata.
    let mut random = File::open("/dev/urandom")?;
    random.read_exact(&mut part[0x1bf..0x1cf])?;
    random.read_exact(&mut part[0x1d0..0x1d8])?;
    part[0x1dc..0x1e4].copy_from_slice(&title_id);
    part[0x1e4..0x1e6].fill(0xff);
    part[0x222..0x242].fill(0xff);
    word(part, 0x2a4, 0x208);
    word(part, 0x2a8, 0x2c0 / 4);
    word(part, 0x2b8, 0x8000 / 4);
    let tmd = &mut part[0x2c0..];
    word(tmd, 0, 0x10001);
    tmd[0x140..0x15a].copy_from_slice(b"Root-CA00000002-CP00000007");
    word(tmd, 0x184, 1);
    word(tmd, 0x188, 33);
    tmd[0x18c..0x194].copy_from_slice(&title_id);
    word(tmd, 0x194, 1);
    tmd[0x198..0x19a].copy_from_slice(b"ZZ");
    word(tmd, 0x1dc, 1);
    word(tmd, 0x1e8, 3);
    Ok(disc)
}

fn layout(file: &mut File, title: &str, app: &[u8], dol: &[u8]) -> io::Result<u64> {
    let dol_pos = (0x2440 + app.len()).next_multiple_of(32);
    let fst = (dol_pos + dol.len()).next_multiple_of(32);
    let info = fst + 64;
    let version = (info + title.len()).next_multiple_of(32);
    let groups = (version + 1).div_ceil(GROUP);
    let size = (groups * 0x200000) as u64;
    if size + PART as u64 + 0x20000 > DISC_SIZE {
        return Err(io::Error::other("Executable exceeds disc size"));
    }
    let disc = header(title)?;
    file.write_all(&disc)?;
    let mut boot = [0; 0x2440];
    boot[..0x60].copy_from_slice(&disc[..0x60]);
    // Wii boot block and FST file positions are in 32-bit words.
    word(&mut boot, 0x420, dol_pos as u32 / 4);
    word(&mut boot, 0x424, fst as u32 / 4);
    word(&mut boot, 0x428, 64 / 4);
    word(&mut boot, 0x42c, 64 / 4);
    word(&mut boot, 0x430, 0x81200000 - 64);
    word(&mut boot, 0x434, info as u32 / 4);
    word(&mut boot, 0x438, ((groups * GROUP - info) / 4) as u32);
    word(&mut boot, 0x45c, 1);
    word(&mut boot, 0x460, 1);
    word(&mut boot, 0x464, 5);
    word(&mut boot, 0x46c, 64 << 20);
    file.write_all(&boot)?;
    file.write_all(app)?;
    file.write_all_at(dol, (DATA + dol_pos) as u64)?;
    let mut table = [0; 64];
    word(&mut table, 0, 0x01000000);
    word(&mut table, 8, 3);
    word(&mut table, 16, info as u32 / 4);
    word(&mut table, 20, title.len() as u32);
    word(&mut table, 24, 9);
    word(&mut table, 28, version as u32 / 4);
    word(&mut table, 32, 1);
    table[36..44].copy_from_slice(b"info.txt");
    table[45..56].copy_from_slice(b"version.txt");
    file.write_all_at(&table, (DATA + fst) as u64)?;
    file.write_all_at(title.as_bytes(), (DATA + info) as u64)?;
    file.write_all_at(b"1", (DATA + version) as u64)?;
    file.set_len((DATA + groups * GROUP) as u64)?;
    Ok(size)
}

fn master(source: &Path, target: &Path, size: u64, stop: &AtomicBool) -> io::Result<()> {
    image::master(source, target, stop)?;
    let image = File::options().read(true).write(true).open(target)?;
    let mut header = [0; 0x2c0];
    image.read_exact_at(&mut header, PART as u64)?;
    let tmd = u32::from_be_bytes(header[0x2a8..0x2ac].try_into().unwrap()) as u64 * 4;
    let mut ios = [0; 8];
    image.read_exact_at(&mut ios, PART as u64 + tmd + 0x184)?;
    if u64::from_be_bytes(ios) != 0x100000021
        || header[0x2b8..0x2bc] != 0x8000u32.to_be_bytes()
        || image.metadata()?.len() != PART as u64 + 0x20000 + size
    {
        return Err(io::Error::other("Unexpected rvthtool partition layout"));
    }
    // rvthtool 2.0.1 reports the input length, excluding sector hash blocks.
    image.write_all_at(&((size / 4) as u32).to_be_bytes(), PART as u64 + 0x2bc)?;
    image.set_len(DISC_SIZE)
}

pub fn build(input: &Path, gc: bool, stop: &AtomicBool) -> io::Result<Option<Image>> {
    let ext = input
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    if gc && ext != "dol" {
        return Err(io::Error::other("Expected --gc <program.dol>"));
    }
    let data = match ext.as_str() {
        "elf" => executable::elf_to_dol(&fs::read(input)?)?,
        "dol" => fs::read(input)?,
        _ => return Ok(None),
    };
    let name: String = input
        .file_stem()
        .unwrap_or_default()
        .to_string_lossy()
        .chars()
        .take(40)
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    package(data, &name, gc, stop).map(Some)
}

pub(super) fn package(
    mut data: Vec<u8>,
    name: &str,
    gc: bool,
    stop: &AtomicBool,
) -> io::Result<Image> {
    if gc {
        gamecube::prepare(&mut data)?;
    }
    executable::prepare_dol(&mut data)?;
    let image = Image::new()?;
    let title = format!("NDEV {name}");
    if gc {
        gamecube::layout(&File::create_new(&image.path)?, &title, &data)?;
        return Ok(image);
    }
    let app = apploader()?;
    let source = image.dir().join("homebrew.iso");
    let size = layout(&mut File::create_new(&source)?, &title, &app, &data)?;
    master(&source, &image.path, size, stop)?;
    fs::remove_file(source)?;
    Ok(image)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process;

    #[test]
    fn disc_images_skip_packaging() {
        assert!(build(Path::new("game.iso"), false, &AtomicBool::new(false))
            .unwrap()
            .is_none());
    }

    #[test]
    fn gamecube_dol() -> io::Result<()> {
        use executable::word as read;
        let dir = env::temp_dir().join(format!("ndev-gc-{}", process::id()));
        fs::create_dir(&dir)?;
        assert!(build(Path::new("game.iso"), true, &AtomicBool::new(false)).is_err());
        let input = dir.join("test.dol");
        let mut dol = [0; 320];
        word(&mut dol, 0, 256);
        word(&mut dol, 0x48, 0x81300000);
        word(&mut dol, 0x90, 32);
        word(&mut dol, 0xe0, 0x81300000);
        word(&mut dol, 0x1c, 288);
        word(&mut dol, 0x64, 0x81300040);
        word(&mut dol, 0xac, 32);
        word(&mut dol, 0xd8, 0x81300020);
        word(&mut dol, 0xdc, 32);
        dol[256..264].copy_from_slice(b"H\0\0 _arg");
        dol[288..].fill(42);
        fs::write(&input, dol)?;
        let build_gc = || build(&input, true, &AtomicBool::new(false));
        {
            let image = build_gc()?.unwrap();
            let file = File::open(&image.path)?;
            assert_eq!(file.metadata()?.len(), 1_459_978_240);
            let mut data = vec![0; 0x20000];
            file.read_exact_at(&mut data, 0)?;
            assert_eq!(read(&data, 0x1c), 0xc2339f3d);
            let app = include_bytes!("gc_apploader.img");
            assert_eq!(app.len(), 32 + read(app, 0x14) + read(app, 0x18));
            assert_eq!(&data[0x2440..0x2440 + app.len()], app);
            let program = read(&data, 0x420);
            let staged = &data[program..];
            assert_eq!(read(staged, 0xe0), 0x80004000);
            assert_eq!(read(staged, 0x108), 0x3c808130);
            assert_eq!(read(staged, 0x114), 0x60a50018);
            assert_eq!(&staged[0x160..0x180], &dol[256..288]);
            assert_eq!(&staged[0x180..0x1a0], &[0; 32]);
            assert_eq!(&staged[0x1a0..0x1c0], &dol[288..]);
            let fst = read(&data, 0x424);
            assert!(fst >= program + dol.len());
            assert_eq!(read(&data, fst), 0x01000000);
            assert_eq!(read(&data, fst + 8), 1);
        }
        word(&mut dol, 0x64, 0x80003140);
        word(&mut dol, 0xd8, 0x80003120);
        word(&mut dol, 0x48, 0x80003100);
        word(&mut dol, 0xe0, 0x80003100);
        fs::write(&input, dol)?;
        let mut data = vec![0; 0x20000];
        File::open(&build_gc()?.unwrap().path)?.read_exact_at(&mut data, 0)?;
        let program = read(&data, 0x420);
        assert_eq!(read(&data, program + 0xe0), 0x80003100);
        for addr in [0x811fffe0, 0x81200000, 0x817ffff0, 0x90000000] {
            word(&mut dol, 0xd8, addr);
            word(&mut dol, 0xdc, 32);
            fs::write(&input, dol)?;
            assert!(build_gc().is_err());
        }
        fs::remove_file(input)?;
        fs::remove_dir(dir)
    }

    #[test]
    fn boot_offsets_and_fst_point_to_payloads() -> io::Result<()> {
        let dir = PathBuf::from(env::var_os("HOME").unwrap()).join("tmp/_junk");
        fs::create_dir_all(&dir)?;
        let path = dir.join(format!("ndev-layout-{}", process::id()));
        let mut file = File::options()
            .create_new(true)
            .read(true)
            .write(true)
            .open(&path)?;
        fs::remove_file(path)?;
        let title = "NDEV sample";
        let dol = vec![42; GROUP];
        assert_eq!(layout(&mut file, title, b"loader", &dol)?, 0x400000);
        assert_eq!(file.metadata()?.len(), (DATA + GROUP * 2) as u64);
        let mut data = vec![0; GROUP * 2];
        file.read_exact_at(&mut data, DATA as u64)?;
        let offset = |i: usize| u32::from_be_bytes(data[i..i + 4].try_into().unwrap()) as usize * 4;
        let program = offset(0x420);
        let fst = offset(0x424);
        assert_eq!(&data[0x2440..0x2446], b"loader");
        assert_eq!(&data[program..program + dol.len()], dol);
        assert!(fst >= program + dol.len());
        assert_eq!(offset(0x428), 64);
        let info = offset(fst + 16);
        assert_eq!(&data[info..info + title.len()], title.as_bytes());
        assert_eq!(data[offset(fst + 28)], b'1');
        Ok(())
    }
}
