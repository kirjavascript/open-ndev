use super::library::Entry;

const PAGE: usize = 6;
const fn color(y: u8, cb: u8, cr: u8) -> u32 {
    u32::from_be_bytes([y, cb, y, cr])
}
const WHITE: u32 = color(235, 128, 128);
const INK: u32 = color(54, 148, 112);
const AQUA: u32 = color(154, 169, 46);
const SLATE: u32 = color(99, 146, 111);
const LINE: u32 = color(196, 136, 120);
const SKY: u32 = color(222, 133, 121);
const PALETTE: [u32; 6] = [
    color(117, 158, 96),
    color(125, 154, 157),
    color(142, 101, 173),
    color(130, 112, 76),
    color(112, 166, 144),
    color(105, 169, 102),
];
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

fn tile_origin(i: usize) -> (u16, u16) {
    (36 + 194 * (i % 3) as u16, 86 + 152 * (i / 3) as u16)
}

pub fn hit(selected: usize, count: usize, (x, y): (u16, u16)) -> Option<usize> {
    let start = selected / PAGE * PAGE;
    (start..count.min(start + PAGE)).find(|i| {
        let (left, top) = tile_origin(i % PAGE);
        (left..left + 180).contains(&x) && (top..top + 136).contains(&y)
    })
}

pub fn turn_page(at: usize, count: usize, pressed: u32) -> Option<usize> {
    let pages = count.div_ceil(PAGE);
    if pages < 2 {
        return None;
    }
    let page = at / PAGE;
    let next = match pressed & 0x60 {
        0x40 => (page + pages - 1) % pages,
        0x20 => (page + 1) % pages,
        _ => return None,
    };
    Some((next * PAGE + at % PAGE).min(count - 1))
}

pub fn navigate(mut at: usize, count: usize, pressed: u32) -> usize {
    if pressed & 1 != 0 {
        at = (at + count - 1) % count;
    }
    if pressed & 2 != 0 {
        at = (at + 1) % count;
    }
    if pressed & 8 != 0 && at >= 3 {
        at -= 3;
    }
    if pressed & 4 != 0 && at + 3 < count {
        at += 3;
    }
    at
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
                b'%' => [35, 19, 8, 100, 98],
                b' ' => [0; 5],
                _ => FONT[38],
            };
            self.0.extend_from_slice(&glyph);
            self.0.push(0);
        }
        self.0.resize(self.0.len().next_multiple_of(4), 0);
    }
    fn tile(&mut self, x: u16, y: u16, item: &Entry, selected: bool, missing: Option<u8>) {
        let title: String = item
            .label
            .chars()
            .take(39)
            .map(|c| {
                if c.is_ascii_graphic() {
                    c.to_ascii_uppercase()
                } else {
                    ' '
                }
            })
            .collect();
        let hue = title
            .bytes()
            .fold(0u32, |v, b| v.wrapping_mul(31).wrapping_add(u32::from(b)));
        let accent = if missing.is_some() {
            color(100, 90, 192)
        } else if item.kind == "HBC" {
            color(98, 185, 77)
        } else {
            PALETTE[hue as usize % 6]
        };
        self.rect(x, y + 4, 180, 136, 18, LINE);
        self.rect(x, y, 180, 136, 18, if selected { AQUA } else { WHITE });
        self.rect(x + 4, y + 4, 172, 128, 14, WHITE);
        self.rect(x + 10, y + 10, 160, 66, 10, accent);
        if let Some(slot) = missing {
            self.text(x + 22, y + 36, &format!("IOS{slot}"), WHITE);
        } else {
            self.text(x + 22, y + 36, item.kind, WHITE);
        }
        match item.kind {
            "HBC" => {
                for i in 0..3 {
                    let (r, dx, dy) = (12 - i * 2, x + 108 + i * 16, y + 38 - i * 10);
                    self.rect(dx, dy, 2 * r, 2 * r, r, WHITE);
                    self.rect(dx + 2, dy + 2, 2 * r - 4, 2 * r - 4, r - 2, accent);
                }
            }
            "GC" | "WII" | "DISC" => {
                self.rect(x + 106, y + 19, 48, 48, 24, WHITE);
                self.rect(x + 122, y + 35, 16, 16, 8, accent);
                self.rect(x + 126, y + 39, 8, 8, 4, WHITE);
            }
            _ => {
                for i in 0..14 {
                    self.rect(x + 126 + 2 * i, y + 27 + i, 2, 30 - 2 * i, 0, WHITE);
                }
            }
        }
        let mut rest = title.as_str();
        let mut lines = Vec::new();
        while !rest.is_empty() && lines.len() < 3 {
            let mut n = rest.len().min(13);
            if rest.len() > 13 && lines.len() < 2 && rest.as_bytes()[13] != b' ' {
                n = rest[..13].rfind(' ').filter(|&i| i > 0).unwrap_or(n);
            }
            lines.push(&rest[..n]);
            rest = rest[n..].trim_start();
        }
        for (i, line) in lines.iter().enumerate() {
            self.text(
                x + 90 - 6 * line.len() as u16,
                y + 104 - 8 * lines.len() as u16 + 16 * i as u16,
                line,
                INK,
            );
        }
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
    let page = selected / PAGE;
    for (right, value) in [
        (526, if entries.is_empty() { 0 } else { page + 1 }),
        (596, entries.len().div_ceil(PAGE)),
    ] {
        let s = value.to_string();
        ui.text(right - 12 * s.len() as u16, 39, &s, SLATE);
    }
    ui.text(536, 39, "/", SLATE);
    for i in 0..PAGE {
        let (x, y) = tile_origin(i);
        if let Some(item) = entries.get(page * PAGE + i) {
            ui.tile(
                x,
                y,
                item,
                i == selected % PAGE,
                super::verify::missing(item.ios, installed),
            );
        } else {
            ui.rect(x, y, 180, 136, 18, LINE);
        }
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
        ui.rect(464, 416, 34, 34, 16, AQUA);
        ui.text(476, 426, "A", WHITE);
        ui.text(510, 426, "LAUNCH", INK);
    }
    ui.0
}
