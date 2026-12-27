//! Keyboard: core X11 keymap lookup and the byte sequences applications expect.

use xkeysym::Keysym;

pub const SHIFT: u16 = 1;
const LOCK: u16 = 2;
pub const CTRL: u16 = 4;
pub const ALT: u16 = 8;
const NUM: u16 = 16;
const LEVEL3: u16 = 128;

pub struct Keymap {
    pub min: u8,
    pub per: usize,
    pub syms: Vec<u32>,
}

impl Keymap {
    fn at(&self, code: u8, col: usize) -> Keysym {
        let i = (code.wrapping_sub(self.min)) as usize * self.per + col;
        Keysym::new(if col < self.per { self.syms.get(i).copied().unwrap_or(0) } else { 0 })
    }

    pub fn lookup(&self, code: u8, state: u16) -> Keysym {
        // Columns: group 1 levels 1-2, group 2 levels 1-2, group 1 levels 3-4, group 2 levels 3-4.
        let none = Keysym::new(0);
        let mut group = (state >> 13 & 1) as usize;
        if self.at(code, group * 2) == none {
            group = 0;
        }
        let shift = state & SHIFT != 0;
        let mut base = group * 2;
        if state & LEVEL3 != 0 && self.at(code, 4 + group * 2) != none {
            base += 4;
        }
        let pick = |up: bool| {
            let s = self.at(code, base + up as usize);
            if s == none { self.at(code, base) } else { s }
        };
        let keypad = (0xff80..=0xffbd).contains(&pick(true).raw());
        if keypad {
            return pick(shift != (state & NUM != 0));
        }
        let sym = pick(shift);
        if state & LOCK != 0 && sym.key_char().is_some_and(char::is_alphabetic) {
            return pick(!shift);
        }
        // Ctrl+C should work in a Cyrillic or Greek layout too.
        if state & CTRL != 0 && group == 1 && sym.key_char().is_some_and(|c| !c.is_ascii()) {
            return self.at(code, shift as usize);
        }
        sym
    }
}

pub fn encode(sym: Keysym, state: u16, app_cursor: bool) -> Vec<u8> {
    let (shift, alt, ctrl) = (state & SHIFT != 0, state & ALT != 0, state & CTRL != 0);
    let m = 1 + shift as u8 + 2 * alt as u8 + 4 * ctrl as u8;
    let letter = |c: char| match (m, app_cursor) {
        (1, true) => format!("\x1bO{c}"),
        (1, false) => format!("\x1b[{c}"),
        _ => format!("\x1b[1;{m}{c}"),
    };
    let tilde = |n: u8| if m == 1 { format!("\x1b[{n}~") } else { format!("\x1b[{n};{m}~") };
    let fkey = |c: char| if m == 1 { format!("\x1bO{c}") } else { format!("\x1b[1;{m}{c}") };
    let esc = |s: &str| if alt { format!("\x1b{s}") } else { s.to_string() };
    let s = match sym {
        Keysym::Up | Keysym::KP_Up => letter('A'),
        Keysym::Down | Keysym::KP_Down => letter('B'),
        Keysym::Right | Keysym::KP_Right => letter('C'),
        Keysym::Left | Keysym::KP_Left => letter('D'),
        Keysym::Home | Keysym::KP_Home => letter('H'),
        Keysym::End | Keysym::KP_End => letter('F'),
        Keysym::Insert | Keysym::KP_Insert => tilde(2),
        Keysym::Delete | Keysym::KP_Delete => tilde(3),
        Keysym::Prior | Keysym::KP_Prior => tilde(5),
        Keysym::Next | Keysym::KP_Next => tilde(6),
        Keysym::F1 => fkey('P'),
        Keysym::F2 => fkey('Q'),
        Keysym::F3 => fkey('R'),
        Keysym::F4 => fkey('S'),
        Keysym::F5 => tilde(15),
        Keysym::F6 => tilde(17),
        Keysym::F7 => tilde(18),
        Keysym::F8 => tilde(19),
        Keysym::F9 => tilde(20),
        Keysym::F10 => tilde(21),
        Keysym::F11 => tilde(23),
        Keysym::F12 => tilde(24),
        Keysym::BackSpace => esc(if ctrl { "\x08" } else { "\x7f" }),
        Keysym::Return | Keysym::KP_Enter => esc("\r"),
        Keysym::Escape => esc("\x1b"),
        Keysym::ISO_Left_Tab => "\x1b[Z".to_string(),
        Keysym::Tab if shift => "\x1b[Z".to_string(),
        Keysym::Tab => esc("\t"),
        _ => {
            let Some(mut c) = sym.key_char() else { return Vec::new() };
            if ctrl {
                c = match c {
                    'a'..='z' | 'A'..='Z' | '[' | '\\' | ']' | '^' | '_' => (c as u8 & 0x1f) as char,
                    ' ' | '@' | '2' | '`' => '\0',
                    '3'..='7' => (c as u8 - b'3' + 0x1b) as char,
                    '/' | '-' => '\x1f',
                    '8' | '?' => '\x7f',
                    c => c,
                };
            }
            esc(c.encode_utf8(&mut [0; 4]))
        }
    };
    s.into_bytes()
}
