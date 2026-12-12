//! A small single-line flexbox: direction, justify, align, gap, padding, margin,
//! fixed sizes and grow/shrink. No wrapping, no min/max sizes, no percentages.
//!
//! All style lengths are in *logical* pixels; [`Tree::compute`] multiplies them by `scale`.
//! Leaf nodes get their content size from [`Tree::set_intrinsic`] (physical pixels).

use crate::{Rect, Vec2};

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct NodeId(pub(crate) usize);

impl NodeId {
    pub fn index(self) -> usize {
        self.0
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edges {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}

impl Edges {
    pub const ZERO: Edges = Edges {
        left: 0.0,
        top: 0.0,
        right: 0.0,
        bottom: 0.0,
    };
    pub const fn all(v: f32) -> Self {
        Self {
            left: v,
            top: v,
            right: v,
            bottom: v,
        }
    }
    /// `x` on left/right, `y` on top/bottom.
    pub const fn xy(x: f32, y: f32) -> Self {
        Self {
            left: x,
            top: y,
            right: x,
            bottom: y,
        }
    }
    pub fn horiz(&self) -> f32 {
        self.left + self.right
    }
    pub fn vert(&self) -> f32 {
        self.top + self.bottom
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Direction {
    #[default]
    Row,
    Column,
}

/// Distribution of leftover main-axis space (when nothing grows).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Justify {
    #[default]
    Start,
    Center,
    End,
    SpaceBetween,
}

/// Cross-axis alignment. `Stretch` only stretches children whose cross size is `Auto`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Align {
    Start,
    Center,
    End,
    #[default]
    Stretch,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Size {
    /// Content size (leaf: intrinsic, container: sum/max of children) plus padding.
    #[default]
    Auto,
    /// Fixed border-box size, logical px.
    Px(f32),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Style {
    pub direction: Direction,
    pub justify: Justify,
    pub align_items: Align,
    pub align_self: Option<Align>,
    pub gap: f32,
    pub padding: Edges,
    pub margin: Edges,
    pub width: Size,
    pub height: Size,
    pub flex_grow: f32,
    pub flex_shrink: f32,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            direction: Direction::Row,
            justify: Justify::Start,
            align_items: Align::Stretch,
            align_self: None,
            gap: 0.0,
            padding: Edges::ZERO,
            margin: Edges::ZERO,
            width: Size::Auto,
            height: Size::Auto,
            flex_grow: 0.0,
            flex_shrink: 1.0,
        }
    }
}

impl Style {
    pub fn row() -> Self {
        Self::default()
    }
    pub fn column() -> Self {
        Self {
            direction: Direction::Column,
            ..Self::default()
        }
    }
    pub fn justify(mut self, j: Justify) -> Self {
        self.justify = j;
        self
    }
    /// `align-items`.
    pub fn align(mut self, a: Align) -> Self {
        self.align_items = a;
        self
    }
    pub fn align_self(mut self, a: Align) -> Self {
        self.align_self = Some(a);
        self
    }
    pub fn gap(mut self, g: f32) -> Self {
        self.gap = g;
        self
    }
    pub fn padding(mut self, e: Edges) -> Self {
        self.padding = e;
        self
    }
    pub fn margin(mut self, e: Edges) -> Self {
        self.margin = e;
        self
    }
    pub fn width(mut self, px: f32) -> Self {
        self.width = Size::Px(px);
        self
    }
    pub fn height(mut self, px: f32) -> Self {
        self.height = Size::Px(px);
        self
    }
    pub fn grow(mut self, g: f32) -> Self {
        self.flex_grow = g;
        self
    }
    pub fn shrink(mut self, s: f32) -> Self {
        self.flex_shrink = s;
        self
    }
}

struct Node {
    style: Style,
    children: Vec<NodeId>,
    /// Content size of a leaf, physical px (excludes padding).
    intrinsic: Vec2,
    /// Border-box rect from the last `compute`, in root coordinates.
    rect: Rect,
}

impl Node {
    fn new(style: Style) -> Self {
        Self {
            style,
            children: Vec::new(),
            intrinsic: Vec2::default(),
            rect: Rect::default(),
        }
    }
}

pub struct Tree {
    nodes: Vec<Node>,
}

fn split(v: Vec2, row: bool) -> (f32, f32) {
    if row {
        (v.x, v.y)
    } else {
        (v.y, v.x)
    }
}

/// (main_start, main_end, cross_start, cross_end)
fn split_edges(e: &Edges, row: bool) -> (f32, f32, f32, f32) {
    if row {
        (e.left, e.right, e.top, e.bottom)
    } else {
        (e.top, e.bottom, e.left, e.right)
    }
}

struct Item {
    id: NodeId,
    style: Style,
    basis: f32,
    cross_pref: f32,
    /// Scaled margins: (main_start, main_end, cross_start, cross_end).
    m: (f32, f32, f32, f32),
}

impl Tree {
    pub fn new(root_style: Style) -> Self {
        Self {
            nodes: vec![Node::new(root_style)],
        }
    }

    pub fn root(&self) -> NodeId {
        NodeId(0)
    }

    pub fn add(&mut self, parent: NodeId, style: Style) -> NodeId {
        let id = NodeId(self.nodes.len());
        self.nodes.push(Node::new(style));
        self.nodes[parent.0].children.push(id);
        id
    }

    pub fn len(&self) -> usize {
        self.nodes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    pub fn children(&self, id: NodeId) -> &[NodeId] {
        &self.nodes[id.0].children
    }

    pub fn style(&self, id: NodeId) -> &Style {
        &self.nodes[id.0].style
    }

    pub fn style_mut(&mut self, id: NodeId) -> &mut Style {
        &mut self.nodes[id.0].style
    }

    pub fn set_intrinsic(&mut self, id: NodeId, size: Vec2) {
        self.nodes[id.0].intrinsic = size;
    }

    /// Border-box rect from the last [`compute`](Self::compute).
    pub fn rect(&self, id: NodeId) -> Rect {
        self.nodes[id.0].rect
    }

    /// Lays out the whole tree; the root fills `available`.
    pub fn compute(&mut self, available: Vec2, scale: f32) {
        self.layout_node(
            NodeId(0),
            Rect::new(0.0, 0.0, available.x, available.y),
            scale,
        );
    }

    /// Preferred border-box size of a node.
    fn preferred(&self, id: NodeId, s: f32) -> Vec2 {
        let n = &self.nodes[id.0];
        let row = n.style.direction == Direction::Row;
        let content = if n.children.is_empty() {
            n.intrinsic
        } else {
            let gap = n.style.gap * s;
            let (mut main, mut cross) = (0.0f32, 0.0f32);
            for (i, &c) in n.children.iter().enumerate() {
                let p = self.preferred(c, s);
                let m = &self.nodes[c.0].style.margin;
                let outer = Vec2::new(p.x + m.horiz() * s, p.y + m.vert() * s);
                let (cm, cc) = split(outer, row);
                main += cm;
                if i > 0 {
                    main += gap;
                }
                cross = cross.max(cc);
            }
            if row {
                Vec2::new(main, cross)
            } else {
                Vec2::new(cross, main)
            }
        };
        let w = match n.style.width {
            Size::Px(v) => v * s,
            Size::Auto => content.x + n.style.padding.horiz() * s,
        };
        let h = match n.style.height {
            Size::Px(v) => v * s,
            Size::Auto => content.y + n.style.padding.vert() * s,
        };
        Vec2::new(w, h)
    }

    fn layout_node(&mut self, id: NodeId, rect: Rect, s: f32) {
        self.nodes[id.0].rect = rect;
        let style = self.nodes[id.0].style;
        let children = self.nodes[id.0].children.clone();
        if children.is_empty() {
            return;
        }

        let row = style.direction == Direction::Row;
        let pad = style.padding;
        let x0 = rect.x0 + pad.left * s;
        let y0 = rect.y0 + pad.top * s;
        let x1 = (rect.x1 - pad.right * s).max(x0);
        let y1 = (rect.y1 - pad.bottom * s).max(y0);
        let (main_len, cross_len) = split(Vec2::new(x1 - x0, y1 - y0), row);
        let (main0, cross0) = if row { (x0, y0) } else { (y0, x0) };
        let gap = style.gap * s;
        let n = children.len();

        let items: Vec<Item> = children
            .iter()
            .map(|&c| {
                let cstyle = self.nodes[c.0].style;
                let (basis, cross_pref) = split(self.preferred(c, s), row);
                let (ms, me, cs, ce) = split_edges(&cstyle.margin, row);
                Item {
                    id: c,
                    style: cstyle,
                    basis,
                    cross_pref,
                    m: (ms * s, me * s, cs * s, ce * s),
                }
            })
            .collect();

        // Resolve main-axis sizes (flex-basis -> grow / shrink).
        let total_basis: f32 = items.iter().map(|i| i.basis + i.m.0 + i.m.1).sum();
        let total_gap = gap * n.saturating_sub(1) as f32;
        let free = main_len - total_basis - total_gap;
        let mut sizes: Vec<f32> = items.iter().map(|i| i.basis).collect();
        let mut leftover = 0.0f32;
        if free > 0.0 {
            let total_grow: f32 = items.iter().map(|i| i.style.flex_grow).sum();
            if total_grow > 0.0 {
                for (sz, it) in sizes.iter_mut().zip(&items) {
                    *sz += free * it.style.flex_grow / total_grow;
                }
            } else {
                leftover = free;
            }
        } else if free < 0.0 {
            let weight: f32 = items.iter().map(|i| i.style.flex_shrink * i.basis).sum();
            if weight > 0.0 {
                for (sz, it) in sizes.iter_mut().zip(&items) {
                    let share = free * (it.style.flex_shrink * it.basis) / weight;
                    *sz = (*sz + share).max(0.0);
                }
            }
        }

        let (start_off, between) = match style.justify {
            Justify::Start => (0.0, 0.0),
            Justify::Center => (leftover / 2.0, 0.0),
            Justify::End => (leftover, 0.0),
            Justify::SpaceBetween => {
                if n > 1 {
                    (0.0, leftover / (n - 1) as f32)
                } else {
                    (0.0, 0.0)
                }
            }
        };

        // Place children.
        let mut pos = main0 + start_off;
        for (it, &size) in items.iter().zip(&sizes) {
            pos += it.m.0;
            let align = it.style.align_self.unwrap_or(style.align_items);
            let cross_is_auto = matches!(
                if row { it.style.height } else { it.style.width },
                Size::Auto
            );
            let avail_cross = (cross_len - it.m.2 - it.m.3).max(0.0);
            let (csize, coff) = match align {
                Align::Stretch if cross_is_auto => (avail_cross, 0.0),
                Align::Start | Align::Stretch => (it.cross_pref, 0.0),
                Align::Center => (it.cross_pref, (avail_cross - it.cross_pref) / 2.0),
                Align::End => (it.cross_pref, avail_cross - it.cross_pref),
            };
            let cpos = cross0 + it.m.2 + coff;
            let child_rect = if row {
                Rect::new(pos, cpos, pos + size, cpos + csize)
            } else {
                Rect::new(cpos, pos, cpos + csize, pos + size)
            };
            self.layout_node(it.id, child_rect, s);
            pos += size + it.m.1 + gap + between;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn grow_fills_remaining_space() {
        let mut t = Tree::new(Style::row());
        let root = t.root();
        let a = t.add(root, Style::default().width(50.0));
        let b = t.add(root, Style::default().grow(1.0));
        let c = t.add(root, Style::default().width(50.0));
        t.compute(Vec2::new(300.0, 100.0), 1.0);
        assert_eq!(t.rect(a), Rect::new(0.0, 0.0, 50.0, 100.0));
        assert_eq!(t.rect(b), Rect::new(50.0, 0.0, 250.0, 100.0));
        assert_eq!(t.rect(c), Rect::new(250.0, 0.0, 300.0, 100.0));
    }

    #[test]
    fn column_center_center() {
        let mut t = Tree::new(
            Style::column()
                .justify(Justify::Center)
                .align(Align::Center),
        );
        let root = t.root();
        let a = t.add(root, Style::default().width(40.0).height(20.0));
        t.compute(Vec2::new(100.0, 200.0), 1.0);
        assert_eq!(t.rect(a), Rect::new(30.0, 90.0, 70.0, 110.0));
    }
}
