use super::{executable::word as read, word};
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

const MAGIC: u32 = 0xc2339f3d;
const SIZE: u32 = 0x57058000;
const LOADER: usize = 0x81200000;
const FST: usize = LOADER - 32;

pub(super) fn layout(file: &File, title: &str, dol: &[u8]) -> io::Result<()> {
    let app = include_bytes!("gc_apploader.img");
    let loader_end = LOADER + read(app, 0x14).next_multiple_of(32);
    for i in 0..=18 {
        let (addr, len) = if i == 18 {
            (read(dol, 0xd8), read(dol, 0xdc))
        } else {
            (read(dol, 0x48 + i * 4), read(dol, 0x90 + i * 4))
        };
        if len == 0 {
            continue;
        }
        if !(0x80000000..0x81800000).contains(&addr) || len > 0x81800000 - addr {
            return Err(io::Error::other("DOL outside GameCube MEM1"));
        }
        if addr < loader_end && addr + len.next_multiple_of(32) > FST {
            return Err(io::Error::other("DOL overlaps GameCube apploader or FST"));
        }
    }
    let program = (0x2440 + app.len()).next_multiple_of(0x100);
    if dol.len() > SIZE as usize - program - 0x8000 {
        return Err(io::Error::other("DOL exceeds GameCube disc size"));
    }
    let fst = (program + dol.len()).next_multiple_of(0x100);
    let user = (fst + 32).next_multiple_of(0x8000) as u32;
    let mut boot = [0; 0x2440];
    boot[..6].copy_from_slice(b"GDXEZZ");
    word(&mut boot, 0x1c, MAGIC);
    boot[0x20..0x20 + title.len()].copy_from_slice(title.as_bytes());
    // GameCube BB2 uses byte offsets, not Wii partition words.
    word(&mut boot, 0x420, program as u32);
    word(&mut boot, 0x424, fst as u32);
    word(&mut boot, 0x428, 32);
    word(&mut boot, 0x42c, 32);
    word(&mut boot, 0x430, FST as u32);
    word(&mut boot, 0x434, user);
    word(&mut boot, 0x438, SIZE - user);
    word(&mut boot, 0x458, 1);
    word(&mut boot, 0x45c, 1);
    word(&mut boot, 0x460, 1);
    word(&mut boot, 0x464, 5);
    let mut root = [0; 32];
    word(&mut root, 0, 0x01000000);
    word(&mut root, 8, 1);
    file.write_all_at(&boot, 0)?;
    file.write_all_at(app, 0x2440)?;
    file.write_all_at(dol, program as u64)?;
    file.write_all_at(&root, fst as u64)?;
    file.set_len(SIZE as u64)
}
