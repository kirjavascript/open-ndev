use std::io;

pub(super) fn word(data: &[u8], offset: usize) -> usize {
    u32::from_be_bytes(data[offset..offset + 4].try_into().unwrap()) as usize
}

fn put(data: &mut [u8], offset: usize, value: usize) {
    data[offset..offset + 4].copy_from_slice(&(value as u32).to_be_bytes());
}

pub fn elf_to_dol(data: &[u8]) -> io::Result<Vec<u8>> {
    if data.len() < 52 || data[..7] != [127, 69, 76, 70, 1, 2, 1] || word(data, 16) != 0x00020014 {
        return Err(io::Error::other(
            "Expected a 32-bit big-endian PowerPC ELF executable",
        ));
    }
    let table = word(data, 28);
    let stride = u16::from_be_bytes([data[42], data[43]]);
    let count = u16::from_be_bytes([data[44], data[45]]) as usize;
    if stride != 32 || count == 0 || data.len().saturating_sub(table) < count * 32 {
        return Err(io::Error::other("Invalid ELF program header table"));
    }
    let mut dol = vec![0; 256];
    put(&mut dol, 0xe0, word(data, 24));
    let mut text = 0;
    let mut writable = 7;
    let mut bss = None;
    for segment in data[table..].chunks_exact(32).take(count) {
        if word(segment, 0) != 1 {
            continue;
        }
        let offset = word(segment, 4);
        let address = word(segment, 8);
        let length = word(segment, 16);
        let size = word(segment, 20);
        let end = address as u64 + size as u64;
        if length > size || end > 1 << 32 || offset > data.len() || length > data.len() - offset {
            return Err(io::Error::other("Invalid ELF load segment"));
        }
        if size > length {
            // A DOL has only one zero-fill range. Never clear a gap between segments.
            let start = address as u64 + length as u64;
            bss = Some(match bss {
                None => (start, end),
                Some((lo, hi)) if hi == start => (lo, end),
                Some((lo, hi)) if lo == end => (start, hi),
                _ => return Err(io::Error::other("Noncontiguous ELF BSS ranges")),
            });
        }
        if length == 0 {
            continue;
        }
        let index = if word(segment, 24) & 1 != 0 {
            if text == 7 {
                return Err(io::Error::other("Too many DOL text sections"));
            }
            text += 1;
            text - 1
        } else {
            if writable == 18 {
                return Err(io::Error::other("Too many DOL data sections"));
            }
            writable += 1;
            writable - 1
        };
        let pos = dol.len().next_multiple_of(32);
        if pos as u64 + length as u64 > u32::MAX as u64 {
            return Err(io::Error::other("DOL too large"));
        }
        put(&mut dol, index * 4, pos);
        put(&mut dol, 0x48 + index * 4, address);
        put(&mut dol, 0x90 + index * 4, length);
        dol.resize(pos, 0);
        dol.extend_from_slice(&data[offset..offset + length]);
    }
    if let Some((start, end)) = bss {
        put(&mut dol, 0xd8, start as usize);
        put(&mut dol, 0xdc, (end - start) as usize);
    }
    Ok(dol)
}

pub(super) fn validate_dol(data: &[u8]) -> io::Result<(usize, u64)> {
    if data.len() < 256 {
        return Err(io::Error::other("Truncated DOL header"));
    }
    let entry = word(data, 0xe0) as u64;
    let mut location = None;
    for i in 0..18 {
        let offset = word(data, i * 4);
        let address = word(data, 0x48 + i * 4) as u64;
        let length = word(data, 0x90 + i * 4);
        if length == 0 {
            continue;
        }
        let end = address + length as u64;
        if offset < 256 || length > data.len().saturating_sub(offset) || end > 1 << 32 {
            return Err(io::Error::other(format!("Invalid DOL section {i}")));
        }
        if i < 7 && (address..end).contains(&entry) && entry.is_multiple_of(4) {
            location = Some((offset + (entry - address) as usize, end - entry));
        }
    }
    location
        .ok_or_else(|| io::Error::other("DOL entry point outside executable sections or unaligned"))
}

pub fn prepare_dol(data: &mut [u8]) -> io::Result<()> {
    let (offset, available) = validate_dol(data)?;
    let entry = word(data, 0xe0);
    if available >= 32 {
        let header = &mut data[offset..offset + 32];
        if word(header, 0) == 0x48000020 && &header[4..8] == b"_arg" && header[8..] == [0; 24] {
            // libogc copies the command before populating argc, argv and endARGV.
            header[8..12].copy_from_slice(b"_arg");
            header[12..16].copy_from_slice(&(entry as u32 + 20).to_be_bytes());
            header[16..20].copy_from_slice(&9u32.to_be_bytes());
            header[20..28].copy_from_slice(b"boot.dol");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dol(length: u32) -> Vec<u8> {
        let mut data = vec![0; 256 + length as usize];
        for (offset, value) in [
            (0, 256),
            (0x48, 0x80004000),
            (0x90, length),
            (0xe0, 0x80004000),
        ] {
            data[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
        }
        data
    }

    #[test]
    fn entry_must_be_in_text() {
        let mut data = dol(4);
        prepare_dol(&mut data).unwrap();
        data[0xe3] = 4;
        assert!(prepare_dol(&mut data).is_err());
    }

    #[test]
    fn rejects_truncated_dol() {
        assert!(prepare_dol(&mut [0; 255]).is_err());
        assert!(prepare_dol(&mut dol(4)[..259]).is_err());
    }

    #[test]
    fn libogc_arguments_at_nonzero_entry_offset() {
        let mut data = dol(96);
        data[0xe3] = 32;
        data[288..292].copy_from_slice(&0x48000020u32.to_be_bytes());
        data[292..296].copy_from_slice(b"_arg");
        data[320..].fill(42);
        let mut expected = data.clone();
        expected[296..300].copy_from_slice(b"_arg");
        expected[300..304].copy_from_slice(&0x80004034u32.to_be_bytes());
        expected[307] = 9;
        expected[308..316].copy_from_slice(b"boot.dol");
        prepare_dol(&mut data).unwrap();
        assert_eq!(data, expected);
    }

    #[test]
    fn preserves_other_headers_and_existing_arguments() {
        for (size, marker, fill) in [(32, b"else", 0), (32, b"_arg", 1), (16, b"_arg", 0)] {
            let mut data = dol(size);
            data[256..260].copy_from_slice(&0x48000020u32.to_be_bytes());
            data[260..264].copy_from_slice(marker);
            data[264..].fill(fill);
            let original = data.clone();
            prepare_dol(&mut data).unwrap();
            assert_eq!(data, original);
        }
    }

    #[test]
    fn elf_machine_and_segment_bounds() {
        let mut data = [0; 88];
        data[..7].copy_from_slice(&[127, 69, 76, 70, 1, 2, 1]);
        for (offset, value) in [
            (16, 0x00020014u32),
            (24, 0x80004000),
            (28, 52),
            (42, 0x00200001),
            (52, 1),
            (56, 84),
            (60, 0x80004000),
            (68, 4),
            (72, 12),
            (76, 5),
        ] {
            data[offset..offset + 4].copy_from_slice(&value.to_be_bytes());
        }
        data[84..].copy_from_slice(b"code");
        let mut dol = elf_to_dol(&data).unwrap();
        prepare_dol(&mut dol).unwrap();
        assert_eq!(&dol[256..], b"code");
        assert_eq!(word(&dol, 0xd8), 0x80004004);
        assert_eq!(word(&dol, 0xdc), 8);
        assert!(elf_to_dol(&data[..87]).is_err());
        data[19] = 62;
        assert!(elf_to_dol(&data).is_err());
    }
}
