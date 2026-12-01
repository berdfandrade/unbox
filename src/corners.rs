//! Rounded window corners on X11 via the Shape extension: the window's outline itself is cut,
//! so it works without a compositor and without a transparent (alpha) visual.

use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use x11rb::protocol::shape::{ConnectionExt as _, SK, SO};
use x11rb::protocol::xproto::{ClipOrdering, Rectangle};

/// macOS windows use about 10–12 pt; concentric inner shapes use this minus their inset.
pub const RADIUS: f32 = 12.0;

/// Shape `window` as a rounded rectangle of `w`×`h` physical pixels. No-op off X11.
pub fn apply(window: &impl HasWindowHandle, w: u32, h: u32, radius: u32) {
    let Ok(handle) = window.window_handle() else { return };
    let id = match handle.as_raw() {
        RawWindowHandle::Xlib(x) => x.window as u32,
        RawWindowHandle::Xcb(x) => x.window.get(),
        _ => return, // Wayland: the compositor decides.
    };
    let Ok((conn, _)) = x11rb::connect(None) else { return };
    let rects = rounded_rects(w, h, radius);
    // Wait for the server to answer: a request still buffered when the connection is dropped can
    // be lost, leaving the previous mask in place and the window clipped to its old size.
    let sent = conn.shape_rectangles(SO::SET, SK::BOUNDING, ClipOrdering::UNSORTED, id, 0, 0, &rects);
    if let Err(e) = sent.map_err(|e| e.to_string()).and_then(|c| c.check().map_err(|e| e.to_string())) {
        eprintln!("unbox: could not round the window corners: {e}");
    }
}

/// One rectangle per pixel row inside the corner bands, plus the full-width middle.
fn rounded_rects(w: u32, h: u32, r: u32) -> Vec<Rectangle> {
    let r = r.min(w / 2).min(h / 2);
    let mut rects = Vec::with_capacity(2 * r as usize + 1);
    for y in 0..r {
        let dy = r as f32 - y as f32 - 0.5;
        let inset = (r as f32 - (r as f32 * r as f32 - dy * dy).max(0.0).sqrt()).round() as u32;
        let width = w.saturating_sub(2 * inset) as u16;
        rects.push(Rectangle { x: inset as i16, y: y as i16, width, height: 1 });
        rects.push(Rectangle { x: inset as i16, y: (h - 1 - y) as i16, width, height: 1 });
    }
    rects.push(Rectangle { x: 0, y: r as i16, width: w as u16, height: (h - 2 * r) as u16 });
    rects
}
