# Pix Image Viewer

- **Left-drag** – move the window (no title bar); once the image is larger than the window, or in fullscreen, pans the image instead
- **Scroll wheel** – smooth zoom. The image eases to the new size; the window follows (grows first, shrinks after the image settles) until it reaches the monitor size, then the image zooms inside it, anchored at the cursor
- **Right-click** – toggle fullscreen
- **Space** – pause / resume animated GIF and WebP
- **Top-right buttons** – copy the image to the clipboard (CF_DIBV5 + PNG), close
- **Esc** – quit

Windows only: (edition 2024 needs 1.85+).

Build: `cargo build --release`   (fat LTO, 1 codegen unit: slow build, fastest binary)
Run:   `target/release/pix path/to/image.jpg`

Rendering: the window is a per-pixel-alpha layered window. Each frame, the visible part of the image is resampled (SIMD, bilinear/area) into an `ArgbCanvas` and shown with one `UpdateLayeredWindow` call that also moves/resizes the window, so zoom-resize never tears.

Formats: JPEG, PNG, BMP (zune-image fast path); GIF and WebP, animated or not (image crate); ICO, TIFF (image crate).
Animations play on loop with their own frame timing; frames are decoded on a worker thread and playback starts with the first one (up to ~1 GiB of decoded frames per animation).
EXIF rotation is applied.

Clanker made it.
