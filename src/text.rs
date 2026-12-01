//! Text drawn the way GTK draws it: Pango for shaping and fallback, Cairo for subpixel (RGB)
//! antialiasing with slight hinting. egui's own rasterizer only does grayscale, which looks soft
//! next to the rest of a 96 dpi desktop.
//!
//! Subpixel AA needs to know the color underneath, so every call passes its background; the
//! result is an opaque texture shown 1:1 at a whole-pixel position (nearest filtering).

use std::cell::RefCell;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};

use eframe::egui::{self, Align2, Color32, ColorImage, Painter, Pos2, Rect, TextureHandle, TextureOptions, Vec2};
use pangocairo::{cairo, pango};
use pangocairo::pango::prelude::FontMapExt;

#[derive(Clone, Copy, PartialEq)]
pub enum Face {
    Regular,
    Semibold,
    Mono,
}

#[derive(Clone, Copy, PartialEq)]
pub struct Font {
    pub size: f32,
    pub face: Face,
}

pub fn regular(size: f32) -> Font {
    Font { size, face: Face::Regular }
}
pub fn semibold(size: f32) -> Font {
    Font { size, face: Face::Semibold }
}
pub fn mono(size: f32) -> Font {
    Font { size, face: Face::Mono }
}

/// One styled run of a line: text, font, color.
pub type Run<'a> = (&'a str, Font, Color32);

struct Entry {
    texture: TextureHandle,
    size: Vec2,
    used: u64,
}

#[derive(Default)]
struct Cache {
    entries: HashMap<u64, Entry>,
    frame: u64,
    families: (String, String),
    context: Option<pango::Context>,
}

thread_local! {
    static CACHE: RefCell<Cache> = RefCell::new(Cache::default());
}

/// Call once per frame: drops textures nobody drew for a while, and everything when fonts change.
pub fn begin_frame(sans: &str, mono: &str) {
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        c.frame += 1;
        let families = (format!("{sans}, sans-serif"), format!("{mono}, monospace"));
        if c.families != families {
            c.families = families;
            c.entries.clear();
        }
        let frame = c.frame;
        c.entries.retain(|_, e| frame - e.used < 600);
    });
}

fn context(c: &mut Cache) -> pango::Context {
    c.context
        .get_or_insert_with(|| {
            let ctx = pangocairo::FontMap::default().create_context();
            let mut opts = cairo::FontOptions::new().expect("cairo font options");
            opts.set_antialias(cairo::Antialias::Subpixel);
            opts.set_subpixel_order(cairo::SubpixelOrder::Rgb);
            opts.set_hint_style(cairo::HintStyle::Slight);
            opts.set_hint_metrics(cairo::HintMetrics::On);
            pangocairo::functions::context_set_font_options(&ctx, Some(&opts));
            ctx
        })
        .clone()
}

fn description(c: &Cache, font: Font, ppp: f32) -> pango::FontDescription {
    let mut d = pango::FontDescription::new();
    d.set_family(if font.face == Face::Mono { &c.families.1 } else { &c.families.0 });
    d.set_weight(if font.face == Face::Semibold { pango::Weight::Semibold } else { pango::Weight::Normal });
    d.set_absolute_size(f64::from(font.size * ppp) * f64::from(pango::SCALE));
    d
}

/// Opaque color of `fg` (which may be translucent) over `bg`.
pub fn over(fg: Color32, bg: Color32) -> Color32 {
    let [r, g, b, a] = fg.to_srgba_unmultiplied();
    let a = a as f32 / 255.0;
    let mix = |f: u8, b: u8| (f as f32 * a + b as f32 * (1.0 - a)).round() as u8;
    Color32::from_rgb(mix(r, bg.r()), mix(g, bg.g()), mix(b, bg.b()))
}

fn layout(c: &mut Cache, runs: &[Run], bg: Color32, wrap: Option<f32>, center: bool, ppp: f32) -> pango::Layout {
    let ctx = context(c);
    let layout = pango::Layout::new(&ctx);
    let text: String = runs.iter().map(|r| r.0).collect();
    layout.set_text(&text);
    let attrs = pango::AttrList::new();
    let mut start = 0u32;
    for (s, font, color) in runs {
        let end = start + s.len() as u32;
        let mut f = pango::AttrFontDesc::new(&description(c, *font, ppp));
        f.set_start_index(start);
        f.set_end_index(end);
        attrs.insert(f);
        let col = over(*color, bg);
        let w = |v: u8| u16::from(v) * 257;
        let mut fg = pango::AttrColor::new_foreground(w(col.r()), w(col.g()), w(col.b()));
        fg.set_start_index(start);
        fg.set_end_index(end);
        attrs.insert(fg);
        start = end;
    }
    if wrap.is_some() {
        // Hashes and paths break anywhere; a hyphen there would read as part of the value.
        attrs.insert(pango::AttrInt::new_insert_hyphens(false));
    }
    layout.set_attributes(Some(&attrs));
    if let Some(width) = wrap {
        layout.set_width((width * ppp) as i32 * pango::SCALE);
        layout.set_wrap(pango::WrapMode::WordChar);
    }
    if center {
        layout.set_alignment(pango::Alignment::Center);
    }
    layout
}

fn key(runs: &[Run], bg: Color32, wrap: Option<f32>, center: bool, ppp: f32) -> u64 {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for (s, font, color) in runs {
        s.hash(&mut h);
        font.size.to_bits().hash(&mut h);
        (font.face as u8).hash(&mut h);
        color.to_array().hash(&mut h);
    }
    bg.to_array().hash(&mut h);
    wrap.map(f32::to_bits).hash(&mut h);
    center.hash(&mut h);
    ppp.to_bits().hash(&mut h);
    h.finish()
}

/// Size in points of the laid-out runs.
pub fn measure(ctx: &egui::Context, runs: &[Run], wrap: Option<f32>) -> Vec2 {
    let ppp = ctx.pixels_per_point();
    CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let (w, h) = layout(&mut c, runs, Color32::BLACK, wrap, false, ppp).pixel_size();
        Vec2::new(w as f32, h as f32) / ppp
    })
}

/// Draw `runs` anchored at `at`, on top of `bg`. Returns the rect it covers.
pub fn paint(p: &Painter, at: Pos2, anchor: Align2, runs: &[Run], bg: Color32, wrap: Option<f32>, center: bool) -> Rect {
    let ctx = p.ctx();
    let ppp = ctx.pixels_per_point();
    let id = key(runs, bg, wrap, center, ppp);
    let (texture, size) = CACHE.with(|c| {
        let mut c = c.borrow_mut();
        let frame = c.frame;
        if let Some(e) = c.entries.get_mut(&id) {
            e.used = frame;
            return (e.texture.id(), e.size);
        }
        let layout = layout(&mut c, runs, bg, wrap, center, ppp);
        let (w, h) = layout.pixel_size();
        let (w, h) = (w.max(1), h.max(1));
        let image = rasterize(&layout, w, h, bg);
        let texture = ctx.load_texture(format!("text-{id:x}"), image, TextureOptions::NEAREST);
        let size = Vec2::new(w as f32, h as f32) / ppp;
        let tid = texture.id();
        c.entries.insert(id, Entry { texture, size, used: frame });
        (tid, size)
    });
    let rect = anchor.anchor_size(at, size);
    // Whole physical pixels, so the texture maps 1:1 and stays sharp.
    let min = Pos2::new((rect.min.x * ppp).round() / ppp, (rect.min.y * ppp).round() / ppp);
    let rect = Rect::from_min_size(min, size);
    p.image(texture, rect, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE);
    rect
}

fn rasterize(layout: &pango::Layout, w: i32, h: i32, bg: Color32) -> ColorImage {
    let mut surface = cairo::ImageSurface::create(cairo::Format::Rgb24, w, h).expect("cairo surface");
    {
        let cr = cairo::Context::new(&surface).expect("cairo context");
        cr.set_source_rgb(f64::from(bg.r()) / 255.0, f64::from(bg.g()) / 255.0, f64::from(bg.b()) / 255.0);
        let _ = cr.paint();
        pangocairo::functions::update_context(&cr, &layout.context());
        pangocairo::functions::show_layout(&cr, layout);
    }
    surface.flush();
    let stride = surface.stride() as usize;
    let data = surface.data().expect("cairo pixels");
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h as usize {
        for x in 0..w as usize {
            // Rgb24 is stored as native-endian 0xXXRRGGBB: B, G, R, X on little-endian.
            let i = y * stride + x * 4;
            rgba.extend_from_slice(&[data[i + 2], data[i + 1], data[i], 255]);
        }
    }
    ColorImage::from_rgba_unmultiplied([w as usize, h as usize], &rgba)
}
