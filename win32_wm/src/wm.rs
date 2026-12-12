//! Safe window-manager API over the raw bindings in [`crate::sys`].
//!
//! Design notes
//! ------------
//! * Everything is single-threaded and thread-affine (Win32 windows belong to
//!   the thread that created them). [`WindowManager`], [`Window`] and friends
//!   are `!Send`/`!Sync`; the only cross-thread piece is [`Waker`].
//! * The window procedure finds its state through a thread-local, and never
//!   holds a `RefCell` borrow across a Win32 call or a user callback, so
//!   re-entrancy (e.g. `SetWindowPos` -> `WM_PAINT` -> your paint callback ->
//!   more window calls) is fine.
//! * Panics inside the window procedure are caught (unwinding across an FFI
//!   boundary is not allowed) and re-raised from [`WindowManager::get_events`].

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::ffi::{c_void, OsString};
use std::io;
use std::mem::size_of;
use std::ops::BitOr;
use std::os::windows::ffi::OsStringExt;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::rc::Rc;
use std::sync::OnceLock;
use std::time::Duration;

use crate::canvas::ArgbCanvas;
use crate::clipboard;
use crate::keys::{Key, Modifiers};
use crate::sys::*;

const CLASS_NAME: &str = "graphical-window";

////////////////////////////////
// Geometry

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Vec2 {
    pub x: f32,
    pub y: f32,
}

impl Vec2 {
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

/// Axis-aligned rectangle, `[x0, x1) x [y0, y1)`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
}

impl Rect {
    pub const fn new(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        Self { x0, y0, x1, y1 }
    }
    pub fn from_pos_size(pos: Vec2, size: Vec2) -> Self {
        Self::new(pos.x, pos.y, pos.x + size.x, pos.y + size.y)
    }
    pub fn pos(&self) -> Vec2 {
        Vec2::new(self.x0, self.y0)
    }
    pub fn size(&self) -> Vec2 {
        Vec2::new(self.x1 - self.x0, self.y1 - self.y0)
    }
    pub fn contains(&self, p: Vec2) -> bool {
        self.x0 <= p.x && p.x < self.x1 && self.y0 <= p.y && p.y < self.y1
    }
    fn from_raw(r: RECT) -> Self {
        Self::new(r.left as f32, r.top as f32, r.right as f32, r.bottom as f32)
    }
}

////////////////////////////////
// Public enums / flags

/// Window creation flags.
#[derive(Clone, Copy, PartialEq, Eq, Default, Debug)]
pub struct WindowFlags(u32);

impl WindowFlags {
    pub const NONE: Self = Self(0);
    /// Draw your own title bar / border (see the `*_custom_*` / title-bar methods on [`Window`]).
    pub const CUSTOM_BORDER: Self = Self(1);
    /// Ignore the rect's position and let Windows choose one.
    pub const USE_DEFAULT_POSITION: Self = Self(2);
    /// `WS_EX_NOREDIRECTIONBITMAP`: use for D3D / flip-model swapchains, not for OpenGL/GDI.
    pub const NO_REDIRECTION_BITMAP: Self = Self(4);
    /// A plain `WS_POPUP` window: no title bar, no border, no shadow, no system resize
    /// handles. Move / resize it yourself ([`Window::set_rect`], [`Window::present`]).
    /// Takes precedence over [`CUSTOM_BORDER`](Self::CUSTOM_BORDER).
    pub const BORDERLESS: Self = Self(8);
    /// Per-pixel alpha (`WS_EX_LAYERED`). Implies [`BORDERLESS`](Self::BORDERLESS). The window shows
    /// nothing until you [`present`](Window::present) an [`ArgbCanvas`] (no `WM_PAINT`s arrive).
    pub const TRANSPARENT: Self = Self(16);
    /// `WS_EX_TOPMOST`: stay above normal windows. Can be changed later with
    /// [`Window::set_always_on_top`].
    pub const ALWAYS_ON_TOP: Self = Self(32);

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for WindowFlags {
    type Output = Self;
    fn bitor(self, rhs: Self) -> Self {
        Self(self.0 | rhs.0)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Cursor {
    Pointer,
    IBar,
    LeftRight,
    UpDown,
    DownRight,
    UpRight,
    UpDownLeftRight,
    HandPoint,
    Disabled,
}

/// Stable identity of a window; carried by events. Never dereferenced.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct WindowId(usize);

impl WindowId {
    fn from_hwnd(hwnd: HWND) -> Self {
        Self(hwnd as usize)
    }
}

/// A top-level window owned by some other application.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct ExternalWindow(usize);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SystemInfo {
    /// Seconds.
    pub double_click_time: f32,
    /// Seconds.
    pub caret_blink_time: f32,
    /// Hz.
    pub default_refresh_rate: f32,
}

////////////////////////////////
// Events

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct KeyEvent {
    pub key: Key,
    /// Client-space position; only meaningful for mouse buttons.
    pub pos: Vec2,
    pub repeat_count: u16,
    pub is_repeat: bool,
    pub right_sided: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum EventKind {
    WindowClose,
    WindowLoseFocus,
    Press(KeyEvent),
    Release(KeyEvent),
    MouseMove {
        pos: Vec2,
    },
    /// `delta.y` is positive when scrolling *down* (matches the original: `-wheel_delta`).
    Scroll {
        pos: Vec2,
        delta: Vec2,
    },
    /// A character typed (Unicode scalar value; `\r` is reported as `\n`).
    Text(char),
    FileDrop {
        pos: Vec2,
        paths: Vec<PathBuf>,
    },
    /// The cursor left the window's client area (sent once after a `MouseMove`).
    MouseLeave,
    /// The window's DPI changed (it moved to another monitor, or the user changed the scale).
    /// [`Window::dpi`] already returns the new value. Borderless windows are *not* resized
    /// automatically; normal ones are moved/resized to Windows' suggested rect.
    DpiChanged(f32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Event {
    /// `None` for process-level events (e.g. `WM_QUIT`).
    pub window: Option<WindowId>,
    pub modifiers: Modifiers,
    pub kind: EventKind,
}

////////////////////////////////
// Dynamically-resolved Win32 entry points

struct Api {
    get_dpi_for_window: Option<GetDpiForWindowFn>,
    get_dpi_for_monitor: Option<GetDpiForMonitorFn>,
    get_system_metrics_for_dpi: Option<GetSystemMetricsForDpiFn>,
}

impl Api {
    fn dpi_for_window(&self, hwnd: HWND) -> u32 {
        match self.get_dpi_for_window {
            Some(f) => unsafe { f(hwnd) },
            None => 96,
        }
    }
    fn metric(&self, index: i32, dpi: u32) -> i32 {
        match self.get_system_metrics_for_dpi {
            Some(f) => unsafe { f(index, dpi) },
            None => unsafe { GetSystemMetrics(index) },
        }
    }
}

/// Resolve `name` (NUL-terminated) from `module` as a function pointer of type `T`.
///
/// # Safety
/// `T` must be a plain `extern "system"` fn-pointer type matching the export.
unsafe fn load_proc<T: Copy>(module: HMODULE, name: &'static [u8]) -> Option<T> {
    debug_assert!(name.ends_with(&[0]));
    debug_assert_eq!(size_of::<T>(), size_of::<usize>());
    if module.is_null() {
        return None;
    }
    let p = GetProcAddress(module, name.as_ptr())?;
    Some(core::mem::transmute_copy::<_, T>(&p))
}

fn api() -> &'static Api {
    static API: OnceLock<Api> = OnceLock::new();
    API.get_or_init(|| unsafe {
        let user32 = GetModuleHandleA(b"user32.dll\0".as_ptr());
        // shcore.dll is intentionally never freed: we keep fn pointers into it.
        let shcore = LoadLibraryA(b"shcore.dll\0".as_ptr());
        Api {
            get_dpi_for_window: load_proc(user32, b"GetDpiForWindow\0"),
            // NOTE: GetDpiForMonitor lives in shcore.dll, not user32.dll.
            get_dpi_for_monitor: load_proc(shcore, b"GetDpiForMonitor\0"),
            get_system_metrics_for_dpi: load_proc(user32, b"GetSystemMetricsForDpi\0"),
        }
    })
}

////////////////////////////////
// Internal state

struct WindowData {
    hwnd: HWND,
    hdc: HDC,
    dpi: Cell<f32>,
    custom_border: bool,
    borderless: bool,
    transparent: bool,
    fullscreen: Cell<bool>,
    mouse_tracking: Cell<bool>,
    saved_rect: Cell<RECT>,
    composition_enabled: Cell<bool>,
    title_thickness: Cell<f32>,
    edge_thickness: Cell<f32>,
    title_bar_client_areas: RefCell<Vec<Rect>>,
    saved_placement: Cell<WINDOWPLACEMENT>,
    first_paint_done: Cell<bool>,
    maximize_on_first_paint: Cell<bool>,
    high_surrogate: Cell<u16>,
}

struct State {
    hinstance: HINSTANCE,
    thread_id: u32,
    system_info: SystemInfo,
    /// Set by the first `get_events`; before that every message gets default handling.
    ready: Cell<bool>,
    in_get_events: Cell<bool>,
    resizing: Cell<bool>,
    new_window_custom_border: Cell<bool>,
    cursor: Cell<HCURSOR>,
    /// High-resolution waitable timer used by `get_events_timeout` (null = unavailable).
    wait_timer: Cell<HANDLE>,
    windows: RefCell<Vec<Rc<WindowData>>>,
    events: RefCell<Vec<Event>>,
    paint_callback: RefCell<Option<Box<dyn FnMut()>>>,
    pending_panic: RefCell<Option<Box<dyn Any + Send>>>,
}

impl Drop for State {
    fn drop(&mut self) {
        let t = self.wait_timer.get();
        if !t.is_null() {
            unsafe {
                CloseHandle(t);
            }
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<Rc<State>>> = RefCell::new(None);
}

fn current_state() -> Option<Rc<State>> {
    STATE.try_with(|s| s.borrow().clone()).ok().flatten()
}

impl State {
    fn find_window(&self, hwnd: HWND) -> Option<Rc<WindowData>> {
        self.windows
            .borrow()
            .iter()
            .find(|w| w.hwnd == hwnd)
            .cloned()
    }

    fn push_event_with_modifiers(
        &self,
        window: Option<WindowId>,
        modifiers: Modifiers,
        kind: EventKind,
    ) {
        self.events.borrow_mut().push(Event {
            window,
            modifiers,
            kind,
        });
    }

    fn push_event(&self, window: Option<WindowId>, kind: EventKind) {
        self.push_event_with_modifiers(window, current_modifiers(), kind);
    }

    fn run_paint_callback(&self) {
        // Take the callback out while it runs so it can freely call back into
        // this API (including `set_paint_callback`), and so a nested WM_PAINT
        // can't recurse into it.
        let cb = self.paint_callback.borrow_mut().take();
        if let Some(mut cb) = cb {
            cb();
            let mut slot = self.paint_callback.borrow_mut();
            if slot.is_none() {
                *slot = Some(cb);
            }
        }
    }

    fn resume_panic(&self) {
        let p = self.pending_panic.borrow_mut().take();
        if let Some(p) = p {
            resume_unwind(p);
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

fn key_state_down(vk: u32) -> bool {
    unsafe { GetKeyState(vk as i32) < 0 }
}

fn current_modifiers() -> Modifiers {
    let mut m = Modifiers::NONE;
    if key_state_down(VK_CONTROL) {
        m |= Modifiers::CTRL;
    }
    if key_state_down(VK_SHIFT) {
        m |= Modifiers::SHIFT;
    }
    if key_state_down(VK_MENU) {
        m |= Modifiers::ALT;
    }
    m
}

fn lparam_pos(lparam: LPARAM) -> Vec2 {
    Vec2::new(
        (lparam as u16 as i16) as f32,
        ((lparam >> 16) as u16 as i16) as f32,
    )
}

fn client_rect(hwnd: HWND) -> Rect {
    let mut r = RECT::default();
    unsafe { GetClientRect(hwnd, &mut r) };
    Rect::from_raw(r)
}

fn mouse_pos(hwnd: HWND) -> Vec2 {
    let mut p = POINT::default();
    unsafe {
        if GetCursorPos(&mut p) != 0 {
            ScreenToClient(hwnd, &mut p);
            Vec2::new(p.x as f32, p.y as f32)
        } else {
            Vec2::default()
        }
    }
}

fn monitor_info(m: Monitor) -> Option<MONITORINFOEXW> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    let ok = unsafe {
        GetMonitorInfoW(
            m.raw(),
            &mut info as *mut MONITORINFOEXW as *mut MONITORINFO,
        )
    };
    (ok != 0).then_some(info)
}

////////////////////////////////
// Window procedure

// Safe `extern "system" fn`: it coerces to the `unsafe extern "system" fn` WNDPROC type.
extern "system" fn wnd_proc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let Some(st) = current_state() else {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    };
    // A panic is pending: stop running user code until `get_events` re-raises it.
    if st.pending_panic.borrow().is_some() {
        return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
    }
    match catch_unwind(AssertUnwindSafe(|| {
        handle_message(&st, hwnd, msg, wparam, lparam)
    })) {
        Ok(v) => v,
        Err(payload) => {
            *st.pending_panic.borrow_mut() = Some(payload);
            0
        }
    }
}

fn push_key_event(st: &State, wid: Option<WindowId>, wparam: WPARAM, lparam: LPARAM) {
    let vk = wparam as u32;
    let lp = lparam as u32;

    let was_down = lp & (1 << 30) != 0;
    let is_down = lp & (1 << 31) == 0;
    let mut release = false;
    let mut is_repeat = false;
    if !is_down {
        release = true;
    } else if was_down {
        is_repeat = true;
    }

    let right_sided = lp & (1 << 24) != 0
        && matches!(
            vk,
            VK_CONTROL | VK_RCONTROL | VK_MENU | VK_RMENU | VK_SHIFT | VK_RSHIFT
        );

    let key = Key::from_vkey(vk);
    let mut mods = current_modifiers();
    // A modifier key's own press/release doesn't count as a held modifier.
    match key {
        Key::Alt => mods.remove(Modifiers::ALT),
        Key::Ctrl => mods.remove(Modifiers::CTRL),
        Key::Shift => mods.remove(Modifiers::SHIFT),
        _ => {}
    }

    let ev = KeyEvent {
        key,
        pos: Vec2::default(),
        repeat_count: (lp & 0xFFFF) as u16,
        is_repeat,
        right_sided,
    };
    st.push_event_with_modifiers(
        wid,
        mods,
        if release {
            EventKind::Release(ev)
        } else {
            EventKind::Press(ev)
        },
    );
}

fn handle_message(st: &State, hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        let def = || DefWindowProcW(hwnd, msg, wparam, lparam);
        if !st.ready.get() {
            return def();
        }

        let window = st.find_window(hwnd);
        let wid = window.as_ref().map(|w| WindowId::from_hwnd(w.hwnd));
        let window_custom_border = window.as_ref().map_or(false, |w| w.custom_border);
        let window_composition = window
            .as_ref()
            .map_or(false, |w| w.composition_enabled.get());
        // `true` while a window with a custom border is being created (or exists).
        let custom_chrome = st.new_window_custom_border.get() || window_custom_border;

        match msg {
            WM_ENTERSIZEMOVE => {
                st.resizing.set(true);
                0
            }
            WM_EXITSIZEMOVE => {
                st.resizing.set(false);
                0
            }

            WM_SIZE | WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                BeginPaint(hwnd, &mut ps);
                st.run_paint_callback();
                EndPaint(hwnd, &ps);
                DwmFlush();
                0
            }

            WM_CLOSE => {
                st.push_event(wid, EventKind::WindowClose);
                PostThreadMessageW(st.thread_id, WM_USER_WAKEUP, 0, 0);
                0
            }

            WM_LBUTTONUP | WM_MBUTTONUP | WM_RBUTTONUP | WM_LBUTTONDOWN | WM_MBUTTONDOWN
            | WM_RBUTTONDOWN => {
                let release = matches!(msg, WM_LBUTTONUP | WM_MBUTTONUP | WM_RBUTTONUP);
                let key = match msg {
                    WM_LBUTTONUP | WM_LBUTTONDOWN => Key::LeftMouseButton,
                    WM_MBUTTONUP | WM_MBUTTONDOWN => Key::MiddleMouseButton,
                    _ => Key::RightMouseButton,
                };
                let ev = KeyEvent {
                    key,
                    pos: lparam_pos(lparam),
                    ..KeyEvent::default()
                };
                st.push_event(
                    wid,
                    if release {
                        EventKind::Release(ev)
                    } else {
                        EventKind::Press(ev)
                    },
                );
                if release {
                    ReleaseCapture();
                } else {
                    SetCapture(hwnd);
                }
                0
            }

            WM_MOUSEMOVE => {
                if let Some(w) = &window {
                    if !w.mouse_tracking.get() {
                        let mut t = TRACKMOUSEEVENT::default();
                        t.cbSize = size_of::<TRACKMOUSEEVENT>() as u32;
                        t.dwFlags = TME_LEAVE;
                        t.hwndTrack = hwnd;
                        if TrackMouseEvent(&mut t) != 0 {
                            w.mouse_tracking.set(true);
                        }
                    }
                }
                st.push_event(
                    wid,
                    EventKind::MouseMove {
                        pos: lparam_pos(lparam),
                    },
                );
                0
            }

            WM_MOUSELEAVE => {
                if let Some(w) = &window {
                    w.mouse_tracking.set(false);
                }
                st.push_event(wid, EventKind::MouseLeave);
                0
            }

            // A layered window is fully redrawn by `present`; erasing would only flicker.
            WM_ERASEBKGND if window.as_ref().map_or(false, |w| w.transparent) => 1,

            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                let wheel = ((wparam >> 16) as u16 as i16) as f32;
                // Wheel messages carry *screen* coordinates.
                let mut p = POINT {
                    x: (lparam as u16 as i16) as i32,
                    y: ((lparam >> 16) as u16 as i16) as i32,
                };
                ScreenToClient(hwnd, &mut p);
                let delta = if msg == WM_MOUSEWHEEL {
                    Vec2::new(0.0, -wheel)
                } else {
                    Vec2::new(wheel, 0.0)
                };
                st.push_event(
                    wid,
                    EventKind::Scroll {
                        pos: Vec2::new(p.x as f32, p.y as f32),
                        delta,
                    },
                );
                0
            }

            WM_SYSKEYDOWN | WM_SYSKEYUP | WM_KEYDOWN | WM_KEYUP => {
                let vk = wparam as u32;
                let mut result = 0;
                if (msg == WM_SYSKEYDOWN || msg == WM_SYSKEYUP)
                    && vk != VK_MENU
                    && (vk < VK_F1 || VK_F24 < vk || vk == VK_F4)
                {
                    result = def();
                }
                push_key_event(st, wid, wparam, lparam);
                result
            }

            WM_SYSCHAR => {
                if (wparam as u16) as u32 == VK_SPACE {
                    def()
                } else {
                    0
                }
            }

            WM_CHAR => {
                let mut c = wparam as u32;
                if (0xD800..0xDC00).contains(&c) {
                    // High surrogate: stash it and wait for the low half.
                    if let Some(w) = &window {
                        w.high_surrogate.set(c as u16);
                    }
                    return 0;
                }
                if (0xDC00..0xE000).contains(&c) {
                    let hi = window.as_ref().map_or(0, |w| w.high_surrogate.replace(0));
                    if hi == 0 {
                        return 0;
                    }
                    c = 0x10000 + (((hi as u32) - 0xD800) << 10) + (c - 0xDC00);
                }
                if (c >= 32 && c != 127) || c == '\r' as u32 {
                    if c == '\r' as u32 {
                        c = '\n' as u32;
                    }
                    if let Some(ch) = char::from_u32(c) {
                        let mut mods = current_modifiers();
                        // Bit 29 of lParam is the "ALT key is down" context code.
                        if lparam & (1 << 29) != 0 {
                            mods |= Modifiers::ALT;
                        }
                        st.push_event_with_modifiers(wid, mods, EventKind::Text(ch));
                    }
                }
                0
            }

            WM_KILLFOCUS => {
                st.push_event(wid, EventKind::WindowLoseFocus);
                ReleaseCapture();
                0
            }

            WM_SETCURSOR => {
                let Some(w) = window.as_ref() else {
                    return def();
                };
                let client = client_rect(hwnd);
                let mouse = mouse_pos(hwnd);
                let is_fullscreen = w.fullscreen.get();
                let mut on_border = false;
                if w.custom_border && !is_fullscreen {
                    let t = w.edge_thickness.get();
                    let on_x = mouse.x <= t || client.x1 - t <= mouse.x;
                    let on_y = mouse.y <= t || client.y1 - t <= mouse.y;
                    on_border = on_x || on_y;
                }
                if !st.resizing.get() && !on_border && client.contains(mouse) {
                    SetCursor(st.cursor.get());
                    0
                } else {
                    def()
                }
            }

            WM_DPICHANGED => {
                let new_dpi = (wparam & 0xFFFF) as f32;
                let r = *(lparam as *const RECT);
                let borderless = window.as_ref().map_or(false, |w| w.borderless);
                if let Some(w) = &window {
                    w.dpi.set(new_dpi);
                }
                // Borderless windows are sized by the app (often in physical px): keep their size.
                if !borderless {
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        0,
                    );
                }
                st.push_event(wid, EventKind::DpiChanged(new_dpi));
                0
            }

            WM_DROPFILES => {
                let drop = wparam as HDROP;
                let mut pt = POINT::default();
                DragQueryPoint(drop, &mut pt);
                let count = DragQueryFileW(drop, 0xFFFF_FFFF, null_mut(), 0);
                let mut paths = Vec::with_capacity(count as usize);
                for i in 0..count {
                    let len = DragQueryFileW(drop, i, null_mut(), 0);
                    let mut buf = vec![0u16; len as usize + 1];
                    let copied = DragQueryFileW(drop, i, buf.as_mut_ptr(), buf.len() as u32);
                    paths.push(PathBuf::from(OsString::from_wide(&buf[..copied as usize])));
                }
                DragFinish(drop);
                st.push_event(
                    wid,
                    EventKind::FileDrop {
                        pos: Vec2::new(pt.x as f32, pt.y as f32),
                        paths,
                    },
                );
                0
            }

            //- custom border
            WM_NCPAINT => {
                if st.new_window_custom_border.get()
                    || (window_custom_border && !window_composition)
                {
                    0
                } else {
                    def()
                }
            }

            WM_DWMCOMPOSITIONCHANGED => {
                if window_custom_border {
                    let mut enabled: BOOL = 0;
                    DwmIsCompositionEnabled(&mut enabled);
                    if let Some(w) = &window {
                        w.composition_enabled.set(enabled != 0);
                    }
                    if enabled != 0 {
                        let m = MARGINS {
                            cxLeftWidth: 0,
                            cxRightWidth: 0,
                            cyTopHeight: 1,
                            cyBottomHeight: 0,
                        };
                        DwmExtendFrameIntoClientArea(hwnd, &m);
                        // NOTE: the C original passes `&enabled` (a BOOL, i.e. 1 ==
                        // DWMNCRP_DISABLED) rather than the DWMNCRP_ENABLED variable it
                        // declares right above. Behaviour is preserved here on purpose;
                        // switch to `DWMNCRP_ENABLED` if that was not intended.
                        let policy: u32 = enabled as u32;
                        let _ = DWMNCRP_ENABLED;
                        DwmSetWindowAttribute(
                            hwnd,
                            DWMWA_NCRENDERING_POLICY,
                            &policy as *const u32 as *const c_void,
                            size_of::<u32>() as u32,
                        );
                    }
                    0
                } else {
                    def()
                }
            }

            // As in the original: swallowing this means DefWindowProc never turns it
            // into WM_SIZE / WM_MOVE, so repainting is driven by WM_PAINT.
            WM_WINDOWPOSCHANGED => 0,

            // Undocumented messages for drawing themed window borders.
            WM_NCUAHDRAWCAPTION | WM_NCUAHDRAWFRAME => {
                if custom_chrome {
                    0
                } else {
                    def()
                }
            }

            WM_SETICON | WM_SETTEXT => {
                if st.new_window_custom_border.get()
                    || (window_custom_border && !window_composition)
                {
                    // https://blogs.msdn.microsoft.com/wpfsdk/2008/09/08/custom-window-chrome-in-wpf/
                    let old_style = GetWindowLongW(hwnd, GWL_STYLE);
                    SetWindowLongW(hwnd, GWL_STYLE, old_style & !(WS_VISIBLE as i32));
                    let r = def();
                    SetWindowLongW(hwnd, GWL_STYLE, old_style);
                    r
                } else {
                    def()
                }
            }

            // Without forcing lParam to -1 here, custom-border windows flicker on activation.
            WM_NCACTIVATE => {
                if !custom_chrome {
                    def()
                } else {
                    DefWindowProcW(hwnd, msg, wparam, -1)
                }
            }

            WM_NCCALCSIZE => {
                if custom_chrome {
                    let api = api();
                    let dpi = api.dpi_for_window(hwnd);
                    let frame_x = api.metric(SM_CXFRAME, dpi);
                    let frame_y = api.metric(SM_CYFRAME, dpi);
                    let padding = api.metric(SM_CXPADDEDBORDER, dpi);
                    let is_fullscreen = window.as_ref().map_or(false, |w| w.fullscreen.get());
                    if !is_fullscreen {
                        let rect: *mut RECT = if wparam == 0 {
                            lparam as *mut RECT
                        } else {
                            core::ptr::addr_of_mut!((*(lparam as *mut NCCALCSIZE_PARAMS)).rgrc)
                                as *mut RECT
                        };
                        (*rect).right -= frame_x + padding;
                        (*rect).left += frame_x + padding;
                        (*rect).bottom -= frame_y + padding;
                        if IsZoomed(hwnd) != 0 {
                            (*rect).top += frame_y + padding;
                            // Without this a hidden taskbar can't be revealed by hovering
                            // the screen edge (can leave a 1px bottom border when maximized).
                            (*rect).bottom -= 1;
                        }
                    }
                    0
                } else {
                    def()
                }
            }

            WM_NCHITTEST => {
                let is_fullscreen = window.as_ref().map_or(false, |w| w.fullscreen.get());
                let Some(w) = window
                    .as_ref()
                    .filter(|w| w.custom_border && !is_fullscreen)
                else {
                    return def();
                };

                // Let the default procedure handle the resize borders.
                let result = def();
                if matches!(
                    result,
                    HTNOWHERE
                        | HTRIGHT
                        | HTLEFT
                        | HTTOPLEFT
                        | HTTOPRIGHT
                        | HTBOTTOMRIGHT
                        | HTBOTTOM
                        | HTBOTTOMLEFT
                ) {
                    return result;
                }

                let mut pos = POINT {
                    x: (lparam as u16 as i16) as i32,
                    y: ((lparam >> 16) as u16 as i16) as i32,
                };
                ScreenToClient(hwnd, &mut pos);

                // NCCALCSIZE adjustments confuse the default top-edge detection,
                // so test the top resize band manually.
                let api = api();
                let dpi = api.dpi_for_window(hwnd);
                let frame_y = api.metric(SM_CYFRAME, dpi);

                let over_top_resize = pos.y >= 0 && pos.y < frame_y;
                let over_title_bar = pos.y >= 0 && (pos.y as f32) < w.title_thickness.get();
                let (px, py) = (pos.x as f32, pos.y as f32);
                let over_client_area = w
                    .title_bar_client_areas
                    .borrow()
                    .iter()
                    .any(|r| r.x0 <= px && px < r.x1 && r.y0 <= py && py < r.y1);

                if IsZoomed(hwnd) != 0 {
                    if over_client_area {
                        HTCLIENT
                    } else if over_title_bar {
                        HTCAPTION
                    } else {
                        HTCLIENT
                    }
                } else {
                    // Swap the first two branches to prefer resizing over title-bar widgets
                    // when hovering the very top edge.
                    if over_client_area {
                        HTCLIENT
                    } else if over_top_resize {
                        HTTOP
                    } else if over_title_bar {
                        HTCAPTION
                    } else {
                        HTCLIENT
                    }
                }
            }

            _ => def(),
        }
    }
}

////////////////////////////////
// Monitors

/// A display monitor handle (may go stale if monitors are unplugged; queries then fail softly).
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct Monitor(usize);

impl Monitor {
    fn raw(self) -> HMONITOR {
        self.0 as HMONITOR
    }

    /// Device name, e.g. `\\.\DISPLAY1`.
    pub fn name(self) -> Option<String> {
        let info = monitor_info(self)?;
        let end = info
            .szDevice
            .iter()
            .position(|&c| c == 0)
            .unwrap_or(info.szDevice.len());
        Some(String::from_utf16_lossy(&info.szDevice[..end]))
    }

    /// Full monitor rect (including the taskbar area), in virtual-screen coordinates.
    pub fn bounds(self) -> Option<Rect> {
        monitor_info(self).map(|i| Rect::from_raw(i.monitorInfo.rcMonitor))
    }

    /// Work area (monitor minus taskbar), in virtual-screen coordinates.
    pub fn work_area(self) -> Option<Rect> {
        monitor_info(self).map(|i| Rect::from_raw(i.monitorInfo.rcWork))
    }

    /// Work-area size; zero if the monitor is gone.
    pub fn work_area_size(self) -> Vec2 {
        self.work_area().map_or(Vec2::default(), |r| r.size())
    }

    /// Effective DPI (96 if unavailable).
    pub fn dpi(self) -> f32 {
        if let Some(f) = api().get_dpi_for_monitor {
            let (mut x, mut y) = (0u32, 0u32);
            let hr = unsafe { f(self.raw(), MDT_EFFECTIVE_DPI, &mut x, &mut y) };
            if hr >= 0 && x != 0 {
                return x as f32;
            }
        }
        96.0
    }
}

// Only ever invoked synchronously by `WindowManager::monitors`, which passes a valid
// `*mut Vec<Monitor>` in `data`.
extern "system" fn enum_monitors_proc(
    monitor: HMONITOR,
    _hdc: HDC,
    _rect: *mut RECT,
    data: LPARAM,
) -> BOOL {
    let v = unsafe { &mut *(data as *mut Vec<Monitor>) };
    v.push(Monitor(monitor as usize));
    1
}

////////////////////////////////
// Waker

/// Wakes a blocked [`WindowManager::get_events`]`(wait = true)` from any thread.
#[derive(Clone, Copy, Debug)]
pub struct Waker {
    thread_id: u32,
}

impl Waker {
    pub fn wake(&self) {
        unsafe {
            PostThreadMessageW(self.thread_id, WM_USER_WAKEUP, 0, 0);
        }
    }
}

////////////////////////////////
// WindowManager

struct ResetFlag<'a>(&'a Cell<bool>);
impl Drop for ResetFlag<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

#[derive(Clone, Copy)]
enum Wait {
    No,
    Forever,
    For(Duration),
}

/// Sleeps until a message is queued or `timeout` elapsed (whichever comes first).
unsafe fn wait_for_input(st: &State, timeout: Duration) {
    let timer = st.wait_timer.get();
    if !timer.is_null() {
        // Negative = relative, in 100 ns units.
        let due = -((timeout.as_nanos() / 100).min(i64::MAX as u128) as i64).max(1);
        if SetWaitableTimer(timer, &due, 0, null(), null(), 0) != 0 {
            let handles = [timer];
            MsgWaitForMultipleObjectsEx(
                1,
                handles.as_ptr(),
                INFINITE,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            );
            CancelWaitableTimer(timer);
            return;
        }
    }
    // Fallback: plain timeout (15.6 ms granularity on older Windows).
    let ms = timeout.as_millis().min((INFINITE - 1) as u128) as u32;
    MsgWaitForMultipleObjectsEx(0, null(), ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
}

/// Entry point. One per thread; that thread owns all windows it creates and must pump
/// [`get_events`](Self::get_events).
pub struct WindowManager {
    state: Rc<State>,
}

impl WindowManager {
    /// Sets per-monitor-v2 DPI awareness (process-wide), registers the window class and
    /// gathers system info. Fails if this thread already has a `WindowManager`.
    pub fn init() -> io::Result<WindowManager> {
        if current_state().is_some() {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "WindowManager already initialised on this thread",
            ));
        }

        unsafe {
            //- dpi awareness
            let user32 = GetModuleHandleA(b"user32.dll\0".as_ptr());
            let shcore = LoadLibraryA(b"shcore.dll\0".as_ptr());
            if let Some(f) = load_proc::<SetProcessDpiAwarenessContextFn>(
                user32,
                b"SetProcessDpiAwarenessContext\0",
            ) {
                f(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            } else {
                if let Some(f) =
                    load_proc::<SetProcessDpiAwarenessFn>(shcore, b"SetProcessDpiAwareness\0")
                {
                    f(2); // PROCESS_PER_MONITOR_DPI_AWARE
                }
                SetProcessDPIAware();
            }
            let _ = api(); // resolve the rest up front

            // Force creation of this thread's message queue: `PostThreadMessage` (the Waker)
            // fails until it exists, and a worker may try to wake us before the first window.
            let mut probe = MSG::default();
            PeekMessageW(&mut probe, null_mut(), WM_USER, WM_USER, PM_NOREMOVE);

            //- window class
            let hinstance = GetModuleHandleW(null());
            let class_name = wide(CLASS_NAME);
            let wc = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                style: CS_VREDRAW | CS_HREDRAW,
                lpfnWndProc: Some(wnd_proc),
                cbClsExtra: 0,
                cbWndExtra: 0,
                hInstance: hinstance,
                // Icon resource #1 of the executable, if any.
                hIcon: LoadIconW(hinstance, 1usize as *const u16),
                hCursor: LoadCursorW(null_mut(), IDC_ARROW as *const u16),
                hbrBackground: null_mut(),
                lpszMenuName: null(),
                lpszClassName: class_name.as_ptr(),
                hIconSm: null_mut(),
            };
            if RegisterClassExW(&wc) == 0 {
                let err = io::Error::last_os_error();
                if GetLastError() != ERROR_CLASS_ALREADY_EXISTS {
                    return Err(err);
                }
            }

            //- system info
            let mut dm = DEVMODEW::default();
            dm.dmSize = size_of::<DEVMODEW>() as u16;
            let refresh = if EnumDisplaySettingsW(null(), ENUM_CURRENT_SETTINGS, &mut dm) != 0 {
                dm.dmDisplayFrequency as f32
            } else {
                60.0
            };
            let system_info = SystemInfo {
                double_click_time: GetDoubleClickTime() as f32 / 1000.0,
                caret_blink_time: GetCaretBlinkTime() as f32 / 1000.0,
                default_refresh_rate: refresh,
            };

            let state = Rc::new(State {
                hinstance,
                thread_id: GetCurrentThreadId(),
                system_info,
                // Handle messages from the start: otherwise the first WM_NCCALCSIZE of a
                // custom-border window (sent during creation) gets the default frame.
                ready: Cell::new(true),
                in_get_events: Cell::new(false),
                resizing: Cell::new(false),
                new_window_custom_border: Cell::new(false),
                cursor: Cell::new(LoadCursorW(null_mut(), IDC_ARROW as *const u16)),
                wait_timer: Cell::new(CreateWaitableTimerExW(
                    null(),
                    null(),
                    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                    TIMER_ALL_ACCESS,
                )),
                windows: RefCell::new(Vec::new()),
                events: RefCell::new(Vec::new()),
                paint_callback: RefCell::new(None),
                pending_panic: RefCell::new(None),
            });
            STATE.with(|s| *s.borrow_mut() = Some(state.clone()));
            Ok(WindowManager { state })
        }
    }

    pub fn system_info(&self) -> SystemInfo {
        self.state.system_info
    }

    //- paint callback (the original's `update()`)

    /// Called from inside the window procedure on `WM_PAINT`/`WM_SIZE`, which includes the
    /// modal move/resize loop that runs *inside* [`get_events`](Self::get_events). It may call
    /// any window API except `get_events` itself.
    pub fn set_paint_callback(&self, f: impl FnMut() + 'static) {
        *self.state.paint_callback.borrow_mut() = Some(Box::new(f));
    }

    pub fn clear_paint_callback(&self) {
        *self.state.paint_callback.borrow_mut() = None;
    }

    //- events

    /// Pumps the message queue and returns the events produced.
    ///
    /// With `wait = true` this blocks until at least one message arrives (see [`Waker`]).
    /// Events produced between calls (e.g. by synchronous messages from other API calls)
    /// are retained and returned here. Calling this re-entrantly (from the paint callback)
    /// returns an empty list. A panic in the window procedure is re-raised here.
    pub fn get_events(&self, wait: bool) -> Vec<Event> {
        self.pump(if wait { Wait::Forever } else { Wait::No })
    }

    /// Like [`get_events`](Self::get_events), but blocks for at most `timeout` (it returns as soon
    /// as a message arrives, or a [`Waker`] fires). `Duration::ZERO` never blocks.
    ///
    /// Uses a high-resolution waitable timer when Windows has one (10 1803+), so animation
    /// frame times are accurate to ~1 ms instead of the 15.6 ms system tick.
    pub fn get_events_timeout(&self, timeout: Duration) -> Vec<Event> {
        self.pump(if timeout.is_zero() {
            Wait::No
        } else {
            Wait::For(timeout)
        })
    }

    /// Blocks until the next display refresh (`DwmFlush`). Call it after presenting a frame
    /// while animating to pace the loop to the monitor.
    pub fn wait_for_vsync(&self) {
        unsafe {
            DwmFlush();
        }
    }

    fn pump(&self, wait: Wait) -> Vec<Event> {
        let st = &*self.state;
        if st.in_get_events.replace(true) {
            return Vec::new();
        }
        let _reset = ResetFlag(&st.in_get_events);
        st.ready.set(true);

        unsafe {
            let mut msg = MSG::default();
            let mut have_first = false;
            match wait {
                Wait::No => {}
                Wait::Forever => match GetMessageW(&mut msg, null_mut(), 0, 0) {
                    0 => st.push_event(None, EventKind::WindowClose), // WM_QUIT
                    -1 => {}
                    _ => have_first = true,
                },
                Wait::For(d) => wait_for_input(st, d),
            }
            if !matches!(wait, Wait::Forever) || have_first {
                loop {
                    if have_first {
                        have_first = false;
                    } else if PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) == 0 {
                        break;
                    }
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                    if msg.message == WM_QUIT {
                        st.push_event(None, EventKind::WindowClose);
                    }
                    st.resume_panic();
                }
            }
        }

        std::mem::take(&mut *st.events.borrow_mut())
    }

    /// A `Send + Sync` handle that wakes a blocked `get_events(true)`.
    pub fn waker(&self) -> Waker {
        Waker {
            thread_id: self.state.thread_id,
        }
    }

    pub fn wake_up(&self) {
        self.waker().wake();
    }

    //- input state

    pub fn modifiers(&self) -> Modifiers {
        current_modifiers()
    }

    pub fn is_key_down(&self, key: Key) -> bool {
        let vk = key.to_vkey();
        vk != 0 && key_state_down(vk)
    }

    /// Mouse position in `window`'s client space.
    pub fn mouse_position(&self, window: &Window) -> Vec2 {
        mouse_pos(window.data.hwnd)
    }

    /// Mouse position in screen (virtual-desktop) pixels. Sampling this instead of the
    /// window-relative position keeps a window glued to the cursor while *it* is moving.
    pub fn cursor_position(&self) -> Vec2 {
        let mut p = POINT::default();
        unsafe { GetCursorPos(&mut p) };
        Vec2::new(p.x as f32, p.y as f32)
    }

    /// The monitor the cursor is on.
    pub fn monitor_at_cursor(&self) -> Monitor {
        let mut p = POINT::default();
        unsafe {
            GetCursorPos(&mut p);
            Monitor(MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST) as usize)
        }
    }

    //- cursor

    pub fn set_cursor(&self, cursor: Cursor) {
        let id = match cursor {
            Cursor::Pointer => IDC_ARROW,
            Cursor::IBar => IDC_IBEAM,
            Cursor::LeftRight => IDC_SIZEWE,
            Cursor::UpDown => IDC_SIZENS,
            Cursor::DownRight => IDC_SIZENWSE,
            Cursor::UpRight => IDC_SIZENESW,
            Cursor::UpDownLeftRight => IDC_SIZEALL,
            Cursor::HandPoint => IDC_HAND,
            Cursor::Disabled => IDC_NO,
        };
        unsafe {
            let hcursor = LoadCursorW(null_mut(), id as *const u16);
            if !self.state.resizing.get() {
                if hcursor != self.state.cursor.get() {
                    PostMessageW(null_mut(), WM_SETCURSOR, 0, 0);
                    // Nudging the cursor makes Windows re-send WM_SETCURSOR.
                    let mut p = POINT::default();
                    GetCursorPos(&mut p);
                    SetCursorPos(p.x, p.y);
                }
                self.state.cursor.set(hcursor);
            }
        }
    }

    //- clipboard

    pub fn set_clipboard_text(&self, text: &str) -> io::Result<()> {
        clipboard::set_text(text)
    }

    pub fn clipboard_text(&self) -> Option<String> {
        clipboard::text()
    }

    /// See [`clipboard::set_image`] (also available as a free function usable from any thread).
    pub fn set_clipboard_image(
        &self,
        width: u32,
        height: u32,
        rgba: &[u8],
        png: Option<&[u8]>,
    ) -> io::Result<()> {
        clipboard::set_image(width, height, rgba, png)
    }

    //- external windows

    pub fn focused_external_window(&self) -> Option<ExternalWindow> {
        let h = unsafe { GetForegroundWindow() };
        (!h.is_null()).then(|| ExternalWindow(h as usize))
    }

    pub fn focus_external_window(&self, w: ExternalWindow) {
        let h = w.0 as HWND;
        unsafe {
            SetForegroundWindow(h);
            SetFocus(h);
        }
    }

    //- monitors

    pub fn monitors(&self) -> Vec<Monitor> {
        let mut v: Vec<Monitor> = Vec::new();
        unsafe {
            // The callback runs synchronously inside this call, so the pointer is valid.
            EnumDisplayMonitors(
                null_mut(),
                null(),
                Some(enum_monitors_proc),
                &mut v as *mut Vec<Monitor> as LPARAM,
            );
        }
        v
    }

    pub fn primary_monitor(&self) -> Monitor {
        let h = unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) };
        Monitor(h as usize)
    }

    //- windows

    /// Creates a (hidden) window. Call [`Window::first_paint`] after your first frame to show it.
    pub fn open_window(&self, rect: Rect, flags: WindowFlags, title: &str) -> io::Result<Window> {
        let st = &*self.state;
        let transparent = flags.contains(WindowFlags::TRANSPARENT);
        let borderless = flags.contains(WindowFlags::BORDERLESS) || transparent;
        let custom_border = flags.contains(WindowFlags::CUSTOM_BORDER) && !borderless;
        let use_default_position = flags.contains(WindowFlags::USE_DEFAULT_POSITION);
        let size = rect.size();

        let title16 = wide(title);
        let class16 = wide(CLASS_NAME);
        let mut ex_style = WS_EX_APPWINDOW;
        if flags.contains(WindowFlags::NO_REDIRECTION_BITMAP) && !transparent {
            ex_style |= WS_EX_NOREDIRECTIONBITMAP;
        }
        if transparent {
            ex_style |= WS_EX_LAYERED;
        }
        if flags.contains(WindowFlags::ALWAYS_ON_TOP) {
            ex_style |= WS_EX_TOPMOST;
        }
        let style = if borderless {
            WS_POPUP
        } else {
            WS_OVERLAPPEDWINDOW | WS_SIZEBOX
        };

        // The window procedure sees WM_NCCALCSIZE etc. *during* CreateWindowExW, before the
        // window is registered, so it learns about the custom border through this flag.
        st.new_window_custom_border.set(custom_border);
        let hwnd = unsafe {
            CreateWindowExW(
                ex_style,
                class16.as_ptr(),
                title16.as_ptr(),
                style,
                if use_default_position {
                    CW_USEDEFAULT
                } else {
                    rect.x0 as i32
                },
                if use_default_position {
                    CW_USEDEFAULT
                } else {
                    rect.y0 as i32
                },
                size.x as i32,
                size.y as i32,
                null_mut(),
                null_mut(),
                st.hinstance,
                null_mut(),
            )
        };
        // Capture the OS error immediately; only used if creation failed.
        let create_err = io::Error::last_os_error();
        st.new_window_custom_border.set(false);
        if hwnd.is_null() {
            return Err(create_err);
        }

        let mut placement = WINDOWPLACEMENT::default();
        placement.length = size_of::<WINDOWPLACEMENT>() as u32;

        let data = unsafe {
            DragAcceptFiles(hwnd, 1);
            let mut comp: BOOL = 0;
            DwmIsCompositionEnabled(&mut comp);
            Rc::new(WindowData {
                hwnd,
                hdc: GetDC(hwnd),
                dpi: Cell::new(api().dpi_for_window(hwnd) as f32),
                custom_border,
                borderless,
                transparent,
                fullscreen: Cell::new(false),
                mouse_tracking: Cell::new(false),
                saved_rect: Cell::new(RECT::default()),
                composition_enabled: Cell::new(comp != 0),
                title_thickness: Cell::new(0.0),
                edge_thickness: Cell::new(0.0),
                title_bar_client_areas: RefCell::new(Vec::new()),
                saved_placement: Cell::new(placement),
                first_paint_done: Cell::new(false),
                maximize_on_first_paint: Cell::new(false),
                high_surrogate: Cell::new(0),
            })
        };
        st.windows.borrow_mut().push(data.clone());

        if custom_border {
            unsafe {
                // Keep the drop shadow / rounded corners, then make Windows recompute the
                // non-client area now that the window is registered with the custom border.
                if data.composition_enabled.get() {
                    let m = MARGINS {
                        cxLeftWidth: 0,
                        cxRightWidth: 0,
                        cyTopHeight: 1,
                        cyBottomHeight: 0,
                    };
                    DwmExtendFrameIntoClientArea(hwnd, &m);
                }
                SetWindowPos(
                    hwnd,
                    null_mut(),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE | SWP_FRAMECHANGED,
                );
            }
        }
        Ok(Window { data })
    }
}

////////////////////////////////
// Window

/// An owned top-level window. Dropping it destroys the OS window.
pub struct Window {
    data: Rc<WindowData>,
}

impl Window {
    pub fn id(&self) -> WindowId {
        WindowId::from_hwnd(self.data.hwnd)
    }

    /// Raw `HWND`, e.g. for `raw-window-handle` / wgpu surface creation.
    pub fn hwnd(&self) -> *mut c_void {
        self.data.hwnd
    }

    /// Raw `HINSTANCE` of the running module.
    pub fn hinstance(&self) -> *mut c_void {
        unsafe { GetModuleHandleW(null()) }
    }

    /// The window's `HDC` (obtained once with `GetDC`; released on drop).
    pub fn hdc(&self) -> *mut c_void {
        self.data.hdc
    }

    /// Explicitly destroys the window (same as dropping it).
    pub fn close(self) {}

    pub fn set_title(&self, title: &str) {
        let t = wide(title);
        unsafe {
            SetWindowTextW(self.data.hwnd, t.as_ptr());
        }
    }

    /// Shows the window (call after the first frame is ready). Applies a maximize requested earlier.
    pub fn first_paint(&self) {
        self.data.first_paint_done.set(true);
        unsafe {
            ShowWindow(self.data.hwnd, SW_SHOW);
            if self.data.maximize_on_first_paint.get() {
                ShowWindow(self.data.hwnd, SW_MAXIMIZE);
            }
        }
    }

    pub fn focus(&self) {
        unsafe {
            SetForegroundWindow(self.data.hwnd);
            SetFocus(self.data.hwnd);
        }
    }

    pub fn is_focused(&self) -> bool {
        unsafe { GetForegroundWindow() == self.data.hwnd }
    }

    pub fn is_fullscreen(&self) -> bool {
        self.data.fullscreen.get()
    }

    /// Borderless fullscreen on the monitor the window is on; leaving restores the old
    /// placement. Works for normal, custom-border and [`BORDERLESS`](WindowFlags::BORDERLESS) windows.
    pub fn set_fullscreen(&self, fullscreen: bool) {
        let hwnd = self.data.hwnd;
        let already = self.data.fullscreen.get();
        unsafe {
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            if fullscreen {
                if already {
                    return;
                }
                let mut mi = MONITORINFO::default();
                mi.cbSize = size_of::<MONITORINFO>() as u32;
                if GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut mi) == 0
                {
                    return;
                }
                if self.data.borderless {
                    let mut r = RECT::default();
                    GetWindowRect(hwnd, &mut r);
                    self.data.saved_rect.set(r);
                } else {
                    let mut p = self.data.saved_placement.get();
                    p.length = size_of::<WINDOWPLACEMENT>() as u32;
                    GetWindowPlacement(hwnd, &mut p);
                    self.data.saved_placement.set(p);
                }
                // Set the flag first: the messages SetWindowPos sends consult it.
                self.data.fullscreen.set(true);
                let (x, y) = (mi.rcMonitor.left, mi.rcMonitor.top);
                let (w, h) = (
                    mi.rcMonitor.right - mi.rcMonitor.left,
                    mi.rcMonitor.bottom - mi.rcMonitor.top,
                );
                if self.data.borderless {
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        x,
                        y,
                        w,
                        h,
                        SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE,
                    );
                } else {
                    SetWindowLongW(hwnd, GWL_STYLE, (style & !WS_OVERLAPPEDWINDOW) as i32);
                    SetWindowPos(
                        hwnd,
                        HWND_TOP,
                        x,
                        y,
                        w,
                        h,
                        SWP_NOOWNERZORDER | SWP_FRAMECHANGED,
                    );
                }
            } else if already {
                // (Only restore if we actually went fullscreen; otherwise the saved
                // placement is empty and restoring it would hide the window.)
                self.data.fullscreen.set(false);
                if self.data.borderless {
                    let r = self.data.saved_rect.get();
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        r.left,
                        r.top,
                        r.right - r.left,
                        r.bottom - r.top,
                        SWP_NOZORDER | SWP_NOOWNERZORDER | SWP_NOACTIVATE,
                    );
                } else {
                    SetWindowLongW(hwnd, GWL_STYLE, (style | WS_OVERLAPPEDWINDOW) as i32);
                    let p = self.data.saved_placement.get();
                    SetWindowPlacement(hwnd, &p);
                    SetWindowPos(
                        hwnd,
                        null_mut(),
                        0,
                        0,
                        0,
                        0,
                        SWP_NOMOVE
                            | SWP_NOSIZE
                            | SWP_NOZORDER
                            | SWP_NOOWNERZORDER
                            | SWP_FRAMECHANGED,
                    );
                }
            }
        }
    }

    /// Moves and resizes the window (outer rect, screen coordinates, physical px).
    /// For a [`TRANSPARENT`](WindowFlags::TRANSPARENT) window prefer [`present`](Self::present),
    /// which moves, resizes and redraws in one atomic step.
    pub fn set_rect(&self, rect: Rect) {
        let s = rect.size();
        unsafe {
            SetWindowPos(
                self.data.hwnd,
                null_mut(),
                rect.x0.round() as i32,
                rect.y0.round() as i32,
                s.x.round() as i32,
                s.y.round() as i32,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Moves the window's top-left corner to `pos` (screen coordinates), keeping its size.
    pub fn set_position(&self, pos: Vec2) {
        unsafe {
            SetWindowPos(
                self.data.hwnd,
                null_mut(),
                pos.x.round() as i32,
                pos.y.round() as i32,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Resizes the window (outer size, physical px), keeping its top-left corner.
    pub fn set_size(&self, size: Vec2) {
        unsafe {
            SetWindowPos(
                self.data.hwnd,
                null_mut(),
                0,
                0,
                size.x.round() as i32,
                size.y.round() as i32,
                SWP_NOMOVE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// Toggles `WS_EX_TOPMOST` (see [`WindowFlags::ALWAYS_ON_TOP`]).
    pub fn set_always_on_top(&self, on: bool) {
        unsafe {
            SetWindowPos(
                self.data.hwnd,
                if on { HWND_TOPMOST } else { HWND_NOTOPMOST },
                0,
                0,
                0,
                0,
                SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
            );
        }
    }

    /// Shows `canvas` as the window's content (`UpdateLayeredWindow`, per-pixel alpha).
    ///
    /// Needs [`WindowFlags::TRANSPARENT`]. The window takes the canvas' size; if `pos` is
    /// `Some`, it also moves its top-left corner to that screen position in the *same*
    /// atomic step, so resizing a window around its centre never tears or flickers.
    /// The pixels must be premultiplied (see [`ArgbCanvas`]).
    pub fn present(&self, canvas: &ArgbCanvas, pos: Option<Vec2>) -> io::Result<()> {
        if !self.data.transparent {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "window was not created with WindowFlags::TRANSPARENT",
            ));
        }
        let size = SIZE {
            cx: canvas.size.0,
            cy: canvas.size.1,
        };
        let dst = pos.map(|p| POINT {
            x: p.x.round() as i32,
            y: p.y.round() as i32,
        });
        let src = POINT { x: 0, y: 0 };
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER,
            BlendFlags: 0,
            SourceConstantAlpha: 255,
            AlphaFormat: AC_SRC_ALPHA,
        };
        let ok = unsafe {
            UpdateLayeredWindow(
                self.data.hwnd,
                null_mut(),
                dst.as_ref().map_or(null(), |p| p as *const POINT),
                &size,
                canvas.dc,
                &src,
                0,
                &blend,
                ULW_ALPHA,
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }

    pub fn is_maximized(&self) -> bool {
        unsafe { IsZoomed(self.data.hwnd) != 0 }
    }

    /// Before [`first_paint`](Self::first_paint) this only records the request.
    pub fn set_maximized(&self, maximized: bool) {
        if self.data.first_paint_done.get() {
            unsafe {
                ShowWindow(
                    self.data.hwnd,
                    if maximized { SW_MAXIMIZE } else { SW_RESTORE },
                );
            }
        } else {
            self.data.maximize_on_first_paint.set(maximized);
        }
    }

    pub fn is_minimized(&self) -> bool {
        unsafe { IsIconic(self.data.hwnd) != 0 }
    }

    pub fn set_minimized(&self, minimized: bool) {
        if minimized != self.is_minimized() {
            unsafe {
                ShowWindow(
                    self.data.hwnd,
                    if minimized { SW_MINIMIZE } else { SW_RESTORE },
                );
            }
        }
    }

    /// Invalidates the whole client area so a `WM_PAINT` (and your paint callback) follows.
    pub fn request_redraw(&self) {
        unsafe {
            InvalidateRect(self.data.hwnd, null(), 0);
        }
    }

    pub fn bring_to_front(&self) {
        unsafe {
            BringWindowToTop(self.data.hwnd);
        }
    }

    pub fn monitor(&self) -> Monitor {
        let h = unsafe { MonitorFromWindow(self.data.hwnd, MONITOR_DEFAULTTOPRIMARY) };
        Monitor(h as usize)
    }

    /// Centres the window in `monitor`'s work area, keeping its size.
    pub fn set_monitor(&self, monitor: Monitor) {
        let Some(info) = monitor_info(monitor) else {
            return;
        };
        let work = info.monitorInfo.rcWork;
        let size = self.rect().size();
        let x = (work.left + work.right) as f32 / 2.0 - size.x / 2.0;
        let y = (work.top + work.bottom) as f32 / 2.0 - size.y / 2.0;
        unsafe {
            SetWindowPos(
                self.data.hwnd,
                HWND_TOP,
                x as i32,
                y as i32,
                size.x as i32,
                size.y as i32,
                0,
            );
        }
    }

    /// Outer window rect in screen coordinates.
    pub fn rect(&self) -> Rect {
        let mut r = RECT::default();
        unsafe { GetWindowRect(self.data.hwnd, &mut r) };
        Rect::from_raw(r)
    }

    /// Client rect (origin at 0,0).
    pub fn client_rect(&self) -> Rect {
        client_rect(self.data.hwnd)
    }

    /// Current DPI (updated on `WM_DPICHANGED`).
    pub fn dpi(&self) -> f32 {
        self.data.dpi.get()
    }

    //- custom border (only meaningful with `WindowFlags::CUSTOM_BORDER`)
    //
    // Call `clear_custom_border_data` at the start of each frame, then re-declare the title
    // bar thickness, edge thickness and any interactive regions inside the title bar.

    pub fn clear_custom_border_data(&self) {
        if self.data.custom_border {
            self.data.title_bar_client_areas.borrow_mut().clear();
            self.data.title_thickness.set(0.0);
            self.data.edge_thickness.set(0.0);
        }
    }

    /// Height (client-space pixels) of the draggable caption strip.
    pub fn set_title_bar_thickness(&self, thickness: f32) {
        self.data.title_thickness.set(thickness);
    }

    /// Width of the border band where the resize cursor is used instead of yours.
    pub fn set_edge_thickness(&self, thickness: f32) {
        self.data.edge_thickness.set(thickness);
    }

    /// A rect inside the title bar that behaves as client area (buttons, tabs, menus).
    pub fn push_title_bar_client_area(&self, rect: Rect) {
        if self.data.custom_border {
            self.data.title_bar_client_areas.borrow_mut().push(rect);
        }
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        unsafe {
            ReleaseDC(self.data.hwnd, self.data.hdc);
            DestroyWindow(self.data.hwnd);
        }
        if let Some(st) = current_state() {
            st.windows
                .borrow_mut()
                .retain(|w| !Rc::ptr_eq(w, &self.data));
        }
    }
}
