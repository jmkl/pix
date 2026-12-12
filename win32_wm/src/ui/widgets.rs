//! Widgets and the backend-agnostic [`Painter`] they draw with.

use crate::{Key, Modifiers, Rect, Vec2};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Color(pub u8, pub u8, pub u8);

impl Color {
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self(r, g, b)
    }
    /// GDI `COLORREF` (0x00BBGGRR).
    pub const fn colorref(self) -> u32 {
        self.0 as u32 | (self.1 as u32) << 8 | (self.2 as u32) << 16
    }
}

pub mod theme {
    use super::Color;
    pub const BG: Color = Color::rgb(30, 32, 38);
    pub const TEXT: Color = Color::rgb(230, 232, 238);
    pub const MUTED: Color = Color::rgb(130, 136, 148);
    pub const ACCENT: Color = Color::rgb(90, 150, 255);
    pub const BORDER: Color = Color::rgb(80, 86, 100);
    pub const BUTTON: Color = Color::rgb(58, 63, 76);
    pub const BUTTON_HOVER: Color = Color::rgb(72, 78, 94);
    pub const BUTTON_DOWN: Color = Color::rgb(44, 48, 60);
    pub const INPUT_BG: Color = Color::rgb(22, 24, 29);
    pub const SELECTION: Color = Color::rgb(55, 90, 150);
}

/// Drawing backend. Coordinates are physical pixels.
pub trait Painter {
    /// Physical pixels per logical pixel (DPI / 96).
    fn scale(&self) -> f32;
    /// Size of `text` in the UI font (height is the line height, also for empty text).
    fn text_size(&mut self, text: &str) -> Vec2;
    fn fill_rect(&mut self, r: Rect, c: Color);
    /// 1px outline just inside `r`.
    fn stroke_rect(&mut self, r: Rect, c: Color);
    /// Draws `text` with its top-left at `pos`.
    fn text(&mut self, pos: Vec2, text: &str, c: Color);
    fn push_clip(&mut self, r: Rect);
    fn pop_clip(&mut self);
}

/// Clipboard access for text editing (implemented for [`crate::WindowManager`]).
pub trait Clipboard {
    fn clipboard_get(&self) -> Option<String>;
    fn clipboard_set(&self, text: &str);
}

impl Clipboard for crate::WindowManager {
    fn clipboard_get(&self) -> Option<String> {
        crate::WindowManager::clipboard_text(self)
    }
    fn clipboard_set(&self, text: &str) {
        let _ = crate::WindowManager::set_clipboard_text(self, text);
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct WidgetState {
    pub hovered: bool,
    /// Has mouse capture (mouse button went down on it and is still held).
    pub pressed: bool,
    pub focused: bool,
}

////////////////////////////////
// Label

pub struct Label {
    pub text: String,
    pub color: Color,
}

impl Label {
    pub fn measure(&self, p: &mut dyn Painter) -> Vec2 {
        p.text_size(&self.text)
    }
    pub fn paint(&self, p: &mut dyn Painter, r: Rect) {
        p.push_clip(r);
        p.text(r.pos(), &self.text, self.color);
        p.pop_clip();
    }
}

////////////////////////////////
// Button

pub struct Button {
    pub label: String,
}

impl Button {
    pub fn measure(&self, p: &mut dyn Painter) -> Vec2 {
        let s = p.scale();
        let t = p.text_size(&self.label);
        Vec2::new(t.x + 2.0 * 14.0 * s, t.y + 2.0 * 7.0 * s)
    }

    pub fn paint(&self, p: &mut dyn Painter, r: Rect, st: WidgetState) {
        let bg = if st.pressed && st.hovered {
            theme::BUTTON_DOWN
        } else if st.hovered {
            theme::BUTTON_HOVER
        } else {
            theme::BUTTON
        };
        p.fill_rect(r, bg);
        p.stroke_rect(
            r,
            if st.focused {
                theme::ACCENT
            } else {
                theme::BORDER
            },
        );
        let t = p.text_size(&self.label);
        let size = r.size();
        p.push_clip(r);
        p.text(
            Vec2::new(r.x0 + (size.x - t.x) / 2.0, r.y0 + (size.y - t.y) / 2.0),
            &self.label,
            theme::TEXT,
        );
        p.pop_clip();
    }
}

////////////////////////////////
// TextBox

pub(crate) const PAD_X: f32 = 8.0;
const PAD_Y: f32 = 6.0;

#[derive(Clone, Copy, Debug, Default)]
pub struct KeyOutcome {
    pub handled: bool,
    pub changed: bool,
    pub submitted: bool,
}

/// Single-line text input: caret, selection (shift+arrows, mouse drag, Ctrl+A),
/// Backspace/Delete/Home/End, and Ctrl+C/X/V. Cursor positions are byte offsets on char boundaries.
pub struct TextBox {
    pub text: String,
    pub placeholder: String,
    cursor: usize,
    anchor: usize,
    scroll: f32,
}

impl TextBox {
    pub fn new(text: &str, placeholder: &str) -> Self {
        Self {
            text: text.to_string(),
            placeholder: placeholder.to_string(),
            cursor: text.len(),
            anchor: text.len(),
            scroll: 0.0,
        }
    }

    pub fn set_text(&mut self, text: &str) {
        self.text = text.to_string();
        self.cursor = self.text.len();
        self.anchor = self.cursor;
        self.scroll = 0.0;
    }

    pub fn selection(&self) -> Option<(usize, usize)> {
        if self.cursor == self.anchor {
            None
        } else {
            Some((self.cursor.min(self.anchor), self.cursor.max(self.anchor)))
        }
    }

    pub fn measure(&self, p: &mut dyn Painter) -> Vec2 {
        let s = p.scale();
        Vec2::new(160.0 * s, p.text_size("").y + 2.0 * PAD_Y * s)
    }

    fn prev(&self, i: usize) -> usize {
        self.text[..i]
            .char_indices()
            .next_back()
            .map_or(0, |(j, _)| j)
    }

    fn next(&self, i: usize) -> usize {
        self.text[i..]
            .chars()
            .next()
            .map_or(i, |c| i + c.len_utf8())
    }

    pub(crate) fn move_to(&mut self, i: usize, extend: bool) {
        self.cursor = i.min(self.text.len());
        if !extend {
            self.anchor = self.cursor;
        }
    }

    fn delete_selection(&mut self) -> bool {
        if let Some((a, b)) = self.selection() {
            self.text.replace_range(a..b, "");
            self.cursor = a;
            self.anchor = a;
            true
        } else {
            false
        }
    }

    fn insert(&mut self, s: &str) {
        self.delete_selection();
        self.text.insert_str(self.cursor, s);
        self.cursor += s.len();
        self.anchor = self.cursor;
    }

    /// Typed character. Returns whether the text changed.
    pub fn on_text(&mut self, c: char) -> bool {
        if c.is_control() {
            return false;
        }
        let mut buf = [0u8; 4];
        self.insert(c.encode_utf8(&mut buf));
        true
    }

    pub fn on_key(&mut self, key: Key, mods: Modifiers, clip: &dyn Clipboard) -> KeyOutcome {
        let ctrl = mods.contains(Modifiers::CTRL);
        let shift = mods.contains(Modifiers::SHIFT);
        let mut out = KeyOutcome {
            handled: true,
            ..KeyOutcome::default()
        };
        match key {
            Key::Left => {
                let to = match self.selection() {
                    Some((a, _)) if !shift => a,
                    _ => self.prev(self.cursor),
                };
                self.move_to(to, shift);
            }
            Key::Right => {
                let to = match self.selection() {
                    Some((_, b)) if !shift => b,
                    _ => self.next(self.cursor),
                };
                self.move_to(to, shift);
            }
            Key::Home => self.move_to(0, shift),
            Key::End => self.move_to(self.text.len(), shift),
            Key::Backspace => {
                if !self.delete_selection() && self.cursor > 0 {
                    let p = self.prev(self.cursor);
                    self.text.replace_range(p..self.cursor, "");
                    self.cursor = p;
                    self.anchor = p;
                }
                out.changed = true;
            }
            Key::Delete => {
                if !self.delete_selection() && self.cursor < self.text.len() {
                    let n = self.next(self.cursor);
                    self.text.replace_range(self.cursor..n, "");
                }
                out.changed = true;
            }
            Key::A if ctrl => {
                self.anchor = 0;
                self.cursor = self.text.len();
            }
            Key::C if ctrl => {
                if let Some((a, b)) = self.selection() {
                    clip.clipboard_set(&self.text[a..b]);
                }
            }
            Key::X if ctrl => {
                if let Some((a, b)) = self.selection() {
                    clip.clipboard_set(&self.text[a..b]);
                    self.delete_selection();
                    out.changed = true;
                }
            }
            Key::V if ctrl => {
                if let Some(t) = clip.clipboard_get() {
                    let t: String = t
                        .chars()
                        .map(|c| if c.is_control() { ' ' } else { c })
                        .collect();
                    self.insert(&t);
                    out.changed = true;
                }
            }
            Key::Return => out.submitted = true,
            _ => out.handled = false,
        }
        out
    }

    /// Byte index nearest to `x`, measured from the start of the text (scroll not applied).
    pub(crate) fn index_at(&self, p: &mut dyn Painter, x: f32) -> usize {
        let mut best = 0;
        let mut best_dist = f32::MAX;
        let mut check = |i: usize, p: &mut dyn Painter| {
            let d = (p.text_size(&self.text[..i]).x - x).abs();
            if d < best_dist {
                best_dist = d;
                best = i;
            }
        };
        for (i, _) in self.text.char_indices() {
            check(i, p);
        }
        check(self.text.len(), p);
        best
    }

    /// Index for a window-space x coordinate, given the widget's rect.
    pub(crate) fn index_from_x(&self, p: &mut dyn Painter, rect: Rect, x: f32) -> usize {
        let s = p.scale();
        self.index_at(p, x - (rect.x0 + PAD_X * s) + self.scroll)
    }

    /// Scrolls horizontally so the caret stays inside `inner_w`.
    pub(crate) fn ensure_visible(&mut self, p: &mut dyn Painter, inner_w: f32) {
        let w = inner_w.max(0.0);
        let cx = p.text_size(&self.text[..self.cursor]).x;
        if cx - self.scroll > w {
            self.scroll = cx - w;
        }
        if cx - self.scroll < 0.0 {
            self.scroll = cx;
        }
        let total = p.text_size(&self.text).x;
        self.scroll = self.scroll.clamp(0.0, (total - w).max(0.0));
    }

    pub fn paint(&self, p: &mut dyn Painter, r: Rect, st: WidgetState) {
        let s = p.scale();
        p.fill_rect(r, theme::INPUT_BG);
        p.stroke_rect(
            r,
            if st.focused {
                theme::ACCENT
            } else {
                theme::BORDER
            },
        );

        let lh = p.text_size("").y;
        let ox = r.x0 + PAD_X * s - self.scroll;
        let ty = r.y0 + (r.size().y - lh) / 2.0;

        p.push_clip(Rect::new(r.x0 + 1.0, r.y0 + 1.0, r.x1 - 1.0, r.y1 - 1.0));
        if let Some((a, b)) = self.selection() {
            let xa = ox + p.text_size(&self.text[..a]).x;
            let xb = ox + p.text_size(&self.text[..b]).x;
            p.fill_rect(Rect::new(xa, ty, xb, ty + lh), theme::SELECTION);
        }
        if self.text.is_empty() {
            p.text(Vec2::new(ox, ty), &self.placeholder, theme::MUTED);
        } else {
            p.text(Vec2::new(ox, ty), &self.text, theme::TEXT);
        }
        if st.focused {
            let cx = ox + p.text_size(&self.text[..self.cursor]).x;
            p.fill_rect(Rect::new(cx, ty, cx + s.max(1.0), ty + lh), theme::TEXT);
        }
        p.pop_clip();
    }
}

////////////////////////////////
// Widget

pub enum Widget {
    Label(Label),
    Button(Button),
    TextBox(TextBox),
}

impl Widget {
    pub fn focusable(&self) -> bool {
        !matches!(self, Widget::Label(_))
    }

    pub fn measure(&self, p: &mut dyn Painter) -> Vec2 {
        match self {
            Widget::Label(w) => w.measure(p),
            Widget::Button(w) => w.measure(p),
            Widget::TextBox(w) => w.measure(p),
        }
    }

    pub fn paint(&self, p: &mut dyn Painter, r: Rect, st: WidgetState) {
        match self {
            Widget::Label(w) => w.paint(p, r),
            Widget::Button(w) => w.paint(p, r, st),
            Widget::TextBox(w) => w.paint(p, r, st),
        }
    }
}
