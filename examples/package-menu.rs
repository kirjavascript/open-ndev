#[path = "../src/bin/ndev_run/package.rs"]
mod package;

use std::fs::{self, File};
use std::io::{self, Read};
use std::os::unix::fs::FileExt;
use std::path::Path;

fn main() -> io::Result<()> {
    let launcher = Path::new(env!("CARGO_MANIFEST_DIR")).join("launcher");
    let stop = ndev::image::stop_flag()?;
    let image = package::build(&launcher.join("menu.elf"), false, &stop)?
        .ok_or_else(|| io::Error::other("Expected launcher ELF"))?;
    let file = File::open(&image.path)?;
    let part = ndev::image::game_partition(&file, 0)?
        .ok_or_else(|| io::Error::other("Missing launcher partition"))?;
    // The launcher has one partition. Omit the sparse padding after its last sector.
    let mut info = [0; 8];
    file.read_exact_at(&mut info, part + 0x2b8)?;
    let offset = u32::from_be_bytes(info[..4].try_into().unwrap());
    let size = u32::from_be_bytes(info[4..].try_into().unwrap());
    let end = part + (u64::from(offset) + u64::from(size)) * 4;
    let mut data = Vec::new();
    file.take(end).read_to_end(&mut data)?;
    if data.len() as u64 != end {
        return Err(io::Error::other("Truncated launcher partition"));
    }
    fs::write(launcher.join("menu.bin"), data)
}
