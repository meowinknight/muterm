//! Terminal state: grid, scrollback and escape sequence handling. No I/O.

use crate::config::Config;
use std::collections::VecDeque;
use unicode_width::UnicodeWidthChar;
use vte::{Params, Perform};

// Cell.c holds the char in the low 21 bits and these flags above it.
pub const BOLD: u32 = 1 << 21;
pub const ITALIC: u32 = 1 << 22;
pub const DIM: u32 = 1 << 23;
pub const UNDER: u32 = 1 << 24;
pub const REVERSE: u32 = 1 << 25;
pub const STRIKE: u32 = 1 << 26;
pub const HIDDEN: u32 = 1 << 27;
pub const WIDE: u32 = 1 << 28;
pub const SPACER: u32 = 1 << 29;
pub const WRAP: u32 = 1 << 30;
const CHAR: u32 = (1 << 21) - 1;

// Colors: 0 is the default, otherwise a tag plus palette index or RGB.
pub const INDEXED: u32 = 1 << 24;
pub const RGB: u32 = 2 << 24;

/// 12 bytes: with thousands of scrollback lines this is most of our memory.
#[derive(Clone, Copy, PartialEq)]
pub struct Cell {
    pub c: u32,
    pub fg: u32,
    pub bg: u32,
}

pub const BLANK: Cell = Cell { c: ' ' as u32, fg: 0, bg: 0 };

impl Cell {
    pub fn ch(self) -> char {
        char::from_u32(self.c & CHAR).unwrap_or(' ')
    }
    pub fn has(self, flag: u32) -> bool {
        self.c & flag != 0
    }
    fn invisible(self) -> bool {
        self.c == ' ' as u32 && self.bg == 0
    }
}

type Row = Vec<Cell>;

#[derive(Clone, Copy, PartialEq)]
pub enum Mouse {
    Off,
    Click,
    Drag,
    Motion,
}

#[derive(Clone, Copy)]
struct Cursor {
    x: usize,
    y: usize,
    pen: Cell,
    graphics: [bool; 2],
    gl: usize,
    origin: bool,
}

const HOME: Cursor =
    Cursor { x: 0, y: 0, pen: BLANK, graphics: [false; 2], gl: 0, origin: false };

/// (absolute line, column). Absolute lines keep counting as scrollback is evicted.
pub type Point = (usize, usize);

pub struct Term {
    pub cols: usize,
    pub rows: usize,
    grid: Vec<Row>,
    main: Vec<Row>, // main screen while the alternate one is showing
    pub alt: bool,
    scrollback: VecDeque<Box<[Cell]>>,
    max_scrollback: usize,
    evicted: usize,
    pub view: usize, // lines scrolled back
    cur: Cursor,
    main_cur: Cursor,
    saved: [Cursor; 2],
    wrap_next: bool,
    top: usize,
    bot: usize,
    tabs: Vec<bool>,
    last: char,
    autowrap: bool,
    insert: bool,
    newline: bool,
    pub cursor_visible: bool,
    pub cursor_shape: u16,
    pub app_cursor: bool,
    pub bracketed: bool,
    pub focus_events: bool,
    pub inverse: bool,
    pub mouse: Mouse,
    pub mouse_sgr: bool,
    pub sync: bool,
    pub title: String,
    pub title_changed: bool,
    pub out: Vec<u8>, // replies for the application
    pub dirty: Vec<bool>,
    pub selection: Option<(Point, Point)>,
    fg: u32,
    bg: u32,
}

impl Term {
    pub fn new(cols: usize, rows: usize, cfg: &Config) -> Term {
        Term {
            cols,
            rows,
            grid: vec![vec![BLANK; cols]; rows],
            main: Vec::new(),
            alt: false,
            scrollback: VecDeque::new(),
            max_scrollback: cfg.scrollback,
            evicted: 0,
            view: 0,
            cur: HOME,
            main_cur: HOME,
            saved: [HOME; 2],
            wrap_next: false,
            top: 0,
            bot: rows - 1,
            tabs: tab_stops(cols),
            last: ' ',
            autowrap: true,
            insert: false,
            newline: false,
            cursor_visible: true,
            cursor_shape: 0,
            app_cursor: false,
            bracketed: false,
            focus_events: false,
            inverse: false,
            mouse: Mouse::Off,
            mouse_sgr: false,
            sync: false,
            title: String::new(),
            title_changed: false,
            out: Vec::new(),
            dirty: vec![true; rows],
            selection: None,
            fg: cfg.fg,
            bg: cfg.bg,
        }
    }

    // ---- what the window needs ----

    /// Absolute line number of the first visible row.
    pub fn view_top(&self) -> usize {
        self.evicted + self.scrollback.len() - self.view
    }

    /// May be shorter than `cols`: scrollback lines are stored trimmed.
    pub fn line(&self, abs: usize) -> &[Cell] {
        let i = abs.saturating_sub(self.evicted);
        let sb = self.scrollback.len();
        if i < sb {
            &self.scrollback[i]
        } else {
            self.grid.get(i - sb).map_or(&[], |r| r)
        }
    }

    /// Cursor as (column, row) on screen, if it is showing.
    pub fn cursor(&self) -> Option<(usize, usize)> {
        let y = self.cur.y + self.view;
        (self.cursor_visible && y < self.rows).then_some((self.cur.x, y))
    }

    pub fn damage_all(&mut self) {
        self.dirty.fill(true);
    }

    pub fn scroll_view(&mut self, up: isize) {
        let v = self.view.saturating_add_signed(up).min(self.scrollback.len());
        if v != self.view && !self.alt {
            self.view = v;
            self.damage_all();
        }
    }

    pub fn select(&mut self, sel: Option<(Point, Point)>) {
        if sel != self.selection {
            self.selection = sel;
            self.damage_all();
        }
    }

    /// Selection with its ends in order; both are inclusive.
    pub fn ordered_selection(&self) -> Option<(Point, Point)> {
        self.selection.map(|(a, b)| if a <= b { (a, b) } else { (b, a) })
    }

    pub fn selected_text(&self) -> String {
        let Some((a, b)) = self.ordered_selection() else { return String::new() };
        let mut s = String::new();
        for l in a.0..=b.0 {
            let row = self.line(l);
            let from = if l == a.0 { a.1 } else { 0 }.min(row.len());
            let to = if l == b.0 { b.1 + 1 } else { usize::MAX }.min(row.len()).max(from);
            let part = &row[from..to];
            let wrapped = row.last().is_some_and(|c| c.has(WRAP));
            let start = s.len();
            s.extend(part.iter().filter(|c| !c.has(SPACER)).map(|c| c.ch()));
            if !wrapped {
                s.truncate(start + s[start..].trim_end_matches(' ').len());
                if l != b.0 {
                    s.push('\n');
                }
            }
        }
        s
    }

    pub fn word_at(&self, (l, x): Point) -> (Point, Point) {
        let row = self.line(l);
        let word = |i: usize| {
            row.get(i).is_some_and(|c| {
                c.has(SPACER) || c.ch().is_alphanumeric() || "-_./~:@%+?&=#".contains(c.ch())
            })
        };
        if !word(x) {
            return ((l, x), (l, x));
        }
        let (mut a, mut b) = (x, x);
        while a > 0 && word(a - 1) {
            a -= 1;
        }
        while word(b + 1) {
            b += 1;
        }
        ((l, a), (l, b))
    }

    pub fn resize(&mut self, cols: usize, rows: usize) {
        if (cols, rows) == (self.cols, self.rows) {
            return;
        }
        // The main screen trades lines with scrollback; the alternate one just crops.
        let (main, cur) = if self.alt {
            (&mut self.main, &mut self.main_cur)
        } else {
            (&mut self.grid, &mut self.cur)
        };
        while main.len() > rows {
            if cur.y + 1 < main.len() {
                main.pop();
            } else {
                push_line(&mut self.scrollback, self.max_scrollback, &mut self.evicted, &main[0]);
                main.remove(0);
                cur.y = cur.y.saturating_sub(1);
            }
        }
        while main.len() < rows {
            if let Some(l) = self.scrollback.pop_back() {
                main.insert(0, l.into_vec());
                cur.y += 1;
            } else {
                main.push(vec![BLANK; cols]);
            }
        }
        if self.alt {
            self.grid.resize(rows, vec![BLANK; cols]);
        }
        for r in self.grid.iter_mut().chain(self.main.iter_mut()) {
            r.resize(cols, BLANK);
            r.shrink_to_fit();
            // Never leave half of a wide character on the edge.
            if r[cols - 1].has(WIDE) {
                r[cols - 1] = BLANK;
            }
        }
        for c in [&mut self.cur, &mut self.main_cur].into_iter().chain(&mut self.saved) {
            c.x = c.x.min(cols - 1);
            c.y = c.y.min(rows - 1);
        }
        self.cols = cols;
        self.rows = rows;
        self.top = 0;
        self.bot = rows - 1;
        self.tabs = tab_stops(cols);
        self.wrap_next = false;
        self.view = 0;
        self.selection = None;
        self.dirty = vec![true; rows];
    }

    // ---- grid operations ----

    /// Mark a grid row changed, dropping the selection if it covered that row.
    fn touch(&mut self, y: usize) {
        if let Some((a, b)) = self.ordered_selection() {
            let l = self.evicted + self.scrollback.len() + y;
            if (a.0..=b.0).contains(&l) {
                self.select(None);
            }
        }
        if let Some(d) = self.dirty.get_mut(y + self.view) {
            *d = true;
        }
    }

    fn blank(&self) -> Cell {
        Cell { bg: self.cur.pen.bg, ..BLANK }
    }

    fn scroll_up(&mut self, top: usize, n: usize) {
        let bot = self.bot;
        let n = n.min(bot + 1 - top);
        let blank = self.blank();
        if top == 0 && !self.alt {
            for y in 0..n {
                push_line(&mut self.scrollback, self.max_scrollback, &mut self.evicted, &self.grid[y]);
                if self.view > 0 {
                    self.view = (self.view + 1).min(self.scrollback.len());
                }
            }
            if self.selection.is_some_and(|(a, b)| a.0.min(b.0) < self.evicted)
                || bot + 1 != self.rows
            {
                self.selection = None;
            }
        } else {
            self.selection = None;
        }
        self.grid[top..=bot].rotate_left(n);
        for r in &mut self.grid[bot + 1 - n..=bot] {
            r.fill(blank);
        }
        self.damage_all();
    }

    fn scroll_down(&mut self, top: usize, n: usize) {
        let bot = self.bot;
        let n = n.min(bot + 1 - top);
        let blank = self.blank();
        self.grid[top..=bot].rotate_right(n);
        for r in &mut self.grid[top..top + n] {
            r.fill(blank);
        }
        self.selection = None;
        self.damage_all();
    }

    fn linefeed(&mut self) {
        self.wrap_next = false;
        if self.cur.y == self.bot {
            self.scroll_up(self.top, 1);
        } else if self.cur.y + 1 < self.rows {
            self.cur.y += 1;
        }
    }

    fn reverse_linefeed(&mut self) {
        self.wrap_next = false;
        if self.cur.y == self.top {
            self.scroll_down(self.top, 1);
        } else {
            self.cur.y = self.cur.y.saturating_sub(1);
        }
    }

    /// Clear columns [a, b) of a row, taking the other half of split wide chars along.
    fn erase(&mut self, y: usize, a: usize, b: usize) {
        let b = b.min(self.cols);
        if a >= b {
            return;
        }
        let blank = self.blank();
        self.split_wide(y, a);
        self.split_wide(y, b);
        self.grid[y][a..b].fill(blank);
        self.touch(y);
    }

    /// If a wide char straddles the boundary before column x, blank both halves.
    fn split_wide(&mut self, y: usize, x: usize) {
        if x > 0 && x < self.cols && self.grid[y][x].has(SPACER) {
            self.grid[y][x - 1] = BLANK;
            self.grid[y][x] = BLANK;
        }
    }

    fn goto(&mut self, x: usize, y: usize) {
        let (lo, hi) = if self.cur.origin { (self.top, self.bot) } else { (0, self.rows - 1) };
        self.cur.x = x.min(self.cols - 1);
        self.cur.y = y.saturating_add(lo).min(hi);
        self.wrap_next = false;
    }

    fn set_alt(&mut self, on: bool) {
        if on == self.alt {
            return;
        }
        self.alt = on;
        self.view = 0;
        self.selection = None;
        if on {
            self.main_cur = self.cur;
            let blank = vec![vec![self.blank(); self.cols]; self.rows];
            self.main = std::mem::replace(&mut self.grid, blank);
        } else {
            self.grid = std::mem::take(&mut self.main);
        }
        self.damage_all();
    }

    fn save_cursor(&mut self) {
        self.saved[self.alt as usize] = self.cur;
    }

    fn restore_cursor(&mut self) {
        self.cur = self.saved[self.alt as usize];
        self.wrap_next = false;
    }

    fn reset(&mut self) {
        self.set_alt(false);
        for y in 0..self.rows {
            self.grid[y].fill(BLANK);
        }
        self.cur = HOME;
        self.saved = [HOME; 2];
        self.wrap_next = false;
        self.top = 0;
        self.bot = self.rows - 1;
        self.tabs = tab_stops(self.cols);
        self.autowrap = true;
        self.insert = false;
        self.newline = false;
        self.cursor_visible = true;
        self.cursor_shape = 0;
        self.app_cursor = false;
        self.bracketed = false;
        self.focus_events = false;
        self.inverse = false;
        self.mouse = Mouse::Off;
        self.mouse_sgr = false;
        self.sync = false;
        self.selection = None;
        self.view = 0;
        self.damage_all();
    }

    fn mode(&mut self, m: u16, on: bool) {
        match m {
            1 => self.app_cursor = on,
            5 => {
                self.inverse = on;
                self.damage_all();
            }
            6 => {
                self.cur.origin = on;
                self.goto(0, 0);
            }
            7 => self.autowrap = on,
            25 => self.cursor_visible = on,
            47 | 1047 => self.set_alt(on),
            1048 if on => self.save_cursor(),
            1048 => self.restore_cursor(),
            1049 if on && !self.alt => {
                self.save_cursor();
                self.set_alt(true);
            }
            1049 if !on && self.alt => {
                self.set_alt(false);
                self.restore_cursor();
            }
            1000 | 1002 | 1003 => {
                self.mouse = match (on, m) {
                    (false, _) => Mouse::Off,
                    (_, 1000) => Mouse::Click,
                    (_, 1002) => Mouse::Drag,
                    _ => Mouse::Motion,
                }
            }
            1004 => self.focus_events = on,
            1006 => self.mouse_sgr = on,
            2004 => self.bracketed = on,
            2026 => self.sync = on,
            _ => {}
        }
    }

    fn mode_state(&self, m: u16) -> u8 {
        let on = match m {
            1 => self.app_cursor,
            5 => self.inverse,
            6 => self.cur.origin,
            7 => self.autowrap,
            25 => self.cursor_visible,
            47 | 1047 | 1049 => self.alt,
            1000 => self.mouse == Mouse::Click,
            1002 => self.mouse == Mouse::Drag,
            1003 => self.mouse == Mouse::Motion,
            1004 => self.focus_events,
            1006 => self.mouse_sgr,
            2004 => self.bracketed,
            2026 => self.sync,
            _ => return 0,
        };
        if on { 1 } else { 2 }
    }

    fn sgr(&mut self, params: &Params) {
        let mut it = params.iter();
        while let Some(p) = it.next() {
            let pen = &mut self.cur.pen;
            match p[0] {
                0 => *pen = BLANK,
                1 => pen.c |= BOLD,
                2 => pen.c |= DIM,
                3 => pen.c |= ITALIC,
                4 if p.get(1) == Some(&0) => pen.c &= !UNDER,
                4 | 21 => pen.c |= UNDER,
                7 => pen.c |= REVERSE,
                8 => pen.c |= HIDDEN,
                9 => pen.c |= STRIKE,
                22 => pen.c &= !(BOLD | DIM),
                23 => pen.c &= !ITALIC,
                24 => pen.c &= !UNDER,
                27 => pen.c &= !REVERSE,
                28 => pen.c &= !HIDDEN,
                29 => pen.c &= !STRIKE,
                n @ 30..=37 => pen.fg = INDEXED | (n - 30) as u32,
                39 => pen.fg = 0,
                n @ 40..=47 => pen.bg = INDEXED | (n - 40) as u32,
                49 => pen.bg = 0,
                n @ 90..=97 => pen.fg = INDEXED | (n - 82) as u32,
                n @ 100..=107 => pen.bg = INDEXED | (n - 92) as u32,
                n @ (38 | 48 | 58) => {
                    let color = if p.len() > 1 {
                        // Colon form, with or without a color space id.
                        match p[1] {
                            2 if p.len() >= 6 => rgb(p[3], p[4], p[5]),
                            2 if p.len() == 5 => rgb(p[2], p[3], p[4]),
                            5 if p.len() >= 3 => Some(INDEXED | (p[2] & 255) as u32),
                            _ => None,
                        }
                    } else {
                        let mut next = || it.next().map(|p| p[0]);
                        match next() {
                            Some(2) => match (next(), next(), next()) {
                                (Some(r), Some(g), Some(b)) => rgb(r, g, b),
                                _ => None,
                            },
                            Some(5) => next().map(|i| INDEXED | (i & 255) as u32),
                            _ => None,
                        }
                    };
                    match (n, color) {
                        (38, Some(c)) => self.cur.pen.fg = c,
                        (48, Some(c)) => self.cur.pen.bg = c,
                        _ => {}
                    }
                }
                _ => {}
            }
        }
    }
}

fn rgb(r: u16, g: u16, b: u16) -> Option<u32> {
    Some(RGB | (r as u32 & 255) << 16 | (g as u32 & 255) << 8 | (b as u32 & 255))
}

fn tab_stops(cols: usize) -> Vec<bool> {
    (0..cols).map(|i| i % 8 == 0).collect()
}

fn push_line(sb: &mut VecDeque<Box<[Cell]>>, max: usize, evicted: &mut usize, row: &[Cell]) {
    if max == 0 {
        *evicted += 1;
        return;
    }
    if sb.len() >= max {
        sb.pop_front();
        *evicted += 1;
    }
    let len = row.iter().rposition(|c| !c.invisible()).map_or(0, |i| i + 1);
    sb.push_back(row[..len].into());
}

/// DEC special graphics, for characters '`' to '~'.
const GRAPHICS: [char; 31] = [
    '◆', '▒', '␉', '␌', '␍', '␊', '°', '±', '␤', '␋', '┘', '┐', '┌', '└', '┼', '⎺', '⎻', '─', '⎼',
    '⎽', '├', '┤', '┴', '┬', '│', '≤', '≥', 'π', '≠', '£', '·',
];

impl Perform for Term {
    fn print(&mut self, mut c: char) {
        if self.cur.graphics[self.cur.gl] && ('`'..='~').contains(&c) {
            c = GRAPHICS[c as usize - '`' as usize];
        }
        let w = if c < '\u{7f}' { 1 } else { c.width().unwrap_or(0) };
        if w == 0 || w > self.cols {
            return; // combining marks are not supported
        }
        self.last = c;
        if self.autowrap && (self.wrap_next || self.cur.x + w > self.cols) {
            let y = self.cur.y;
            self.grid[y][self.cols - 1].c |= WRAP;
            self.linefeed();
            self.cur.x = 0;
        }
        let (x, y) = (self.cur.x.min(self.cols - w), self.cur.y);
        if self.insert {
            self.split_wide(y, x);
            self.grid[y][x..].rotate_right(w);
            if self.grid[y][self.cols - 1].has(WIDE) {
                self.grid[y][self.cols - 1] = BLANK;
            }
        } else {
            self.split_wide(y, x);
            self.split_wide(y, x + w);
        }
        let pen = self.cur.pen;
        let attrs = pen.c & !CHAR;
        if w == 2 {
            self.grid[y][x] = Cell { c: c as u32 | attrs | WIDE, ..pen };
            self.grid[y][x + 1] = Cell { c: ' ' as u32 | attrs | SPACER, ..pen };
        } else {
            self.grid[y][x] = Cell { c: c as u32 | attrs, ..pen };
        }
        self.touch(y);
        self.wrap_next = x + w >= self.cols;
        self.cur.x = (x + w).min(self.cols - 1);
    }

    fn execute(&mut self, b: u8) {
        match b {
            8 => {
                self.cur.x = self.cur.x.saturating_sub(1);
                self.wrap_next = false;
            }
            9 => {
                let next = (self.cur.x + 1..self.cols).find(|&i| self.tabs[i]);
                self.cur.x = next.unwrap_or(self.cols - 1);
            }
            10..=12 => {
                self.linefeed();
                if self.newline {
                    self.cur.x = 0;
                }
            }
            13 => {
                self.cur.x = 0;
                self.wrap_next = false;
            }
            14 => self.cur.gl = 1,
            15 => self.cur.gl = 0,
            _ => {}
        }
    }

    fn csi_dispatch(&mut self, params: &Params, inter: &[u8], ignore: bool, action: char) {
        if ignore {
            return;
        }
        let arg = |i: usize| params.iter().nth(i).map_or(0, |p| p[0]);
        let n = arg(0).max(1) as usize;
        let (x, y) = (self.cur.x, self.cur.y);
        match (inter, action) {
            ([], '@') => {
                let n = n.min(self.cols - x);
                self.split_wide(y, x);
                self.split_wide(y, self.cols - n);
                self.grid[y][x..].rotate_right(n);
                self.erase(y, x, x + n);
                self.wrap_next = false;
            }
            ([], 'P') => {
                let n = n.min(self.cols - x);
                self.split_wide(y, x);
                self.split_wide(y, x + n);
                self.grid[y][x..].rotate_left(n);
                self.erase(y, self.cols - n, self.cols);
                self.wrap_next = false;
            }
            ([], 'X') => self.erase(y, x, x + n),
            ([], 'A') => {
                let lo = if y >= self.top { self.top } else { 0 };
                self.cur.y = y.saturating_sub(n).max(lo);
                self.wrap_next = false;
            }
            ([], 'B' | 'e') => {
                let hi = if y <= self.bot { self.bot } else { self.rows - 1 };
                self.cur.y = (y + n).min(hi);
                self.wrap_next = false;
            }
            ([], 'C' | 'a') => {
                self.cur.x = (x + n).min(self.cols - 1);
                self.wrap_next = false;
            }
            ([], 'D') => {
                self.cur.x = x.saturating_sub(n);
                self.wrap_next = false;
            }
            ([], 'E') => {
                self.csi_dispatch(params, inter, false, 'B');
                self.cur.x = 0;
            }
            ([], 'F') => {
                self.csi_dispatch(params, inter, false, 'A');
                self.cur.x = 0;
            }
            ([], 'G' | '`') => {
                self.cur.x = (n - 1).min(self.cols - 1);
                self.wrap_next = false;
            }
            ([], 'd') => self.goto(x, n - 1),
            ([], 'H' | 'f') => self.goto(arg(1).max(1) as usize - 1, n - 1),
            ([], 'I') => (0..n.min(self.cols)).for_each(|_| self.execute(9)),
            ([], 'Z') => {
                for _ in 0..n.min(self.cols) {
                    self.cur.x = (0..self.cur.x).rev().find(|&i| self.tabs[i]).unwrap_or(0);
                }
                self.wrap_next = false;
            }
            ([] | [b'?'], 'J') => match arg(0) {
                0 => {
                    self.erase(y, x, self.cols);
                    (y + 1..self.rows).for_each(|y| self.erase(y, 0, self.cols));
                }
                1 => {
                    (0..y).for_each(|y| self.erase(y, 0, self.cols));
                    self.erase(y, 0, x + 1);
                }
                2 => (0..self.rows).for_each(|y| self.erase(y, 0, self.cols)),
                3 => {
                    self.evicted += self.scrollback.len();
                    self.scrollback = VecDeque::new();
                    self.view = 0;
                    self.selection = None;
                    self.damage_all();
                }
                _ => {}
            },
            ([] | [b'?'], 'K') => match arg(0) {
                0 => self.erase(y, x, self.cols),
                1 => self.erase(y, 0, x + 1),
                2 => self.erase(y, 0, self.cols),
                _ => {}
            },
            ([], 'L') if (self.top..=self.bot).contains(&y) => {
                self.scroll_down(y, n);
                self.cur.x = 0;
                self.wrap_next = false;
            }
            ([], 'M') if (self.top..=self.bot).contains(&y) => {
                // Deleted lines never go to scrollback, even from the top row.
                let n = n.min(self.bot + 1 - y);
                let blank = self.blank();
                self.grid[y..=self.bot].rotate_left(n);
                for r in &mut self.grid[self.bot + 1 - n..=self.bot] {
                    r.fill(blank);
                }
                self.selection = None;
                self.damage_all();
                self.cur.x = 0;
                self.wrap_next = false;
            }
            ([], 'S') => self.scroll_up(self.top, n),
            ([], 'T') => self.scroll_down(self.top, n),
            ([], 'b') => {
                let c = self.last;
                (0..n.min(self.cols * self.rows)).for_each(|_| self.print(c));
            }
            ([], 'c') => self.out.extend(b"\x1b[?62;22c"),
            ([b'>'], 'c') => self.out.extend(b"\x1b[>0;1;0c"),
            ([], 'g') => match arg(0) {
                0 => self.tabs[x] = false,
                3 => self.tabs.fill(false),
                _ => {}
            },
            ([], 'h' | 'l') => {
                for p in params {
                    match p[0] {
                        4 => self.insert = action == 'h',
                        20 => self.newline = action == 'h',
                        _ => {}
                    }
                }
            }
            ([b'?'], 'h' | 'l') => params.iter().for_each(|p| self.mode(p[0], action == 'h')),
            ([b'?', b'$'], 'p') => {
                let m = arg(0);
                let s = format!("\x1b[?{m};{}$y", self.mode_state(m));
                self.out.extend(s.as_bytes());
            }
            ([], 'm') => self.sgr(params),
            ([], 'n') => match arg(0) {
                5 => self.out.extend(b"\x1b[0n"),
                6 => {
                    let top = if self.cur.origin { self.top } else { 0 };
                    let s = format!("\x1b[{};{}R", y.saturating_sub(top) + 1, x + 1);
                    self.out.extend(s.as_bytes());
                }
                _ => {}
            },
            ([], 'r') => {
                let bot = if arg(1) == 0 { self.rows } else { (arg(1) as usize).min(self.rows) };
                if n < bot {
                    self.top = n - 1;
                    self.bot = bot - 1;
                    self.goto(0, 0);
                }
            }
            ([], 's') => self.save_cursor(),
            ([], 'u') => self.restore_cursor(),
            ([], 't') if arg(0) == 18 => {
                let s = format!("\x1b[8;{};{}t", self.rows, self.cols);
                self.out.extend(s.as_bytes());
            }
            ([b' '], 'q') => self.cursor_shape = arg(0),
            ([b'!'], 'p') => {
                self.cur.pen = BLANK;
                self.cur.origin = false;
                self.cur.graphics = [false; 2];
                self.cur.gl = 0;
                self.top = 0;
                self.bot = self.rows - 1;
                self.insert = false;
                self.autowrap = true;
                self.app_cursor = false;
                self.cursor_visible = true;
            }
            _ => {}
        }
    }

    fn esc_dispatch(&mut self, inter: &[u8], _ignore: bool, b: u8) {
        match (inter, b) {
            ([], b'7') => self.save_cursor(),
            ([], b'8') => self.restore_cursor(),
            ([], b'D') => self.linefeed(),
            ([], b'E') => {
                self.linefeed();
                self.cur.x = 0;
            }
            ([], b'H') => self.tabs[self.cur.x] = true,
            ([], b'M') => self.reverse_linefeed(),
            ([], b'c') => self.reset(),
            ([b'('], _) => self.cur.graphics[0] = b == b'0',
            ([b')'], _) => self.cur.graphics[1] = b == b'0',
            ([b'#'], b'8') => {
                for y in 0..self.rows {
                    self.grid[y].fill(Cell { c: 'E' as u32, ..BLANK });
                    self.touch(y);
                }
            }
            _ => {}
        }
    }

    fn osc_dispatch(&mut self, p: &[&[u8]], _bell: bool) {
        let query = p.get(1) == Some(&&b"?"[..]);
        match p[0] {
            b"0" | b"2" if p.len() > 1 => {
                // A title may contain ';', which the parser split on.
                let t = p[1..].join(&b';');
                self.title = String::from_utf8_lossy(&t).chars().filter(|c| !c.is_control()).take(256).collect();
                self.title_changed = true;
            }
            b"10" | b"11" if query => {
                let (n, c) = if p[0] == b"10" { (10, self.fg) } else { (11, self.bg) };
                let (r, g, b) = (c >> 16, c >> 8 & 255, c & 255);
                let s = format!("\x1b]{n};rgb:{r:02x}{r:02x}/{g:02x}{g:02x}/{b:02x}{b:02x}\x1b\\");
                self.out.extend(s.as_bytes());
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn term(cols: usize, rows: usize, input: &str) -> Term {
        let mut t = Term::new(cols, rows, &Config::load());
        feed(&mut t, input);
        t
    }
    fn feed(t: &mut Term, s: &str) {
        vte::Parser::new().advance(t, s.as_bytes());
    }
    fn text(t: &Term) -> Vec<String> {
        let row = |r: &Row| r.iter().map(|c| c.ch()).collect::<String>().trim_end().to_string();
        t.grid.iter().map(row).collect()
    }

    #[test]
    fn wraps_and_scrolls() {
        let t = term(4, 2, "abcdef\r\nxy");
        assert_eq!(text(&t), ["ef", "xy"]);
        assert_eq!(t.scrollback.len(), 1);
    }

    #[test]
    fn wrapped_lines_copy_joined() {
        let mut t = term(4, 3, "abcdef\r\nxy  ");
        t.selection = Some(((2, 3), (0, 0)));
        assert_eq!(t.selected_text(), "abcdef\nxy");
    }

    #[test]
    fn scroll_region_and_line_ops() {
        let t = term(3, 4, "a\r\nb\r\nc\r\nd\x1b[2;3r\x1b[3;1H\n");
        assert_eq!(text(&t), ["a", "c", "", "d"]);
        let t = term(3, 4, "a\r\nb\r\nc\r\nd\x1b[1;1H\x1b[M");
        assert_eq!(text(&t), ["b", "c", "d", ""]);
        assert_eq!(t.scrollback.len(), 0);
        let t = term(3, 4, "a\r\nb\r\nc\r\nd\x1b[2;1H\x1b[L");
        assert_eq!(text(&t), ["a", "", "b", "c"]);
    }

    #[test]
    fn insert_delete_chars() {
        assert_eq!(text(&term(6, 1, "abcdef\x1b[1;2H\x1b[2@")), ["a  bcd"]);
        assert_eq!(text(&term(6, 1, "abcdef\x1b[1;2H\x1b[2P")), ["adef"]);
    }

    #[test]
    fn alt_screen_restores() {
        let mut t = term(5, 2, "hi\x1b[?1049h\x1b[Hvim");
        assert_eq!(text(&t), ["vim", ""]);
        t.resize(6, 3);
        feed(&mut t, "\x1b[?1049l!");
        assert_eq!(text(&t), ["hi!", "", ""]);
    }

    #[test]
    fn wide_chars_never_split() {
        let t = term(4, 2, "日本\x1b[1;2Hx");
        assert_eq!(t.grid[0][0].ch(), ' ');
        assert!(t.grid[0][2].has(WIDE));
        assert_eq!(text(&term(3, 2, "ab日")), ["ab", "日"]);
    }

    #[test]
    fn colors() {
        let t = term(9, 1, "\x1b[38;2;1;2;3;1ma\x1b[38:2::4:5:6mb\x1b[0;95mc\x1b[48;5;200md");
        assert_eq!(t.grid[0][0].fg, RGB | 0x010203);
        assert!(t.grid[0][0].has(BOLD));
        assert_eq!(t.grid[0][1].fg, RGB | 0x040506);
        assert_eq!(t.grid[0][2].fg, INDEXED | 13);
        assert_eq!(t.grid[0][3].bg, INDEXED | 200);
    }

    #[test]
    fn resize_trades_with_scrollback() {
        let mut t = term(3, 3, "a\r\nb\r\nc");
        t.resize(3, 2);
        assert_eq!(text(&t), ["b", "c"]);
        t.resize(3, 3);
        assert_eq!(text(&t), ["a", "b", "c"]);
        assert_eq!(t.cur.y, 2);
    }

    #[test]
    fn replies() {
        assert_eq!(term(9, 3, "\x1b[2;3H\x1b[6n").out, b"\x1b[2;3R");
        assert_eq!(term(9, 3, "\x1b[?2026$p").out, b"\x1b[?2026;2$y");
    }

    /// Random escape soup with resizes must never panic.
    #[test]
    fn fuzz() {
        let mut seed = 1u64;
        let mut rnd = |n: u64| {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed % n
        };
        let mut t = term(10, 5, "");
        let mut p = vte::Parser::new();
        let finals = b"@ABCDEFGHIJKLMPSTXZ`abcdefghlmnrsu";
        for i in 0..300_000 {
            let s = match rnd(8) {
                0 => "日".to_string(),
                1 => "\n".to_string(),
                2 => "\x1bM".to_string(),
                3 => format!("\x1b[?{}{}", [6, 7, 47, 1049, 1048][rnd(5) as usize], ["h", "l"][rnd(2) as usize]),
                4 => format!("\x1b[4{}", ["h", "l"][rnd(2) as usize]),
                5 => "x".to_string(),
                _ => format!("\x1b[{};{}{}", rnd(14), rnd(14), finals[rnd(finals.len() as u64) as usize] as char),
            };
            p.advance(&mut t, s.as_bytes());
            t.out.clear();
            if i % 50 == 0 {
                t.resize(1 + rnd(20) as usize, 1 + rnd(12) as usize);
            }
            if i % 7 == 0 {
                t.scroll_view(rnd(9) as isize - 4);
                t.select(Some(((t.view_top(), 0), (t.view_top() + 2, 3))));
                t.selected_text();
            }
            for r in &t.grid {
                assert_eq!(r.len(), t.cols);
            }
        }
    }
}
