//! Flex layout + widgets demo with a custom (self-drawn) title bar.
//!
//! ```text
//! +--------------------------------------------+
//! | win32_wm ui demo                  [-][ ][x]|  <- custom title bar (drag to move)
//! | Flex layout demo                           |
//! | Name: [____________ grows ____________][Add]|
//! | status label (grows, pushes footer down)   |
//! |                              [Clear] [Quit]|
//! +--------------------------------------------+
//! ```
//! Tab / Shift+Tab cycle focus; Enter in the text box also adds.

use std::cell::RefCell;
use std::rc::Rc;

use win32_wm::ui::{theme, Align, Edges, GdiPainter, Justify, NodeId, Painter, Style, Ui, UiEvent};
use win32_wm::{EventKind, Rect, WindowFlags, WindowManager};

const TITLE_H: f32 = 32.0; // logical px

struct App {
    ui: Ui,
    painter: GdiPainter,
}

fn submit(app: &RefCell<App>, input: NodeId, status: NodeId) {
    let mut a = app.borrow_mut();
    let text = a.ui.text(input).unwrap_or("").trim().to_string();
    if !text.is_empty() {
        a.ui.set_text(status, &format!("Added: {text}"));
        a.ui.set_text(input, "");
    }
}

fn main() -> std::io::Result<()> {
    let wm = WindowManager::init()?;
    let window = Rc::new(wm.open_window(
        Rect::new(120.0, 120.0, 720.0, 420.0),
        WindowFlags::CUSTOM_BORDER,
        "win32_wm ui demo",
    )?);

    // Build the widget tree (style lengths are logical px).
    let mut ui = Ui::new(Style::column());
    let root = ui.root();

    // Custom title bar: title on the left (grows), window buttons on the right.
    let title_bar = ui.container(root, Style::row().height(TITLE_H));
    ui.label(
        title_bar,
        Style::default()
            .grow(1.0)
            .align_self(Align::Center)
            .margin(Edges::xy(12.0, 0.0)),
        "win32_wm ui demo",
    );
    let btn_min = ui.button(title_bar, Style::default().width(44.0), "-");
    let btn_max = ui.button(title_bar, Style::default().width(44.0), "[ ]");
    let btn_close = ui.button(title_bar, Style::default().width(44.0), "x");

    // Content.
    let body = ui.container(
        root,
        Style::column()
            .padding(Edges::all(16.0))
            .gap(12.0)
            .grow(1.0),
    );
    ui.label(body, Style::default(), "Flex layout demo");

    let row = ui.container(body, Style::row().gap(8.0).align(Align::Center));
    ui.label(row, Style::default(), "Name:");
    let input = ui.textbox(row, Style::default().grow(1.0), "type something...");
    let add = ui.button(row, Style::default(), "Add");

    let status = ui.label(body, Style::default().grow(1.0), "Nothing added yet.");

    let footer = ui.container(body, Style::row().justify(Justify::End).gap(8.0));
    let clear = ui.button(footer, Style::default(), "Clear");
    let quit = ui.button(footer, Style::default(), "Quit");

    ui.set_focus(Some(input));

    let painter = GdiPainter::new(window.hdc(), window.dpi() / 96.0);
    let app = Rc::new(RefCell::new(App { ui, painter }));

    {
        let app = app.clone();
        let w = window.clone();
        wm.set_paint_callback(move || {
            let Ok(mut a) = app.try_borrow_mut() else {
                return;
            };
            let a = &mut *a;
            let size = w.client_rect().size();
            let scale = w.dpi() / 96.0;
            let title_h = TITLE_H * scale;

            a.painter.set_scale(scale);
            a.painter.begin(size.x as i32, size.y as i32);
            a.painter
                .fill_rect(Rect::new(0.0, 0.0, size.x, size.y), theme::BG);
            a.painter
                .fill_rect(Rect::new(0.0, 0.0, size.x, title_h), theme::INPUT_BG);
            a.ui.layout(&mut a.painter, size);
            a.ui.paint(&mut a.painter);
            a.painter.end();

            // Tell the window which parts are caption (draggable) and which are client.
            let r0 = a.ui.rect(btn_min);
            let r1 = a.ui.rect(btn_close);
            w.clear_custom_border_data();
            w.set_title_bar_thickness(title_h);
            w.set_edge_thickness(5.0 * scale);
            w.push_title_bar_client_area(Rect::new(r0.x0, 0.0, r1.x1, title_h));
        });
    }

    window.first_paint();
    window.focus();

    'main: loop {
        let mut redraw = false;
        for ev in wm.get_events(true) {
            if matches!(ev.kind, EventKind::WindowClose) {
                break 'main;
            }
            let (ui_events, dirty) = {
                let mut a = app.borrow_mut();
                let a = &mut *a;
                let out = a.ui.handle_event(&mut a.painter, &wm, &ev);
                (out, a.ui.take_dirty())
            };
            redraw |= dirty;

            for ue in ui_events {
                match ue {
                    UiEvent::Clicked(id) if id == btn_min => window.set_minimized(true),
                    UiEvent::Clicked(id) if id == btn_max => {
                        window.set_maximized(!window.is_maximized())
                    }
                    UiEvent::Clicked(id) if id == btn_close => break 'main,
                    UiEvent::Clicked(id) if id == add => submit(&app, input, status),
                    UiEvent::Submitted(id) if id == input => submit(&app, input, status),
                    UiEvent::Clicked(id) if id == clear => {
                        let mut a = app.borrow_mut();
                        a.ui.set_text(input, "");
                        a.ui.set_text(status, "Cleared.");
                    }
                    UiEvent::Clicked(id) if id == quit => break 'main,
                    _ => {}
                }
                redraw = true;
            }
        }
        if redraw {
            window.request_redraw();
        }
    }

    // The paint callback holds clones of `app` and `window`; release them.
    wm.clear_paint_callback();
    Ok(())
}
