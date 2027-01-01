use super::{executable::word as read, word};
use std::fs::File;
use std::io;
use std::os::unix::fs::FileExt;

const MAGIC: u32 = 0xc2339f3d;
const SIZE: u32 = 0x57058000;
const LOADER: usize = 0x81200000;
const FST: usize = LOADER - 32;

// The SDK apploader won't load above 0x81200000. Keep the copy loop below
// the destination so even a self-extracting DOL starts at its linked address.
fn stage(dol: &[u8], start: usize, end: usize) -> io::Result<Vec<u8>> {
    if !start.is_multiple_of(4) {
        return Err(io::Error::other("Unaligned high GameCube DOL"));
    }
    const BASE: u32 = 0x80004000;
    const PAYLOAD: usize = 0x160;
    let size = (end - start).next_multiple_of(4);
    let mut out = vec![0; PAYLOAD + size];
    word(&mut out, 0, 256);
    word(&mut out, 0x48, BASE);
    word(&mut out, 0x90, (PAYLOAD + size - 256) as u32);
    word(&mut out, 0xe0, BASE);

    let load = |reg: u32, value: u32| {
        [
            0x3c000000 | (reg << 21) | (value >> 16),
            0x60000000 | (reg << 21) | (reg << 16) | (value & 0xffff),
        ]
    };
    let code = [
        &load(3, BASE + PAYLOAD as u32 - 256)[..],
        &load(4, start as u32),
        &load(5, (size / 4) as u32),
        // Flush each store before invalidating the instruction cache on Gekko.
        &[
            0x7ca903a6, 0x80c30000, 0x90c40000, 0x7c00206c, 0x7c0004ac, 0x7c0027ac, 0x38630004,
            0x38840004, 0x4200ffe4, 0x7c0004ac, 0x4c00012c,
        ],
        &load(6, read(dol, 0xe0) as u32),
        &[0x7cc903a6, 0x4e800420],
    ]
    .concat();
    for (i, op) in code.into_iter().enumerate() {
        word(&mut out, 256 + 4 * i, op);
    }
    for i in 0..18 {
        let len = read(dol, 0x90 + i * 4);
        if len != 0 {
            let src = read(dol, i * 4);
            let dst = PAYLOAD + (read(dol, 0x48 + i * 4) - start);
            out[dst..dst + len].copy_from_slice(&dol[src..src + len]);
        }
    }
    Ok(out)
}

const APP: &[u8] = include_bytes!("gc_apploader.img");

pub(super) fn prepare(dol: &mut Vec<u8>) -> io::Result<()> {
    super::executable::validate_dol(dol)?;
    let loader_end = LOADER + read(APP, 0x14).next_multiple_of(32);
    let mut start = 0x81800000;
    let mut end = 0;
    for i in 0..=18 {
        let (addr, len) = if i == 18 {
            (read(dol, 0xd8), read(dol, 0xdc))
        } else {
            (read(dol, 0x48 + i * 4), read(dol, 0x90 + i * 4))
        };
        if len == 0 {
            continue;
        }
        let size = len.next_multiple_of(32);
        if !(0x80000000..0x81800000).contains(&addr) || size > 0x81800000 - addr {
            return Err(io::Error::other("DOL outside GameCube MEM1"));
        }
        start = start.min(addr);
        end = end.max(addr + len);
        if addr < loader_end && addr + size > FST {
            return Err(io::Error::other("DOL overlaps GameCube apploader or FST"));
        }
    }
    if start >= loader_end {
        *dol = stage(dol, start, end)?;
    }
    Ok(())
}

pub(super) fn layout(file: &File, title: &str, dol: &[u8]) -> io::Result<()> {
    let program = (0x2440 + APP.len()).next_multiple_of(0x100);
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
    file.write_all_at(APP, 0x2440)?;
    file.write_all_at(dol, program as u64)?;
    file.write_all_at(&root, fst as u64)?;
    file.set_len(SIZE as u64)
}
