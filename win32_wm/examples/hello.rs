use std::rc::Rc;
use win32_wm::{sys, Cursor, EventKind, Key, Rect, WindowFlags, WindowManager};
const TITLE_H: f32 = 32.;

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
        Rect::new(120., 120., 920., 640.),
        WindowFlags::CUSTOM_BORDER,
        "Hello world",
    )?);
    // 0x00BBGGRR
    let brush = unsafe { sys::CreateSolidBrush(0x0030_2418) };
    {
        let w = window.clone();
        wm.set_paint_callback(move || unsafe {
            let mut rc = sys::RECT::default();
            sys::GetClientRect(w.hwnd(), &mut rc);
            sys::FillRect(w.hwnd(), &rc, brush);
        });
    }
    window.first_paint();
    window.focus();
    wm.set_cursor(Cursor::Pointer);
    'main: loop {
        let client = window.client_rect();
        window.clear_custom_border_data();
        window.set_edge_thickness(4.);
        window.set_title_bar_thickness(TITLE_H);
        window.push_title_bar_client_area(Rect::new(client.x1 - 140., 0., client.x1, TITLE_H));
        for e in wm.get_events(true) {
            match e.kind {
                EventKind::MouseMove { .. } | EventKind::WindowLoseFocus => {}
                EventKind::WindowClose => break 'main,
                EventKind::Press(k) if k.key == Key::Esc => break 'main,
                _ => {}
            }
        }
    }
    wm.clear_paint_callback();
    unsafe { sys::DeleteObject(brush) };
    Ok(())
}
