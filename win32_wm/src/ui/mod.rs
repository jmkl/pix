//! Tiny retained-mode UI: a flex-layout tree of widgets (label, button, text box),
//! driven by [`crate::Event`]s and drawn through a [`Painter`].
//!
//! Typical loop:
//! 1. build the tree once (`Ui::new`, then `container` / `label` / `button` / `textbox`);
//! 2. in the window's paint callback: `painter.begin(..)`, `ui.layout(..)`, `ui.paint(..)`, `painter.end()`;
//! 3. in the event loop: `ui.handle_event(..)` for every event, react to the returned
//!    [`UiEvent`]s, and `window.request_redraw()` when `ui.take_dirty()` is true.

mod gdi;
mod layout;
mod widgets;

pub use gdi::GdiPainter;
pub use layout::{Align, Direction, Edges, Justify, NodeId, Size, Style, Tree};
pub use widgets::{
    theme, Button, Clipboard, Color, KeyOutcome, Label, Painter, TextBox, Widget, WidgetState,
};

use crate::{Event, EventKind, Key, Modifiers, Rect, Vec2};
use widgets::PAD_X;

/// Things the application usually wants to react to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UiEvent {
    /// A button was clicked (mouse release over it, or Space/Enter while focused).
    Clicked(NodeId),
    /// A text box's content changed.
    TextChanged(NodeId),
    /// Enter was pressed in a text box.
    Submitted(NodeId),
}

pub struct Ui {
    tree: Tree,
    /// Parallel to the tree's nodes (index = `NodeId::index()`).
    widgets: Vec<Option<Widget>>,
    hover: Option<NodeId>,
    captured: Option<NodeId>,
    focus: Option<NodeId>,
    drag_select: bool,
    dirty: bool,
}

impl Ui {
    pub fn new(root_style: Style) -> Self {
        Self {
            tree: Tree::new(root_style),
            widgets: vec![None],
            hover: None,
            captured: None,
            focus: None,
            drag_select: false,
            dirty: true,
        }
    }

    pub fn root(&self) -> NodeId {
        self.tree.root()
    }

    pub fn tree(&self) -> &Tree {
        &self.tree
    }

    /// Mutable access to styles (e.g. to change `flex_grow` at runtime). Call
    /// [`mark_dirty`](Self::mark_dirty) afterwards.
    pub fn tree_mut(&mut self) -> &mut Tree {
        &mut self.tree
    }

    fn add_node(&mut self, parent: NodeId, style: Style, w: Option<Widget>) -> NodeId {
        let id = self.tree.add(parent, style);
        self.widgets.push(w);
        debug_assert_eq!(self.widgets.len(), self.tree.len());
        self.dirty = true;
        id
    }

    /// A plain flex container.
    pub fn container(&mut self, parent: NodeId, style: Style) -> NodeId {
        self.add_node(parent, style, None)
    }

    pub fn label(&mut self, parent: NodeId, style: Style, text: &str) -> NodeId {
        let w = Widget::Label(Label {
            text: text.to_string(),
            color: theme::TEXT,
        });
        self.add_node(parent, style, Some(w))
    }

    pub fn button(&mut self, parent: NodeId, style: Style, label: &str) -> NodeId {
        let w = Widget::Button(Button {
            label: label.to_string(),
        });
        self.add_node(parent, style, Some(w))
    }

    pub fn textbox(&mut self, parent: NodeId, style: Style, placeholder: &str) -> NodeId {
        let w = Widget::TextBox(TextBox::new("", placeholder));
        self.add_node(parent, style, Some(w))
    }

    /// Text of a label, button or text box.
    pub fn text(&self, id: NodeId) -> Option<&str> {
        match self.widgets.get(id.index())?.as_ref()? {
            Widget::Label(l) => Some(&l.text),
            Widget::Button(b) => Some(&b.label),
            Widget::TextBox(t) => Some(&t.text),
        }
    }

    pub fn set_text(&mut self, id: NodeId, text: &str) {
        match self.widgets.get_mut(id.index()).and_then(|w| w.as_mut()) {
            Some(Widget::Label(l)) => l.text = text.to_string(),
            Some(Widget::Button(b)) => b.label = text.to_string(),
            Some(Widget::TextBox(t)) => t.set_text(text),
            None => return,
        }
        self.dirty = true;
    }

    pub fn focused(&self) -> Option<NodeId> {
        self.focus
    }

    pub fn set_focus(&mut self, id: Option<NodeId>) {
        self.focus = id;
        self.dirty = true;
    }

    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Returns (and clears) whether anything visible changed since the last call.
    pub fn take_dirty(&mut self) -> bool {
        std::mem::replace(&mut self.dirty, false)
    }

    /// Border-box rect from the last layout.
    pub fn rect(&self, id: NodeId) -> Rect {
        self.tree.rect(id)
    }

    //- layout / paint

    /// Measures widgets and runs flex layout for a client area of `size` (physical px).
    pub fn layout(&mut self, p: &mut dyn Painter, size: Vec2) {
        let scale = p.scale();
        for i in 0..self.widgets.len() {
            if let Some(w) = &self.widgets[i] {
                let v = w.measure(p);
                self.tree.set_intrinsic(NodeId(i), v);
            }
        }
        self.tree.compute(size, scale);
    }

    pub fn paint(&self, p: &mut dyn Painter) {
        self.paint_node(p, self.tree.root());
    }

    fn paint_node(&self, p: &mut dyn Painter, id: NodeId) {
        if let Some(w) = &self.widgets[id.index()] {
            let st = WidgetState {
                hovered: self.hover == Some(id),
                pressed: self.captured == Some(id),
                focused: self.focus == Some(id),
            };
            w.paint(p, self.tree.rect(id), st);
        }
        for &c in self.tree.children(id) {
            self.paint_node(p, c);
        }
    }

    //- input

    /// Topmost focusable widget (button / text box) at `pos`.
    pub fn hit_test(&self, pos: Vec2) -> Option<NodeId> {
        self.hit(self.tree.root(), pos)
    }

    fn hit(&self, id: NodeId, pos: Vec2) -> Option<NodeId> {
        for &c in self.tree.children(id).iter().rev() {
            if let Some(h) = self.hit(c, pos) {
                return Some(h);
            }
        }
        match &self.widgets[id.index()] {
            Some(w) if w.focusable() && self.tree.rect(id).contains(pos) => Some(id),
            _ => None,
        }
    }

    fn is_textbox(&self, id: NodeId) -> bool {
        matches!(self.widgets[id.index()], Some(Widget::TextBox(_)))
    }

    fn textbox_pointer(&mut self, p: &mut dyn Painter, id: NodeId, x: f32, extend: bool) {
        let rect = self.tree.rect(id);
        let s = p.scale();
        if let Some(Widget::TextBox(tb)) = &mut self.widgets[id.index()] {
            let idx = tb.index_from_x(p, rect, x);
            tb.move_to(idx, extend);
            tb.ensure_visible(p, rect.size().x - 2.0 * PAD_X * s);
            self.dirty = true;
        }
    }

    fn collect_focusable(&self, id: NodeId, out: &mut Vec<NodeId>) {
        if matches!(&self.widgets[id.index()], Some(w) if w.focusable()) {
            out.push(id);
        }
        for &c in self.tree.children(id) {
            self.collect_focusable(c, out);
        }
    }

    fn cycle_focus(&mut self, back: bool) {
        let mut order = Vec::new();
        self.collect_focusable(self.tree.root(), &mut order);
        if order.is_empty() {
            return;
        }
        let n = order.len();
        let cur = self.focus.and_then(|f| order.iter().position(|&x| x == f));
        let next = match (cur, back) {
            (None, false) => 0,
            (None, true) => n - 1,
            (Some(i), false) => (i + 1) % n,
            (Some(i), true) => (i + n - 1) % n,
        };
        self.focus = Some(order[next]);
        self.dirty = true;
    }

    fn on_key(
        &mut self,
        p: &mut dyn Painter,
        clip: &dyn Clipboard,
        mods: Modifiers,
        key: Key,
        out: &mut Vec<UiEvent>,
    ) {
        if key == Key::Tab {
            self.cycle_focus(mods.contains(Modifiers::SHIFT));
            return;
        }
        let Some(id) = self.focus else {
            return;
        };
        let rect = self.tree.rect(id);
        let s = p.scale();
        match &mut self.widgets[id.index()] {
            Some(Widget::Button(_)) => {
                if matches!(key, Key::Space | Key::Return) {
                    out.push(UiEvent::Clicked(id));
                    self.dirty = true;
                }
            }
            Some(Widget::TextBox(tb)) => {
                let r = tb.on_key(key, mods, clip);
                if r.changed {
                    out.push(UiEvent::TextChanged(id));
                }
                if r.submitted {
                    out.push(UiEvent::Submitted(id));
                }
                if r.handled {
                    tb.ensure_visible(p, rect.size().x - 2.0 * PAD_X * s);
                    self.dirty = true;
                }
            }
            _ => {}
        }
    }

    /// Feeds one window event into the UI. Layout must have run at least once (it does on
    /// every paint). Returns the UI-level events it produced.
    pub fn handle_event(
        &mut self,
        p: &mut dyn Painter,
        clip: &dyn Clipboard,
        ev: &Event,
    ) -> Vec<UiEvent> {
        let mut out = Vec::new();
        let shift = ev.modifiers.contains(Modifiers::SHIFT);
        match &ev.kind {
            EventKind::MouseMove { pos } => {
                let h = self.hit_test(*pos);
                if h != self.hover {
                    self.hover = h;
                    self.dirty = true;
                }
                if self.drag_select {
                    if let Some(id) = self.captured {
                        self.textbox_pointer(p, id, pos.x, true);
                    }
                }
            }
            EventKind::Press(k) if k.key == Key::LeftMouseButton => {
                let hit = self.hit_test(k.pos);
                self.focus = hit;
                self.captured = hit;
                self.dirty = true;
                if let Some(id) = hit {
                    if self.is_textbox(id) {
                        self.textbox_pointer(p, id, k.pos.x, shift);
                        self.drag_select = true;
                    }
                }
            }
            EventKind::Release(k) if k.key == Key::LeftMouseButton => {
                self.drag_select = false;
                if let Some(id) = self.captured.take() {
                    self.dirty = true;
                    let over = self.hit_test(k.pos) == Some(id);
                    if over && matches!(self.widgets[id.index()], Some(Widget::Button(_))) {
                        out.push(UiEvent::Clicked(id));
                    }
                }
            }
            EventKind::Press(k) => {
                self.on_key(p, clip, ev.modifiers, k.key, &mut out);
            }
            EventKind::Text(c) => {
                if let Some(id) = self.focus {
                    let rect = self.tree.rect(id);
                    let s = p.scale();
                    if let Some(Widget::TextBox(tb)) = &mut self.widgets[id.index()] {
                        if tb.on_text(*c) {
                            tb.ensure_visible(p, rect.size().x - 2.0 * PAD_X * s);
                            out.push(UiEvent::TextChanged(id));
                            self.dirty = true;
                        }
                    }
                }
            }
            EventKind::MouseLeave => {
                if self.hover.take().is_some() {
                    self.dirty = true;
                }
            }
            EventKind::WindowLoseFocus => {
                self.captured = None;
                self.drag_select = false;
                self.dirty = true;
            }
            _ => {}
        }
        out
    }
}
