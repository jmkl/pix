//! Minimal, fast image viewer. Win32 only: windowing, input and drawing come from the
//! hand-written `win32_wm` crate (no eframe / egui / GPU context).
//!
//!   * Left mouse drag   -> move the (title-bar-less) window; once the image is
//!                          larger than the window, or in fullscreen -> pan the image
//!   * Mouse wheel       -> smooth zoom (centered on the cursor)
//!   * Right click       -> toggle fullscreen
//!   * Esc               -> quit
//!   * Zoom (windowed)   -> also resizes the window around its center, until it
//!                          reaches the monitor size; then the image zooms inside it
//!   * Space             -> pause / resume an animated GIF or WebP
//!   * Top-right buttons -> copy the image to the clipboard / close
//!   * Window is always on top, and per-pixel transparent
//!
//! Usage: pix <image-file>
//!
//! Design:
//!   * Decoding starts on a worker thread right after `WindowManager::init`, so window
//!     startup and decode run in parallel. The worker wakes the UI thread with a `Waker`.
//!   * JPEG/PNG/BMP use zune-image (SIMD) over a memory-mapped file; everything
//!     else falls back to the `image` crate.
//!   * The worker produces premultiplied BGRA, the exact format of the layered window's
//!     surface, so the UI thread never converts pixels.
//!   * Every frame the visible part of the image is resampled straight into the window's
//!     `ArgbCanvas` with fast_image_resize (SIMD, bilinear / area filter), then
//!     `Window::present` moves + resizes + redraws the layered window in ONE call.
//!   * Animated GIF / WebP frames are decoded on the worker and streamed to the UI as they
//!     finish: the first frame shows (and starts playing) immediately.
//!   * Nothing repaints unless input, a finished decode or a running animation asks for it
//!     (the loop blocks in `get_events` otherwise: 0% idle CPU).

#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(not(windows))]
compile_error!("pix uses the Win32 backend (win32_wm) and only builds for Windows targets");

#[allow(dead_code)]
mod icon;

use fast_image_resize as fir;
use image::codecs::png::{CompressionType, FilterType as PngFilter, PngEncoder};
use image::codecs::{gif::GifDecoder, webp::WebPDecoder};
use image::{
    AnimationDecoder, DynamicImage, ExtendedColorType, ImageDecoder, ImageEncoder, ImageFormat,
    ImageReader, metadata::Orientation,
};
use memmap2::Mmap;
use std::cell::Cell;
use std::io::Cursor;
use std::ops::{Add, Mul, Sub};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::time::{Duration, Instant};
use win32_wm::canvas::HIT_TESTABLE_CLEAR;
use win32_wm::{
    ArgbCanvas, Cursor as MouseCursor, Event, EventKind, Key, Rect, Rgba, Vec2, Waker, Window,
    WindowFlags, WindowManager, clipboard,
};
use zune_core::{colorspace::ColorSpace, options::DecoderOptions};
use zune_image::image::Image as ZuneImage;

/// Largest side kept in memory for display (bounds RAM to ~256 MB per frame). Bigger
/// images are downscaled for display only; layout/zoom use the original size.
const MAX_DISPLAY_SIDE: u32 = 8192;
/// Refuse absurd images (decompression bombs) before allocating.
const MAX_PIXELS: u64 = 400_000_000;
const MIN_ZOOM: f32 = 0.02;
const MAX_ZOOM: f32 = 64.0;
/// Zoom speed: factor = exp(scroll_points * ZOOM_SPEED).
const ZOOM_SPEED: f32 = 0.0055;
/// Scroll points per mouse-wheel notch (egui's default line scroll speed).
const WHEEL_POINTS: f32 = 40.0;
/// Time constant of the zoom easing (the displayed zoom closes ~63% of the gap per tau).
const ZOOM_TAU: f32 = 0.06;
/// RAM budget for the decoded frames of one animation (BGRA8). Frames beyond it
/// are dropped and the animation loops over the ones that fit.
const MAX_ANIM_BYTES: usize = 1 << 30;

// ───────────────────────────── decoding ──────────────────────────────

/// Premultiplied BGRA8, top-down: exactly what the canvas stores.
struct Pixels {
    w: u32,
    h: u32,
    bgra: Vec<u8>,
    /// Some pixel may be (partly) transparent.
    has_alpha: bool,
}

struct Decoded {
    /// Display pixels (possibly downscaled to MAX_DISPLAY_SIDE).
    pix: Arc<Pixels>,
    /// Original size in pixels after EXIF rotation.
    size: (u32, u32),
}

/// What the decode thread sends to the UI.
enum Msg {
    /// A single still image; nothing else follows.
    Still(Decoded),
    /// One animation frame, in order. The first one also sets the image size.
    Frame {
        pix: Arc<Pixels>,
        delay: Duration,
        size: (u32, u32),
    },
    /// No more frames.
    End,
    Err(String),
}

/// RGBA8 (straight alpha) -> premultiplied BGRA8, in place.
fn into_pixels(w: u32, h: u32, mut rgba: Vec<u8>, has_alpha: bool) -> Pixels {
    #[inline]
    fn mul(c: u8, a: u8) -> u8 {
        ((c as u32 * a as u32 + 127) / 255) as u8
    }
    if has_alpha {
        for p in rgba.chunks_exact_mut(4) {
            let (r, g, b, a) = (p[0], p[1], p[2], p[3]);
            p[0] = mul(b, a);
            p[1] = mul(g, a);
            p[2] = mul(r, a);
        }
    } else {
        // Opaque: just swizzle (and make sure alpha really is 255).
        for p in rgba.chunks_exact_mut(4) {
            p.swap(0, 2);
            p[3] = 255;
        }
    }
    Pixels {
        w,
        h,
        bgra: rgba,
        has_alpha,
    }
}

fn swaps_axes(o: Orientation) -> bool {
    matches!(
        o,
        Orientation::Rotate90
            | Orientation::Rotate270
            | Orientation::Rotate90FlipH
            | Orientation::Rotate270FlipH
    )
}

/// Header-only read: (width, height, orientation). Microseconds, no pixel decode.
fn probe(bytes: &[u8]) -> Option<(u32, u32, Orientation, Option<ImageFormat>)> {
    let reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let format = reader.format();
    let mut dec = reader.into_decoder().ok()?;
    let (w, h) = dec.dimensions();
    let o = dec.orientation().unwrap_or(Orientation::NoTransforms);
    Some((w, h, o, format))
}

/// Fast path: zune-image. Returns (w, h, RGBA bytes).
fn decode_zune(bytes: &[u8], jpeg: bool, w: u32, h: u32) -> Result<(u32, u32, Vec<u8>), String> {
    let mut options = DecoderOptions::new_fast()
        .png_set_decode_animated(false)
        .set_max_width(w as usize)
        .set_max_height(h as usize);
    if jpeg {
        options = options.jpeg_set_out_colorspace(ColorSpace::RGBA);
    }
    let mut img = ZuneImage::read(Cursor::new(bytes), options).map_err(|e| e.to_string())?;
    img.convert_color(ColorSpace::RGBA)
        .map_err(|e| e.to_string())?;
    let (w, h) = img.dimensions();
    let pixels = img
        .flatten_to_u8()
        .into_iter()
        .next()
        .ok_or("decoder returned no pixels")?;
    if pixels.len() != w * h * 4 {
        return Err("pixel buffer size mismatch".into());
    }
    Ok((w as u32, h as u32, pixels))
}

/// Fallback path: the `image` crate. Returns (w, h, RGBA bytes, has_alpha), orientation applied.
fn decode_image_crate(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>, bool), String> {
    let mut dec = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| e.to_string())?
        .into_decoder()
        .map_err(|e| e.to_string())?;
    let o = dec.orientation().unwrap_or(Orientation::NoTransforms);
    let mut img = DynamicImage::from_decoder(dec).map_err(|e| e.to_string())?;
    img.apply_orientation(o);
    let has_alpha = img.color().has_alpha();
    let rgba = img.into_rgba8();
    Ok((rgba.width(), rgba.height(), rgba.into_raw(), has_alpha))
}

/// The single resize boundary for decoding: shrink only if the image exceeds the display limit.
fn downscale_if_needed(w: u32, h: u32, rgba: Vec<u8>) -> Result<(u32, u32, Vec<u8>), String> {
    if w <= MAX_DISPLAY_SIDE && h <= MAX_DISPLAY_SIDE {
        return Ok((w, h, rgba));
    }
    let scale = (MAX_DISPLAY_SIDE as f64 / w as f64).min(MAX_DISPLAY_SIDE as f64 / h as f64);
    let nw = ((w as f64 * scale).round() as u32).max(1);
    let nh = ((h as f64 * scale).round() as u32).max(1);

    let src =
        fir::images::ImageRef::new(w, h, &rgba, fir::PixelType::U8x4).map_err(|e| e.to_string())?;
    let mut dst = fir::images::Image::new(nw, nh, fir::PixelType::U8x4);
    let options = fir::ResizeOptions::new()
        .resize_alg(fir::ResizeAlg::Convolution(fir::FilterType::Bilinear));
    fir::Resizer::new()
        .resize(&src, &mut dst, Some(&options))
        .map_err(|e| e.to_string())?;
    Ok((nw, nh, dst.into_vec()))
}

/// Full-resolution, EXIF-oriented RGBA. Returns (w, h, pixels, has_alpha).
fn decode_rgba(path: &Path) -> Result<(u32, u32, Vec<u8>, bool), String> {
    let file = std::fs::File::open(path).map_err(|e| format!("Failed to open file: {e}"))?;
    // SAFETY: the mapping is read-only and owned for the duration of the decode.
    let mmap = unsafe { Mmap::map(&file) }.map_err(|e| format!("Failed to map file: {e}"))?;

    let (w, h, orientation, format) = probe(&mmap).ok_or("Unsupported or corrupt image")?;
    if (w as u64) * (h as u64) > MAX_PIXELS {
        return Err(format!("Image too large ({w}x{h})"));
    }

    // Fast path for the common formats; any failure falls through to `image`.
    let zune = match format {
        Some(ImageFormat::Jpeg) => decode_zune(&mmap, true, w, h).ok().map(|r| (r, false)),
        Some(ImageFormat::Png) | Some(ImageFormat::Bmp) => {
            decode_zune(&mmap, false, w, h).ok().map(|r| (r, true))
        }
        _ => None,
    };

    match zune {
        Some(((w, h, mut px), has_alpha)) => {
            let (mut w, mut h) = (w, h);
            if !matches!(orientation, Orientation::NoTransforms) {
                let buf = image::RgbaImage::from_raw(w, h, px).ok_or("bad pixel buffer")?;
                let mut dynimg = DynamicImage::ImageRgba8(buf);
                dynimg.apply_orientation(orientation);
                let out = dynimg.into_rgba8();
                (w, h) = (out.width(), out.height());
                px = out.into_raw();
            }
            Ok((w, h, px, has_alpha))
        }
        None => decode_image_crate(&mmap),
    }
}

/// Display decode: full decode, then the single downscale boundary, then the
/// canvas-ready buffer (all on the worker thread).
fn decode(path: &Path) -> Result<Decoded, String> {
    let (w, h, rgba, has_alpha) = decode_rgba(path)?;
    let (tw, th, rgba) = downscale_if_needed(w, h, rgba)?;
    Ok(Decoded {
        pix: Arc::new(into_pixels(tw, th, rgba, has_alpha)),
        size: (w, h),
    })
}

/// Browsers show a 0 / 10 ms GIF delay as 100 ms; so do we, or those files race.
fn frame_delay(d: image::Delay) -> Duration {
    let d = Duration::from(d);
    if d <= Duration::from_millis(10) {
        Duration::from_millis(100)
    } else {
        d
    }
}

/// Decode every frame of an animated GIF / WebP and stream them to the UI.
/// Returns how many frames were sent (0 = not animated, or nothing decodable:
/// the caller falls back to the still path). A failure after the first frame
/// just ends the animation early.
fn stream_animation(bytes: &[u8], format: ImageFormat, tx: &Sender<Msg>, waker: &Waker) -> usize {
    let (frames, orientation) = match format {
        ImageFormat::Gif => match GifDecoder::new(Cursor::new(bytes)) {
            Ok(d) => (d.into_frames(), Orientation::NoTransforms),
            Err(_) => return 0,
        },
        ImageFormat::WebP => match WebPDecoder::new(Cursor::new(bytes)) {
            Ok(mut d) if d.has_animation() => {
                let o = d.orientation().unwrap_or(Orientation::NoTransforms);
                (d.into_frames(), o)
            }
            _ => return 0,
        },
        _ => return 0,
    };

    let mut sent = 0;
    let mut budget = MAX_ANIM_BYTES;
    for frame in frames {
        let Ok(frame) = frame else { break };
        let delay = frame_delay(frame.delay());
        let mut buf = frame.into_buffer();
        if !matches!(orientation, Orientation::NoTransforms) {
            let mut img = DynamicImage::ImageRgba8(buf);
            img.apply_orientation(orientation);
            buf = img.into_rgba8();
        }
        let (w, h) = buf.dimensions();
        let Ok((tw, th, px)) = downscale_if_needed(w, h, buf.into_raw()) else {
            break;
        };
        if px.len() > budget {
            break;
        }
        budget -= px.len();
        let msg = Msg::Frame {
            pix: Arc::new(into_pixels(tw, th, px, true)),
            delay,
            size: (w, h),
        };
        if tx.send(msg).is_err() {
            return sent; // the window is gone
        }
        sent += 1;
        waker.wake();
    }
    sent
}

/// Worker entry point: animation if the file is one, otherwise a still image.
fn decode_job(path: &Path, tx: &Sender<Msg>, waker: &Waker) {
    if let Ok(file) = std::fs::File::open(path) {
        // SAFETY: read-only mapping, dropped before this function returns.
        if let Ok(mmap) = unsafe { Mmap::map(&file) } {
            if let Some((w, h, _, Some(f @ (ImageFormat::Gif | ImageFormat::WebP)))) = probe(&mmap)
            {
                if (w as u64) * (h as u64) <= MAX_PIXELS
                    && stream_animation(&mmap, f, tx, waker) > 0
                {
                    let _ = tx.send(Msg::End);
                    return;
                }
            }
        }
    }
    let msg = match decode(path) {
        Ok(d) => Msg::Still(d),
        Err(e) => Msg::Err(format!("Failed to open {}: {e}", path.display())),
    };
    let _ = tx.send(msg);
}

/// Put the full-resolution image on the clipboard (as CF_DIBV5 + PNG). Re-decodes from
/// disk (on a worker thread) so no full-size copy has to stay in RAM while viewing.
fn copy_to_clipboard(path: &Path) -> Result<(), String> {
    let (w, h, rgba, _) = decode_rgba(path)?;
    // PNG keeps transparency in apps that ignore CF_DIBV5. Fast compression: this is a
    // clipboard transfer, not an archive. Failing to encode only loses that extra format.
    let mut png = Vec::new();
    let png = PngEncoder::new_with_quality(&mut png, CompressionType::Fast, PngFilter::Sub)
        .write_image(&rgba, w, h, ExtendedColorType::Rgba8)
        .ok()
        .map(|_| png);
    clipboard::set_image(w, h, &rgba, png.as_deref()).map_err(|e| e.to_string())
}

// ───────────────────────────── geometry ──────────────────────────────

#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct V2 {
    x: f32,
    y: f32,
}

const fn v2(x: f32, y: f32) -> V2 {
    V2 { x, y }
}

impl Add for V2 {
    type Output = V2;
    fn add(self, o: V2) -> V2 {
        v2(self.x + o.x, self.y + o.y)
    }
}
impl Sub for V2 {
    type Output = V2;
    fn sub(self, o: V2) -> V2 {
        v2(self.x - o.x, self.y - o.y)
    }
}
impl Mul<f32> for V2 {
    type Output = V2;
    fn mul(self, k: f32) -> V2 {
        v2(self.x * k, self.y * k)
    }
}
impl From<Vec2> for V2 {
    fn from(v: Vec2) -> V2 {
        v2(v.x, v.y)
    }
}
impl From<V2> for Vec2 {
    fn from(v: V2) -> Vec2 {
        Vec2::new(v.x, v.y)
    }
}

// ───────────────────────────── viewer ────────────────────────────────

/// What the current left-button drag is doing, latched at press time.
#[derive(Clone, Copy)]
enum DragMode {
    None,
    /// Pan the image inside the window; `last` is the previous client-space pointer position.
    Pan {
        last: V2,
    },
    /// Move the window. Positions are screen pixels sampled from the global cursor
    /// (not the window-relative pointer), so the window stays glued to the cursor while
    /// it is itself moving, and a DPI change mid-drag cannot leak into the delta.
    Window {
        cursor: V2,
        origin: V2,
    },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Btn {
    Copy,
    Close,
}

const COPY_IDLE: u8 = 0;
const COPY_BUSY: u8 = 1;
const COPY_OK: u8 = 2;
const COPY_ERR: u8 = 3;
const COPY_FEEDBACK: Duration = Duration::from_millis(1500);
const TOOLTIP_DELAY: Duration = Duration::from_millis(500);
/// Logical px (multiplied by the DPI scale).
const BTN_SIZE: f32 = 30.0;
const BTN_MARGIN: f32 = 10.0;
/// Smallest window the zoom-resize will shrink to (logical px).
const MIN_WINDOW: V2 = v2(200.0, 150.0);

struct AnimFrame {
    pix: Arc<Pixels>,
    delay: Duration,
}

struct App {
    wm: WindowManager,
    window: Window,
    canvas: ArgbCanvas,
    resizer: fir::Resizer,
    /// Reused destination buffer for the resampler.
    scratch: Vec<u32>,
    /// Shown for the first time yet? (the layered window starts hidden)
    visible: bool,
    dirty: bool,
    quit: bool,

    path: Option<PathBuf>,
    rx: Option<Receiver<Msg>>,
    /// The pixels on screen right now (a still, or the current animation frame).
    shown: Option<Arc<Pixels>>,
    /// Animation frames received so far (empty for a still image).
    frames: Vec<AnimFrame>,
    /// Index of the frame currently in `shown`.
    cur: usize,
    /// When the current frame is due to be replaced.
    next_at: Instant,
    paused: bool,
    /// Original image size in pixels.
    size: (u32, u32),
    error: Option<String>,

    /// DPI scale (DPI / 96). View math is in physical pixels, where zoom 1 == 1 image px
    /// per screen px; only the UI chrome is scaled.
    scale: f32,
    /// Displayed zoom, and the zoom it is easing towards.
    zoom: f32,
    target_zoom: f32,
    last_tick: Instant,
    /// Client-space pointer position of the latest wheel event (the zoom anchor).
    anchor: V2,
    /// Offset of the image center from the viewport center, in px.
    offset: V2,
    /// While true the image is re-fitted to the window every frame
    /// (initial state, and after toggling fullscreen).
    fitted: bool,

    /// The window rect we drive (screen px). `win_center` is authoritative while zooming, so
    /// rounding never makes the window drift.
    win_pos: (i32, i32),
    win_size: (i32, i32),
    win_center: V2,
    pending_pos: bool,

    drag: DragMode,
    mouse: Option<V2>,
    hover: Option<Btn>,
    /// Were the buttons drawn last frame? (they only show while the pointer is in the window)
    btn_visible: bool,
    hover_since: Instant,
    pressed: Option<Btn>,
    copy_state: Arc<AtomicU8>,
    copy_done_at: Option<Instant>,
    last_copy_state: Cell<u8>,
    tooltip_shown: Cell<bool>,
    waker: Waker,
}

impl App {
    fn new(
        wm: WindowManager,
        window: Window,
        canvas: ArgbCanvas,
        path: Option<PathBuf>,
        rx: Option<Receiver<Msg>>,
        error: Option<String>,
        waker: Waker,
    ) -> Self {
        let r = window.rect();
        let scale = window.dpi() / 96.0;
        Self {
            wm,
            window,
            canvas,
            resizer: fir::Resizer::new(),
            scratch: Vec::new(),
            visible: false,
            dirty: true,
            quit: false,
            path,
            rx,
            shown: None,
            frames: Vec::new(),
            cur: 0,
            next_at: Instant::now(),
            paused: false,
            size: (1, 1),
            error,
            scale,
            zoom: 1.0,
            target_zoom: 1.0,
            last_tick: Instant::now(),
            anchor: V2::default(),
            offset: V2::default(),
            fitted: true,
            win_pos: (r.x0.round() as i32, r.y0.round() as i32),
            win_size: (r.size().x.round() as i32, r.size().y.round() as i32),
            win_center: v2((r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0),
            pending_pos: false,
            drag: DragMode::None,
            mouse: None,
            hover: None,
            btn_visible: false,
            hover_since: Instant::now(),
            pressed: None,
            copy_state: Arc::new(AtomicU8::new(COPY_IDLE)),
            copy_done_at: None,
            last_copy_state: Cell::new(COPY_IDLE),
            tooltip_shown: Cell::new(false),
            waker,
        }
    }

    // ------------------------------------------------------------ main loop

    fn run(&mut self) {
        while !self.quit {
            // Draw first: it also shows the window once the first frame exists.
            self.update();
            if self.dirty {
                let easing = self.easing();
                let t0 = Instant::now();
                self.render();
                // Pace the zoom animation to the monitor, but only if the frame was cheap:
                // after a slow frame, waiting for the next vsync would just add latency.
                if easing && t0.elapsed() < Duration::from_millis(10) {
                    self.wm.wait_for_vsync();
                }
            }
            let events = match self.timeout() {
                None => self.wm.get_events(true),
                Some(t) => self.wm.get_events_timeout(t),
            };
            for ev in events {
                self.on_event(ev);
            }
        }
    }

    /// How long the loop may sleep; `None` = until the next event or a decode wake-up.
    fn timeout(&self) -> Option<Duration> {
        if self.dirty || self.easing() {
            return Some(Duration::ZERO);
        }
        let now = Instant::now();
        let mut t: Option<Duration> = None;
        let mut want = |d: Duration| t = Some(t.map_or(d, |x| x.min(d)));
        if self.frames.len() >= 2 && !self.paused {
            let at_end = self.cur + 1 >= self.frames.len();
            // Last frame so far and more are still being decoded: hold it; the worker
            // wakes us when the next one arrives.
            if !(at_end && self.rx.is_some()) {
                want(self.next_at.saturating_duration_since(now));
            }
        }
        if let Some(done) = self.copy_done_at {
            want(COPY_FEEDBACK.saturating_sub(done.elapsed()));
        }
        if self.hover.is_some()
            && !matches!(self.drag, DragMode::Pan { .. } | DragMode::Window { .. })
        {
            let el = self.hover_since.elapsed();
            if el < TOOLTIP_DELAY {
                want(TOOLTIP_DELAY - el);
            }
        }
        t
    }

    /// Per-iteration housekeeping: decode results, animation, feedback timers, zoom easing.
    fn update(&mut self) {
        self.poll_decode();
        self.advance_animation();
        self.copy_feedback();
        self.ease_zoom();
        if self.pending_pos {
            self.pending_pos = false;
            self.window
                .set_position(Vec2::new(self.win_pos.0 as f32, self.win_pos.1 as f32));
        }
        // The tooltip appears on a timer, with no event to trigger a redraw.
        if self.hover.is_some()
            && !self.dragging()
            && self.hover_since.elapsed() >= TOOLTIP_DELAY
            && !self.tooltip_drawn()
        {
            self.dirty = true;
        }
    }

    fn tooltip_drawn(&self) -> bool {
        self.tooltip_shown.get()
    }

    // ------------------------------------------------------------ decode / animation

    fn poll_decode(&mut self) {
        let Some(rx) = self.rx.take() else { return };
        loop {
            match rx.try_recv() {
                Ok(Msg::Still(d)) => {
                    self.shown = Some(d.pix);
                    self.size = d.size;
                    self.dirty = true;
                    return;
                }
                Ok(Msg::Frame { pix, delay, size }) => {
                    if self.frames.is_empty() {
                        self.shown = Some(pix.clone());
                        self.size = size;
                        self.cur = 0;
                        self.next_at = Instant::now() + delay;
                        self.dirty = true;
                    }
                    self.frames.push(AnimFrame { pix, delay });
                }
                Ok(Msg::End) => return,
                Ok(Msg::Err(e)) => {
                    self.error = Some(e);
                    self.dirty = true;
                    return;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if self.shown.is_none() {
                        self.error = Some("Decoder thread stopped unexpectedly".into());
                        self.dirty = true;
                    }
                    return;
                }
            }
        }
        self.rx = Some(rx); // still decoding
    }

    /// Step the animation (if any).
    fn advance_animation(&mut self) {
        if self.frames.len() < 2 || self.paused {
            return;
        }
        let now = Instant::now();
        if now >= self.next_at {
            let at_end = self.cur + 1 >= self.frames.len();
            if at_end && self.rx.is_some() {
                return;
            }
            self.cur = if at_end { 0 } else { self.cur + 1 };
            let frame = &self.frames[self.cur];
            self.shown = Some(frame.pix.clone());
            self.dirty = true;
            // Accumulate from the due time (no drift); after a stall, restart from now.
            let due = self.next_at + frame.delay;
            self.next_at = if due < now { now + frame.delay } else { due };
        }
    }

    fn copy_state_now(&self) -> u8 {
        self.copy_state.load(Ordering::Relaxed)
    }

    fn copy_feedback(&mut self) {
        let st = self.copy_state_now();
        if st == COPY_OK || st == COPY_ERR {
            let since = self.copy_done_at.get_or_insert_with(Instant::now);
            if since.elapsed() >= COPY_FEEDBACK {
                self.copy_state.store(COPY_IDLE, Ordering::Relaxed);
                self.copy_done_at = None;
            }
        } else if self.copy_done_at.is_some() {
            self.copy_done_at = None;
        }
        // Redraw only when the icon actually changes (a worker started/finished a copy, or
        // the feedback expired), otherwise the loop would spin.
        let st = self.copy_state_now();
        if st != self.last_copy_state.get() {
            self.last_copy_state.set(st);
            self.dirty = true;
        }
    }

    fn start_copy(&mut self) {
        let Some(path) = self.path.clone() else {
            return;
        };
        self.copy_state.store(COPY_BUSY, Ordering::Relaxed);
        self.dirty = true;
        let state = self.copy_state.clone();
        let waker = self.waker;
        std::thread::spawn(move || {
            let ok = copy_to_clipboard(&path).is_ok();
            state.store(if ok { COPY_OK } else { COPY_ERR }, Ordering::Relaxed);
            waker.wake();
        });
    }

    // ------------------------------------------------------------ input

    fn on_event(&mut self, ev: Event) {
        match ev.kind {
            EventKind::WindowClose => self.quit = true,
            EventKind::WindowLoseFocus => self.drag = DragMode::None,
            EventKind::MouseLeave => {
                self.mouse = None;
                self.set_hover(None);
                self.refresh_visibility();
            }
            EventKind::DpiChanged(dpi) => {
                self.scale = dpi / 96.0;
                self.canvas.set_scale(self.scale);
                self.dirty = true;
            }
            EventKind::MouseMove { pos } => self.on_move(pos.into()),
            EventKind::Press(k) => match k.key {
                Key::Esc => self.quit = true,
                Key::Space if !k.is_repeat => {
                    if self.frames.len() >= 2 {
                        self.paused = !self.paused;
                        if !self.paused {
                            self.next_at = Instant::now() + self.frames[self.cur].delay;
                        }
                    }
                }
                Key::LeftMouseButton => self.on_left_press(k.pos.into()),
                _ => {}
            },
            EventKind::Release(k) => match k.key {
                Key::LeftMouseButton => self.on_left_release(k.pos.into()),
                // Right click: toggle fullscreen (works while loading, too).
                Key::RightMouseButton => self.toggle_fullscreen(),
                _ => {}
            },
            EventKind::Scroll { pos, delta } => self.on_scroll(pos.into(), delta.y),
            EventKind::Text(_) | EventKind::FileDrop { .. } => {}
        }
    }

    fn button_rect(&self, b: Btn) -> Rect {
        let s = self.scale;
        let (size, margin) = (BTN_SIZE * s, BTN_MARGIN * s);
        let w = self.win_size.0 as f32;
        let x = match b {
            Btn::Close => w - margin - size,
            Btn::Copy => w - margin * 2.0 - size * 2.0,
        };
        Rect::new(x, margin, x + size, margin + size)
    }

    /// The buttons exist only once there is an image, and show only while the pointer is
    /// inside the window (also while dragging: the mouse is captured, so it can leave the rect).
    fn buttons_visible(&self) -> bool {
        let (w, h) = (self.win_size.0 as f32, self.win_size.1 as f32);
        self.shown.is_some()
            && self
                .mouse
                .is_some_and(|p| p.x >= 0.0 && p.y >= 0.0 && p.x < w && p.y < h)
    }

    /// Redraw (and drop any hover) when the buttons appear or disappear.
    fn refresh_visibility(&mut self) {
        let vis = self.buttons_visible();
        if vis != self.btn_visible {
            self.btn_visible = vis;
            self.dirty = true;
            if !vis {
                self.set_hover(None);
            }
        }
    }

    fn hit_button(&self, p: V2) -> Option<Btn> {
        if !self.buttons_visible() {
            return None;
        }
        [Btn::Copy, Btn::Close]
            .into_iter()
            .find(|&b| self.button_rect(b).contains(p.into()))
    }

    fn set_hover(&mut self, h: Option<Btn>) {
        if h != self.hover {
            self.hover = h;
            self.hover_since = Instant::now();
            self.dirty = true;
        }
    }

    fn dragging(&self) -> bool {
        !matches!(self.drag, DragMode::None)
    }

    fn update_cursor(&self) {
        let c = if self.dragging() {
            MouseCursor::UpDownLeftRight
        } else if self.hover.is_some() {
            MouseCursor::HandPoint
        } else {
            MouseCursor::Pointer
        };
        self.wm.set_cursor(c);
    }

    fn on_left_press(&mut self, p: V2) {
        self.mouse = Some(p);
        if let Some(b) = self.hit_button(p) {
            // Clicking a button never starts a drag.
            self.pressed = Some(b);
            return;
        }
        if self.shown.is_none() {
            return;
        }
        self.sync_fit();
        let view = v2(self.win_size.0 as f32, self.win_size.1 as f32);
        let shown = v2(self.size.0 as f32, self.size.1 as f32) * self.zoom;
        let exceeds_window = shown.x > view.x + 1.0 || shown.y > view.y + 1.0;
        self.drag = if self.window.is_fullscreen() || exceeds_window {
            DragMode::Pan { last: p }
        } else {
            DragMode::Window {
                cursor: self.wm.cursor_position().into(),
                origin: v2(self.win_pos.0 as f32, self.win_pos.1 as f32),
            }
        };
    }

    fn on_move(&mut self, p: V2) {
        self.mouse = Some(p);
        self.refresh_visibility();
        match self.drag {
            DragMode::Pan { last } => {
                self.offset = self.offset + (p - last);
                self.drag = DragMode::Pan { last: p };
                self.fitted = false;
                self.dirty = true;
            }
            DragMode::Window { cursor, origin } => {
                let now: V2 = self.wm.cursor_position().into();
                let pos = origin + (now - cursor);
                self.win_pos = (pos.x.round() as i32, pos.y.round() as i32);
                self.win_center = v2(
                    self.win_pos.0 as f32 + self.win_size.0 as f32 / 2.0,
                    self.win_pos.1 as f32 + self.win_size.1 as f32 / 2.0,
                );
                self.pending_pos = true; // applied once per loop iteration
            }
            DragMode::None => {
                let h = self.hit_button(p);
                self.set_hover(h);
            }
        }
        self.update_cursor();
    }

    fn on_left_release(&mut self, p: V2) {
        self.mouse = Some(p);
        self.refresh_visibility();
        self.drag = DragMode::None;
        if let Some(b) = self.pressed.take() {
            if self.hit_button(p) == Some(b) {
                match b {
                    Btn::Close => self.quit = true,
                    Btn::Copy => {
                        if self.copy_state_now() != COPY_BUSY {
                            self.start_copy();
                        }
                    }
                }
            }
        }
        let h = self.hit_button(p);
        self.set_hover(h);
        self.update_cursor();
    }

    fn toggle_fullscreen(&mut self) {
        let fs = self.window.is_fullscreen();
        self.window.set_fullscreen(!fs);
        self.window.set_always_on_top(true); // never lose topmost across the mode switch
        let r = self.window.rect();
        self.win_pos = (r.x0.round() as i32, r.y0.round() as i32);
        self.win_size = (r.size().x.round() as i32, r.size().y.round() as i32);
        self.win_center = v2((r.x0 + r.x1) / 2.0, (r.y0 + r.y1) / 2.0);
        self.fitted = true;
        self.dirty = true;
    }

    // ------------------------------------------------------------ zoom

    /// While `fitted`, bring `zoom` / `offset` up to date with the current window size.
    fn sync_fit(&mut self) {
        if !self.fitted {
            return;
        }
        let view = v2(self.win_size.0 as f32, self.win_size.1 as f32);
        let base = v2(self.size.0 as f32, self.size.1 as f32);
        let fit = (view.x / base.x).min(view.y / base.y);
        self.zoom = fit.clamp(MIN_ZOOM, MAX_ZOOM);
        self.target_zoom = self.zoom;
        self.offset = V2::default();
    }

    fn on_scroll(&mut self, pos: V2, delta_y: f32) {
        if self.shown.is_none() {
            return;
        }
        self.sync_fit();
        // win32_wm: delta.y > 0 means "scrolling down"; one notch is 120 units.
        let points = -delta_y / 120.0 * WHEEL_POINTS;
        if !self.easing() {
            // Start the easing with a plausible first frame time.
            self.last_tick = Instant::now() - Duration::from_millis(8);
        }
        self.target_zoom =
            (self.target_zoom * (points * ZOOM_SPEED).exp()).clamp(MIN_ZOOM, MAX_ZOOM);
        self.anchor = pos;
        self.fitted = false;
    }

    fn easing(&self) -> bool {
        self.shown.is_some() && !self.fitted && (self.target_zoom / self.zoom).ln().abs() >= 1e-4
    }

    /// Moves the displayed zoom towards the target (frame-rate independent) and applies it.
    fn ease_zoom(&mut self) {
        if !self.easing() {
            return;
        }
        let now = Instant::now();
        let dt = now
            .duration_since(self.last_tick)
            .as_secs_f32()
            .clamp(0.001, 0.05);
        self.last_tick = now;
        let gap = (self.target_zoom / self.zoom).ln();
        let a = 1.0 - (-dt / ZOOM_TAU).exp();
        let mut new_zoom = self.zoom * (gap * a).exp();
        if (self.target_zoom / new_zoom).ln().abs() < 2e-3 {
            new_zoom = self.target_zoom;
        }
        self.apply_zoom(new_zoom);
    }

    /// Windowed: the window follows the zoom, growing/shrinking around its own center,
    /// until it reaches the monitor. Beyond that the window stays monitor-sized (aspect
    /// kept) and the image zooms inside it, anchored at the cursor. Fullscreen: the image
    /// zooms anchored at the cursor.
    fn apply_zoom(&mut self, new_zoom: f32) {
        let view = v2(self.win_size.0 as f32, self.win_size.1 as f32);
        let ratio = new_zoom / self.zoom;
        let p = self.anchor;
        // Keep the image point under the cursor fixed.
        let anchored = |off: V2| {
            let from_center = p - view * 0.5;
            from_center - (from_center - off) * ratio
        };

        if self.window.is_fullscreen() {
            self.offset = anchored(self.offset);
        } else {
            let base = v2(self.size.0 as f32, self.size.1 as f32);
            let desired = base * new_zoom;
            let monitor = self
                .window
                .monitor()
                .bounds()
                .map(|r| r.size())
                .filter(|m| m.x > 0.0 && m.y > 0.0);
            let mut target = desired;
            let mut inside = false;
            if let Some(m) = monitor {
                if desired.x > m.x || desired.y > m.y {
                    target = desired * (m.x / desired.x).min(m.y / desired.y);
                    inside = true;
                }
            }
            let min = MIN_WINDOW * self.scale;
            let target = v2(target.x.max(min.x), target.y.max(min.y));
            self.offset = if inside {
                anchored(self.offset)
            } else {
                V2::default()
            };
            self.resize_window_centered(target);
        }
        self.zoom = new_zoom;
        self.fitted = false;
        self.dirty = true;
    }

    /// Resize the window to `target`, keeping its center fixed.
    fn resize_window_centered(&mut self, target: V2) {
        let size = (
            (target.x.round() as i32).max(1),
            (target.y.round() as i32).max(1),
        );
        if size == self.win_size {
            return;
        }
        self.win_size = size;
        self.win_pos = (
            (self.win_center.x - size.0 as f32 / 2.0).round() as i32,
            (self.win_center.y - size.1 as f32 / 2.0).round() as i32,
        );
        self.dirty = true;
    }

    // ------------------------------------------------------------ drawing

    fn render(&mut self) {
        self.dirty = false;
        self.tooltip_shown.set(false);
        let (w, h) = (self.win_size.0.max(1) as u32, self.win_size.1.max(1) as u32);
        if self.canvas.resize(w, h).is_err() {
            return;
        }

        match self.shown.clone() {
            Some(img) => {
                self.sync_fit();
                let base = v2(self.size.0 as f32, self.size.1 as f32);
                let center = v2(w as f32 / 2.0, h as f32 / 2.0) + self.offset;
                let half = base * self.zoom * 0.5;
                // While the zoom is moving, trade filter quality for speed; the frame after it
                // settles is drawn with the full-quality filter.
                let moving = self.easing();
                self.draw_image(
                    &img,
                    [
                        center.x - half.x,
                        center.y - half.y,
                        center.x + half.x,
                        center.y + half.y,
                    ],
                    moving,
                );
                if self.buttons_visible() {
                    self.draw_buttons();
                    self.draw_tooltip();
                }
            }
            None => {
                self.canvas.clear(HIT_TESTABLE_CLEAR);
                if let Some(msg) = self.error.clone() {
                    self.canvas.set_font_size(16.0);
                    let sz = self.canvas.text_size(&msg);
                    let pos = Vec2::new((w as f32 - sz.x) / 2.0, (h as f32 - sz.y) / 2.0);
                    self.canvas.text(pos, &msg, Rgba::rgb(211, 211, 211));
                    self.canvas.set_font_size(15.0);
                }
            }
        }

        // One call: move + resize + redraw the layered window.
        let _ = self.window.present(
            &self.canvas,
            Some(Vec2::new(self.win_pos.0 as f32, self.win_pos.1 as f32)),
        );
        if !self.visible {
            self.visible = true;
            self.window.first_paint();
            self.window.set_always_on_top(true);
        }
    }

    /// `rect` = where the whole image lands in the canvas (float, may extend past the edges).
    /// Resamples just the visible part of the (premultiplied BGRA) source into the canvas.
    fn draw_image(&mut self, img: &Pixels, rect: [f32; 4], moving: bool) {
        let (w, h) = self.win_size;
        let cx0 = (rect[0].round() as i32).max(0);
        let cy0 = (rect[1].round() as i32).max(0);
        let cx1 = (rect[2].round() as i32).min(w);
        let cy1 = (rect[3].round() as i32).min(h);
        if cx1 <= cx0 || cy1 <= cy0 {
            self.canvas.clear(HIT_TESTABLE_CLEAR);
            return;
        }
        if !(cx0 == 0 && cy0 == 0 && cx1 == w && cy1 == h) {
            self.canvas.clear(HIT_TESTABLE_CLEAR); // image doesn't cover the window
        }
        let (dw, dh) = ((cx1 - cx0) as usize, (cy1 - cy0) as usize);

        // Source region (in source pixels) that lands on the visible dst rect.
        let sx = img.w as f64 / (rect[2] - rect[0]) as f64; // source px per canvas px
        let sy = img.h as f64 / (rect[3] - rect[1]) as f64;
        let left = ((cx0 as f32 - rect[0]) as f64 * sx).max(0.0);
        let top = ((cy0 as f32 - rect[1]) as f64 * sy).max(0.0);
        let cw = (dw as f64 * sx).min(img.w as f64 - left);
        let ch = (dh as f64 * sy).min(img.h as f64 - top);
        if cw <= 0.0 || ch <= 0.0 {
            return;
        }

        let (iw, ih) = (img.w as usize, img.h as usize);
        let (li, ti) = (left.round(), top.round());
        let one_to_one = (sx - 1.0).abs() < 1e-4
            && (sy - 1.0).abs() < 1e-4
            && (left - li).abs() < 1e-3
            && (top - ti).abs() < 1e-3
            && li as usize + dw <= iw
            && ti as usize + dh <= ih;

        if one_to_one {
            // 1:1: plain row copies, no resampling.
            let (li, ti) = (li as usize, ti as usize);
            for j in 0..dh {
                let s = &img.bgra[((ti + j) * iw + li) * 4..((ti + j) * iw + li + dw) * 4];
                let row = &mut self.canvas.row_mut((cy0 as usize + j) as u32)
                    [cx0 as usize..cx0 as usize + dw];
                copy_row(row, s, img.has_alpha);
            }
            return;
        }

        let Ok(src) = fir::images::ImageRef::new(img.w, img.h, &img.bgra, fir::PixelType::U8x4)
        else {
            return;
        };
        self.scratch.resize(dw * dh, 0);
        // `use_alpha(false)`: the data is already premultiplied, so interpolate it as plain
        // 4-channel data (that is the correct way to filter premultiplied pixels).
        let alg = if !moving {
            fir::ResizeAlg::Convolution(fir::FilterType::Bilinear) // area-aware: sharp, no aliasing
        } else if sx > 1.0 && dw * dh > 2_000_000 {
            fir::ResizeAlg::Nearest // big downscale while moving: speed over looks
        } else {
            fir::ResizeAlg::Interpolation(fir::FilterType::Bilinear) // plain 2x2 bilinear
        };
        let options = fir::ResizeOptions::new()
            .resize_alg(alg)
            .crop(left, top, cw, ch)
            .use_alpha(false);
        let ok = {
            // SAFETY: a u32 buffer viewed as bytes (alignment 1, same length in bytes).
            let bytes = unsafe {
                std::slice::from_raw_parts_mut(
                    self.scratch.as_mut_ptr() as *mut u8,
                    self.scratch.len() * 4,
                )
            };
            match fir::images::Image::from_slice_u8(
                dw as u32,
                dh as u32,
                bytes,
                fir::PixelType::U8x4,
            ) {
                Ok(mut dst) => self.resizer.resize(&src, &mut dst, Some(&options)).is_ok(),
                Err(_) => false,
            }
        };
        if ok {
            for j in 0..dh {
                let row = &mut self.canvas.row_mut((cy0 as usize + j) as u32)
                    [cx0 as usize..cx0 as usize + dw];
                copy_row_u32(row, &self.scratch[j * dw..(j + 1) * dw], img.has_alpha);
            }
        }
    }

    fn draw_buttons(&mut self) {
        let s = self.scale;
        let close = self.button_rect(Btn::Close);
        let copy = self.button_rect(Btn::Copy);
        let state = self.copy_state_now();
        let hv = self.hover;
        draw_copy_button(&mut self.canvas, copy, hv == Some(Btn::Copy), state, s);
        draw_close_button(&mut self.canvas, close, hv == Some(Btn::Close), s);
    }

    fn draw_tooltip(&mut self) {
        let Some(b) = self.hover else { return };
        if self.dragging() || self.hover_since.elapsed() < TOOLTIP_DELAY {
            return;
        }
        let text = match b {
            Btn::Copy => "Copy image to clipboard",
            Btn::Close => "Close that bitch!",
        };
        let s = self.scale;
        let sz = self.canvas.text_size(text);
        let pad = 6.0 * s;
        let (tw, th) = (sz.x + 2.0 * pad, sz.y + 2.0 * pad);
        let (ww, wh) = (self.win_size.0 as f32, self.win_size.1 as f32);
        let br = self.button_rect(b);
        let x = (br.x1 - tw).clamp(0.0, (ww - tw).max(0.0));
        let below = br.y1 + 6.0 * s;
        let y = if below + th <= wh {
            below
        } else {
            (br.y0 - 6.0 * s - th).max(0.0)
        };
        let r = Rect::new(x, y, x + tw, y + th);
        self.canvas
            .fill_round_rect(r, 4.0 * s, Rgba::new(28, 28, 28, 240));
        self.canvas
            .text(Vec2::new(x + pad, y + pad), text, Rgba::rgb(225, 225, 225));
        self.tooltip_shown.set(true);
    }
}

/// BGRA bytes -> canvas pixels (`0xAARRGGBB` little-endian is exactly BGRA in memory). With
/// `fix_alpha`, fully transparent pixels become alpha 1: layered windows let mouse input through
/// alpha 0, and a transparent PNG should still be draggable / right-clickable everywhere.
fn copy_row(dst: &mut [u32], src: &[u8], fix_alpha: bool) {
    for (d, s) in dst.iter_mut().zip(src.chunks_exact(4)) {
        let p = u32::from_le_bytes([s[0], s[1], s[2], s[3]]);
        *d = if fix_alpha {
            p | (((p >> 24) == 0) as u32) << 24
        } else {
            p
        };
    }
}

fn copy_row_u32(dst: &mut [u32], src: &[u32], fix_alpha: bool) {
    if fix_alpha {
        for (d, &p) in dst.iter_mut().zip(src) {
            *d = p | (((p >> 24) == 0) as u32) << 24;
        }
    } else {
        dst.copy_from_slice(src); // opaque image: a plain memcpy
    }
}

fn outline(c: &mut ArgbCanvas, r: Rect, w: f32, col: Rgba) {
    let (a, b, d, e) = (
        Vec2::new(r.x0, r.y0),
        Vec2::new(r.x1, r.y0),
        Vec2::new(r.x1, r.y1),
        Vec2::new(r.x0, r.y1),
    );
    for (p, q) in [(a, b), (b, d), (d, e), (e, a)] {
        c.line(p, q, w, col);
    }
}

fn pt(c: Vec2, dx: f32, dy: f32, s: f32) -> Vec2 {
    Vec2::new(c.x + dx * s, c.y + dy * s)
}

/// The close button, drawn from plain shapes (no icon font needed).
fn draw_close_button(c: &mut ArgbCanvas, rect: Rect, hovered: bool, s: f32) {
    c.fill_round_rect(
        rect,
        6.0 * s,
        Rgba::new(0, 0, 0, if hovered { 210 } else { 140 }),
    );
    let fg = Rgba::rgb(235, 235, 235);
    let w = 1.6 * s;
    let m = Vec2::new((rect.x0 + rect.x1) / 2.0, (rect.y0 + rect.y1) / 2.0);
    c.line(pt(m, -5.0, -5.0, s), pt(m, 5.0, 5.0, s), w, fg);
    c.line(pt(m, -5.0, 5.0, s), pt(m, 5.0, -5.0, s), w, fg);
}

/// The copy button, drawn from plain shapes (no icon font needed).
fn draw_copy_button(c: &mut ArgbCanvas, rect: Rect, hovered: bool, state: u8, s: f32) {
    c.fill_round_rect(
        rect,
        6.0 * s,
        Rgba::new(0, 0, 0, if hovered { 210 } else { 140 }),
    );
    let fg = Rgba::rgb(235, 235, 235);
    let w = 1.6 * s;
    let m = Vec2::new((rect.x0 + rect.x1) / 2.0, (rect.y0 + rect.y1) / 2.0);
    match state {
        COPY_OK => {
            c.line(pt(m, -6.0, 0.0, s), pt(m, -2.0, 5.0, s), w, fg);
            c.line(pt(m, -2.0, 5.0, s), pt(m, 7.0, -5.0, s), w, fg);
        }
        COPY_ERR => {
            c.line(pt(m, -5.0, -5.0, s), pt(m, 5.0, 5.0, s), w, fg);
            c.line(pt(m, -5.0, 5.0, s), pt(m, 5.0, -5.0, s), w, fg);
        }
        COPY_BUSY => {
            for dx in [-6.0, 0.0, 6.0] {
                c.fill_circle(pt(m, dx, 0.0, s), 1.8 * s, fg);
            }
        }
        _ => {
            // Two overlapping pages: only the back page's top/left edges show.
            let half = 5.0 * s;
            let (bc, fc) = (pt(m, -2.5, -2.5, s), pt(m, 2.5, 2.5, s));
            let back = Rect::new(bc.x - half, bc.y - half, bc.x + half, bc.y + half);
            let front = Rect::new(fc.x - half, fc.y - half, fc.x + half, fc.y + half);
            c.line(
                Vec2::new(back.x0, back.y1),
                Vec2::new(back.x0, back.y0),
                w,
                fg,
            );
            c.line(
                Vec2::new(back.x0, back.y0),
                Vec2::new(back.x1, back.y0),
                w,
                fg,
            );
            outline(c, front, w, fg);
        }
    }
}

// ────────────────────────────── main ─────────────────────────────────

/// Window size (logical px) from the header alone, scaled to fit 1280x800 keeping aspect.
fn initial_window_size(path: &Path) -> [f32; 2] {
    let dims = std::fs::File::open(path)
        .ok()
        .and_then(|f| unsafe { Mmap::map(&f) }.ok())
        .and_then(|m| probe(&m))
        .map(|(w, h, o, _)| if swaps_axes(o) { (h, w) } else { (w, h) });
    match dims {
        Some((w, h)) if w > 0 && h > 0 => {
            let (w, h) = (w as f32, h as f32);
            let s = (1280.0 / w).min(800.0 / h).min(1.0);
            [(w * s).max(240.0), (h * s).max(240.0)]
        }
        _ => [800.0, 600.0],
    }
}

fn main() -> std::io::Result<()> {
    let path = std::env::args_os().nth(1).map(PathBuf::from);
    let wm = WindowManager::init()?;
    let waker = wm.waker();

    // Start decoding immediately; it overlaps with window creation below. (`init` already
    // created this thread's message queue, so an early `waker.wake()` is never lost.)
    let (rx, error) = match &path {
        Some(p) => {
            let (tx, rx) = mpsc::channel();
            let p = p.clone();
            std::thread::spawn(move || {
                decode_job(&p, &tx, &waker);
                waker.wake();
            });
            (Some(rx), None)
        }
        None => (None, Some("Usage: pix <image-file>".to_string())),
    };

    let title = path
        .as_ref()
        .and_then(|p| p.file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "Image Viewer".into());
    let inner = path
        .as_deref()
        .map(initial_window_size)
        .unwrap_or([640.0, 360.0]);

    // Centered on the monitor under the cursor. Logical size -> physical px by that monitor's DPI.
    let monitor = wm.monitor_at_cursor();
    let scale = monitor.dpi() / 96.0;
    let (iw, ih) = ((inner[0] * scale).round(), (inner[1] * scale).round());
    let area = monitor
        .work_area()
        .unwrap_or(Rect::new(0.0, 0.0, 1280.0, 800.0));
    let (x, y) = (
        (area.x0 + (area.size().x - iw) / 2.0).round(),
        (area.y0 + (area.size().y - ih) / 2.0).round(),
    );

    let window = wm.open_window(
        Rect::new(x, y, x + iw, y + ih),
        WindowFlags::TRANSPARENT | WindowFlags::ALWAYS_ON_TOP,
        &title,
    )?;
    let mut canvas = ArgbCanvas::new(iw as u32, ih as u32, window.dpi() / 96.0)?;
    // Zoom grows the window up to the monitor size: allocate that once, up front.
    if let Some(m) = monitor.bounds() {
        canvas.reserve(m.size().x as u32, m.size().y as u32)?;
    }

    let mut app = App::new(wm, window, canvas, path, rx, error, waker);
    app.run();
    Ok(())
}
