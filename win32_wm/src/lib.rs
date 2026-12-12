//! Win32 window manager using hand-declared FFI only (no `windows` / `winapi` crates),
//! with a safe wrapper API on top.
//!
//! * [`sys`]  – raw, `unsafe` Win32 declarations.
//! * [`Key`], [`Modifiers`] – key tables and modifier set.
//! * [`WindowManager`], [`Window`], [`Monitor`], [`Event`] … – the safe API.
//!
//! ```no_run
//! use win32_wm::*;
//!
//! fn main() -> std::io::Result<()> {
//!     let wm = WindowManager::init()?;
//!     let window = wm.open_window(Rect::new(100.0, 100.0, 900.0, 600.0), WindowFlags::NONE, "hello")?;
//!     window.first_paint();
//!     'main: loop {
//!         for ev in wm.get_events(true) {
//!             if matches!(ev.kind, EventKind::WindowClose) {
//!                 break 'main;
//!             }
//!         }
//!     }
//!     Ok(())
//! }
//! ```

#![cfg(windows)]

pub mod canvas;
pub mod clipboard;
mod keys;
pub mod sys;
pub mod ui;
mod wm;

pub use canvas::{ArgbCanvas, Rgba};
pub use keys::{Key, Modifiers};
pub use wm::*;
