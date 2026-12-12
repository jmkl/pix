# win32_wm

A small Win32 window manager with **hand-declared FFI only** (no `windows` / `winapi` crates)
and a **safe wrapper API**, plus a tiny retained-mode **UI toolkit** on top: flex layout,
label / button / text box widgets, and a GDI renderer.

- Windows only, no dependencies, Rust 1.82+ (`unsafe extern` blocks).
- Single-threaded by design: everything is `!Send`, except `Waker`.
- Ported from a C window manager (`win32_window_manager.c`), keeping its behaviour: per-monitor-v2
  DPI, custom borders (self-drawn title bar with proper snapping/resizing), file drops, clipboard,
  monitors, cursor control.

> Status: written without access to a Windows toolchain at first; treat it as young code and
> expect small fixes.

## Contents

1. [Layout of the crate](#layout-of-the-crate)
2. [Quick start](#quick-start)
3. [Window manager API](#window-manager-api)
4. [Custom border (self-drawn title bar)](#custom-border-self-drawn-title-bar)
5. [UI toolkit](#ui-toolkit)
6. [Styling](#styling)
7. [Widgets and how to create your own](#widgets-and-how-to-create-your-own)
8. [Rendering with something other than GDI](#rendering-with-something-other-than-gdi)
9. [Behavioural notes and gotchas](#behavioural-notes-and-gotchas)

---

## Layout of the crate

```
src/
  lib.rs          crate root, re-exports
  sys.rs          raw, unsafe Win32 declarations (hand-written)
  keys.rs         Key, Modifiers, virtual-key tables
  canvas.rs       ArgbCanvas: per-pixel-alpha pixel surface for transparent windows
  clipboard.rs    clipboard text + image as free functions (thread-independent)
  wm.rs           safe API: WindowManager, Window, Monitor, Event, ...
  ui/
    mod.rs        Ui (widget tree, input routing), UiEvent
    layout.rs     flex layout engine (pure, no Win32)
    widgets.rs    Label, Button, TextBox, Painter/Clipboard traits, theme colours
    gdi.rs        GdiPainter (Segoe UI, back-buffered)
examples/
  demo.rs         custom-border window printing input events
  transparent_demo.rs  borderless, translucent, always-on-top window drawn with ArgbCanvas
  ui_demo.rs      flex layout + widgets + self-drawn title bar
```

Run the examples:

```
cargo run --example demo
cargo run --example ui_demo
```

---

## Quick start

```rust
use win32_wm::{EventKind, Rect, WindowFlags, WindowManager};

fn main() -> std::io::Result<()> {
    let wm = WindowManager::init()?;
    let window = wm.open_window(
        Rect::new(100.0, 100.0, 900.0, 600.0), // x0, y0, x1, y1 (screen px)
        WindowFlags::NONE,
        "hello",
    )?;
    window.first_paint(); // windows are created hidden; this shows them

    'main: loop {
        for ev in wm.get_events(true) {
            match ev.kind {
                EventKind::WindowClose => break 'main,
                EventKind::Text(c) => println!("typed {c:?}"),
                _ => {}
            }
        }
    }
    Ok(())
}
```

Key points:

- `WindowManager::init()` once per thread. It makes the process per-monitor-v2 DPI aware,
  registers the window class and captures system info.
- Closing the OS window does **not** destroy it; you get `EventKind::WindowClose` and decide
  (drop the `Window`, or ignore it).
- Dropping a `Window` destroys the OS window.
- Drawing is up to you: install a paint callback (below) and render however you like.

---

## Window manager API

### `WindowManager`

| Method | Purpose |
|---|---|
| `init() -> io::Result<WindowManager>` | Initialise (once per thread). |
| `open_window(rect, flags, title) -> io::Result<Window>` | Create a hidden top-level window. |
| `get_events(wait: bool) -> Vec<Event>` | Pump messages. `wait = true` blocks until something arrives. |
| `get_events_timeout(Duration) -> Vec<Event>` | Like `get_events`, but blocks at most this long (high-resolution timer, ~1 ms accurate). `ZERO` never blocks. For animations / timers. |
| `wait_for_vsync()` | `DwmFlush`: block until the next display refresh. Pace animation loops with it. |
| `cursor_position() -> Vec2`, `monitor_at_cursor()` | Cursor in *screen* px (use it to drag a window that is itself moving). |
| `set_clipboard_image(w, h, rgba, png)` | See `clipboard::set_image`. |
| `set_paint_callback(impl FnMut() + 'static)` / `clear_paint_callback()` | Called on `WM_PAINT` / `WM_SIZE`, including during live resize. |
| `waker() -> Waker`, `wake_up()` | Wake a blocked `get_events(true)` (the `Waker` is `Send + Sync`). |
| `system_info() -> SystemInfo` | Double-click time, caret blink time (seconds), refresh rate (Hz). |
| `modifiers() -> Modifiers`, `is_key_down(Key) -> bool` | Current keyboard state. |
| `mouse_position(&Window) -> Vec2` | Cursor in the window's client space. |
| `set_cursor(Cursor)` | `Pointer`, `IBar`, `LeftRight`, `UpDown`, `DownRight`, `UpRight`, `UpDownLeftRight`, `HandPoint`, `Disabled`. |
| `clipboard_text() -> Option<String>`, `set_clipboard_text(&str) -> io::Result<()>` | Unicode text clipboard. |
| `monitors() -> Vec<Monitor>`, `primary_monitor()` | Monitor enumeration. |
| `focused_external_window()`, `focus_external_window(w)` | Foreground window of *other* apps. |

`WindowFlags` (combine with `|`):

| Flag | Meaning |
|---|---|
| `NONE` | Normal window with the system title bar. |
| `CUSTOM_BORDER` | No system title bar; you draw it (see next section). |
| `USE_DEFAULT_POSITION` | Ignore the rect's position; Windows picks one. |
| `NO_REDIRECTION_BITMAP` | `WS_EX_NOREDIRECTIONBITMAP`: use for D3D / flip-model swapchains, **not** for GDI/OpenGL. |
| `BORDERLESS` | Plain `WS_POPUP`: no title bar, border, shadow or resize handles. You move/resize it. Wins over `CUSTOM_BORDER`. |
| `TRANSPARENT` | Per-pixel alpha (`WS_EX_LAYERED`), implies `BORDERLESS`. Show content with `Window::present`. |
| `ALWAYS_ON_TOP` | `WS_EX_TOPMOST` (toggle later with `set_always_on_top`). |

### `Window`

| Method | Purpose |
|---|---|
| `id() -> WindowId` | Identity carried by events (`Copy + Eq + Hash`). |
| `hwnd()`, `hinstance()`, `hdc()` | Raw handles (for wgpu / raw-window-handle / GDI). |
| `first_paint()` | Show the window; applies a pending `set_maximized(true)`. |
| `request_redraw()` | Invalidate the client area, so the paint callback runs. |
| `set_title(&str)` | |
| `set_rect(Rect)`, `set_position(Vec2)`, `set_size(Vec2)` | Move / resize (outer rect, screen physical px). |
| `set_always_on_top(bool)` | |
| `present(&ArgbCanvas, Option<Vec2>)` | `TRANSPARENT` windows: show the canvas; with `Some(pos)` also move to `pos`, and the window takes the canvas size, all in one atomic `UpdateLayeredWindow`. |
| `focus()`, `is_focused()`, `bring_to_front()` | |
| `is_fullscreen()`, `set_fullscreen(bool)` | Borderless fullscreen on the current monitor; restores the old placement. |
| `is_maximized()`, `set_maximized(bool)`, `is_minimized()`, `set_minimized(bool)` | |
| `rect()`, `client_rect()` | Outer rect (screen) / client rect (origin 0,0), in physical px. |
| `dpi() -> f32` | Current DPI (96 = 100 %); updated on `WM_DPICHANGED`. |
| `monitor()`, `set_monitor(Monitor)` | Which monitor it is on / centre it on another. |
| `close(self)` | Same as dropping. |

### `Monitor`

`name()`, `bounds() -> Option<Rect>` (full monitor), `work_area() -> Option<Rect>`, `work_area_size() -> Vec2`, `dpi() -> f32`.

### Events

`get_events` returns `Vec<Event>`:

```rust
pub struct Event {
    pub window: Option<WindowId>, // None for process-level events (WM_QUIT)
    pub modifiers: Modifiers,     // Ctrl / Shift / Alt held when it happened
    pub kind: EventKind,
}

pub enum EventKind {
    WindowClose,
    WindowLoseFocus,
    Press(KeyEvent),              // keyboard keys and mouse buttons
    Release(KeyEvent),
    MouseMove { pos: Vec2 },      // client space
    Scroll { pos: Vec2, delta: Vec2 }, // delta.y > 0 = scrolling down
    Text(char),                   // typed character ('\r' arrives as '\n')
    FileDrop { pos: Vec2, paths: Vec<PathBuf> },
    MouseLeave,                   // cursor left the client area
    DpiChanged(f32),              // new DPI; Window::dpi() already returns it
}

pub struct KeyEvent {
    pub key: Key,        // Key::A, Key::F5, Key::LeftMouseButton, ...
    pub pos: Vec2,       // only meaningful for mouse buttons
    pub repeat_count: u16,
    pub is_repeat: bool,
    pub right_sided: bool, // right Ctrl / Alt / Shift
}
```

Use `Press` for shortcuts and `Text` for text input (it handles layouts, dead keys, surrogate
pairs). Modifier keys' own press/release don't include themselves in `modifiers`.

`Key` names: letters `A..Z`, top-row digits `D0..D9`, numpad `Num0..Num9`, `NumSlash`, `NumStar`,
`NumMinus`, `NumPlus`, `NumPeriod`, `NumLock`, `F1..F24`, `Esc`, `Tab`, `Return`, `Space`,
`Backspace`, `Delete`, `Insert`, `Home`, `End`, `PageUp`, `PageDown`, arrows
(`Up/Down/Left/Right`), `Ctrl`, `Shift`, `Alt`, `Menu`, `CapsLock`, `ScrollLock`, `Pause`,
punctuation (`Tick`, `Minus`, `Equal`, `LeftBracket`, `RightBracket`, `BackSlash`, `Semicolon`,
`Quote`, `Comma`, `Period`, `Slash`), `Ex0..Ex29` (OEM keys), mouse buttons
(`LeftMouseButton`, `MiddleMouseButton`, `RightMouseButton`) and `Unknown`.
`Key::from_vkey(u32)` / `key.to_vkey()` convert to and from Win32 virtual-key codes.

### Paint callback

```rust
let w = window.clone(); // Rc<Window>
wm.set_paint_callback(move || {
    // render a frame for `w` here
});
```

The callback runs *inside* the window procedure, so it also runs during the modal move/resize
loop (live resize). It may call any window API, but not `get_events`. If it shares state with
your main loop, use `RefCell::try_borrow_mut` and skip painting when it fails (see `ui_demo.rs`).

### Waking the loop from another thread

```rust
let waker = wm.waker();
std::thread::spawn(move || loop {
    std::thread::sleep(std::time::Duration::from_millis(500));
    waker.wake(); // get_events(true) returns (possibly with no events)
});
```

---

## Custom border (self-drawn title bar)

Open the window with `WindowFlags::CUSTOM_BORDER`. The system title bar disappears, but resizing,
snapping, shadows and maximize still work. You draw the title bar and tell the window which
parts of it are "caption" (draggable) versus normal client area (buttons, tabs). Declare this
**every frame**:

```rust
window.clear_custom_border_data();
window.set_title_bar_thickness(32.0 * scale);   // draggable strip height, physical px
window.set_edge_thickness(5.0 * scale);          // keep the resize cursor on the edges
window.push_title_bar_client_area(Rect::new(x0, 0.0, x1, 32.0 * scale)); // e.g. the buttons
```

Everything in the strip *not* covered by a `push_title_bar_client_area` rect drags the window and
double-click maximizes it. Implement minimize / maximize / close yourself with
`set_minimized`, `set_maximized(!is_maximized())` and by closing. `ui_demo.rs` shows a complete
example.

---

## UI toolkit

`win32_wm::ui` is a retained-mode widget tree with flex layout. Pieces:

| Type | Role |
|---|---|
| `Ui` | Owns the tree, focus, hover, mouse capture; routes events. |
| `Style` | Flex style of a node (direction, sizes, padding, ...). |
| `Painter` (trait) | Drawing backend. `GdiPainter` is provided. |
| `UiEvent` | What the app reacts to: `Clicked(id)`, `TextChanged(id)`, `Submitted(id)`. |
| `NodeId` | Handle to a node (`Copy`). |

### 1. Build the tree once

```rust
use win32_wm::ui::{Align, Edges, Justify, Style, Ui};

let mut ui = Ui::new(Style::column().padding(Edges::all(16.0)).gap(12.0));
let root = ui.root();

ui.label(root, Style::default(), "Hello");

let row = ui.container(root, Style::row().gap(8.0).align(Align::Center));
let input = ui.textbox(row, Style::default().grow(1.0), "type here...");
let ok = ui.button(row, Style::default(), "OK");
```

Builders: `container(parent, style)`, `label(parent, style, text)`,
`button(parent, style, label)`, `textbox(parent, style, placeholder)`. Each returns a `NodeId`.

Read / change content later: `ui.text(id) -> Option<&str>`, `ui.set_text(id, "..")`
(works for labels, buttons and text boxes).

### 2. Paint (in the paint callback)

```rust
use win32_wm::ui::{theme, GdiPainter, Painter};

// once:
let mut painter = GdiPainter::new(window.hdc(), window.dpi() / 96.0);

// every paint:
let size = window.client_rect().size();
painter.set_scale(window.dpi() / 96.0);      // recreates the font only if the scale changed
painter.begin(size.x as i32, size.y as i32); // start a back-buffered frame
painter.fill_rect(Rect::new(0.0, 0.0, size.x, size.y), theme::BG); // clear
ui.layout(&mut painter, size);               // measure widgets + run flex layout
ui.paint(&mut painter);                      // draw widgets
painter.end();                               // blit to the window
```

Note that **containers draw nothing**. If you want a background behind a container, fill its
rect yourself (`ui.rect(id)`), before `ui.paint`.

### 3. Feed events (in the main loop)

```rust
for ev in wm.get_events(true) {
    let ui_events = ui.handle_event(&mut painter, &wm, &ev); // `&wm` provides the clipboard
    for ue in ui_events {
        match ue {
            UiEvent::Clicked(id) if id == ok => { /* ... */ }
            UiEvent::Submitted(id) if id == input => { /* Enter pressed in the text box */ }
            UiEvent::TextChanged(id) => { /* ... */ }
            _ => {}
        }
    }
}
if ui.take_dirty() {
    window.request_redraw(); // something visible changed
}
```

`handle_event` needs a layout from a previous paint (it uses the widgets' rects). `Tab` and
`Shift+Tab` move focus between buttons and text boxes. Buttons also react to Space / Enter when
focused. Because the paint callback and the loop both need `ui` and `painter`, wrap them in one
struct inside `Rc<RefCell<_>>` (see `ui_demo.rs`).

---

## Borderless, transparent windows (`ArgbCanvas`)

```rust
use win32_wm::{ArgbCanvas, Rect, Rgba, Vec2, WindowFlags};
use win32_wm::canvas::HIT_TESTABLE_CLEAR;

let window = wm.open_window(rect, WindowFlags::TRANSPARENT | WindowFlags::ALWAYS_ON_TOP, "title")?;
let mut canvas = ArgbCanvas::new(w, h, window.dpi() / 96.0)?;

// every frame:
canvas.resize(w, h)?;                     // cheap: the store only grows / shrinks when far off
canvas.clear(HIT_TESTABLE_CLEAR);         // see "hit testing" below
canvas.fill_round_rect(Rect::new(0.0, 0.0, w as f32, h as f32), 12.0, Rgba::new(30, 32, 38, 200));
canvas.line(a, b, 1.6, Rgba::rgb(235, 235, 235));
canvas.text(Vec2::new(10.0, 10.0), "hello", Rgba::rgb(255, 255, 255));
window.present(&canvas, Some(Vec2::new(x, y)))?;   // move + resize + redraw, atomically
window.first_paint();                     // once, after the first present (windows start hidden)
```

- **Pixels** are premultiplied `0xAARRGGBB` `u32` (BGRA in memory). Write them directly with
  `canvas.row_mut(y)` / `pixels_mut()` + `stride()` (the backing store may be wider than the
  window). Blit your own images this way, e.g. a software-resampled picture.
- **Primitives** (all anti-aliased except `fill_rect`): `fill_rect`, `stroke_rect`, `fill_round_rect`,
  `line`, `fill_circle`, `text` / `text_size`, `push_clip` / `pop_clip`. Colours are `Rgba`
  (straight alpha); `Color` converts into it. Text is GDI-rasterised (Segoe UI, greyscale AA).
- It also implements `ui::Painter`, so the widget toolkit works on transparent windows: skip
  `begin`/`end`, call `ui.layout(&mut canvas, size)`, `ui.paint(&mut canvas)`, then `present`.
- **No `WM_PAINT`** arrives for layered windows: you redraw when *you* decide to (the loop in
  `pix` blocks in `get_events` / `get_events_timeout` and redraws only on input, a `Waker` or a timer).
- **Hit testing:** a layered window lets mouse input *through* pixels with alpha 0. To keep the
  whole window clickable/draggable, clear with `HIT_TESTABLE_CLEAR` (alpha 1, invisible) instead of 0.
- **Resize around the centre:** keep your own float centre, compute the new top-left from it and
  `present` with that position: no tearing, no drift from rounding.
- **DPI:** a borderless window is *not* resized on `WM_DPICHANGED`; you get `DpiChanged(dpi)` and
  decide. (Normal windows still jump to Windows' suggested rect.)
- `is_fullscreen()` is now a flag set by `set_fullscreen`, so it also works for borderless windows
  (it used to be derived from the window style).

## Clipboard from any thread

`win32_wm::clipboard::{set_text, text, set_image}` are free functions (no `WindowManager`
needed, so they can run on a worker thread). `set_image(w, h, rgba, png)` publishes `CF_DIBV5`
(straight alpha) and, if you pass PNG bytes, the registered `"PNG"` format that browsers and chat
apps prefer for transparent images.

## Styling

### Layout: `Style`

Style values are **logical pixels** and are multiplied by the DPI scale. Build styles with
chained methods:

```rust
Style::row()                // or Style::column(); Style::default() is a row
    .gap(8.0)               // space between children
    .padding(Edges::xy(12.0, 8.0))
    .margin(Edges::all(4.0))
    .width(200.0)           // fixed border-box width  (default: Auto)
    .height(32.0)           // fixed border-box height (default: Auto)
    .grow(1.0)              // flex-grow   (default 0)
    .shrink(1.0)            // flex-shrink (default 1)
    .justify(Justify::End)  // main-axis distribution of leftover space
    .align(Align::Center)   // cross-axis alignment of the children (align-items)
    .align_self(Align::End) // override for this node inside its parent
```

| Field | Values | Notes |
|---|---|---|
| `direction` | `Row` (default), `Column` | Main axis: horizontal / vertical. |
| `justify` | `Start` (default), `Center`, `End`, `SpaceBetween` | Only applies when nothing grows (no leftover to give). |
| `align_items` | `Start`, `Center`, `End`, `Stretch` (default) | `Stretch` only stretches children whose cross size is `Auto`. |
| `align_self` | `Option<Align>` | Overrides the parent's `align_items`. |
| `gap` | px | Between children on the main axis. |
| `padding`, `margin` | `Edges` | `Edges::all(v)`, `Edges::xy(x, y)`, or `Edges { left, top, right, bottom }`. |
| `width`, `height` | `Size::Auto` / `Size::Px(v)` | `Auto` = content size (plus padding); `Px` = border-box. |
| `flex_grow`, `flex_shrink` | `f32` | Shares of free / missing main-axis space. |

How sizes are resolved (single line, no wrapping):

1. Each child's *basis* is its preferred main size: fixed `Px`, or content size
   (label: text size, button: text + padding, container: sum of children + gaps + padding).
2. If the children don't fill the container, free space is shared by `flex_grow`. If nobody
   grows, `justify` distributes it. If they overflow, the deficit is shared by
   `flex_shrink * basis`.
3. On the cross axis, `align_items` / `align_self` place each child; `Stretch` fills the
   container's cross size when the child's cross size is `Auto`.

Not supported: wrapping, min/max sizes, percentages, absolute positioning.

Common recipes:

```rust
// Footer with right-aligned buttons, pushed to the bottom
let status = ui.label(root, Style::default().grow(1.0), "..."); // takes the free space
let footer = ui.container(root, Style::row().justify(Justify::End).gap(8.0));

// Left title, right buttons, vertically centred title
ui.label(bar, Style::default().grow(1.0).align_self(Align::Center), "Title");
ui.button(bar, Style::default().width(44.0), "x");

// Even spacing
ui.container(root, Style::row().justify(Justify::SpaceBetween));

// Fixed-size sidebar + flexible content
let side = ui.container(root, Style::column().width(200.0));
let main = ui.container(root, Style::column().grow(1.0));
```

You can change styles after building: `ui.tree_mut().style_mut(id).flex_grow = 2.0;`, then
`ui.mark_dirty()`.

### Colours and fonts

Colours are constants in `win32_wm::ui::theme` (`BG`, `TEXT`, `MUTED`, `ACCENT`, `BORDER`,
`BUTTON`, `BUTTON_HOVER`, `BUTTON_DOWN`, `INPUT_BG`, `SELECTION`). They are used directly by the
widgets' `paint` methods, so to re-skin, edit `theme` in `ui/widgets.rs`. You can also use them
(or your own `Color::rgb(r, g, b)`) when painting backgrounds yourself.

The font is Segoe UI at 15 logical px, set in `GdiPainter::set_scale` (`ui/gdi.rs`). Per-widget
colours / fonts are not configurable yet; widget internals (button padding, text box padding
`PAD_X` / `PAD_Y`) are constants in `ui/widgets.rs`.

---

## Widgets and how to create your own

### Built-in widgets

| Widget | Builder | Behaviour |
|---|---|---|
| Label | `ui.label(parent, style, text)` | Static text, top-left aligned in its rect. Not focusable. |
| Button | `ui.button(parent, style, label)` | Hover / pressed / focus visuals. `UiEvent::Clicked` on release over it or Space/Enter. |
| TextBox | `ui.textbox(parent, style, placeholder)` | Single line. Caret, selection (Shift+arrows, mouse drag, Ctrl+A), Backspace / Delete / Home / End, Ctrl+C / X / V, horizontal scrolling. Emits `TextChanged` and `Submitted` (Enter). Default width 160 logical px; give it `grow` or `width`. |

Limitations: no caret blink, IME, undo, word-wise movement or multi-line editing.

### Creating a new widget

Widgets are variants of the `Widget` enum (no trait objects), so a new widget means touching a
handful of places in this crate. Example: a **checkbox**.

**1. Define the widget in `ui/widgets.rs`.** A widget provides:

- `measure(&self, p: &mut dyn Painter) -> Vec2`: its content size in *physical* px
  (multiply logical sizes by `p.scale()`);
- `paint(&self, p: &mut dyn Painter, r: Rect, st: WidgetState)`: draw inside `r`.
  `WidgetState` has `hovered`, `pressed` (has mouse capture), `focused`.

```rust
pub struct Checkbox {
    pub label: String,
    pub checked: bool,
}

impl Checkbox {
    pub fn measure(&self, p: &mut dyn Painter) -> Vec2 {
        let s = p.scale();
        let t = p.text_size(&self.label);
        Vec2::new(t.x + 24.0 * s, t.y.max(16.0 * s))
    }

    pub fn paint(&self, p: &mut dyn Painter, r: Rect, st: WidgetState) {
        let s = p.scale();
        let b = 16.0 * s;
        let top = r.y0 + (r.size().y - b) / 2.0;
        let box_r = Rect::new(r.x0, top, r.x0 + b, top + b);
        p.fill_rect(box_r, theme::INPUT_BG);
        p.stroke_rect(box_r, if st.focused { theme::ACCENT } else { theme::BORDER });
        if self.checked {
            let i = 4.0 * s;
            p.fill_rect(Rect::new(box_r.x0 + i, box_r.y0 + i, box_r.x1 - i, box_r.y1 - i), theme::ACCENT);
        }
        let t = p.text_size(&self.label);
        p.text(Vec2::new(r.x0 + 24.0 * s, r.y0 + (r.size().y - t.y) / 2.0), &self.label, theme::TEXT);
    }
}
```

**2. Add it to the `Widget` enum** (same file) and to its `measure` / `paint` matches.
`focusable()` returns `true` for everything except labels, so a checkbox is focusable
automatically.

```rust
pub enum Widget { Label(Label), Button(Button), TextBox(TextBox), Checkbox(Checkbox) }
// ... add `Widget::Checkbox(w) => w.measure(p)` / `w.paint(p, r, st)` arms
```

**3. Add a builder and an event to `ui/mod.rs`.**

```rust
pub enum UiEvent { Clicked(NodeId), TextChanged(NodeId), Submitted(NodeId), Toggled(NodeId, bool) }

impl Ui {
    pub fn checkbox(&mut self, parent: NodeId, style: Style, label: &str) -> NodeId {
        let w = Widget::Checkbox(Checkbox { label: label.to_string(), checked: false });
        self.add_node(parent, style, Some(w))
    }
}
```

**4. Handle input in `Ui::handle_event` / `on_key`.** For a checkbox, toggle on mouse release
over it (next to the existing `Button` check in the `Release` branch) and on Space when
focused (in `on_key`):

```rust
if over {
    if let Some(Widget::Checkbox(c)) = &mut self.widgets[id.index()] {
        c.checked = !c.checked;
        out.push(UiEvent::Toggled(id, c.checked));
    }
}
```

**5. Fix the exhaustive matches.** `Ui::text` and `Ui::set_text` match on `Widget`, so the
compiler will flag them; add a `Widget::Checkbox(c)` arm. Re-export the new type from
`ui/mod.rs` if apps should name it.

Things a widget can rely on: layout is done before `paint`; `hit_test` returns the topmost
*focusable* widget under the mouse; mouse capture means a widget that got a press keeps
receiving `MouseMove` / `Release`-related state until release; `Ui::mark_dirty()` requests a
redraw.

---

## Rendering with something other than GDI

The widgets only talk to the `Painter` trait, so implementing it swaps the renderer
(wgpu, Direct2D, ...):

```rust
pub trait Painter {
    fn scale(&self) -> f32;                        // physical px per logical px (DPI / 96)
    fn text_size(&mut self, text: &str) -> Vec2;   // width, and line height (also for "")
    fn fill_rect(&mut self, r: Rect, c: Color);
    fn stroke_rect(&mut self, r: Rect, c: Color);  // 1px outline just inside r
    fn text(&mut self, pos: Vec2, text: &str, c: Color); // pos = top-left
    fn push_clip(&mut self, r: Rect);
    fn pop_clip(&mut self);
}
```

For a GPU renderer that doesn't use `ui`, get the surface handles with `window.hwnd()` and
`window.hinstance()`, render in the paint callback, and call `window.request_redraw()` when
needed. Use `WindowFlags::NO_REDIRECTION_BITMAP` for D3D flip-model swapchains.

`Clipboard` is the other small trait (`clipboard_get` / `clipboard_set`); `WindowManager`
implements it.

---

## Behavioural notes and gotchas

- **Thread affinity.** Create everything on one thread and pump `get_events` there. Only `Waker`
  crosses threads.
- **Re-entrancy.** Window procedure calls can happen inside your own API calls (e.g.
  `set_fullscreen` triggers messages). No internal borrow is held across callbacks, so calling
  the API from the paint callback is fine. Calling `get_events` from it returns an empty list.
- **Panics.** A panic inside the window procedure or paint callback is caught and re-raised from
  the next `get_events` call.
- **No `WM_SIZE` / `WM_MOVE`.** `WM_WINDOWPOSCHANGED` is swallowed (as in the C original), so
  repainting is driven by `WM_PAINT`. Query `client_rect()` in your paint callback instead of
  caching sizes.
- **Events between calls** (produced by synchronous messages) are kept and returned by the next
  `get_events`.
- **Redraw after changes.** Nothing repaints on its own after UI state changes; call
  `window.request_redraw()` (the demos do so when `ui.take_dirty()` is true).
- **Hidden at creation.** `open_window` creates a hidden window; call `first_paint()` once your
  first frame is ready.
- **Custom border flicker / title bar on startup.** Fixed by handling messages from `init()`;
  if you see a system title bar with `CUSTOM_BORDER`, make sure you use the current `wm.rs`.
- **File drops** arrive as native `PathBuf`s (backslashes, not normalised).
- **Clipboard** uses `OpenClipboard(NULL)`, so it is not tied to a window.
