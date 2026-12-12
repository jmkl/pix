//! [`ArgbCanvas`]: a CPU pixel surface with **per-pixel alpha**, for windows opened with
//! [`WindowFlags::TRANSPARENT`](crate::WindowFlags::TRANSPARENT).
//!
//! * The pixels live in a 32-bit top-down DIB section, so they can be written directly
//!   ([`pixels_mut`](ArgbCanvas::pixels_mut) / [`row_mut`](ArgbCanvas::row_mut)) *and* handed to
//!   the window with [`Window::present`](crate::Window::present) (`UpdateLayeredWindow`).
//! * Pixel format: **premultiplied** `0xAARRGGBB` (`u32`), i.e. BGRA bytes in memory.
//! * It comes with a few anti-aliased primitives (rect, rounded rect, line, circle, text), and
//!   implements [`Painter`], so the [`ui`](crate::ui) toolkit can draw on a transparent window.
//!   Text is rasterised by GDI (greyscale AA) and used as a coverage mask.
//!
//! Hit testing: a layered window lets mouse input *through* pixels whose alpha is 0. If you want
//! the whole window to be clickable/draggable, make the background alpha 1 instead of 0, e.g.
//! `canvas.clear(HIT_TESTABLE_CLEAR)` (invisible: it darkens what is behind by 0.4 %).

use crate::sys::*;
use crate::ui::{Color, Painter};
use crate::{Rect, Vec2};
use core::ffi::c_void;
use core::mem::size_of;
use core::ptr::null_mut;
use std::io;

/// Fully transparent background that still receives mouse input (alpha = 1, premultiplied).
pub const HIT_TESTABLE_CLEAR: u32 = 0x0100_0000;

/// Straight (non-premultiplied) colour with alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rgba(pub u8, pub u8, pub u8, pub u8);

impl Rgba {
    pub const TRANSPARENT: Self = Self(0, 0, 0, 0);
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self(r, g, b, a)
    }
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self(r, g, b, 255)
    }
    pub const fn with_alpha(self, a: u8) -> Self {
        Self(self.0, self.1, self.2, a)
    }
    /// Premultiplied `0xAARRGGBB`.
    pub fn premultiplied(self) -> u32 {
        let a = self.3 as u32;
        a << 24
            | mul255(self.0 as u32, a) << 16
            | mul255(self.1 as u32, a) << 8
            | mul255(self.2 as u32, a)
    }
}

impl From<Color> for Rgba {
    fn from(c: Color) -> Self {
        Rgba(c.0, c.1, c.2, 255)
    }
}

/// `round(a * b / 255)` for `a, b` in `0..=255`.
#[inline]
fn mul255(a: u32, b: u32) -> u32 {
    let t = a * b + 128;
    (t + (t >> 8)) >> 8
}

/// Source-over of straight colour `(r, g, b)` with alpha `a` onto a premultiplied pixel.
#[inline]
fn blend_over(dst: &mut u32, r: u32, g: u32, b: u32, a: u32) {
    if a == 0 {
        return;
    }
    if a == 255 {
        *dst = 0xFF00_0000 | r << 16 | g << 8 | b;
        return;
    }
    let d = *dst;
    let ia = 255 - a;
    let oa = (a + mul255(d >> 24, ia)).min(255);
    let or = (mul255(r, a) + mul255((d >> 16) & 255, ia)).min(255);
    let og = (mul255(g, a) + mul255((d >> 8) & 255, ia)).min(255);
    let ob = (mul255(b, a) + mul255(d & 255, ia)).min(255);
    *dst = oa << 24 | or << 16 | og << 8 | ob;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct IRect {
    x0: i32,
    y0: i32,
    x1: i32,
    y1: i32,
}

impl IRect {
    fn intersect(self, o: IRect) -> IRect {
        IRect {
            x0: self.x0.max(o.x0),
            y0: self.y0.max(o.y0),
            x1: self.x1.min(o.x1),
            y1: self.y1.min(o.y1),
        }
    }
    fn is_empty(self) -> bool {
        self.x1 <= self.x0 || self.y1 <= self.y0
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// A premultiplied-BGRA surface backed by a DIB section. See the [module docs](self).
pub struct ArgbCanvas {
    /// Memory DC with the DIB selected; used by `UpdateLayeredWindow`.
    pub(crate) dc: HDC,
    bitmap: HBITMAP,
    stock_bitmap: HGDIOBJ,
    bits: *mut u32,
    /// Allocated size in pixels; the row stride equals `cap.0`.
    cap: (i32, i32),
    /// Backing-store size that is never shrunk below (see [`reserve`](Self::reserve)).
    min_cap: (i32, i32),
    /// Logical size (what is presented).
    pub(crate) size: (i32, i32),
    clips: Vec<IRect>,
    // text
    text_dc: HDC,
    font: HFONT,
    scale: f32,
    font_logical: f32,
    line_height: f32,
}

impl ArgbCanvas {
    /// New transparent canvas. `scale` is the DPI scale (DPI / 96) used for the text font.
    pub fn new(width: u32, height: u32, scale: f32) -> io::Result<Self> {
        let (dc, text_dc) = unsafe {
            (
                CreateCompatibleDC(null_mut()),
                CreateCompatibleDC(null_mut()),
            )
        };
        if dc.is_null() || text_dc.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut c = Self {
            dc,
            bitmap: null_mut(),
            stock_bitmap: null_mut(),
            bits: null_mut(),
            cap: (0, 0),
            min_cap: (0, 0),
            size: (0, 0),
            clips: Vec::new(),
            text_dc,
            font: null_mut(),
            scale: 0.0,
            font_logical: 15.0,
            line_height: 16.0,
        };
        c.alloc(width.max(1) as i32, height.max(1) as i32)?;
        c.size = (width.max(1) as i32, height.max(1) as i32);
        c.set_scale(scale);
        Ok(c)
    }

    fn alloc(&mut self, w: i32, h: i32) -> io::Result<()> {
        unsafe {
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = w;
            bmi.bmiHeader.biHeight = -h; // top-down
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;
            let mut bits: *mut c_void = null_mut();
            let bmp = CreateDIBSection(self.dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() || bits.is_null() {
                return Err(io::Error::last_os_error());
            }
            let prev = SelectObject(self.dc, bmp);
            if self.bitmap.is_null() {
                self.stock_bitmap = prev; // the DC's original 1x1 bitmap
            } else {
                DeleteObject(self.bitmap); // `prev` was our old bitmap, now deselected
            }
            self.bitmap = bmp;
            self.bits = bits as *mut u32;
            self.cap = (w, h);
        }
        Ok(())
    }

    /// Pre-allocates the backing store for up to `width` x `height` (e.g. the monitor size) and
    /// keeps it, so later [`resize`](Self::resize) calls up to that size never reallocate
    /// (a reallocation zeroes tens of MB, which shows as a hitch in animated resizes).
    pub fn reserve(&mut self, width: u32, height: u32) -> io::Result<()> {
        self.min_cap = (width.max(1) as i32, height.max(1) as i32);
        let (cw, ch) = (
            self.cap.0.max(self.min_cap.0),
            self.cap.1.max(self.min_cap.1),
        );
        if (cw, ch) != self.cap {
            self.alloc(cw, ch)?;
        }
        Ok(())
    }

    /// Sets the logical size. The backing store only grows (with some headroom) or shrinks when
    /// it is much too large, so resizing every frame (e.g. an animated zoom) is cheap.
    /// Contents are **not** preserved when the store is reallocated (it is zeroed = transparent).
    pub fn resize(&mut self, width: u32, height: u32) -> io::Result<()> {
        let (w, h) = (width.max(1) as i32, height.max(1) as i32);
        if self.size == (w, h) {
            return Ok(());
        }
        let need = (w.max(self.min_cap.0), h.max(self.min_cap.1));
        let fits = w <= self.cap.0 && h <= self.cap.1;
        let wasteful = (self.cap.0 as i64 * self.cap.1 as i64)
            > 4 * (need.0 as i64 * need.1 as i64)
            && self.cap.0 > 512;
        if !fits || wasteful {
            let (cw, ch) = if fits {
                need
            } else {
                (
                    need.0.max(self.cap.0 / 4 * 5).max(w + w / 8),
                    need.1.max(self.cap.1 / 4 * 5).max(h + h / 8),
                )
            };
            self.alloc(cw, ch)?;
        }
        self.size = (w, h);
        self.clips.clear();
        Ok(())
    }

    pub fn width(&self) -> u32 {
        self.size.0 as u32
    }
    pub fn height(&self) -> u32 {
        self.size.1 as u32
    }

    /// Distance between rows, in pixels (>= `width()`).
    pub fn stride(&self) -> usize {
        self.cap.0 as usize
    }

    /// The whole backing store (`stride() * allocated_height` pixels). Row `y` starts at
    /// `y * stride()`; only the first `width()` pixels of each of the first `height()` rows are shown.
    pub fn pixels_mut(&mut self) -> &mut [u32] {
        // SAFETY: `bits` points to `cap.0 * cap.1` u32s owned by the DIB section.
        unsafe {
            std::slice::from_raw_parts_mut(self.bits, self.cap.0 as usize * self.cap.1 as usize)
        }
    }

    /// Row `y` (exactly `width()` pixels). Panics if `y >= height()`.
    pub fn row_mut(&mut self, y: u32) -> &mut [u32] {
        assert!((y as i32) < self.size.1, "row out of range");
        let (stride, w) = (self.cap.0 as usize, self.size.0 as usize);
        let start = y as usize * stride;
        &mut self.pixels_mut()[start..start + w]
    }

    /// Fills the visible area with one premultiplied pixel value (0 = transparent,
    /// [`HIT_TESTABLE_CLEAR`] = transparent but clickable).
    pub fn clear(&mut self, premultiplied: u32) {
        let (w, h) = (self.size.0 as usize, self.size.1 as usize);
        let stride = self.cap.0 as usize;
        let px = self.pixels_mut();
        if stride == w {
            px[..w * h].fill(premultiplied);
        } else {
            for y in 0..h {
                px[y * stride..y * stride + w].fill(premultiplied);
            }
        }
    }

    // ---------------------------------------------------------------- clipping

    fn bounds(&self) -> IRect {
        IRect {
            x0: 0,
            y0: 0,
            x1: self.size.0,
            y1: self.size.1,
        }
    }

    fn clip(&self) -> IRect {
        self.clips.last().copied().unwrap_or_else(|| self.bounds())
    }

    /// Restricts drawing to `r` (intersected with the current clip) until [`pop_clip`](Self::pop_clip).
    pub fn push_clip(&mut self, r: Rect) {
        let c = IRect {
            x0: r.x0.round() as i32,
            y0: r.y0.round() as i32,
            x1: r.x1.round() as i32,
            y1: r.y1.round() as i32,
        };
        let c = self.clip().intersect(c);
        self.clips.push(c);
    }

    pub fn pop_clip(&mut self) {
        self.clips.pop();
    }

    // ---------------------------------------------------------------- primitives

    /// Runs `cov(x, y)` (coverage 0..=1 at the pixel centre) over the pixels of `bbox`.
    fn shade(&mut self, bbox: Rect, c: Rgba, cov: impl Fn(f32, f32) -> f32) {
        if c.3 == 0 {
            return;
        }
        let area = self.clip().intersect(IRect {
            x0: bbox.x0.floor() as i32,
            y0: bbox.y0.floor() as i32,
            x1: bbox.x1.ceil() as i32,
            y1: bbox.y1.ceil() as i32,
        });
        if area.is_empty() {
            return;
        }
        let (r, g, b, alpha) = (c.0 as u32, c.1 as u32, c.2 as u32, c.3 as u32);
        let stride = self.cap.0 as usize;
        let px = self.pixels_mut();
        for y in area.y0..area.y1 {
            let row = &mut px[y as usize * stride..];
            for x in area.x0..area.x1 {
                let k = cov(x as f32 + 0.5, y as f32 + 0.5);
                if k <= 0.0 {
                    continue;
                }
                let a = if k >= 1.0 {
                    alpha
                } else {
                    mul255(alpha, (k * 255.0 + 0.5) as u32)
                };
                blend_over(&mut row[x as usize], r, g, b, a);
            }
        }
    }

    /// Pixel-aligned filled rectangle (edges are rounded to whole pixels).
    pub fn fill_rect(&mut self, r: Rect, c: impl Into<Rgba>) {
        let c = c.into();
        let area = self.clip().intersect(IRect {
            x0: r.x0.round() as i32,
            y0: r.y0.round() as i32,
            x1: r.x1.round() as i32,
            y1: r.y1.round() as i32,
        });
        if area.is_empty() || c.3 == 0 {
            return;
        }
        let stride = self.cap.0 as usize;
        let (w, alpha) = ((area.x1 - area.x0) as usize, c.3 as u32);
        let solid = c.premultiplied();
        let px = self.pixels_mut();
        for y in area.y0..area.y1 {
            let start = y as usize * stride + area.x0 as usize;
            let row = &mut px[start..start + w];
            if alpha == 255 {
                row.fill(solid);
            } else {
                for p in row {
                    blend_over(p, c.0 as u32, c.1 as u32, c.2 as u32, alpha);
                }
            }
        }
    }

    /// 1 px outline just inside `r`.
    pub fn stroke_rect(&mut self, r: Rect, c: impl Into<Rgba>) {
        let c = c.into();
        let (x0, y0, x1, y1) = (r.x0.round(), r.y0.round(), r.x1.round(), r.y1.round());
        if x1 - x0 < 1.0 || y1 - y0 < 1.0 {
            return;
        }
        self.fill_rect(Rect::new(x0, y0, x1, y0 + 1.0), c);
        self.fill_rect(Rect::new(x0, y1 - 1.0, x1, y1), c);
        self.fill_rect(Rect::new(x0, y0 + 1.0, x0 + 1.0, y1 - 1.0), c);
        self.fill_rect(Rect::new(x1 - 1.0, y0 + 1.0, x1, y1 - 1.0), c);
    }

    /// Anti-aliased filled rounded rectangle.
    pub fn fill_round_rect(&mut self, r: Rect, radius: f32, c: impl Into<Rgba>) {
        let c = c.into();
        let (hx, hy) = ((r.x1 - r.x0) / 2.0, (r.y1 - r.y0) / 2.0);
        if hx <= 0.0 || hy <= 0.0 {
            return;
        }
        let rad = radius.clamp(0.0, hx.min(hy));
        let (cx, cy) = (r.x0 + hx, r.y0 + hy);
        let bbox = Rect::new(r.x0 - 1.0, r.y0 - 1.0, r.x1 + 1.0, r.y1 + 1.0);
        self.shade(bbox, c, move |px, py| {
            let qx = (px - cx).abs() - (hx - rad);
            let qy = (py - cy).abs() - (hy - rad);
            let d = qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rad;
            (0.5 - d).clamp(0.0, 1.0)
        });
    }

    /// Anti-aliased line segment with round caps and the given width (px).
    pub fn line(&mut self, a: Vec2, b: Vec2, width: f32, c: impl Into<Rgba>) {
        let c = c.into();
        let half = (width / 2.0).max(0.0);
        let pad = half + 1.0;
        let bbox = Rect::new(
            a.x.min(b.x) - pad,
            a.y.min(b.y) - pad,
            a.x.max(b.x) + pad,
            a.y.max(b.y) + pad,
        );
        let (bax, bay) = (b.x - a.x, b.y - a.y);
        let len2 = bax * bax + bay * bay;
        self.shade(bbox, c, move |px, py| {
            let (pax, pay) = (px - a.x, py - a.y);
            let h = if len2 > 0.0 {
                ((pax * bax + pay * bay) / len2).clamp(0.0, 1.0)
            } else {
                0.0
            };
            let d = (pax - bax * h).hypot(pay - bay * h);
            (half - d + 0.5).clamp(0.0, 1.0)
        });
    }

    /// Anti-aliased filled circle.
    pub fn fill_circle(&mut self, center: Vec2, radius: f32, c: impl Into<Rgba>) {
        let c = c.into();
        let bbox = Rect::new(
            center.x - radius - 1.0,
            center.y - radius - 1.0,
            center.x + radius + 1.0,
            center.y + radius + 1.0,
        );
        self.shade(bbox, c, move |px, py| {
            (radius - (px - center.x).hypot(py - center.y) + 0.5).clamp(0.0, 1.0)
        });
    }

    // ---------------------------------------------------------------- text

    /// DPI scale used for the font (`size * scale` physical px). Recreates the font when it changes.
    pub fn set_scale(&mut self, scale: f32) {
        self.scale = scale;
        self.rebuild_font();
    }

    /// Font size in *logical* px (default 15). Recreates the font when it changes.
    pub fn set_font_size(&mut self, logical_px: f32) {
        self.font_logical = logical_px;
        self.rebuild_font();
    }

    fn rebuild_font(&mut self) {
        let px = (self.font_logical * self.scale).round().max(1.0) as i32;
        unsafe {
            let face = wide("Segoe UI");
            let font = CreateFontW(
                -px,
                0,
                0,
                0,
                FW_NORMAL,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                OUT_DEFAULT_PRECIS,
                CLIP_DEFAULT_PRECIS,
                ANTIALIASED_QUALITY, // greyscale AA: the result is used as an alpha mask
                DEFAULT_PITCH | FF_DONTCARE,
                face.as_ptr(),
            );
            SelectObject(self.text_dc, font);
            if !self.font.is_null() {
                DeleteObject(self.font);
            }
            self.font = font;
        }
        self.line_height = self.measure("Ag").1 as f32;
    }

    fn measure(&self, text: &str) -> (i32, i32) {
        let w: Vec<u16> = text.encode_utf16().collect();
        let mut sz = SIZE::default();
        unsafe {
            GetTextExtentPoint32W(self.text_dc, w.as_ptr(), w.len() as i32, &mut sz);
        }
        (sz.cx, sz.cy)
    }

    /// Width and line height of `text` in the current font (height is also valid for "").
    pub fn text_size(&mut self, text: &str) -> Vec2 {
        if text.is_empty() {
            return Vec2::new(0.0, self.line_height);
        }
        let (w, h) = self.measure(text);
        Vec2::new(w as f32, h as f32)
    }

    /// Draws `text` (single line) with its top-left corner at `pos`.
    pub fn text(&mut self, pos: Vec2, text: &str, c: impl Into<Rgba>) {
        let c = c.into();
        if text.is_empty() || c.3 == 0 {
            return;
        }
        let (tw, th) = self.measure(text);
        let (tw, th) = (tw.max(1), th.max(1));
        let (ox, oy) = (pos.x.round() as i32, pos.y.round() as i32);
        let area = self.clip().intersect(IRect {
            x0: ox,
            y0: oy,
            x1: ox + tw,
            y1: oy + th,
        });
        if area.is_empty() {
            return;
        }

        // Rasterise white-on-black with GDI into a scratch DIB; its green channel is the coverage.
        let mask: Vec<u8> = unsafe {
            let mut bmi = BITMAPINFO::default();
            bmi.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
            bmi.bmiHeader.biWidth = tw;
            bmi.bmiHeader.biHeight = -th;
            bmi.bmiHeader.biPlanes = 1;
            bmi.bmiHeader.biBitCount = 32;
            bmi.bmiHeader.biCompression = BI_RGB;
            let mut bits: *mut c_void = null_mut();
            let bmp =
                CreateDIBSection(self.text_dc, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0);
            if bmp.is_null() || bits.is_null() {
                return;
            }
            let old = SelectObject(self.text_dc, bmp);
            SetBkMode(self.text_dc, TRANSPARENT);
            SetTextColor(self.text_dc, 0x00FF_FFFF);
            let w16: Vec<u16> = text.encode_utf16().collect();
            TextOutW(self.text_dc, 0, 0, w16.as_ptr(), w16.len() as i32);
            GdiFlush();
            let px = std::slice::from_raw_parts(bits as *const u32, (tw * th) as usize);
            let mask = px.iter().map(|p| ((p >> 8) & 0xFF) as u8).collect();
            SelectObject(self.text_dc, old);
            DeleteObject(bmp);
            mask
        };

        let stride = self.cap.0 as usize;
        let (r, g, b, alpha) = (c.0 as u32, c.1 as u32, c.2 as u32, c.3 as u32);
        let px = self.pixels_mut();
        for y in area.y0..area.y1 {
            let mrow = &mask[((y - oy) * tw) as usize..];
            let row = &mut px[y as usize * stride..];
            for x in area.x0..area.x1 {
                let cov = mrow[(x - ox) as usize] as u32;
                if cov != 0 {
                    blend_over(&mut row[x as usize], r, g, b, mul255(alpha, cov));
                }
            }
        }
    }
}

impl Drop for ArgbCanvas {
    fn drop(&mut self) {
        unsafe {
            if !self.stock_bitmap.is_null() {
                SelectObject(self.dc, self.stock_bitmap);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.font.is_null() {
                DeleteObject(self.font);
            }
            DeleteDC(self.dc);
            DeleteDC(self.text_dc);
        }
    }
}

/// Lets the [`ui`](crate::ui) toolkit draw straight onto a transparent window's canvas.
/// There is no `begin`/`end`: draw, then call [`Window::present`](crate::Window::present).
impl Painter for ArgbCanvas {
    fn scale(&self) -> f32 {
        self.scale
    }
    fn text_size(&mut self, text: &str) -> Vec2 {
        ArgbCanvas::text_size(self, text)
    }
    fn fill_rect(&mut self, r: Rect, c: Color) {
        ArgbCanvas::fill_rect(self, r, c)
    }
    fn stroke_rect(&mut self, r: Rect, c: Color) {
        ArgbCanvas::stroke_rect(self, r, c)
    }
    fn text(&mut self, pos: Vec2, text: &str, c: Color) {
        ArgbCanvas::text(self, pos, text, c)
    }
    fn push_clip(&mut self, r: Rect) {
        ArgbCanvas::push_clip(self, r)
    }
    fn pop_clip(&mut self) {
        ArgbCanvas::pop_clip(self)
    }
}
