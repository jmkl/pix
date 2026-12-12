//! [`Painter`] implementation on plain GDI (Segoe UI, back-buffered).
//!
//! Frame protocol: `set_scale` (optional) -> `begin(w, h)` -> draw -> `end()`.
//! Measuring (`text_size`) also works outside a frame.

use super::widgets::{Color, Painter};
use crate::sys::*;
use crate::{Rect, Vec2};
use core::ptr::null_mut;

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn to_rect(r: Rect) -> RECT {
    RECT {
        left: r.x0.round() as i32,
        top: r.y0.round() as i32,
        right: r.x1.round() as i32,
        bottom: r.y1.round() as i32,
    }
}

pub struct GdiPainter {
    window_dc: HDC,
    font: HFONT,
    scale: f32,
    line_height: f32,
    // Per-frame state (null outside begin/end).
    mem_dc: HDC,
    bitmap: HBITMAP,
    old_bitmap: HGDIOBJ,
    size: (i32, i32),
}

impl GdiPainter {
    /// `window_dc` must outlive the painter (e.g. [`crate::Window::hdc`]).
    pub fn new(window_dc: HDC, scale: f32) -> Self {
        let mut p = Self {
            window_dc,
            font: null_mut(),
            scale: 0.0,
            line_height: 16.0,
            mem_dc: null_mut(),
            bitmap: null_mut(),
            old_bitmap: null_mut(),
            size: (1, 1),
        };
        p.set_scale(scale);
        p
    }

    /// Recreates the font for a new DPI scale. Do not call between `begin` and `end`.
    pub fn set_scale(&mut self, scale: f32) {
        if !self.font.is_null() && (scale - self.scale).abs() < 1e-3 {
            return;
        }
        unsafe {
            if !self.font.is_null() {
                DeleteObject(self.font);
            }
            let face = wide("Segoe UI");
            self.font = CreateFontW(
                -((15.0 * scale).round() as i32),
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
                CLEARTYPE_QUALITY,
                DEFAULT_PITCH | FF_DONTCARE,
                face.as_ptr(),
            );
        }
        self.scale = scale;
        self.line_height = self.measure("Ag").y;
    }

    pub fn begin(&mut self, width: i32, height: i32) {
        let (w, h) = (width.max(1), height.max(1));
        unsafe {
            self.mem_dc = CreateCompatibleDC(self.window_dc);
            self.bitmap = CreateCompatibleBitmap(self.window_dc, w, h);
            self.old_bitmap = SelectObject(self.mem_dc, self.bitmap);
            SelectObject(self.mem_dc, self.font);
            SetBkMode(self.mem_dc, TRANSPARENT);
        }
        self.size = (w, h);
    }

    /// Blits the back buffer to the window and releases frame resources.
    pub fn end(&mut self) {
        if self.mem_dc.is_null() {
            return;
        }
        unsafe {
            BitBlt(
                self.window_dc,
                0,
                0,
                self.size.0,
                self.size.1,
                self.mem_dc,
                0,
                0,
                SRCCOPY,
            );
            SelectObject(self.mem_dc, self.old_bitmap);
            DeleteObject(self.bitmap);
            DeleteDC(self.mem_dc);
        }
        self.mem_dc = null_mut();
        self.bitmap = null_mut();
        self.old_bitmap = null_mut();
    }

    fn measure(&self, text: &str) -> Vec2 {
        let dc = if self.mem_dc.is_null() {
            self.window_dc
        } else {
            self.mem_dc
        };
        let w: Vec<u16> = text.encode_utf16().collect();
        let mut sz = SIZE::default();
        unsafe {
            let old = SelectObject(dc, self.font);
            GetTextExtentPoint32W(dc, w.as_ptr(), w.len() as i32, &mut sz);
            SelectObject(dc, old);
        }
        Vec2::new(sz.cx as f32, sz.cy as f32)
    }
}

impl Drop for GdiPainter {
    fn drop(&mut self) {
        self.end();
        if !self.font.is_null() {
            unsafe {
                DeleteObject(self.font);
            }
        }
    }
}

impl Painter for GdiPainter {
    fn scale(&self) -> f32 {
        self.scale
    }

    fn text_size(&mut self, text: &str) -> Vec2 {
        if text.is_empty() {
            return Vec2::new(0.0, self.line_height);
        }
        self.measure(text)
    }

    fn fill_rect(&mut self, r: Rect, c: Color) {
        if self.mem_dc.is_null() {
            return;
        }
        let rc = to_rect(r);
        unsafe {
            let b = CreateSolidBrush(c.colorref());
            FillRect(self.mem_dc, &rc, b);
            DeleteObject(b);
        }
    }

    fn stroke_rect(&mut self, r: Rect, c: Color) {
        if self.mem_dc.is_null() {
            return;
        }
        let rc = to_rect(r);
        unsafe {
            let b = CreateSolidBrush(c.colorref());
            FrameRect(self.mem_dc, &rc, b);
            DeleteObject(b);
        }
    }

    fn text(&mut self, pos: Vec2, text: &str, c: Color) {
        if self.mem_dc.is_null() || text.is_empty() {
            return;
        }
        let w: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            SetTextColor(self.mem_dc, c.colorref());
            TextOutW(
                self.mem_dc,
                pos.x.round() as i32,
                pos.y.round() as i32,
                w.as_ptr(),
                w.len() as i32,
            );
        }
    }

    fn push_clip(&mut self, r: Rect) {
        if self.mem_dc.is_null() {
            return;
        }
        let rc = to_rect(r);
        unsafe {
            SaveDC(self.mem_dc);
            IntersectClipRect(self.mem_dc, rc.left, rc.top, rc.right, rc.bottom);
        }
    }

    fn pop_clip(&mut self) {
        if self.mem_dc.is_null() {
            return;
        }
        unsafe {
            RestoreDC(self.mem_dc, -1);
        }
    }
}
