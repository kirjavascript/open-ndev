use ndev::exitousb::ExiDevice;
use std::io::Read;

const ARM: u32 = 0x1840;
const SLOT: usize = 128;
const SLOTS: usize = 8;

#[derive(Debug, PartialEq)]
pub enum Event {
    Log(String),
    Metric(String, f64),
    Heartbeat,
    Dropped(u32),
}

#[derive(Default)]
pub struct Reader {
    session: Option<[u8; 16]>,
    last: u32,
}

impl Reader {
    pub fn start(exi: &ExiDevice) -> ndev::Result<Self> {
        // MrEXI RAM survives reset, including writes from a still-running title.
        let mut session = [0; 16];
        session[..4].copy_from_slice(b"NTL1");
        std::fs::File::open("/dev/urandom")?.read_exact(&mut session[4..])?;
        exi.write_shared_memory(ARM, 32, &session.repeat(2))?;
        Ok(Self {
            session: Some(session),
            last: 0,
        })
    }

    pub fn poll(&mut self, exi: &ExiDevice) -> ndev::Result<Vec<Event>> {
        if self.session.is_none() {
            return Ok(Vec::new());
        }
        let mut ring = [0; SLOT * SLOTS];
        for (i, pair) in ring.chunks_exact_mut(256).enumerate() {
            pair.copy_from_slice(&exi.read_shared_memory(ARM + 32 + i as u32 * 256, 256)?);
        }
        Ok(self.decode(&ring))
    }

    fn decode(&mut self, ring: &[u8; SLOT * SLOTS]) -> Vec<Event> {
        let Some(session) = self.session else {
            return Vec::new();
        };
        let mut pending = Vec::new();
        for (i, slot) in ring.chunks_exact(SLOT).enumerate() {
            let Some((seq, event)) = parse(slot, &session) else {
                continue;
            };
            let delta = seq.wrapping_sub(self.last);
            if seq.wrapping_sub(1) as usize % SLOTS == i && (1..=i32::MAX as u32).contains(&delta) {
                pending.push((delta, event));
            }
        }
        pending.sort_unstable_by_key(|&(delta, _)| delta);
        let mut events = Vec::new();
        let mut seen = 0;
        for (delta, event) in pending {
            if delta > seen + 1 {
                events.push(Event::Dropped(delta - seen - 1));
            }
            events.push(event);
            seen = delta;
        }
        self.last = self.last.wrapping_add(seen);
        events
    }
}

fn checksum(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0u32, |v, &b| v.wrapping_mul(31).wrapping_add(b.into()))
}

fn parse(slot: &[u8], session: &[u8; 16]) -> Option<(u32, Event)> {
    if slot.len() != SLOT
        || slot[..16] != *session
        || slot[22..24] != [0, 0]
        || slot[124..] != checksum(&slot[..124]).to_be_bytes()
    {
        return None;
    }
    let seq = u32::from_be_bytes(slot[16..20].try_into().ok()?);
    let payload = slot[24..124].get(..slot[21] as usize)?;
    let event = match slot[20] {
        1 if !payload.is_empty() => {
            let text = std::str::from_utf8(payload).ok()?;
            if text.chars().any(char::is_control) {
                return None;
            }
            Event::Log(text.to_owned())
        }
        2 if (9..=40).contains(&payload.len()) => {
            let value = f64::from_be_bytes(payload[..8].try_into().ok()?);
            let name = &payload[8..];
            if !value.is_finite()
                || !name[0].is_ascii_alphabetic()
                || !name
                    .iter()
                    .all(|b| b.is_ascii_alphanumeric() || b"_.-".contains(b))
            {
                return None;
            }
            Event::Metric(std::str::from_utf8(name).ok()?.to_owned(), value)
        }
        3 if payload.is_empty() => Event::Heartbeat,
        _ => return None,
    };
    Some((seq, event))
}

#[cfg(test)]
mod tests {
    use super::*;

    const SESSION: [u8; 16] = *b"NTL1abcdefghijkl";

    fn frame(seq: u32, kind: u8, payload: &[u8]) -> [u8; SLOT] {
        let mut slot = [0; SLOT];
        slot[..16].copy_from_slice(&SESSION);
        slot[16..20].copy_from_slice(&seq.to_be_bytes());
        slot[20] = kind;
        slot[21] = payload.len() as u8;
        slot[24..24 + payload.len()].copy_from_slice(payload);
        let sum = checksum(&slot[..124]);
        slot[124..].copy_from_slice(&sum.to_be_bytes());
        slot
    }

    #[test]
    fn reads_console_order() {
        let log = frame(1, 1, "café".as_bytes());
        assert_eq!(parse(&log, &SESSION), Some((1, Event::Log("café".into()))));
        let metric = frame(2, 2, b"\xc0\x04\0\0\0\0\0\0frame.ms");
        assert_eq!(
            parse(&metric, &SESSION),
            Some((2, Event::Metric("frame.ms".into(), -2.5)))
        );
    }

    #[test]
    fn rejects_stale_torn_and_invalid_records() {
        let mut slot = frame(1, 1, b"hello");
        assert_eq!(parse(&slot, &[0; 16]), None);
        assert_eq!(parse(&slot[..127], &SESSION), None);
        slot[24] ^= 1;
        assert_eq!(parse(&slot, &SESSION), None);
        for bad in [
            frame(1, 1, b"\xff"),
            frame(1, 1, b"a\nb"),
            frame(1, 2, &[0; 8]),
            frame(1, 2, b"\x7f\xf0\0\0\0\0\0\0x"),
            frame(1, 2, b"12345678a/b"),
            frame(1, 3, b"x"),
            frame(1, 4, b""),
        ] {
            assert_eq!(parse(&bad, &SESSION), None);
        }
        slot[21] = 255;
        let sum = checksum(&slot[..124]);
        slot[124..].copy_from_slice(&sum.to_be_bytes());
        assert_eq!(parse(&slot, &SESSION), None);
    }

    #[test]
    fn orders_overwrites_counts_gaps_and_skips_replays() {
        let mut reader = Reader {
            session: Some(SESSION),
            last: 0,
        };
        let mut ring = [0; SLOT * SLOTS];
        ring[..SLOT].copy_from_slice(&frame(9, 1, b"last"));
        ring[7 * SLOT..].copy_from_slice(&frame(8, 3, b""));
        assert_eq!(
            reader.decode(&ring),
            [
                Event::Dropped(7),
                Event::Heartbeat,
                Event::Log("last".into())
            ]
        );
        assert!(reader.decode(&ring).is_empty());
    }

    #[test]
    fn handles_sequence_wrap() {
        let mut reader = Reader {
            session: Some(SESSION),
            last: u32::MAX,
        };
        let mut ring = [0; SLOT * SLOTS];
        ring[7 * SLOT..].copy_from_slice(&frame(0, 3, b""));
        assert_eq!(reader.decode(&ring), [Event::Heartbeat]);
        assert!(reader.decode(&ring).is_empty());
    }
}
