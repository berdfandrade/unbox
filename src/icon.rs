//! Unbox's own icon, rasterized from the embedded SVG for the window and the tray.

pub const SVG: &[u8] = include_bytes!("../assets/unbox.svg");

/// Straight (non-premultiplied) RGBA pixels, `size`×`size`.
pub fn rgba(size: u32) -> Vec<u8> {
    let tree = resvg::usvg::Tree::from_data(SVG, &resvg::usvg::Options::default()).expect("embedded icon is valid SVG");
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size, size).expect("non-zero icon size");
    let scale = size as f32 / tree.size().width();
    resvg::render(&tree, resvg::tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    pixmap
        .pixels()
        .iter()
        .flat_map(|p| {
            let c = p.demultiply();
            [c.red(), c.green(), c.blue(), c.alpha()]
        })
        .collect()
}

pub fn window_icon() -> eframe::egui::IconData {
    eframe::egui::IconData { rgba: rgba(128), width: 128, height: 128 }
}

/// ARGB32, network byte order, as StatusNotifierItem expects.
pub fn tray_pixmaps() -> Vec<ksni::Icon> {
    [22, 32, 48, 64]
        .into_iter()
        .map(|s| {
            let data = rgba(s).chunks_exact(4).flat_map(|p| [p[3], p[0], p[1], p[2]]).collect();
            ksni::Icon { width: s as i32, height: s as i32, data }
        })
        .collect()
}
