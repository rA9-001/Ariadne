//! A software canvas: shapes and icons are written into a bitmap, text comes from GDI.
//!
//! Creating a GPU device loads the graphics driver, which takes longer than everything else in a
//! launch put together and costs more memory than the rest of the program. A list of names does
//! not need one.

use crate::icons::section;
use windows::{
    Win32::{Foundation::*, Graphics::Gdi::*},
    core::{HSTRING, PCWSTR, w},
};

/// `0xAARRGGBB`, not premultiplied.
pub type Color = u32;

/// GDI's `0x00BBGGRR` form of a colour.
pub fn colorref(color: Color) -> COLORREF {
    COLORREF((color & 0xFF) << 16 | color & 0xFF00 | color >> 16 & 0xFF)
}

/// In pixels of the window. Right and bottom are not part of it.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub l: i32,
    pub t: i32,
    pub r: i32,
    pub b: i32,
}

impl Rect {
    pub const fn new(l: i32, t: i32, r: i32, b: i32) -> Self {
        Self { l, t, r, b }
    }
    pub const fn sized(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self::new(x, y, x + w, y + h)
    }
    pub fn w(&self) -> i32 {
        self.r - self.l
    }
    pub fn h(&self) -> i32 {
        self.b - self.t
    }
    pub fn is_empty(&self) -> bool {
        self.r <= self.l || self.b <= self.t
    }
    pub fn contains(&self, x: i32, y: i32) -> bool {
        x >= self.l && x < self.r && y >= self.t && y < self.b
    }
    pub fn inset(&self, x: i32, y: i32) -> Self {
        Self::new(self.l + x, self.t + y, self.r - x, self.b - y)
    }
    pub fn and(&self, other: Self) -> Self {
        Self::new(
            self.l.max(other.l),
            self.t.max(other.t),
            self.r.min(other.r),
            self.b.min(other.b),
        )
    }
    /// A box of this size in the middle.
    pub fn middle(&self, w: i32, h: i32) -> Self {
        Self::sized(
            self.l + (self.w() - w) / 2,
            self.t + (self.h() - h) / 2,
            w,
            h,
        )
    }

    // Each cuts a strip off this rectangle and returns it.
    pub fn cut_left(&mut self, w: i32) -> Self {
        let strip = Self {
            r: (self.l + w).min(self.r),
            ..*self
        };
        self.l = strip.r;
        strip
    }
    pub fn cut_right(&mut self, w: i32) -> Self {
        let strip = Self {
            l: (self.r - w).max(self.l),
            ..*self
        };
        self.r = strip.l;
        strip
    }
    pub fn cut_top(&mut self, h: i32) -> Self {
        let strip = Self {
            b: (self.t + h).min(self.b),
            ..*self
        };
        self.t = strip.b;
        strip
    }
    pub fn cut_bottom(&mut self, h: i32) -> Self {
        let strip = Self {
            t: (self.b - h).max(self.t),
            ..*self
        };
        self.b = strip.t;
        strip
    }

    fn native(&self) -> RECT {
        RECT {
            left: self.l,
            top: self.t,
            right: self.r,
            bottom: self.b,
        }
    }
}

fn mul(a: u32, b: u32) -> u32 {
    let t = a * b + 128;
    (t + (t >> 8)) >> 8
}

/// Mixes a colour into a pixel of the window, which is always opaque.
fn blend(pixel: &mut u32, color: Color, alpha: u32) {
    if alpha == 255 {
        *pixel = color;
    } else if alpha > 0 {
        let mix = |shift: u32| {
            let (old, new) = (*pixel >> shift & 0xFF, color >> shift & 0xFF);
            (mul(new, alpha) + mul(old, 255 - alpha)).min(255) << shift
        };
        *pixel = mix(16) | mix(8) | mix(0);
    }
}

/// Premultiplied pixels, first line on top.
#[derive(Clone)]
pub struct Image {
    pub width: i32,
    pub height: i32,
    pub pixels: Vec<u32>,
}

impl Image {
    /// Makes it smaller, if it is larger than a square of this size.
    pub fn fit(self, size: i32) -> Self {
        let largest = self.width.max(self.height);
        if largest <= size {
            return self;
        }
        let scaled = |length: i32| (length * size / largest).max(1);
        let (width, height) = (scaled(self.width), scaled(self.height));
        let mut pixels = Vec::with_capacity((width * height) as usize);
        // Every new pixel is the average of the old ones it covers.
        let range = |i: i32, old: i32, new: i32| {
            let start = i * old / new;
            start..((i + 1) * old / new).max(start + 1)
        };
        for y in 0..height {
            for x in 0..width {
                let (mut sums, mut count) = ([0u32; 4], 0);
                for row in range(y, self.height, height) {
                    for column in range(x, self.width, width) {
                        let pixel = self.pixels[(row * self.width + column) as usize];
                        for (i, sum) in sums.iter_mut().enumerate() {
                            *sum += pixel >> (i * 8) & 0xFF;
                        }
                        count += 1;
                    }
                }
                let channel = |i: usize| ((sums[i] + count / 2) / count) << (i * 8);
                pixels.push(channel(0) | channel(1) | channel(2) | channel(3));
            }
        }
        Self {
            width,
            height,
            pixels,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Font {
    Body,
    Strong,
    Small,
    /// Signs instead of letters.
    Icon,
    /// The same, for the buttons of the window.
    SmallIcon,
}

const FONTS: [(Font, i32, i32); 5] = [
    (Font::Body, 13, 400),
    (Font::Strong, 13, 600),
    (Font::Small, 12, 400),
    (Font::Icon, 15, 400),
    (Font::SmallIcon, 10, 400),
];

#[derive(Clone, Copy, PartialEq)]
pub enum Align {
    Left,
    Centre,
    Right,
}

/// Lines of the window that are drawn at once. A strip of this height fits into the cache of the
/// processor and needs 1 MB on a Full HD display, where the whole window would need 8.
const STRIP: i32 = 128;

pub struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    bits: *mut u32,
    /// The part of the window that is in the bitmap right now.
    strip: Rect,
    /// Nothing is drawn outside of this.
    clip: Rect,
    fonts: [(HFONT, i32); FONTS.len()],
    selected: Option<Font>,
    /// GDI collects what it is asked for. Before anybody else touches the pixels, it has to finish.
    pending: bool,
}

impl Canvas {
    pub fn new(dpi: u32) -> Self {
        let dc = unsafe { CreateCompatibleDC(None) };
        unsafe { SetBkMode(dc, TRANSPARENT) };
        let mut canvas = Self {
            dc,
            bitmap: HBITMAP::default(),
            bits: std::ptr::null_mut(),
            strip: Rect::default(),
            clip: Rect::default(),
            fonts: Default::default(),
            selected: None,
            pending: false,
        };
        canvas.scale(dpi);
        canvas
    }

    /// Makes the fonts for a display.
    pub fn scale(&mut self, dpi: u32) {
        let icons = icon_face(self.dc);
        for (font, size, weight) in FONTS {
            let is_icon = matches!(font, Font::Icon | Font::SmallIcon);
            let face = if is_icon { icons } else { w!("Segoe UI") };
            // Signs have no fine lines worth coloured edges.
            let quality = if is_icon {
                ANTIALIASED_QUALITY
            } else {
                CLEARTYPE_QUALITY
            };
            let pixels = (size * dpi as i32 + 48) / 96;
            let handle = create_font(pixels, weight, face, quality);
            let slot = &mut self.fonts[font as usize];
            let mut metrics = TEXTMETRICW::default();
            unsafe {
                SelectObject(self.dc, handle.into());
                let _ = GetTextMetricsW(self.dc, &mut metrics);
                let _ = DeleteObject(slot.0.into());
            }
            *slot = (handle, metrics.tmHeight);
        }
        self.selected = None;
    }

    pub fn handle(&self, font: Font) -> HFONT {
        self.fonts[font as usize].0
    }

    pub fn line(&self, font: Font) -> i32 {
        self.fonts[font as usize].1
    }

    /// Draws `area` of the window by calling `draw` for one strip after the other.
    pub fn paint(&mut self, target: HDC, width: i32, area: Rect, mut draw: impl FnMut(&mut Self)) {
        let mut top = area.t;
        while top < area.b {
            self.begin(
                width,
                Rect {
                    t: top,
                    b: (top + STRIP).min(area.b),
                    ..area
                },
            );
            draw(self);
            self.settle();
            let Rect { l, t, .. } = self.strip.and(area);
            let (w, h) = (area.r - l, self.strip.and(area).h());
            let _ = unsafe { BitBlt(target, l, t, w, h, Some(self.dc), l, t, SRCCOPY) };
            top += STRIP;
        }
    }

    fn begin(&mut self, width: i32, area: Rect) {
        if width != self.strip.w() {
            unsafe {
                let (bitmap, bits) = section(width.max(1), STRIP);
                SelectObject(self.dc, bitmap.into());
                let _ = DeleteObject(self.bitmap.into());
                (self.bitmap, self.bits) = (bitmap, bits);
            }
        }
        self.strip = Rect::sized(0, area.t, width, STRIP);
        // Everything is drawn in the coordinates of the window.
        let _ = unsafe { SetViewportOrgEx(self.dc, 0, -area.t, None) };
        self.clip = area.and(self.strip);
    }

    /// Runs `draw` with nothing outside of `area` being drawn.
    pub fn within(&mut self, area: Rect, draw: impl FnOnce(&mut Self)) {
        let before = self.clip;
        self.clip = before.and(area);
        draw(self);
        self.clip = before;
    }

    /// Whether anything of `area` is drawn at the moment.
    pub fn sees(&self, area: Rect) -> bool {
        !area.and(self.clip).is_empty()
    }

    fn settle(&mut self) {
        if self.pending {
            let _ = unsafe { GdiFlush() };
            self.pending = false;
        }
    }

    /// The pixels of one line, from `l` to `r`. Both have to be within the bitmap.
    fn row(&mut self, y: i32, l: i32, r: i32) -> &mut [u32] {
        let strip = self.strip;
        debug_assert!(y >= strip.t && y < strip.b && l >= 0 && l <= r && r <= strip.r);
        let start = ((y - strip.t) * strip.r + l) as usize;
        unsafe { std::slice::from_raw_parts_mut(self.bits.add(start), (r - l) as usize) }
    }

    pub fn fill(&mut self, area: Rect, color: Color) {
        self.settle();
        let area = area.and(self.clip);
        if area.is_empty() {
            return;
        }
        for y in area.t..area.b {
            let row = self.row(y, area.l, area.r);
            match color >> 24 {
                255 => row.fill(color),
                alpha => row.iter_mut().for_each(|pixel| blend(pixel, color, alpha)),
            }
        }
    }

    /// A filled box with round corners.
    pub fn round(&mut self, area: Rect, radius: i32, color: Color) {
        self.shape(area, radius, color, None);
    }

    /// The edge of a box with round corners.
    pub fn outline(&mut self, area: Rect, radius: i32, thickness: i32, color: Color) {
        self.shape(area, radius, color, Some(thickness as f32));
    }

    fn shape(&mut self, area: Rect, radius: i32, color: Color, edge: Option<f32>) {
        self.settle();
        let seen = area.and(self.clip);
        if seen.is_empty() {
            return;
        }
        let radius = radius.min(area.w() / 2).min(area.h() / 2).max(0);
        let r = radius as f32;
        let alpha = color >> 24;
        // How much of a pixel the shape covers, from how far it is inside of the edge.
        let coverage = |x: i32, y: i32| {
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let dx = (area.l as f32 + r - px)
                .max(px - (area.r as f32 - r))
                .max(0.0);
            let dy = (area.t as f32 + r - py)
                .max(py - (area.b as f32 - r))
                .max(0.0);
            let inside = if dx > 0.0 && dy > 0.0 {
                r - (dx * dx + dy * dy).sqrt()
            } else {
                let x = (px - area.l as f32).min(area.r as f32 - px);
                x.min(py - area.t as f32).min(area.b as f32 - py)
            };
            let outer = (inside + 0.5).clamp(0.0, 1.0);
            let inner = edge.map_or(0.0, |edge| (inside - edge + 0.5).clamp(0.0, 1.0));
            ((outer - inner) * 255.0) as u32
        };
        let side = radius.max(edge.map_or(0, |edge| edge as i32 + 1));
        for y in seen.t..seen.b {
            let straight = y >= area.t + side && y < area.b - side;
            // Between the corners, a line is one colour, or nothing at all.
            let from = (area.l + side).clamp(seen.l, seen.r);
            let to = (area.r - side).clamp(from, seen.r);
            let middle = if from < to { coverage(from, y) } else { 0 };
            let row = self.row(y, seen.l, seen.r);
            for (x, pixel) in (seen.l..seen.r).zip(row.iter_mut()) {
                if x < from || x >= to {
                    let covered = if straight && radius > 0 && edge.is_none() {
                        255
                    } else {
                        coverage(x, y)
                    };
                    blend(pixel, color, mul(covered, alpha));
                }
            }
            let (from, to) = ((from - seen.l) as usize, (to - seen.l) as usize);
            match mul(middle, alpha) {
                0 => {}
                255 => row[from..to].fill(color),
                mixed => row[from..to]
                    .iter_mut()
                    .for_each(|pixel| blend(pixel, color, mixed)),
            }
        }
    }

    /// `opacity` is 255 for the image as it is.
    pub fn image(&mut self, image: &Image, x: i32, y: i32, opacity: u32) {
        self.settle();
        let seen = Rect::sized(x, y, image.width, image.height).and(self.clip);
        if seen.is_empty() {
            return;
        }
        for line in seen.t..seen.b {
            let start = ((line - y) * image.width + seen.l - x) as usize;
            let source = &image.pixels[start..][..seen.w() as usize];
            for (pixel, &new) in self.row(line, seen.l, seen.r).iter_mut().zip(source) {
                let alpha = mul(new >> 24, opacity);
                if alpha == 255 {
                    *pixel = new;
                } else if alpha > 0 {
                    let mix = |shift: u32| {
                        let old = mul(*pixel >> shift & 0xFF, 255 - alpha);
                        (mul(new >> shift & 0xFF, opacity) + old).min(255) << shift
                    };
                    *pixel = mix(16) | mix(8) | mix(0);
                }
            }
        }
    }

    fn select(&mut self, font: Font) {
        if self.selected != Some(font) {
            unsafe { SelectObject(self.dc, self.fonts[font as usize].0.into()) };
            self.selected = Some(font);
        }
    }

    pub fn measure(&mut self, font: Font, text: &[u16]) -> i32 {
        self.select(font);
        let mut size = SIZE::default();
        let _ = unsafe { GetTextExtentPoint32W(self.dc, text, &mut size) };
        size.cx
    }

    /// One line in the vertical middle of `area`, cut with "…" if it is too long. Returns where
    /// the text ends.
    pub fn text(
        &mut self,
        font: Font,
        text: &[u16],
        area: Rect,
        color: Color,
        align: Align,
    ) -> i32 {
        let seen = area.and(self.clip);
        if text.is_empty() || seen.is_empty() {
            return area.l;
        }
        self.select(font);
        let (mut fits, mut size) = (0, SIZE::default());
        let start = PCWSTR(text.as_ptr());
        // Longer texts than that are not shown anyway, and GDI takes 8192 characters at most.
        let length = text.len().min(4096) as i32;
        let _ = unsafe {
            let room = area.w();
            GetTextExtentExPointW(
                self.dc,
                start,
                length,
                room,
                Some(&mut fits),
                None,
                &mut size,
            )
        };
        let cut;
        let mut text = &text[..length as usize];
        if size.cx > area.w() {
            const DOTS: u16 = 0x2026;
            let dots = self.measure(font, &[DOTS]);
            let room = (area.w() - dots).max(0);
            let _ = unsafe {
                GetTextExtentExPointW(
                    self.dc,
                    start,
                    length,
                    room,
                    Some(&mut fits),
                    None,
                    &mut size,
                )
            };
            let mut keep = fits.max(0) as usize;
            // Never half a character.
            if keep > 0 && (0xD800..0xDC00).contains(&text[keep - 1]) {
                keep -= 1;
            }
            cut = text[..keep]
                .iter()
                .copied()
                .chain([DOTS])
                .collect::<Vec<_>>();
            text = &cut;
            size.cx = self.measure(font, text);
        }
        let x = match align {
            Align::Left => area.l,
            Align::Centre => area.l + (area.w() - size.cx) / 2,
            Align::Right => area.r - size.cx,
        };
        let y = area.t + (area.h() - self.line(font)) / 2;
        self.put(text, x, y, seen, color);
        x + size.cx
    }

    fn put(&mut self, text: &[u16], x: i32, y: i32, seen: Rect, color: Color) {
        unsafe {
            SetTextColor(self.dc, colorref(color));
            let (start, length) = (PCWSTR(text.as_ptr()), text.len() as u32);
            let clip = seen.native();
            let _ = ExtTextOutW(self.dc, x, y, ETO_CLIPPED, Some(&clip), start, length, None);
        }
        self.pending = true;
    }

    /// A sign from the icon font, in the middle of `area`.
    pub fn glyph(&mut self, font: Font, glyph: u16, area: Rect, color: Color) {
        self.text(font, &[glyph], area, color, Align::Centre);
    }

    #[cfg(test)]
    pub fn pixel(&mut self, x: i32, y: i32) -> u32 {
        self.settle();
        self.row(y, x, x + 1)[0] & 0xFF_FFFF
    }
}

fn create_font(pixels: i32, weight: i32, face: PCWSTR, quality: FONT_QUALITY) -> HFONT {
    unsafe {
        CreateFontW(
            -pixels,
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            quality,
            0,
            face,
        )
    }
}

/// Windows 11 has a newer set of signs. Both use the same numbers.
fn icon_face(dc: HDC) -> PCWSTR {
    const NEW: PCWSTR = w!("Segoe Fluent Icons");
    unsafe {
        let font = create_font(16, 400, NEW, DEFAULT_QUALITY);
        let old = SelectObject(dc, font.into());
        // If there is no such font, Windows takes another one without a word.
        let mut face = [0u16; 32];
        let length = GetTextFaceW(dc, Some(&mut face)).max(1) as usize - 1;
        SelectObject(dc, old);
        let _ = DeleteObject(font.into());
        let found = HSTRING::from_wide(&face[..length]) == HSTRING::from_wide(NEW.as_wide());
        if found { NEW } else { w!("Segoe MDL2 Assets") }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const RED: Color = 0xFFFF_0000;

    fn canvas() -> Canvas {
        let mut canvas = Canvas::new(96);
        canvas.begin(100, Rect::new(0, 0, 100, 100));
        canvas.fill(Rect::new(0, 0, 100, 100), 0xFF00_0000);
        canvas
    }

    #[test]
    fn a_box_has_round_corners_and_full_edges() {
        let mut canvas = canvas();
        canvas.round(Rect::new(10, 10, 60, 40), 8, RED);
        assert_eq!(canvas.pixel(10, 10), 0);
        assert_eq!(canvas.pixel(59, 39), 0);
        for (x, y) in [(10, 25), (59, 25), (35, 10), (35, 39), (35, 25)] {
            assert_eq!(canvas.pixel(x, y), 0xFF_0000, "{x} {y}");
        }
        assert_eq!(canvas.pixel(9, 25), 0);
        assert_eq!(canvas.pixel(60, 25), 0);
    }

    #[test]
    fn an_outline_is_empty_inside() {
        let mut canvas = canvas();
        canvas.outline(Rect::new(10, 10, 60, 40), 6, 1, RED);
        assert_eq!(canvas.pixel(35, 10), 0xFF_0000);
        assert_eq!(canvas.pixel(10, 25), 0xFF_0000);
        assert_eq!(canvas.pixel(59, 25), 0xFF_0000);
        assert_eq!(canvas.pixel(35, 25), 0);
        assert_eq!(canvas.pixel(12, 25), 0);
    }

    #[test]
    fn nothing_is_drawn_outside_of_the_clip_or_the_canvas() {
        let mut canvas = canvas();
        canvas.within(Rect::new(20, 20, 50, 50), |canvas| {
            canvas.round(Rect::new(-40, -40, 300, 300), 9, RED);
            let picture = Image {
                width: 90,
                height: 90,
                pixels: vec![0xFF00_FF00; 8100],
            };
            canvas.image(&picture, 40, -20, 255);
            let text: Vec<u16> = "MMMMMMMM".encode_utf16().collect();
            let area = Rect::new(-30, 0, 200, 100);
            canvas.text(Font::Strong, &text, area, 0xFFFF_FFFF, Align::Left);
        });
        assert_eq!(canvas.pixel(19, 30), 0);
        assert_eq!(canvas.pixel(50, 30), 0);
        assert_eq!(canvas.pixel(30, 19), 0);
        assert_eq!(canvas.pixel(21, 21), 0xFF_0000);
        assert_eq!(canvas.pixel(45, 21), 0x00_FF00);
    }

    #[test]
    fn long_text_ends_where_its_place_ends() {
        let mut canvas = canvas();
        let text: Vec<u16> = "a very long name for such a small place 🧵🧵"
            .encode_utf16()
            .collect();
        for width in 0..100 {
            let end = canvas.text(
                Font::Body,
                &text,
                Rect::sized(0, 0, width, 20),
                RED,
                Align::Left,
            );
            assert!(end <= width.max(12), "{end} of {width}");
        }
    }

    #[test]
    fn a_smaller_image_keeps_its_shape_and_colour() {
        let image = Image {
            width: 200,
            height: 100,
            pixels: vec![0x8040_2010; 20_000],
        }
        .fit(50);
        assert_eq!((image.width, image.height), (50, 25));
        assert!(image.pixels.iter().all(|&pixel| pixel == 0x8040_2010));
    }
}
