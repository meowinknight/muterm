//! Drawing through XRender. Glyph bitmaps and the back buffer live in the X server
//! (GPU memory with glamor), so this process never holds a framebuffer.

use crate::config::Config;
use crate::font::Fonts;
use crate::term::*;
use std::collections::{HashMap, HashSet};
use x11rb::connection::Connection;
use x11rb::errors::ReplyOrIdError;
use x11rb::protocol::render::{self, ConnectionExt as _, Glyphinfo, PictOp};
use x11rb::protocol::xproto::{ConnectionExt as _, CreateGCAux, Rectangle};
use x11rb::rust_connection::RustConnection;

type Res<T> = Result<T, ReplyOrIdError>;

struct Run {
    color: u32,
    x: i16,
    y: i16,
    start: usize,
    end: usize,
}

pub struct Draw {
    pub fonts: Fonts,
    win: u32,
    gc: u32,
    depth: u8,
    window_format: u32,
    a8: u32,
    pixmap: u32,
    picture: u32,
    pub w: i32,
    pub h: i32,
    glyphset: u32,
    uploaded: HashSet<u32>,
    solids: HashMap<u32, u32>,
    // Scratch space reused between frames.
    rects: Vec<(u32, Rectangle)>,
    runs: Vec<Run>,
    glyphs: Vec<u32>,
    last_cursor: Option<(usize, usize)>,
}

fn color(c: u32) -> render::Color {
    let ch = |s: u32| (c >> s & 255) as u16 * 257;
    render::Color { red: ch(16), green: ch(8), blue: ch(0), alpha: 0xffff }
}

/// a + (b - a) * t / 256 per channel.
fn mix(a: u32, b: u32, t: u32) -> u32 {
    let ch = |s: u32| ((a >> s & 255) * (256 - t) + (b >> s & 255) * t) / 256 << s;
    ch(16) | ch(8) | ch(0)
}

fn rect(x: i32, y: i32, w: i32, h: i32) -> Rectangle {
    Rectangle { x: x as i16, y: y as i16, width: w.max(0) as u16, height: h.max(0) as u16 }
}

impl Draw {
    pub fn new(
        conn: &RustConnection, fonts: Fonts, win: u32, visual: u32, depth: u8, w: i32, h: i32,
    ) -> Res<Draw> {
        let version = conn.render_query_version(0, 11)?;
        let formats = conn.render_query_pict_formats()?;
        version.reply()?;
        let formats = formats.reply()?;
        let window_format = formats
            .screens
            .iter()
            .flat_map(|s| &s.depths)
            .flat_map(|d| &d.visuals)
            .find(|v| v.visual == visual)
            .map_or(0, |v| v.format);
        let a8 = formats
            .formats
            .iter()
            .find(|f| f.depth == 8 && f.type_ == render::PictType::DIRECT && f.direct.alpha_mask == 255)
            .map_or(0, |f| f.id);
        let gc = conn.generate_id()?;
        conn.create_gc(gc, win, &CreateGCAux::new().graphics_exposures(0))?;
        let mut d = Draw {
            fonts,
            win,
            gc,
            depth,
            window_format,
            a8,
            pixmap: 0,
            picture: 0,
            w: 0,
            h: 0,
            glyphset: conn.generate_id()?,
            uploaded: HashSet::new(),
            solids: HashMap::new(),
            rects: Vec::new(),
            runs: Vec::new(),
            glyphs: Vec::new(),
            last_cursor: None,
        };
        conn.render_create_glyph_set(d.glyphset, a8)?;
        d.resize(conn, w, h)?;
        Ok(d)
    }

    /// New back buffer; its contents are undefined until the next full frame.
    pub fn resize(&mut self, conn: &RustConnection, w: i32, h: i32) -> Res<()> {
        if self.pixmap != 0 {
            conn.render_free_picture(self.picture)?;
            conn.free_pixmap(self.pixmap)?;
        }
        self.pixmap = conn.generate_id()?;
        self.picture = conn.generate_id()?;
        conn.create_pixmap(self.depth, self.pixmap, self.win, w as u16, h as u16)?;
        conn.render_create_picture(self.picture, self.pixmap, self.window_format, &Default::default())?;
        self.w = w;
        self.h = h;
        Ok(())
    }

    pub fn set_font_size(&mut self, conn: &RustConnection, size: f32) -> Res<()> {
        self.fonts.set_size(size);
        conn.render_free_glyph_set(self.glyphset)?;
        self.glyphset = conn.generate_id()?;
        conn.render_create_glyph_set(self.glyphset, self.a8)?;
        self.uploaded.clear();
        Ok(())
    }

    pub fn present(&self, conn: &RustConnection, y: i32, h: i32) -> Res<()> {
        conn.copy_area(self.pixmap, self.win, self.gc, 0, y as i16, 0, y as i16, self.w as u16, h as u16)?;
        Ok(())
    }

    /// Draw the dirty rows, or everything (tab bar and padding too) if `full`.
    pub fn frame(
        &mut self, conn: &RustConnection, cfg: &Config, t: &mut Term, bar: Option<(&[String], usize)>,
        bar_h: i32, focused: bool, full: bool,
    ) -> Res<()> {
        let (cw, ch) = (self.fonts.cw, self.fonts.ch);
        let (fg, bg) = if t.inverse { (cfg.bg, cfg.fg) } else { (cfg.fg, cfg.bg) };
        let top = bar_h + cfg.pad;

        let cursor = t.cursor();
        for y in [self.last_cursor, cursor].into_iter().flatten().map(|c| c.1) {
            if let Some(d) = t.dirty.get_mut(y) {
                *d = true;
            }
        }
        self.last_cursor = cursor;

        self.rects.clear();
        self.runs.clear();
        self.glyphs.clear();
        let mut overlay: Vec<(u32, Rectangle)> = Vec::new();

        if full {
            t.damage_all();
            self.fill(conn, bg, &[rect(0, 0, self.w, self.h)])?;
        }
        let sel = t.ordered_selection();
        let first_line = t.view_top();
        let (mut lo, mut hi) = (usize::MAX, 0);
        let mut clear = Vec::new();
        for y in 0..t.rows {
            if !t.dirty[y] {
                continue;
            }
            lo = lo.min(y);
            hi = y;
            let py = top + y as i32 * ch;
            clear.push(rect(0, py, self.w, ch));
            let abs = first_line + y;
            let line = t.line(abs);
            let mut open: Option<(usize, i32)> = None; // current run and the x it ends at
            for (x, &cell) in line.iter().enumerate().take(t.cols) {
                if cell.has(SPACER) {
                    continue;
                }
                let cells = if cell.has(WIDE) { 2 } else { 1 };
                let px = cfg.pad + x as i32 * cw;
                let resolve = |c: u32, default: u32| match c {
                    0 => default,
                    c if c & RGB != 0 => c & 0xffffff,
                    c => cfg.palette[(c & 255) as usize],
                };
                // Bold brightens the eight basic colors, as most terminals do.
                let bright = cell.has(BOLD) && (INDEXED..INDEXED + 8).contains(&cell.fg);
                let mut f = resolve(cell.fg + if bright { 8 } else { 0 }, fg);
                let mut b = resolve(cell.bg, bg);
                if cell.has(REVERSE) {
                    std::mem::swap(&mut f, &mut b);
                }
                if cell.has(DIM) {
                    f = mix(f, b, 100);
                }
                if sel.is_some_and(|(s, e)| (s..=e).contains(&(abs, x))) {
                    b = mix(bg, 0x5f87d7, 110);
                }
                if focused && cursor == Some((x, y)) && matches!(t.cursor_shape, 0..=2) {
                    f = b;
                    b = cfg.cursor;
                }
                if b != bg {
                    match self.rects.last_mut() {
                        Some((c, r)) if *c == b && r.y as i32 == py && r.x as i32 + r.width as i32 == px => {
                            r.width += (cw * cells) as u16
                        }
                        _ => self.rects.push((b, rect(px, py, cw * cells, ch))),
                    }
                }
                if cell.has(UNDER) {
                    overlay.push((f, rect(px, py + (self.fonts.ascent + 2).min(ch - 1), cw * cells, 1)));
                }
                if cell.has(STRIKE) {
                    overlay.push((f, rect(px, py + self.fonts.ascent * 2 / 3, cw * cells, 1)));
                }
                let c = cell.ch();
                if c == ' ' || cell.has(HIDDEN) {
                    open = None;
                    continue;
                }
                if lines_and_blocks(c, px, py, cw, ch, f, b, &mut overlay) {
                    open = None;
                    continue;
                }
                let style = cell.has(BOLD) as usize | (cell.has(ITALIC) as usize) << 1;
                let id = glyph(conn, &mut self.fonts, self.glyphset, &mut self.uploaded, c, style, cells)?;
                match open {
                    Some((r, end)) if end == px && self.runs[r].color == f => {}
                    _ => {
                        let start = self.glyphs.len();
                        self.runs.push(Run { color: f, x: px as i16, y: py as i16, start, end: start });
                    }
                }
                self.glyphs.push(id);
                let r = self.runs.len() - 1;
                self.runs[r].end = self.glyphs.len();
                open = Some((r, px + cw * cells));
            }
            // The cursor when it is not a filled block, or sits past a trimmed line's end.
            if let Some((cx, _)) = cursor.filter(|c| c.1 == y) {
                let px = cfg.pad + cx as i32 * cw;
                let mut add = |x, y, w, h| overlay.push((cfg.cursor, rect(x, y, w, h)));
                match (focused, t.cursor_shape) {
                    (false, _) => {
                        add(px, py, cw, 1);
                        add(px, py + ch - 1, cw, 1);
                        add(px, py, 1, ch);
                        add(px + cw - 1, py, 1, ch);
                    }
                    (_, 3 | 4) => add(px, py + ch - 2, cw, 2),
                    (_, 5 | 6) => add(px, py, 2, ch),
                    _ if cx >= line.len() => add(px, py, cw, ch),
                    _ => {}
                }
            }
        }
        if !full && !clear.is_empty() {
            self.fill(conn, bg, &clear)?;
        }
        t.dirty.fill(false);

        if let (true, Some((titles, active))) = (full, bar) {
            let tw = self.tab_width(titles.len());
            self.rects.push((mix(bg, fg, 28), rect(0, 0, self.w, bar_h)));
            for (i, title) in titles.iter().enumerate() {
                let x = i as i32 * tw;
                if i == active {
                    overlay.push((mix(bg, fg, 150), rect(x, 0, tw, 2)));
                }
                let f = if i == active { fg } else { mix(bg, fg, 140) };
                let room = ((tw / cw) - 2).max(0) as usize;
                let start = self.glyphs.len();
                for c in format!("{} {title}", i + 1).chars().take(room) {
                    let c = if unicode_width::UnicodeWidthChar::width(c) == Some(1) { c } else { '?' };
                    self.glyphs.push(glyph(conn, &mut self.fonts, self.glyphset, &mut self.uploaded, c, 0, 1)?);
                }
                self.runs.push(Run {
                    color: f,
                    x: (x + cw) as i16,
                    y: ((bar_h - ch) / 2 + 1) as i16,
                    start,
                    end: self.glyphs.len(),
                });
            }
        }

        let mut rects = std::mem::take(&mut self.rects);
        self.fill_groups(conn, &mut rects)?;
        self.rects = rects;
        self.text(conn)?;
        self.fill_groups(conn, &mut overlay)?;

        if full {
            self.present(conn, 0, self.h)?;
        } else if lo != usize::MAX {
            self.present(conn, top + lo as i32 * ch, (hi - lo + 1) as i32 * ch)?;
        }
        Ok(())
    }

    pub fn cursor_moved(&self, t: &Term) -> bool {
        self.last_cursor != t.cursor()
    }

    pub fn tab_width(&self, n: usize) -> i32 {
        (self.w / n.max(1) as i32).min(self.fonts.cw * 26).max(1)
    }

    fn fill(&self, conn: &RustConnection, c: u32, rects: &[Rectangle]) -> Res<()> {
        conn.render_fill_rectangles(PictOp::SRC, self.picture, color(c), rects)?;
        Ok(())
    }

    /// One request per color.
    fn fill_groups(&self, conn: &RustConnection, rects: &mut [(u32, Rectangle)]) -> Res<()> {
        rects.sort_by_key(|r| r.0);
        for g in rects.chunk_by(|a, b| a.0 == b.0) {
            let list: Vec<Rectangle> = g.iter().map(|r| r.1).collect();
            self.fill(conn, g[0].0, &list)?;
        }
        Ok(())
    }

    /// One request per color, however many glyphs.
    fn text(&mut self, conn: &RustConnection) -> Res<()> {
        self.runs.sort_by_key(|r| r.color);
        let mut cmds: Vec<u8> = Vec::new();
        for g in self.runs.chunk_by(|a, b| a.color == b.color) {
            cmds.clear();
            let (mut x, mut y) = (0i16, 0i16); // server's pen position
            for r in g {
                let (mut dx, mut dy) = (r.x.wrapping_sub(x), r.y.wrapping_sub(y));
                x = r.x;
                y = r.y;
                for part in self.glyphs[r.start..r.end].chunks(254) {
                    cmds.extend([part.len() as u8, 0, 0, 0]);
                    cmds.extend(dx.to_ne_bytes());
                    cmds.extend(dy.to_ne_bytes());
                    for &id in part {
                        cmds.extend(id.to_ne_bytes());
                        x = x.wrapping_add((self.fonts.cw << (id >> 23 & 1)) as i16);
                    }
                    (dx, dy) = (0, 0);
                }
            }
            if self.solids.len() > 512 {
                for (_, p) in self.solids.drain() {
                    conn.render_free_picture(p)?;
                }
            }
            let src = match self.solids.get(&g[0].color) {
                Some(&p) => p,
                None => {
                    let p = conn.generate_id()?;
                    conn.render_create_solid_fill(p, color(g[0].color))?;
                    self.solids.insert(g[0].color, p);
                    p
                }
            };
            conn.render_composite_glyphs32(PictOp::OVER, src, self.picture, 0u32, self.glyphset, 0, 0, &cmds)?;
        }
        Ok(())
    }
}

/// Glyph id for a character, uploading it to the server on first use.
/// Bits 21-22 of the id are the style and bit 23 says it is two cells wide.
fn glyph(
    conn: &RustConnection, fonts: &mut Fonts, set: u32, uploaded: &mut HashSet<u32>, c: char,
    style: usize, cells: i32,
) -> Res<u32> {
    let id = c as u32 | (style as u32) << 21 | (cells as u32 - 1) << 23;
    if uploaded.insert(id) {
        let mut info = Glyphinfo { width: 0, height: 0, x: 0, y: 0, x_off: (fonts.cw * cells) as i16, y_off: 0 };
        let bitmap = fonts.raster(c, style, cells);
        let mut data: &[u8] = &[];
        if let Some(b) = &bitmap {
            info = Glyphinfo { width: b.w as u16, height: b.h as u16, x: -b.x as i16, y: -b.y as i16, ..info };
            debug_assert_eq!(b.data.len(), b.stride * b.h);
            data = &b.data;
        }
        conn.render_add_glyphs(set, &[id], &[info], data)?;
    }
    Ok(id)
}

/// Line drawing and block characters as rectangles, so they join with no gaps.
#[allow(clippy::too_many_arguments)]
fn lines_and_blocks(
    c: char, x: i32, y: i32, w: i32, h: i32, f: u32, b: u32, out: &mut Vec<(u32, Rectangle)>,
) -> bool {
    let mut add = |x, y, w, h| out.push((f, rect(x, y, w, h)));
    // Arms: left 1, right 2, up 4, down 8.
    let (arms, t) = match c {
        '─' => (3, 1),
        '│' => (12, 1),
        '┌' => (10, 1),
        '┐' => (9, 1),
        '└' => (6, 1),
        '┘' => (5, 1),
        '├' => (14, 1),
        '┤' => (13, 1),
        '┬' => (11, 1),
        '┴' => (7, 1),
        '┼' => (15, 1),
        '━' => (3, 3),
        '┃' => (12, 3),
        '┏' => (10, 3),
        '┓' => (9, 3),
        '┗' => (6, 3),
        '┛' => (5, 3),
        '▀' => {
            add(x, y, w, h / 2);
            return true;
        }
        '▁'..='█' => {
            let n = (h * (c as i32 - 0x2580) + 4) / 8;
            add(x, y + h - n, w, n);
            return true;
        }
        '▉'..='▏' => {
            add(x, y, (w * (0x2590 - c as i32) + 4) / 8, h);
            return true;
        }
        '▐' => {
            add(x + w / 2, y, w - w / 2, h);
            return true;
        }
        '░' | '▒' | '▓' => {
            out.push((mix(b, f, 64 * (c as u32 - 0x2590)), rect(x, y, w, h)));
            return true;
        }
        '▖'..='▟' => {
            // Quadrants: upper left 1, upper right 2, lower left 4, lower right 8.
            let q = [4, 8, 1, 13, 9, 7, 11, 2, 6, 14][c as usize - 0x2596];
            let (hw, hh) = (w / 2, h / 2);
            for (bit, r) in [
                (1, (x, y, hw, hh)),
                (2, (x + hw, y, w - hw, hh)),
                (4, (x, y + hh, hw, h - hh)),
                (8, (x + hw, y + hh, w - hw, h - hh)),
            ] {
                if q & bit != 0 {
                    add(r.0, r.1, r.2, r.3);
                }
            }
            return true;
        }
        _ => return false,
    };
    let (mx, my) = (x + (w - t) / 2, y + (h - t) / 2);
    if arms & 1 != 0 {
        add(x, my, mx + t - x, t);
    }
    if arms & 2 != 0 {
        add(mx, my, x + w - mx, t);
    }
    if arms & 4 != 0 {
        add(mx, y, t, my + t - y);
    }
    if arms & 8 != 0 {
        add(mx, my, t, y + h - my);
    }
    true
}
