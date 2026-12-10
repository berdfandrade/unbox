//! Panel icon (StatusNotifierItem, shown by Cinnamon, KDE, XFCE and GNOME with the AppIndicator extension).

use std::path::PathBuf;
use std::sync::mpsc::Sender;

use eframe::egui;
use ksni::blocking::TrayMethods;
use ksni::menu::{CheckmarkItem, StandardItem};
use ksni::MenuItem;

use crate::instance::Msg;

struct Tray {
    tx: Sender<Msg>,
    ctx: egui::Context,
    icon: Vec<ksni::Icon>,
}

impl Tray {
    fn send(&self, msg: Msg) {
        let _ = self.tx.send(msg);
        self.ctx.request_repaint();
    }
}

impl ksni::Tray for Tray {
    fn id(&self) -> String {
        "unbox".into()
    }
    fn title(&self) -> String {
        "Unbox".into()
    }
    fn icon_pixmap(&self) -> Vec<ksni::Icon> {
        self.icon.clone()
    }
    fn tool_tip(&self) -> ksni::ToolTip {
        ksni::ToolTip { title: "Unbox".into(), description: "Drop a package to install it".into(), ..Default::default() }
    }
    fn activate(&mut self, _x: i32, _y: i32) {
        self.send(Msg::Show);
    }
    fn menu(&self) -> Vec<MenuItem<Self>> {
        vec![
            StandardItem { label: "Open Unbox".into(), activate: Box::new(|t: &mut Self| t.send(Msg::Show)), ..Default::default() }.into(),
            StandardItem { label: "Install package…".into(), activate: Box::new(|t: &mut Self| t.send(Msg::Pick)), ..Default::default() }.into(),
            StandardItem { label: "Installed apps…".into(), activate: Box::new(|t: &mut Self| t.send(Msg::Apps)), ..Default::default() }.into(),
            StandardItem { label: "Settings…".into(), activate: Box::new(|t: &mut Self| t.send(Msg::Settings)), ..Default::default() }.into(),
            MenuItem::Separator,
            CheckmarkItem {
                label: "Start with the session".into(),
                checked: autostart_enabled(),
                activate: Box::new(|_: &mut Self| toggle_autostart()),
                ..Default::default()
            }
            .into(),
            StandardItem { label: "Quit".into(), activate: Box::new(|t: &mut Self| t.send(Msg::Quit)), ..Default::default() }.into(),
        ]
    }
}

/// False when no panel hosts tray icons; then closing the window quits as usual.
///
/// `at_login`: started by autostart, possibly before the panel is up. The icon is then registered
/// whenever the panel's tray host appears, instead of giving up and showing the window.
pub fn start(tx: Sender<Msg>, ctx: egui::Context, at_login: bool) -> bool {
    let tray = Tray { tx, ctx, icon: crate::icon::tray_pixmaps() };
    match tray.assume_sni_available(at_login).spawn() {
        Ok(handle) => {
            std::mem::forget(handle);
            true
        }
        Err(e) => {
            eprintln!("unbox: no tray icon: {e}");
            false
        }
    }
}

pub fn autostart_enabled() -> bool {
    autostart_file().exists()
}

fn autostart_file() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| crate::install::home().join(".config"))
        .join("autostart/unbox.desktop")
}

fn toggle_autostart() {
    set_autostart(!autostart_enabled());
}

pub fn set_autostart(on: bool) {
    let file = autostart_file();
    if !on {
        let _ = std::fs::remove_file(file);
        return;
    }
    let exe = std::env::current_exe().map(|p| p.to_string_lossy().into_owned()).unwrap_or_else(|_| "unbox".into());
    let entry = format!(
        "[Desktop Entry]\nType=Application\nName=Unbox\nExec={} --tray\nIcon=unbox\nNoDisplay=true\nX-GNOME-Autostart-enabled=true\n",
        crate::desktop::quote_exec_arg(&exe)
    );
    if let Err(e) = crate::install::write_atomic(&file, entry.as_bytes()) {
        eprintln!("unbox: {e}");
    }
}
