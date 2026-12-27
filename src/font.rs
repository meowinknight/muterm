//! Glyph rasterizing from memory-mapped font files.

use ab_glyph::{Font, FontRef, GlyphId, PxScale, ScaleFont};
use std::os::fd::AsRawFd;

const FALLBACK: [&str; 7] = [
    "/usr/share/fonts/dejavu/DejaVuSansMono.ttf",
    "/usr/share/fonts/dejavu/DejaVuSans.ttf",
    "/usr/share/fonts/noto/NotoSansMono-Regular.ttf",
    "/usr/share/fonts/noto/NotoSansSymbols2-Regular.ttf",
    "/usr/share/fonts/noto/NotoSansMath-Regular.ttf",
    "/usr/share/fonts/noto-cjk/NotoSansCJK-Regular.ttc",
    "/usr/share/fonts/liberation-fonts/LiberationMono-Regular.ttf",
];

/// Mapped, not read: only the pages behind glyphs we draw get loaded, and those are
/// shared page cache. Fonts live as long as the process, so they are never unmapped.
fn open(path: &str) -> Option<FontRef<'static>> {
    let f = std::fs::File::open(path).ok()?;
    let len = f.metadata().ok()?.len() as usize;
    // SAFETY: private read-only mapping of a regular file.
    let data: &'static [u8] = unsafe {
        let p = libc::mmap(std::ptr::null_mut(), len, libc::PROT_READ, libc::MAP_PRIVATE, f.as_raw_fd(), 0);
        if p == libc::MAP_FAILED {
            return None;
        }
        std::slice::from_raw_parts(p.cast(), len)
    };
    FontRef::try_from_slice(data).ok()
}

pub struct Bitmap {
    pub x: i32, // offset from the cell's top left corner
    pub y: i32,
    pub w: usize,
    pub h: usize,
    pub stride: usize, // rows are padded to 4 bytes, as XRender wants
    pub data: Vec<u8>,
}

pub struct Fonts {
    path: String,
    regular: FontRef<'static>,
    styles: [Option<Option<FontRef<'static>>>; 3], // bold, italic, bold italic; opened on use
    fallback: Option<Vec<FontRef<'static>>>,
    size: f32,
    pub cw: i32,
    pub ch: i32,
    pub ascent: i32,
}

/// ab_glyph scales by ascent+descent; convert from the usual pixels per em.
fn scale(f: &FontRef, px: f32) -> PxScale {
    PxScale::from(px * f.height_unscaled() / f.units_per_em().unwrap_or(1000.0))
}

impl Fonts {
    pub fn new(path: &str, size: f32) -> Option<Fonts> {
        let regular = open(path)?;
        let mut f = Fonts {
            path: path.to_string(),
            regular,
            styles: [None, None, None],
            fallback: None,
            size,
            cw: 0,
            ch: 0,
            ascent: 0,
        };
        f.set_size(size);
        Some(f)
    }

    pub fn set_size(&mut self, size: f32) {
        self.size = size;
        let s = self.regular.as_scaled(scale(&self.regular, size));
        self.cw = (s.h_advance(s.glyph_id('M')).round() as i32).max(1);
        self.ascent = s.ascent().round() as i32;
        self.ch = (self.ascent - s.descent().round() as i32 + s.line_gap().round() as i32).max(1);
    }

    pub fn size(&self) -> f32 {
        self.size
    }

    /// Find the styled sibling of the font file by the usual naming conventions.
    fn open_style(&self, i: usize) -> Option<FontRef<'static>> {
        let (stem, ext) = self.path.rsplit_once('.')?;
        let stem = stem.strip_suffix("-Regular").unwrap_or(stem);
        let names: &[&str] = [&["Bold"][..], &["Italic", "Oblique"], &["BoldItalic", "BoldOblique"]][i];
        names.iter().find_map(|n| open(&format!("{stem}-{n}.{ext}")))
    }

    /// `style`: bit 0 bold, bit 1 italic. `cells`: 1 or 2.
    pub fn raster(&mut self, c: char, style: usize, cells: i32) -> Option<Bitmap> {
        if style > 0 && self.styles[style - 1].is_none() {
            self.styles[style - 1] = Some(self.open_style(style - 1));
        }
        let styled = if style > 0 { self.styles[style - 1].as_ref()?.as_ref() } else { None };
        let mut font = styled.unwrap_or(&self.regular);
        let mut id = font.glyph_id(c);
        if id == GlyphId(0) {
            let all = self.fallback.get_or_insert_with(|| FALLBACK.iter().filter_map(|p| open(p)).collect());
            if let Some(f) = std::iter::once(&self.regular).chain(all.iter()).find(|f| f.glyph_id(c) != GlyphId(0)) {
                font = f;
                id = f.glyph_id(c);
            }
        }
        let mut px = scale(font, self.size);
        // Shrink fallback glyphs that are too wide for their cells.
        let (adv, room) = (font.as_scaled(px).h_advance(id), (self.cw * cells) as f32);
        if adv > room + 1.0 {
            px = PxScale::from(px.y * room / adv);
        }
        let glyph = id.with_scale_and_position(px, ab_glyph::point(0.0, self.ascent as f32));
        let outline = font.outline_glyph(glyph)?;
        let b = outline.px_bounds();
        let (w, h) = (b.width() as usize, b.height() as usize);
        let stride = w.next_multiple_of(4);
        let mut data = vec![0; stride * h];
        outline.draw(|x, y, cov| {
            if let Some(p) = data.get_mut(y as usize * stride + x as usize) {
                *p = (cov * 255.0 + 0.5) as u8;
            }
        });
        Some(Bitmap { x: b.min.x as i32, y: b.min.y as i32, w, h, stride, data })
    }
}
