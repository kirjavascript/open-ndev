use super::library::Entry;

pub const ROWS: usize = 10;
const TOP: u16 = 84;
const HEIGHT: u16 = 30;
const fn color(y: u8, cb: u8, cr: u8) -> u32 {
    u32::from_be_bytes([y, cb, y, cr])
}
const WHITE: u32 = color(235, 128, 128);
const INK: u32 = color(54, 148, 112);
const AQUA: u32 = color(154, 169, 46);
const SLATE: u32 = color(99, 146, 111);
const LINE: u32 = color(196, 136, 120);
const SKY: u32 = color(222, 133, 121);
const FONT: [[u8; 5]; 39] = [
    [126, 9, 9, 9, 126],
    [127, 73, 73, 73, 54],
    [62, 65, 65, 65, 34],
    [127, 65, 65, 34, 28],
    [127, 73, 73, 73, 65],
    [127, 9, 9, 9, 1],
    [62, 65, 73, 73, 122],
    [127, 8, 8, 8, 127],
    [0, 65, 127, 65, 0],
    [32, 64, 65, 63, 1],
    [127, 8, 20, 34, 65],
    [127, 64, 64, 64, 64],
    [127, 2, 12, 2, 127],
    [127, 4, 8, 16, 127],
    [62, 65, 65, 65, 62],
    [127, 9, 9, 9, 6],
    [62, 65, 81, 33, 94],
    [127, 9, 25, 41, 70],
    [38, 73, 73, 73, 50],
    [1, 1, 127, 1, 1],
    [63, 64, 64, 64, 63],
    [31, 32, 64, 32, 31],
    [127, 32, 24, 32, 127],
    [99, 20, 8, 20, 99],
    [3, 4, 120, 4, 3],
    [97, 81, 73, 69, 67],
    [62, 81, 73, 69, 62],
    [0, 66, 127, 64, 0],
    [98, 81, 73, 73, 70],
    [34, 65, 73, 73, 54],
    [24, 20, 18, 127, 16],
    [39, 69, 69, 69, 57],
    [62, 73, 73, 73, 48],
    [1, 113, 9, 5, 3],
    [54, 73, 73, 73, 54],
    [6, 73, 73, 73, 62],
    [8, 8, 8, 8, 8],
    [64, 32, 16, 8, 4],
    [0, 0, 96, 0, 0],
];

pub fn scroll(first: usize, selected: usize, count: usize) -> usize {
    first
        .min(selected)
        .min(count.saturating_sub(ROWS))
        .max((selected + 1).saturating_sub(ROWS))
}

pub fn hit(first: usize, count: usize, (x, y): (u16, u16)) -> Option<usize> {
    let row = usize::from(y.checked_sub(TOP)? / HEIGHT);
    let index = first + row;
    ((36..592).contains(&x) && row < ROWS && index < count).then_some(index)
}

pub fn jump(at: usize, count: usize, pressed: u32) -> Option<usize> {
    if count <= ROWS {
        return None;
    }
    match pressed & 0x60 {
        0x40 => Some(if at == 0 {
            count - 1
        } else {
            at.saturating_sub(ROWS)
        }),
        0x20 => Some(if at + 1 == count {
            0
        } else {
            (at + ROWS).min(count - 1)
        }),
        _ => None,
    }
}

pub fn navigate(at: usize, count: usize, pressed: u32) -> usize {
    match (pressed & 9 != 0, pressed & 6 != 0) {
        (true, false) => (at + count - 1) % count,
        (false, true) => (at + 1) % count,
        _ => at,
    }
}

struct Frame(Vec<u8>);
impl Frame {
    fn command(&mut self, op: u32, x: u16, y: u16, w: u16, h: u16, color: u32) {
        for word in [
            op,
            (u32::from(x) << 16) | u32::from(y),
            (u32::from(w) << 16) | u32::from(h),
            color,
        ] {
            self.0.extend_from_slice(&word.to_be_bytes());
        }
    }
    fn rect(&mut self, x: u16, y: u16, w: u16, h: u16, r: u16, color: u32) {
        self.command(0x10000 | u32::from(r), x, y, w, h, color);
    }
    fn logo(&mut self) {
        const TUX: [&[u8; 24]; 24] = [
            b".........######.........",
            b"........########........",
            b".......##########.......",
            b".......##########.......",
            b"......###ww##ww###......",
            b"......##www##www##......",
            b"......##ww#ww#ww##......",
            b"......##ww#ww#ww##......",
            b"......###yyyyyy###......",
            b"......##yyyyyyyy##......",
            b".....###wwyyyyww###.....",
            b".....##wwwwwwwwww##.....",
            b"....###wwwwwwwwww###....",
            b"...###wwwwwwwwwwww###...",
            b"...###wwwwwwwwwwww###...",
            b"..###wwwwwwwwwwwwww###..",
            b"..###wwwwwwwwwwwwww###..",
            b"..###wwwwwwwwwwwwww###..",
            b"..#yyywwwwwwwwwwwwyyy#..",
            b"..yyyyywwwwwwwwwwyyyyy..",
            b".yyyyyyywwwwwwwwyyyyyyy.",
            b".yyyyyyyywwwwwwyyyyyyyy.",
            b"...yyyyyy######yyyyyy...",
            b".....yyy........yyy.....",
        ];
        for (i, rows) in TUX.chunks_exact(8).enumerate() {
            for (pixel, ink) in [
                (b'#', color(32, 134, 126)),
                (b'w', WHITE),
                (b'y', color(178, 38, 174)),
            ] {
                self.command(0x30000, 36, 24 + i as u16 * 16, 48, 16, ink);
                for x in 0..24 {
                    self.0.push(
                        rows.iter()
                            .rev()
                            .fold(0, |bits, row| bits << 1 | u8::from(row[x] == pixel)),
                    );
                }
            }
        }

        self.command(0x30000, 96, 40, 80, 16, INK);
        for glyph in [
            [0xff, 0xff, 0x07, 0x0e, 0x1c, 0x38, 0x70, 0xff, 0xff, 0],
            [0xff, 0xff, 0xc3, 0xc3, 0xc3, 0xc3, 0xe7, 0x7e, 0x3c, 0],
            [0xff, 0xff, 0xdb, 0xdb, 0xdb, 0xdb, 0xc3, 0xc3, 0, 0],
            [0x07, 0x1f, 0x7c, 0xf0, 0xc0, 0xf0, 0x7c, 0x1f, 0x07, 0],
        ] {
            self.0.extend_from_slice(&glyph);
        }
    }
    fn text(&mut self, x: u16, y: u16, s: &str, color: u32) {
        self.command(0x30000, x, y, 12 * s.len() as u16, 14, color);
        for c in s.bytes() {
            let glyph = match c {
                b'A'..=b'Z' => FONT[(c - b'A') as usize],
                b'0'..=b'9' => FONT[(c - b'0') as usize + 26],
                b'-' => FONT[36],
                b'/' => FONT[37],
                b'+' => [8, 8, 62, 8, 8],
                b'%' => [35, 19, 8, 100, 98],
                b' ' => [0; 5],
                _ => FONT[38],
            };
            self.0.extend_from_slice(&glyph);
            self.0.push(0);
        }
        self.0.resize(self.0.len().next_multiple_of(4), 0);
    }
    fn row(&mut self, y: u16, item: &Entry, selected: bool, missing: Option<u8>) {
        let mut title: String = item
            .label
            .chars()
            .take(35)
            .map(|c| {
                if c.is_ascii_graphic() {
                    c.to_ascii_uppercase()
                } else {
                    ' '
                }
            })
            .collect();
        if title.len() > 34 {
            title.replace_range(31.., "...");
        }
        let (label, accent) = match (missing, item.kind) {
            (Some(slot), _) => (format!("IOS{slot}"), color(100, 90, 192)),
            (_, "WII") => (item.kind.into(), color(104, 163, 75)),
            (_, "GC") => (item.kind.into(), color(95, 171, 147)),
            (_, "HBC") => (item.kind.into(), color(98, 185, 77)),
            _ => (item.kind.into(), color(109, 107, 82)),
        };
        if selected {
            self.rect(36, y, 556, HEIGHT, 6, INK);
            self.rect(36, y + 2, 6, HEIGHT - 4, 2, AQUA);
            self.command(0x30000, 52, y + 8, 16, 14, AQUA);
            self.0.extend_from_slice(&[127, 62, 62, 28, 28, 8, 0, 0]);
        }
        self.text(76, y + 8, &title, if selected { WHITE } else { INK });
        self.rect(486, y + 4, 96, 22, 6, accent);
        self.text(534 - label.len() as u16 * 6, y + 8, &label, WHITE);
    }
}

pub fn progress(stage: ndev::image::Progress, tick: u16) -> Vec<u8> {
    use ndev::image::Progress::*;
    let (label, percent) = match stage {
        Reading => ("READING IMAGE", None),
        Joining(n) => ("JOINING WBFS", Some(n)),
        Expanding(n) => ("EXPANDING ISO", Some(n)),
        Converting(n) => ("BUILDING GCM", Some(n)),
        Verifying(n) => ("VERIFYING", Some(n)),
        Finalising => ("FINALISING", None),
    };
    let mut ui = Frame(Vec::new());
    ui.rect(0, 400, 640, 80, 0, WHITE);
    ui.text(44, 426, label, INK);
    ui.rect(232, 426, 300, 14, 6, LINE);
    if let Some(n) = percent {
        let width = (u16::from(n) * 3) & !1;
        if width > 0 {
            ui.rect(232, 426, width, 14, 6.min(width / 2) & !1, AQUA);
        }
        ui.text(548, 426, &format!("{n:3}%"), INK);
    } else {
        let offset = (i32::from(tick) * 12 % 480 - 240).unsigned_abs() as u16;
        ui.rect(232 + offset, 426, 60, 14, 6, AQUA);
    }
    ui.0
}

pub fn draw(
    entries: &[Entry],
    selected: usize,
    first: usize,
    status: Option<&str>,
    battery: Option<(u8, u8)>,
    installed: Option<&[u8; 32]>,
) -> Vec<u8> {
    let mut ui = Frame(Vec::new());
    ui.rect(0, 0, 640, 480, 0, SKY);
    ui.command(0x20004, 0, 0, 640, 480, color(218, 133, 122));
    ui.logo();
    if let Some((channel, bars)) = battery {
        ui.text(376, 39, &format!("P{channel}"), SLATE);
        ui.rect(408, 36, 46, 20, 4, INK);
        ui.rect(454, 42, 4, 8, 2, INK);
        ui.rect(410, 38, 42, 16, 2, WHITE);
        for i in 0..4 {
            let fill = if i >= bars {
                LINE
            } else if bars == 1 {
                color(111, 99, 194)
            } else {
                AQUA
            };
            ui.rect(412 + 10 * u16::from(i), 40, 8, 12, 0, fill);
        }
    }
    let count = entries.len();
    let counter = format!("{} / {}", if count == 0 { 0 } else { selected + 1 }, count);
    ui.text(604 - 12 * counter.len() as u16, 39, &counter, SLATE);
    let height = HEIGHT * ROWS as u16;
    ui.rect(32, TOP - 4, 564, height + 8, 10, WHITE);
    for (i, item) in entries.iter().skip(first).take(ROWS).enumerate() {
        let y = TOP + HEIGHT * i as u16;
        if i % 2 == 1 {
            ui.rect(36, y, 556, HEIGHT, 4, color(226, 133, 124));
        }
        ui.row(
            y,
            item,
            first + i == selected,
            super::verify::missing(item.ios, installed),
        );
    }
    if count > ROWS {
        let thumb = ((height as usize * ROWS / count) as u16).max(12);
        let offset = ((height - thumb) as usize * first / (count - ROWS)) as u16;
        ui.rect(602, TOP, 6, height, 2, LINE);
        ui.rect(602, TOP + offset, 6, thumb, 2, AQUA);
    }
    ui.rect(0, 400, 640, 80, 0, WHITE);
    ui.rect(0, 398, 640, 2, 0, AQUA);
    if entries.is_empty() {
        ui.text(44, 426, "WAITING FOR GAMES", INK);
    } else if let Some(s) = status {
        ui.text(32, 426, s, INK);
    } else if let Some(slot) = super::verify::missing(entries[selected].ios, installed) {
        ui.text(
            44,
            426,
            &format!("IOS{slot} NOT INSTALLED"),
            color(100, 90, 192),
        );
    } else {
        ui.text(44, 426, "D-PAD", INK);
        ui.text(116, 426, "BROWSE", SLATE);
        if count > ROWS {
            ui.text(230, 426, "-/+  L/R", INK);
            ui.text(338, 426, "JUMP 10", SLATE);
        }
        ui.rect(464, 416, 34, 34, 16, AQUA);
        ui.text(476, 426, "A", WHITE);
        ui.text(510, 426, "LAUNCH", INK);
    }
    ui.0
}
