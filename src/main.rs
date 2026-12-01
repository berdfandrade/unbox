mod config;
mod corners;
mod desktop;
mod existing;
mod icon;
mod install;
mod instance;
mod package;
mod tray;
mod ui;

use std::path::PathBuf;
use std::process::Command;
use std::sync::Arc;

use eframe::egui::{self, FontData, FontDefinitions, FontFamily};

fn main() -> eframe::Result {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    // `--tray`: start hidden in the panel (used by autostart).
    let hidden = args.iter().any(|a| a == "--tray");
    let initial = args.iter().find(|a| *a != "--tray").map(PathBuf::from);

    // Already running? Hand over the file (or just "show yourself") and exit.
    if instance::forward(if hidden { None } else { initial.as_deref() }) {
        return Ok(());
    }
    let listener = instance::listen();
    if listener.is_some() {
        // We are the only instance, so nothing else is using these.
        install::sweep_leftovers();
    }
    let hidden = hidden && initial.is_none();

    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("Unbox")
            .with_app_id("unbox")
            .with_icon(Arc::new(icon::window_icon()))
            .with_visible(!hidden)
            .with_inner_size([760.0, 566.0])
            .with_decorations(false)
            .with_resizable(false)
            .with_drag_and_drop(true),
        centered: true,
        ..Default::default()
    };
    eframe::run_native(
        "Unbox",
        options,
        Box::new(move |cc| {
            setup_fonts(&cc.egui_ctx, &config::get());
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(ui::App::new(cc, initial, listener, hidden)))
        }),
    )
}

/// Fonts from `[font]` in unbox.toml, resolved by fontconfig, with egui's built-ins as fallback.
pub fn setup_fonts(ctx: &egui::Context, cfg: &config::Config) {
    let find = |pattern: &str| -> Option<Vec<u8>> {
        let out = Command::new("fc-match").args(["-f", "%{file}", pattern]).output().ok()?;
        std::fs::read(String::from_utf8(out.stdout).ok()?.trim()).ok()
    };
    let mut fonts = FontDefinitions::default();
    let fallback = fonts.families[&FontFamily::Proportional].clone();
    let mut semibold = fallback.clone();

    if let Some(bytes) = find(&format!("{},sans-serif:weight=80", cfg.font)) {
        fonts.font_data.insert("sans".into(), Arc::new(FontData::from_owned(bytes)));
        fonts.families.get_mut(&FontFamily::Proportional).unwrap().insert(0, "sans".into());
        semibold.insert(0, "sans".into());
    }
    if let Some(bytes) = find(&format!("{},sans-serif:weight=180", cfg.font)) {
        fonts.font_data.insert("sans-semibold".into(), Arc::new(FontData::from_owned(bytes)));
        semibold.insert(0, "sans-semibold".into());
    }
    if let Some(bytes) = find(&format!("{},monospace", cfg.mono_font)) {
        fonts.font_data.insert("mono".into(), Arc::new(FontData::from_owned(bytes)));
        fonts.families.get_mut(&FontFamily::Monospace).unwrap().insert(0, "mono".into());
    }
    fonts.families.insert(FontFamily::Name("semibold".into()), semibold);
    ctx.set_fonts(fonts);
}
