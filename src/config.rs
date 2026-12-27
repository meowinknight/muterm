//! ~/.config/muterm/muterm.conf, plain `key = value` lines. Everything is optional.

pub struct Config {
    pub font: String,
    pub size: f32,
    pub scrollback: usize,
    pub cols: usize,
    pub rows: usize,
    pub pad: i32,
    pub fg: u32,
    pub bg: u32,
    pub cursor: u32,
    pub palette: [u32; 256],
}

const FONTS: [&str; 5] = [
    "/usr/share/fonts/dejavu/DejaVuSansMono.ttf",
    "/usr/share/fonts/liberation-fonts/LiberationMono-Regular.ttf",
    "/usr/share/fonts/truetype/dejavu/DejaVuSansMono.ttf",
    "/usr/share/fonts/TTF/DejaVuSansMono.ttf",
    "/usr/share/fonts/urw-fonts/NimbusMonoPS-Regular.ttf",
];

const BASE16: [u32; 16] = [
    0x1d1f21, 0xcc6666, 0xb5bd68, 0xf0c674, 0x81a2be, 0xb294bb, 0x8abeb7, 0xc5c8c6, 0x666a6d,
    0xe57373, 0xcbd77a, 0xffd98a, 0x9cc0e0, 0xcdb0d6, 0xa3d8d1, 0xffffff,
];

fn palette() -> [u32; 256] {
    let mut p = [0; 256];
    p[..16].copy_from_slice(&BASE16);
    let level = |v: u32| if v == 0 { 0 } else { 55 + v * 40 };
    for i in 0..216u32 {
        p[16 + i as usize] = level(i / 36) << 16 | level(i / 6 % 6) << 8 | level(i % 6);
    }
    for i in 0..24u32 {
        p[232 + i as usize] = (8 + i * 10) * 0x010101;
    }
    p
}

impl Config {
    pub fn load() -> Config {
        let mut c = Config {
            font: String::new(),
            size: 15.0,
            scrollback: 5000,
            cols: 100,
            rows: 30,
            pad: 4,
            fg: 0xd8dad8,
            bg: 0x141517,
            cursor: 0xd8dad8,
            palette: palette(),
        };
        let path = match std::env::var("XDG_CONFIG_HOME") {
            Ok(d) if !d.is_empty() => format!("{d}/muterm/muterm.conf"),
            _ => format!("{}/.config/muterm/muterm.conf", std::env::var("HOME").unwrap_or_default()),
        };
        for line in std::fs::read_to_string(path).unwrap_or_default().lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let Some((k, v)) = line.split_once('=') else {
                eprintln!("muterm: bad config line: {line}");
                continue;
            };
            if c.set(k.trim(), v.trim()).is_none() {
                eprintln!("muterm: bad config line: {line}");
            }
        }
        if c.font.is_empty() {
            let found = FONTS.iter().find(|p| std::path::Path::new(p).exists());
            c.font = found.unwrap_or(&FONTS[0]).to_string();
        }
        c
    }

    fn set(&mut self, k: &str, v: &str) -> Option<()> {
        let color = || u32::from_str_radix(v.trim_start_matches('#'), 16).ok().filter(|c| *c <= 0xffffff);
        match k {
            "font" => self.font = v.to_string(),
            "size" => self.size = v.parse::<f32>().ok().filter(|s| (4.0..=200.0).contains(s))?,
            "scrollback" => self.scrollback = v.parse().ok()?,
            "cols" => self.cols = v.parse::<usize>().ok().filter(|n| (2..=1000).contains(n))?,
            "rows" => self.rows = v.parse::<usize>().ok().filter(|n| (1..=1000).contains(n))?,
            "pad" => self.pad = v.parse::<i32>().ok().filter(|n| (0..=100).contains(n))?,
            "fg" => self.fg = color()?,
            "bg" => self.bg = color()?,
            "cursor" => self.cursor = color()?,
            _ => {
                let i: usize = k.strip_prefix("color")?.parse().ok()?;
                *self.palette.get_mut(i)? = color()?;
            }
        }
        Some(())
    }
}
