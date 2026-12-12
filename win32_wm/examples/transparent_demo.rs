//! Borderless, per-pixel-alpha, always-on-top window drawn with `ArgbCanvas`.
//!
//! Drag with the left mouse button, wheel = resize around the centre, right click = fullscreen,
//! Esc = quit. Shows: `BORDERLESS | TRANSPARENT | ALWAYS_ON_TOP`, `ArgbCanvas` primitives,
//! `Window::present` (atomic move + resize + redraw), `cursor_position`, `get_events_timeout`.

use win32_wm::canvas::HIT_TESTABLE_CLEAR;
use win32_wm::{ArgbCanvas, EventKind, Key, Rect, Rgba, Vec2, WindowFlags, WindowManager};

fn main() -> std::io::Result<()> {
    let wm = WindowManager::init()?;
    let (mut w, mut h) = (420.0f32, 260.0f32);
    let mut pos = Vec2::new(200.0, 200.0);
    let window = wm.open_window(
        Rect::new(pos.x, pos.y, pos.x + w, pos.y + h),
        WindowFlags::TRANSPARENT | WindowFlags::ALWAYS_ON_TOP,
        "transparent demo",
    )?;
    let mut canvas = ArgbCanvas::new(w as u32, h as u32, window.dpi() / 96.0)?;

    let mut drag: Option<(Vec2, Vec2)> = None; // (cursor at press, window pos at press)
    let mut dirty = true;
    let mut first = true;

    'main: loop {
        if dirty {
            dirty = false;
            canvas.resize(w as u32, h as u32)?;
            canvas.clear(HIT_TESTABLE_CLEAR); // transparent, but still clickable
            let r = Rect::new(0.0, 0.0, w, h);
            canvas.fill_round_rect(r, 24.0, Rgba::new(30, 32, 38, 200)); // translucent panel
            canvas.line(
                Vec2::new(30.0, h - 40.0),
                Vec2::new(w - 30.0, 40.0),
                3.0,
                Rgba::rgb(255, 180, 84),
            );
            canvas.fill_circle(
                Vec2::new(w / 2.0, h / 2.0),
                28.0,
                Rgba::new(95, 201, 192, 230),
            );
            canvas.text(
                Vec2::new(24.0, 18.0),
                "ArgbCanvas: per-pixel alpha, GDI text",
                Rgba::rgb(230, 232, 238),
            );
            canvas.text(
                Vec2::new(24.0, h - 34.0),
                "drag | wheel = resize | right click = fullscreen | Esc",
                Rgba::rgb(160, 166, 178),
            );
            window.present(&canvas, Some(pos))?;
            if first {
                first = false;
                window.first_paint(); // windows start hidden; show after the first frame
            }
        }
        for ev in wm.get_events_timeout(std::time::Duration::from_millis(500)) {
            match ev.kind {
                EventKind::WindowClose => break 'main,
                EventKind::Press(k) if k.key == Key::Esc => break 'main,
                EventKind::Press(k) if k.key == Key::LeftMouseButton => {
                    drag = Some((wm.cursor_position(), pos));
                }
                EventKind::Release(k) if k.key == Key::LeftMouseButton => drag = None,
                EventKind::Release(k) if k.key == Key::RightMouseButton => {
                    window.set_fullscreen(!window.is_fullscreen());
                    let r = window.rect();
                    (pos, w, h) = (r.pos(), r.size().x, r.size().y);
                    dirty = true;
                }
                EventKind::MouseMove { .. } => {
                    if let (Some((c0, p0)), false) = (drag, window.is_fullscreen()) {
                        let c = wm.cursor_position();
                        pos = Vec2::new(p0.x + c.x - c0.x, p0.y + c.y - c0.y);
                        window.set_position(pos);
                    }
                }
                EventKind::Scroll { delta, .. } if !window.is_fullscreen() => {
                    let k = if delta.y < 0.0 { 1.1 } else { 1.0 / 1.1 };
                    let (nw, nh) = ((w * k).clamp(200.0, 2000.0), (h * k).clamp(120.0, 1200.0));
                    // keep the centre fixed
                    pos = Vec2::new(pos.x + (w - nw) / 2.0, pos.y + (h - nh) / 2.0);
                    (w, h) = (nw.round(), nh.round());
                    dirty = true;
                }
                _ => {}
            }
        }
    }
    Ok(())
}
