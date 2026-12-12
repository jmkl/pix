//! Custom-border window that prints input events. Esc or closing the window quits.
//! The paint callback fills the client area with raw GDI just to have something visible;
//! in a real app this is where you'd render a frame (wgpu, D3D, ...).

use std::rc::Rc;
use win32_wm::{sys, Cursor, EventKind, Key, Rect, WindowFlags, WindowManager};

const TITLE_H: f32 = 32.0;

fn main() -> std::io::Result<()> {
    let wm = WindowManager::init()?;
    println!("system info: {:?}", wm.system_info());
    for m in wm.monitors() {
        println!(
            "monitor {:?}: {:?} dpi={}",
            m.name(),
            m.work_area(),
            m.dpi()
        );
    }

    let window = Rc::new(wm.open_window(
        Rect::new(120.0, 120.0, 920.0, 640.0),
        WindowFlags::CUSTOM_BORDER,
        "win32_wm demo",
    )?);

    // 0x00BBGGRR
    let brush = unsafe { sys::CreateSolidBrush(0x0030_2418) };
    {
        let w = window.clone();
        wm.set_paint_callback(move || unsafe {
            let mut rc = sys::RECT::default();
            sys::GetClientRect(w.hwnd(), &mut rc);
            sys::FillRect(w.hdc(), &rc, brush);
        });
    }

    window.first_paint();
    window.focus();
    wm.set_cursor(Cursor::Pointer);

    'main: loop {
        // Re-declare the custom chrome each frame.
        let client = window.client_rect();
        window.clear_custom_border_data();
        window.set_edge_thickness(4.0);
        window.set_title_bar_thickness(TITLE_H);
        // Pretend the right 140px of the title bar hold buttons (they get normal clicks).
        window.push_title_bar_client_area(Rect::new(client.x1 - 140.0, 0.0, client.x1, TITLE_H));

        for ev in wm.get_events(true) {
            match ev.kind {
                EventKind::WindowClose => break 'main,
                EventKind::Press(k) if k.key == Key::Esc => break 'main,
                EventKind::Press(k) if k.key == Key::F11 => {
                    window.set_fullscreen(!window.is_fullscreen());
                }
                EventKind::Press(k) => println!(
                    "press {:?} {:?} repeat={}",
                    k.key, ev.modifiers, k.is_repeat
                ),
                EventKind::Release(k) => println!("release {:?}", k.key),
                EventKind::Text(c) => println!("text {c:?}"),
                EventKind::Scroll { delta, .. } => println!("scroll {delta:?}"),
                EventKind::FileDrop { paths, .. } => println!("dropped {paths:?}"),
                EventKind::DpiChanged(dpi) => println!("dpi changed: {dpi}"),
                EventKind::MouseMove { .. }
                | EventKind::MouseLeave
                | EventKind::WindowLoseFocus => {}
            }
        }
    }

    // The callback holds an Rc<Window>; drop it so the window is destroyed cleanly.
    wm.clear_paint_callback();
    unsafe { sys::DeleteObject(brush) };
    Ok(())
}
