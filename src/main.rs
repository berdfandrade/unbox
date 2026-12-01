mod apps;
mod config;
mod corners;
mod desktop;
mod existing;
mod icon;
mod install;
mod instance;
mod package;
mod text;
mod tray;
mod ui;

use std::path::PathBuf;
use std::sync::Arc;

use eframe::egui;

fn main() -> eframe::Result {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    // `--tray`: start hidden in the panel (used by autostart).
    let hidden = args.iter().any(|a| a == "--tray");
    // `--apps`: open on the list of installed apps.
    let show_apps = args.iter().any(|a| a == "--apps");
    let initial = args.iter().find(|a| !a.to_string_lossy().starts_with("--")).map(PathBuf::from);

    // Already running? Hand over the file (or just "show yourself") and exit.
    if instance::forward(if hidden { None } else { initial.as_deref() }, show_apps) {
        return Ok(());
    }
    let listener = instance::listen();
    if listener.is_some() {
        // We are the only instance, so nothing else is using these.
        install::sweep_leftovers();
    }
    let hidden = hidden && initial.is_none() && !show_apps;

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
            cc.egui_ctx.set_visuals(egui::Visuals::dark());
            Ok(Box::new(ui::App::new(cc, initial, show_apps, listener, hidden)))
        }),
    )
}
