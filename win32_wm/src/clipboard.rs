//! Clipboard access as free functions.
//!
//! They use `OpenClipboard(NULL)`, so they are not tied to a window or a thread: unlike
//! [`WindowManager`](crate::WindowManager) you can call them from a worker thread (e.g. to copy
//! a big image without freezing the UI).

use crate::sys::*;
use std::io;
use std::mem::size_of;
use std::ptr::null_mut;

struct ClipboardGuard;
impl Drop for ClipboardGuard {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(std::iter::once(0)).collect()
}

/// Opens the clipboard, retrying briefly: another app may hold it for a few milliseconds.
fn open() -> io::Result<ClipboardGuard> {
    for attempt in 0..10 {
        if unsafe { OpenClipboard(null_mut()) } != 0 {
            return Ok(ClipboardGuard);
        }
        if attempt < 9 {
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
    }
    Err(io::Error::last_os_error())
}

/// Moves `bytes` into a movable global block and hands it to the clipboard as `format`.
/// On success the clipboard owns the memory.
unsafe fn put(format: u32, bytes: &[&[u8]]) -> io::Result<()> {
    let total: usize = bytes.iter().map(|b| b.len()).sum();
    let h = GlobalAlloc(GMEM_MOVEABLE, total.max(1));
    if h.is_null() {
        return Err(io::Error::last_os_error());
    }
    let dst = GlobalLock(h) as *mut u8;
    if dst.is_null() {
        let e = io::Error::last_os_error();
        GlobalFree(h);
        return Err(e);
    }
    let mut off = 0;
    for b in bytes {
        core::ptr::copy_nonoverlapping(b.as_ptr(), dst.add(off), b.len());
        off += b.len();
    }
    GlobalUnlock(h);
    if SetClipboardData(format, h).is_null() {
        let e = io::Error::last_os_error();
        GlobalFree(h); // ownership was not transferred
        return Err(e);
    }
    Ok(())
}

/// Replaces the clipboard content with Unicode text.
pub fn set_text(text: &str) -> io::Result<()> {
    let _guard = open()?;
    unsafe {
        EmptyClipboard();
        let data = wide(text);
        // SAFETY: reinterpret the u16 slice as bytes.
        let bytes =
            std::slice::from_raw_parts(data.as_ptr() as *const u8, data.len() * size_of::<u16>());
        put(CF_UNICODETEXT, &[bytes])
    }
}

/// Unicode text on the clipboard, if any.
pub fn text() -> Option<String> {
    unsafe {
        if IsClipboardFormatAvailable(CF_UNICODETEXT) == 0 {
            return None;
        }
        let _guard = open().ok()?;
        let h = GetClipboardData(CF_UNICODETEXT);
        if h.is_null() {
            return None;
        }
        let p = GlobalLock(h) as *const u16;
        if p.is_null() {
            return None;
        }
        let max = GlobalSize(h) / size_of::<u16>();
        let mut len = 0;
        while len < max && *p.add(len) != 0 {
            len += 1;
        }
        let s = String::from_utf16_lossy(std::slice::from_raw_parts(p, len));
        GlobalUnlock(h);
        Some(s)
    }
}

/// Replaces the clipboard content with an image.
///
/// * `rgba`: `width * height * 4` bytes, **straight** (non-premultiplied) alpha, top-down.
/// * `png`: optionally the same image already encoded as PNG. It is published as the registered
///   `"PNG"` format, which browsers, chat apps and image editors prefer when the image has
///   transparency. (The crate has no encoder; bring your own, e.g. the `image` crate.)
///
/// The pixels are always published as `CF_DIBV5` (Windows synthesises `CF_DIB` from it for old apps).
pub fn set_image(width: u32, height: u32, rgba: &[u8], png: Option<&[u8]>) -> io::Result<()> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 || rgba.len() != w * h * 4 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "rgba length != width * height * 4",
        ));
    }

    // CF_DIBV5: header + bottom-up BGRA rows.
    let mut header = BITMAPV5HEADER::default();
    header.bV5Size = size_of::<BITMAPV5HEADER>() as u32;
    header.bV5Width = width as i32;
    header.bV5Height = height as i32; // positive = bottom-up (the most compatible)
    header.bV5Planes = 1;
    header.bV5BitCount = 32;
    header.bV5Compression = BI_BITFIELDS;
    header.bV5SizeImage = (w * h * 4) as u32;
    header.bV5RedMask = 0x00FF_0000;
    header.bV5GreenMask = 0x0000_FF00;
    header.bV5BlueMask = 0x0000_00FF;
    header.bV5AlphaMask = 0xFF00_0000;
    header.bV5CSType = LCS_sRGB;
    header.bV5Intent = LCS_GM_IMAGES;

    let mut pixels = vec![0u8; w * h * 4];
    for (y, src_row) in rgba.chunks_exact(w * 4).enumerate() {
        let dst_row = &mut pixels[(h - 1 - y) * w * 4..(h - y) * w * 4];
        for (d, s) in dst_row.chunks_exact_mut(4).zip(src_row.chunks_exact(4)) {
            d[0] = s[2];
            d[1] = s[1];
            d[2] = s[0];
            d[3] = s[3];
        }
    }
    // SAFETY: BITMAPV5HEADER is plain old data.
    let header_bytes = unsafe {
        std::slice::from_raw_parts(
            &header as *const _ as *const u8,
            size_of::<BITMAPV5HEADER>(),
        )
    };

    let _guard = open()?;
    unsafe {
        EmptyClipboard();
        put(CF_DIBV5, &[header_bytes, &pixels])?;
        if let Some(png) = png {
            let fmt = RegisterClipboardFormatW(wide("PNG").as_ptr());
            if fmt != 0 {
                // The PNG is a bonus: failing to set it must not fail the copy.
                let _ = put(fmt, &[png]);
            }
        }
    }
    Ok(())
}
