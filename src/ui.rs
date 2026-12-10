//! Screens: drop a package, drag it to Applications, installing, done, plus a quiet settings page.

use std::cell::Cell;
use std::os::unix::net::UnixListener;
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{channel, Receiver};

use eframe::egui::{
    self, vec2, Align2, Color32, CornerRadius, CursorIcon, Id, Key,
    LayerId, Order, Painter, Pos2, Rect, Response, Role, Sense, Shape, Stroke, StrokeKind, Ui, Vec2,
    ViewportCommand, WidgetInfo,
};

use crate::apps;
use crate::config::{self, Setting};
use crate::corners;
use crate::existing::Origin;
use crate::install::{self, tilde, Installed, Job, CANCELLED};
use crate::instance::{self, Msg};
use crate::package::{self, Format, Package};
use crate::text::{self, mono, regular, semibold, Font, Run};
use crate::tray;

/// Colors come from `unbox.toml`; the rest is derived so a custom palette stays coherent.
mod col {
    use super::mix;
    use eframe::egui::Color32;
    use std::cell::Cell;

    thread_local! {
        static THEME: Cell<Option<crate::config::Colors>> = const { Cell::new(None) };
    }

    pub fn set(c: crate::config::Colors) {
        THEME.with(|t| t.set(Some(c)));
    }
    fn t() -> crate::config::Colors {
        THEME.with(|t| t.get()).unwrap_or_else(|| crate::config::get().colors)
    }
    pub fn bg() -> Color32 { t().background }
    pub fn title() -> Color32 { t().titlebar }
    pub fn border() -> Color32 { t().border }
    pub fn text() -> Color32 { t().text }
    pub fn text2() -> Color32 { t().text_dim }
    pub fn text3() -> Color32 { t().text_faint }
    pub fn accent() -> Color32 { t().accent }
    pub fn green() -> Color32 { t().success }
    pub fn red() -> Color32 { t().error }
    pub fn sep() -> Color32 { mix(bg(), text(), 0.07) }
    pub fn chip() -> Color32 { mix(bg(), text(), 0.04) }
    pub fn chip_border() -> Color32 { mix(bg(), text(), 0.12) }
    pub fn tile() -> Color32 { mix(bg(), text(), 0.04) }
    pub fn green_bg() -> Color32 { mix(bg(), green(), 0.12) }
    pub fn green_border() -> Color32 { mix(bg(), green(), 0.32) }
    pub fn red_bg() -> Color32 { mix(bg(), red(), 0.12) }
    pub fn red_border() -> Color32 { mix(bg(), red(), 0.32) }
    pub const FOLDER_BACK: Color32 = Color32::from_rgb(0x3b, 0x3e, 0x48);
    pub const FOLDER_FRONT: Color32 = Color32::from_rgb(0x4b, 0x4f, 0x5c);
    pub const FOLDER_LIP: Color32 = Color32::from_rgb(0x5d, 0x62, 0x70);
}

thread_local! {
    /// `[general] animations`; ambient motion checks it every frame.
    static ANIMATE: Cell<bool> = const { Cell::new(true) };
}

fn animate() -> bool {
    ANIMATE.with(Cell::get)
}

/// Animation length, or instant when animations are off.
fn dur(seconds: f32) -> f32 {
    if animate() { seconds } else { 0.0 }
}

const TITLE_H: f32 = 45.0;
const R: u8 = corners::RADIUS as u8;

enum Screen {
    Home,
    /// Reading a package: (result, status line).
    Loading(Receiver<Result<Package, String>>, String),
    Ready(Box<Package>),
    Installing(Job),
    Done(Done),
    Settings,
    Apps(AppsView),
}

/// The installed-apps screen.
struct AppsView {
    list: Vec<apps::App>,
    /// Row waiting for "Move to Trash" / "Remove" to be confirmed.
    confirm: Option<String>,
    /// Row being removed, and where the result arrives.
    busy: Option<(String, Receiver<Result<(), String>>)>,
    /// Last outcome: (message, is_error).
    note: Option<(String, bool)>,
}

struct Done {
    inst: Installed,
    source: PathBuf,
    trash: bool,
    trashed: bool,
}

enum Action {
    Pick,
    Install,
    Cancel,
    Home,
    ToggleOptions,
    ToggleTrash,
    ShowFolder,
    Launch,
    Close,
    Minimize,
    OpenSettings,
    OpenApps,
    AskUninstall(String),
    CancelUninstall,
    Uninstall(String),
    Set(Setting),
    Autostart(bool),
    PickInstallDir,
    EditConfig,
}

pub struct App {
    screen: Screen,
    /// (message, is_error) shown on the home screen.
    notice: Option<(String, bool)>,
    options_open: bool,
    pick_rx: Option<Receiver<Option<PathBuf>>>,
    dir_rx: Option<Receiver<Option<PathBuf>>>,
    sent_size: Vec2,
    /// Physical size the rounded-corner mask was last cut for.
    shaped: [u32; 2],
    msgs: Receiver<Msg>,
    /// A tray icon exists, so closing the window can hide it instead of quitting.
    tray: bool,
    quitting: bool,
    kind: u8,
    shown_at: f64,
    /// Started with `--tray`: frames left before hiding (eframe always shows the first frame).
    hide_in: u8,
    /// The window is hidden in the tray.
    hidden: bool,
    cfg: config::Config,
    cfg_problems: Vec<String>,
    autostart: bool,
}

impl App {
    pub fn new(cc: &eframe::CreationContext<'_>, initial: Option<PathBuf>, show_apps: bool, listener: Option<UnixListener>, hidden: bool) -> Self {
        let ctx = &cc.egui_ctx;
        egui_extras::install_image_loaders(ctx);
        let (tx, msgs) = channel();
        let tray = tray::start(tx.clone(), ctx.clone(), hidden);
        if let Some(l) = listener {
            instance::serve(l, tx, ctx.clone());
        }
        if hidden && !tray {
            ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        }
        let (cfg, cfg_problems) = config::reload();
        config::watch(ctx.clone());
        let mut app = Self {
            screen: Screen::Home,
            notice: None,
            options_open: false,
            pick_rx: None,
            dir_rx: None,
            sent_size: Vec2::ZERO,
            shaped: [0, 0],
            msgs,
            tray,
            quitting: false,
            kind: u8::MAX,
            shown_at: 0.0,
            hide_in: if hidden && tray { 2 } else { 0 },
            hidden: hidden && tray,
            cfg,
            cfg_problems,
            autostart: tray::autostart_enabled(),
        };
        if let Some(p) = initial {
            app.open(p, ctx);
        } else if show_apps {
            app.apply(Action::OpenApps, ctx);
        }
        app
    }

    fn open(&mut self, path: PathBuf, ctx: &egui::Context) {
        if matches!(self.screen, Screen::Installing(_)) {
            return;
        }
        self.leave_done();
        let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
        let file = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
        let status = if size > 50 << 20 {
            format!("{} · {} — large files take a few seconds", ellipsize(&file, 40), human_size(size))
        } else {
            format!("{} · {}", ellipsize(&file, 48), human_size(size))
        };
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(package::inspect(&path));
            ctx.request_repaint();
        });
        self.notice = None;
        self.options_open = false;
        self.screen = Screen::Loading(rx, status);
    }

    fn pick(&mut self, ctx: &egui::Context) {
        if self.pick_rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let file = rfd::FileDialog::new()
                .set_title("Choose a package")
                .add_filter("Packages", &["AppImage", "appimage", "deb", "gz", "tgz", "xz", "txz", "bz2", "tbz2", "zst", "tar"])
                .pick_file();
            let _ = tx.send(file);
            ctx.request_repaint();
        });
        self.pick_rx = Some(rx);
    }

    fn pick_install_dir(&mut self, ctx: &egui::Context) {
        if self.dir_rx.is_some() {
            return;
        }
        let (tx, rx) = channel();
        let ctx = ctx.clone();
        let start = self.cfg.install_dir.clone();
        std::thread::spawn(move || {
            let dir = rfd::FileDialog::new().set_title("Install apps into").set_directory(start).pick_folder();
            let _ = tx.send(dir);
            ctx.request_repaint();
        });
        self.dir_rx = Some(rx);
    }

    /// Bring the window to the front. Mapping it is what the window manager raises and focuses;
    /// winit's `Focus` request on an already mapped window stalls the next buffer swap on some
    /// X11 setups (seen with NVIDIA + Muffin), so a window in the background is re-mapped instead.
    fn show(&mut self, ctx: &egui::Context) {
        let (minimized, focused) = ctx.input(|i| (i.viewport().minimized == Some(true), i.viewport().focused == Some(true)));
        if minimized {
            ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        } else if !self.hidden && !focused {
            ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            self.hidden = true;
        }
        if self.hidden {
            self.hidden = false;
            ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        }
    }

    /// Back to the tray. A running install keeps going; anything else resets to the drop screen.
    fn hide(&mut self, ctx: &egui::Context) {
        self.leave_done();
        if !matches!(self.screen, Screen::Installing(_) | Screen::Loading(..)) {
            self.screen = Screen::Home;
            self.notice = None;
            self.options_open = false;
        }
        self.hidden = true;
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
    }

    /// Applies "move to trash" once, when the user leaves the done screen.
    fn leave_done(&mut self) {
        if let Screen::Done(d) = &mut self.screen {
            if d.trash && !d.trashed {
                d.trashed = true;
                if let Err(e) = install::trash(&d.source) {
                    eprintln!("unbox: could not move the package to the Trash: {e}");
                }
            }
        }
    }

    fn reload_config(&mut self, ctx: &egui::Context) {
        let (cfg, problems) = config::reload();
        self.cfg = cfg;
        self.cfg_problems = problems;
        ctx.request_repaint();
    }

    fn poll(&mut self, ctx: &egui::Context) {
        if config::reload_if_changed() {
            self.reload_config(ctx);
        }
        while let Ok(msg) = self.msgs.try_recv() {
            match msg {
                Msg::Show => self.show(ctx),
                Msg::Open(p) => {
                    self.show(ctx);
                    self.open(p, ctx);
                }
                Msg::Pick => {
                    self.show(ctx);
                    self.pick(ctx);
                }
                Msg::Settings => {
                    self.show(ctx);
                    self.apply(Action::OpenSettings, ctx);
                }
                Msg::Apps => {
                    self.show(ctx);
                    self.apply(Action::OpenApps, ctx);
                }
                Msg::Quit => {
                    self.quitting = true;
                    ctx.send_viewport_cmd(ViewportCommand::Close);
                }
            }
        }
        if self.tray && self.cfg.close_to_tray && !self.quitting && ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.hide(ctx);
        }
        if let Some(rx) = &self.pick_rx {
            if let Ok(file) = rx.try_recv() {
                self.pick_rx = None;
                if let Some(path) = file {
                    self.open(path, ctx);
                }
            }
        }
        if let Some(rx) = &self.dir_rx {
            if let Ok(dir) = rx.try_recv() {
                self.dir_rx = None;
                if let Some(d) = dir {
                    self.apply(Action::Set(Setting::InstallDir(d)), ctx);
                }
            }
        }
        if let Screen::Apps(view) = &mut self.screen {
            let finished = view.busy.as_ref().and_then(|(key, rx)| rx.try_recv().ok().map(|r| (key.clone(), r)));
            if let Some((key, result)) = finished {
                view.busy = None;
                let name = view.list.iter().find(|a| a.key() == key).map(|a| a.name.clone()).unwrap_or_default();
                view.note = Some(match result {
                    Ok(()) => (format!("{name} was removed."), false),
                    Err(e) => (e, true),
                });
                view.list = apps::list();
            }
        }
        if let Screen::Loading(rx, _) = &self.screen {
            if let Ok(res) = rx.try_recv() {
                match res {
                    Ok(pkg) => self.screen = Screen::Ready(Box::new(pkg)),
                    Err(e) => {
                        self.notice = Some((e, true));
                        self.screen = Screen::Home;
                    }
                }
            }
        }
        if let Screen::Installing(job) = &self.screen {
            let result = job.progress.lock().unwrap().result.take();
            match result {
                Some(Ok(inst)) => {
                    let source = job.source.clone();
                    self.screen = Screen::Done(Done { inst, source, trash: self.cfg.trash_package, trashed: false });
                    self.show(ctx);
                }
                Some(Err(e)) => {
                    self.notice = Some(if e == CANCELLED {
                        ("Installation cancelled; nothing was changed.".into(), false)
                    } else {
                        (e, true)
                    });
                    self.screen = Screen::Home;
                }
                None => {}
            }
        }
        let dropped = ctx.input(|i| i.raw.dropped_files.first().map(|f| f.path().to_path_buf()));
        if let Some(path) = dropped {
            self.open(path, ctx);
        }
    }

    fn size(&self) -> Vec2 {
        match &self.screen {
            Screen::Home | Screen::Loading(..) => vec2(760.0, 428.0),
            Screen::Ready(_) => vec2(760.0, 400.0),
            Screen::Installing(_) => vec2(760.0, 362.0),
            Screen::Done(_) => vec2(560.0, 380.0),
            Screen::Settings => vec2(760.0, 470.0 + if self.cfg_problems.is_empty() { 0.0 } else { 28.0 }),
            Screen::Apps(v) => vec2(760.0, 56.0 + 62.0 * v.list.len().clamp(3, 6) as f32 + 78.0),
        }
    }

    fn kind(&self) -> u8 {
        match &self.screen {
            Screen::Home => 0,
            Screen::Loading(..) => 1,
            Screen::Ready(_) => 2,
            Screen::Installing(_) => 3,
            Screen::Done(_) => 4,
            Screen::Settings => 5,
            Screen::Apps(_) => 6,
        }
    }

    fn title(&self) -> String {
        match &self.screen {
            Screen::Home | Screen::Loading(..) => "Unbox".into(),
            Screen::Ready(p) => p.file_name(),
            Screen::Installing(j) => format!("{} {}", if j.updated { "Updating" } else { "Installing" }, j.name),
            Screen::Done(_) => String::new(),
            Screen::Settings => "Settings".into(),
            Screen::Apps(_) => "Installed apps".into(),
        }
    }

    fn apply(&mut self, action: Action, ctx: &egui::Context) {
        match action {
            Action::Pick => self.pick(ctx),
            Action::Install => {
                if let Screen::Ready(_) = self.screen {
                    let Screen::Ready(pkg) = std::mem::replace(&mut self.screen, Screen::Home) else { unreachable!() };
                    let job = install::start(*pkg, ctx.clone());
                    self.options_open = false;
                    self.screen = Screen::Installing(job);
                }
            }
            Action::Cancel => {
                if let Screen::Installing(job) = &self.screen {
                    job.cancel.store(true, Ordering::Relaxed);
                }
            }
            Action::Home => {
                self.leave_done();
                self.options_open = false;
                self.screen = Screen::Home;
            }
            Action::ToggleOptions => self.options_open = !self.options_open,
            Action::ToggleTrash => {
                if let Screen::Done(d) = &mut self.screen {
                    d.trash = !d.trash;
                }
            }
            Action::ShowFolder => {
                if let Screen::Done(d) = &self.screen {
                    if let Some(loc) = &d.inst.location {
                        install::open_folder(loc);
                    }
                }
                self.leave_done();
            }
            Action::Launch => {
                if let Screen::Done(d) = &self.screen {
                    if let Some(l) = &d.inst.launcher {
                        install::launch(l);
                    }
                }
                self.leave_done();
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
            Action::Close => ctx.send_viewport_cmd(ViewportCommand::Close),
            Action::Minimize => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
            Action::OpenApps => {
                if !matches!(self.screen, Screen::Installing(_) | Screen::Loading(..)) {
                    self.leave_done();
                    self.screen = Screen::Apps(AppsView { list: apps::list(), confirm: None, busy: None, note: None });
                }
            }
            Action::AskUninstall(key) => {
                if let Screen::Apps(v) = &mut self.screen {
                    v.confirm = Some(key);
                    v.note = None;
                }
            }
            Action::CancelUninstall => {
                if let Screen::Apps(v) = &mut self.screen {
                    v.confirm = None;
                }
            }
            Action::Uninstall(key) => {
                if let Screen::Apps(v) = &mut self.screen {
                    if let (None, Some(app)) = (&v.busy, v.list.iter().find(|a| a.key() == key).cloned()) {
                        let (tx, rx) = channel();
                        let ctx = ctx.clone();
                        std::thread::spawn(move || {
                            let _ = tx.send(apps::uninstall(&app));
                            ctx.request_repaint();
                        });
                        v.confirm = None;
                        v.busy = Some((key, rx));
                    }
                }
            }
            Action::OpenSettings => {
                if !matches!(self.screen, Screen::Installing(_) | Screen::Loading(..)) {
                    self.leave_done();
                    self.autostart = tray::autostart_enabled();
                    self.screen = Screen::Settings;
                }
            }
            Action::Set(s) => {
                if let Err(e) = config::set(s) {
                    self.cfg_problems = vec![e];
                } else {
                    self.reload_config(ctx);
                }
            }
            Action::Autostart(on) => {
                tray::set_autostart(on);
                self.autostart = tray::autostart_enabled();
            }
            Action::PickInstallDir => self.pick_install_dir(ctx),
            Action::EditConfig => match config::ensure_file() {
                Ok(p) => install::open_folder(&p),
                Err(e) => self.cfg_problems = vec![e],
            },
        }
    }
}

impl eframe::App for App {
    fn clear_color(&self, _: &egui::Visuals) -> [f32; 4] {
        col::bg().to_normalized_gamma_f32()
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.leave_done();
        instance::cleanup();
    }

    /// Runs even while the window is hidden in the tray.
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll(ctx);
    }

    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        col::set(self.cfg.colors);
        text::begin_frame(&self.cfg.font, &self.cfg.mono_font);
        ANIMATE.with(|a| a.set(self.cfg.animations));
        if self.hide_in > 0 {
            self.hide_in -= 1;
            if self.hide_in == 0 && !matches!(self.screen, Screen::Loading(..) | Screen::Ready(_)) {
                ctx.send_viewport_cmd(ViewportCommand::Visible(false));
            } else {
                ctx.request_repaint();
            }
        }

        let size = self.size();
        if size != self.sent_size {
            self.sent_size = size;
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
        }
        // The mask follows the size the window really has. Cut for the requested size, it can land
        // before the window manager applies the resize and stay stale, clipping the window.
        let ppp = ctx.pixels_per_point();
        if let Some(r) = ctx.input(|i| i.viewport().inner_rect) {
            let px = [(r.width() * ppp).round() as u32, (r.height() * ppp).round() as u32];
            if px != self.shaped {
                self.shaped = px;
                corners::apply(frame, px[0], px[1], (corners::RADIUS * ppp) as u32);
            }
        }
        let now = ui.input(|i| i.time);
        if self.kind() != self.kind {
            self.kind = self.kind();
            self.shown_at = now;
        }
        let age = if animate() { (now - self.shown_at) as f32 } else { 10.0 };

        let win = Rect::from_min_size(Pos2::ZERO, size);
        let mut actions = Vec::new();
        let gear = matches!(self.screen, Screen::Home);
        window_chrome(ui, win, &self.title(), self.cfg.buttons_right, gear, &mut actions);

        // Screens fade and rise into place.
        let t = ease_out((age / 0.3).min(1.0));
        if t < 1.0 {
            ctx.request_repaint();
        }
        ui.multiply_opacity(t);
        let content = win.translate(vec2(0.0, (1.0 - t) * 10.0));
        match &self.screen {
            Screen::Home | Screen::Loading(..) => self.home(ui, content, &mut actions),
            Screen::Ready(pkg) => ready(ui, content, pkg, self.options_open, age, &mut actions),
            Screen::Installing(job) => installing(ui, content, job, &mut actions),
            Screen::Done(d) => done(ui, content, d, age, &mut actions),
            Screen::Settings => self.settings(ui, content, &mut actions),
            Screen::Apps(v) => apps_screen(ui, content, v, &mut actions),
        }
        for a in actions {
            self.apply(a, &ctx);
        }
    }
}

// ---------------------------------------------------------------- chrome

fn window_chrome(ui: &mut Ui, win: Rect, title: &str, buttons_right: bool, gear: bool, actions: &mut Vec<Action>) {
    let p = ui.painter().clone();
    // The X11 shape cuts the corners; these radii match it so the border follows the curve.
    p.rect(win, R, col::bg(), Stroke::new(1.0, col::border()), StrokeKind::Inside);
    let bar = Rect::from_min_size(win.min, vec2(win.width(), TITLE_H));
    p.rect_filled(bar.shrink(1.0), CornerRadius { nw: R - 1, ne: R - 1, sw: 0, se: 0 }, col::title());
    p.hline(win.x_range().shrink(1.0), bar.bottom(), Stroke::new(1.0, col::sep()));
    txt(&p, bar.center(), Align2::CENTER_CENTER, title, semibold(13.0), col::text2(), col::title());

    let drag = ui.interact(bar, Id::unique("titlebar"), Sense::click_and_drag());
    if drag.drag_started_by(egui::PointerButton::Primary) {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }

    // Linux order on the right (minimize, maximize, close); macOS order on the left.
    let specs: [(Color32, &str, Option<fn() -> Action>); 3] = [
        (Color32::from_rgb(0xff, 0x5f, 0x57), "Close", Some(|| Action::Close)),
        (Color32::from_rgb(0xfe, 0xbc, 0x2e), "Minimize", Some(|| Action::Minimize)),
        (mix(col::title(), col::text(), 0.15), "", None),
    ];
    let order: [usize; 3] = if buttons_right { [1, 2, 0] } else { [0, 1, 2] };
    let x0 = if buttons_right { win.right() - 62.0 } else { win.left() + 22.0 };
    let group = Rect::from_min_size(Pos2::new(x0 - 12.0, 12.0), vec2(64.0, 21.0));
    let show_glyphs = ui.rect_contains_pointer(group);
    for (slot, &i) in order.iter().enumerate() {
        let (color, label, action) = specs[i];
        let c = Pos2::new(x0 + 20.0 * slot as f32, win.top() + TITLE_H / 2.0);
        p.circle_filled(c, 6.0, color);
        let Some(action) = action else { continue };
        let r = ui.interact(Rect::from_center_size(c, Vec2::splat(14.0)), Id::unique(("light", i)), Sense::click());
        r.widget_info(|| WidgetInfo::labeled(Role::Button, true, label));
        if show_glyphs {
            let g = Color32::from_black_alpha(150);
            if i == 0 {
                p.line_segment([c + vec2(-2.5, -2.5), c + vec2(2.5, 2.5)], Stroke::new(1.3, g));
                p.line_segment([c + vec2(-2.5, 2.5), c + vec2(2.5, -2.5)], Stroke::new(1.3, g));
            } else {
                p.line_segment([c + vec2(-3.0, 0.0), c + vec2(3.0, 0.0)], Stroke::new(1.3, g));
            }
        }
        if r.clicked() {
            actions.push(action());
        }
    }

    // Settings: a quiet gear on the other side of the title bar.
    if gear {
        let c = Pos2::new(if buttons_right { win.left() + 24.0 } else { win.right() - 24.0 }, win.top() + TITLE_H / 2.0);
        let r = ui.interact(Rect::from_center_size(c, Vec2::splat(26.0)), Id::unique("gear"), Sense::click());
        r.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Settings"));
        if r.hovered() {
            p.rect_filled(r.rect, 6, Color32::from_white_alpha(8));
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        focus_ring(&p, &r, r.rect, 6);
        gear_icon(&p, c, if r.hovered() { col::text() } else { col::text3() });
        if r.clicked() {
            actions.push(Action::OpenSettings);
        }

        let c = c + vec2(if buttons_right { 30.0 } else { -30.0 }, 0.0);
        let r = ui.interact(Rect::from_center_size(c, Vec2::splat(26.0)), Id::unique("apps-button"), Sense::click());
        r.widget_info(|| WidgetInfo::labeled(Role::Button, true, "Installed apps"));
        if r.hovered() {
            p.rect_filled(r.rect, 6, Color32::from_white_alpha(8));
            ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
        }
        focus_ring(&p, &r, r.rect, 6);
        let color = if r.hovered() { col::text() } else { col::text3() };
        for (dx, dy) in [(-1.0, -1.0), (1.0, -1.0), (-1.0, 1.0), (1.0, 1.0)] {
            p.rect_stroke(Rect::from_center_size(c + vec2(dx * 4.0, dy * 4.0), Vec2::splat(6.0)), 1.0, Stroke::new(1.3, color), StrokeKind::Inside);
        }
        if r.clicked() {
            actions.push(Action::OpenApps);
        }
    }
}

// ---------------------------------------------------------------- 01 home

impl App {
    fn home(&self, ui: &mut Ui, win: Rect, actions: &mut Vec<Action>) {
        let p = ui.painter().clone();
        let o = win.min;
        let cx = win.center().x;
        let time = ui.input(|i| i.time);
        let zone = Rect::from_min_max(o + vec2(29.0, 73.0), o + vec2(731.0, 399.0));
        let hovering = ui.ctx().input(|i| !i.raw.hovered_files.is_empty());
        let heat = ui.ctx().animate_bool_with_time(Id::unique("drop-heat"), hovering, dur(0.18));
        // Concentric with the window: outer radius minus the 29 px inset, kept visible.
        let zone_r = 10.0;
        let zone_bg = mix(col::bg(), col::accent(), 0.07 * heat);
        if heat > 0.0 {
            p.rect_filled(zone, zone_r as u8, col::accent().gamma_multiply(0.07 * heat));
        }
        let border = lerp_color(mix(col::bg(), col::text(), 0.18), col::accent(), heat);
        let offset = if hovering && animate() { (time * 24.0) as f32 % 10.0 } else { 0.0 };
        p.extend(Shape::dashed_line_with_offset(&rounded_path(zone, zone_r), Stroke::new(1.5 + heat, border), &[6.0], &[4.0], offset));
        if hovering && animate() {
            ui.ctx().request_repaint();
        }

        if let Screen::Loading(_, status) = &self.screen {
            spinner(&p, pos(o, 380.0, 150.0), 16.0, time, col::accent());
            txt(&p, pos(o, 380.0, 200.0), Align2::CENTER_CENTER, "Reading package…", semibold(20.0), col::text(), zone_bg);
            txt(&p, pos(o, 380.0, 236.0), Align2::CENTER_CENTER, "Detecting the format, checking the checksum, finding the app", regular(14.5), col::text2(), zone_bg);
            txt(&p, pos(o, 380.0, 262.0), Align2::CENTER_CENTER, status, mono(12.0), col::text3(), zone_bg);
            ui.ctx().request_repaint();
            return;
        }
        let bounce = if hovering && animate() { -5.0 * ((time * 7.0).sin().abs() as f32) } else { 0.0 };
        cube(&p, pos(o, 380.0, 132.0 + bounce), 22.0 * (1.0 + 0.12 * heat), col::accent(), 2.6);
        let title = if hovering { "Release to unbox it" } else { "Drop a package here" };
        txt(&p, pos(o, 380.0, 190.0), Align2::CENTER_CENTER, title, semibold(21.0), col::text(), zone_bg);
        match &self.notice {
            Some((msg, is_err)) => {
                let color = if *is_err { col::red() } else { col::text2() };
                wrapped(&p, pos(o, 380.0, 240.0), Align2::CENTER_CENTER, msg, regular(14.5), color, zone_bg, 560.0, true);
            }
            None => {
                for (i, line) in ["Unbox detects the format, checks the file and shows you", "exactly where the app will go."].iter().enumerate() {
                    txt(&p, pos(o, 380.0, 229.0 + 22.0 * i as f32), Align2::CENTER_CENTER, *line, regular(14.5), col::text2(), zone_bg);
                }
            }
        }
        let chips = [".AppImage", ".deb", ".tar.gz"];
        let widths: Vec<f32> = chips.iter().map(|c| text_width(&p, c, mono(12.5)) + 26.0).collect();
        let total = widths.iter().sum::<f32>() + 8.0 * (chips.len() - 1) as f32;
        let mut x = cx - total / 2.0;
        for (c, w) in chips.iter().zip(widths) {
            let r = Rect::from_min_size(Pos2::new(x, o.y + 281.0), vec2(w, 30.0));
            p.rect(r, 7, col::chip(), Stroke::new(1.0, col::chip_border()), StrokeKind::Inside);
            txt(&p, r.center(), Align2::CENTER_CENTER, *c, mono(12.5), col::text(), col::chip());
            x += w + 8.0;
        }
        let b = Rect::from_center_size(pos(o, 380.0, 353.0), vec2(148.0, 36.0));
        if button(ui, b, "pick", "Choose file…", Btn::Light).clicked() {
            actions.push(Action::Pick);
        }
    }
}

// ---------------------------------------------------------------- 02 ready

fn ready(ui: &mut Ui, win: Rect, pkg: &Package, options_open: bool, age: f32, actions: &mut Vec<Action>) {
    let p = ui.painter().clone();
    let o = win.min;
    let ctx = ui.ctx().clone();
    let time = if animate() { ui.input(|i| i.time) } else { 0.0 };
    if animate() {
        ctx.request_repaint();
    }
    let update = pkg.update_label();
    let folder_name = folder_label();

    // The app pops in, then floats gently, inviting the drag.
    let pop = 0.75 + 0.25 * ease_out_back((age / 0.45).min(1.0));
    let float = 3.0 * (time * 2.0).sin() as f32;
    let home_tile = Rect::from_center_size(pos(o, 147.0, 160.0), Vec2::splat(120.0));
    let tile = home_tile.translate(vec2(0.0, float)).scale_from_center(pop);
    let target = Rect::from_center_size(pos(o, 613.0, 160.0), Vec2::splat(148.0));

    let drag = ui.interact(home_tile, Id::unique("app-tile"), Sense::click_and_drag());
    drag.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Install {}", pkg.name)));
    let pointer = ctx.pointer_latest_pos();
    let dragging = drag.dragged();
    let over = dragging && pointer.is_some_and(|ptr| target.expand(12.0).contains(ptr));
    if drag.hovered() && !dragging {
        ctx.set_cursor_icon(CursorIcon::Grab);
    }
    if dragging {
        ctx.set_cursor_icon(CursorIcon::Grabbing);
    }
    if drag.drag_stopped() && age > 0.3 && pointer.is_some_and(|ptr| target.expand(12.0).contains(ptr)) {
        actions.push(Action::Install);
    }

    app_tile(ui, &p, tile, pkg.icon.as_ref(), if dragging { 0.35 } else { 1.0 });
    focus_ring(&p, &drag, tile, 26);
    txt(&p, pos(o, 147.0, 248.0), Align2::CENTER_CENTER, &pkg.name, semibold(15.0), col::text(), col::bg());
    if let Some(u) = &update {
        txt(&p, pos(o, 147.0, 270.0), Align2::CENTER_CENTER, ellipsize(u, 34), mono(11.5), col::accent(), col::bg());
    }

    // Dashes flow toward the folder; faster and in the accent color while dragging.
    let arrow = Stroke::new(2.0, if dragging { col::accent() } else { mix(col::bg(), col::text(), 0.3) });
    let speed = if dragging { 40.0 } else { 14.0 };
    let offset = 10.0 - (time * speed) as f32 % 10.0;
    p.extend(Shape::dashed_line_with_offset(&[pos(o, 275.0, 160.0), pos(o, 452.0, 160.0)], arrow, &[4.0], &[6.0], offset));
    let nudge = 3.0 * ((time * 3.0).sin() as f32).max(0.0);
    p.line(vec![pos(o, 459.0 + nudge, 150.0), pos(o, 470.0 + nudge, 160.0), pos(o, 459.0 + nudge, 170.0)], arrow);

    let folder_click = ui.interact(target, Id::unique("folder"), Sense::click());
    folder_click.widget_info(|| WidgetInfo::labeled(Role::Button, true, format!("Install into {folder_name}")));
    let hot = over || (folder_click.hovered() && !dragging);
    let heat = ctx.animate_bool_with_time(Id::unique("folder-heat"), hot, dur(0.15));
    let target = target.scale_from_center(1.0 + 0.06 * heat);
    p.rect(
        target,
        22,
        lerp_color(mix(col::bg(), col::text(), 0.02), mix(col::bg(), col::text(), 0.07), heat),
        Stroke::new(1.0 + heat, lerp_color(col::border(), col::accent(), heat)),
        StrokeKind::Inside,
    );
    if folder_click.hovered() && !dragging {
        ctx.set_cursor_icon(CursorIcon::PointingHand);
    }
    focus_ring(&p, &folder_click, target, 22);
    let f = target.shrink2(vec2(18.0, 26.0));
    folder_back(&p, f);
    folder_front(&p, f, true);
    txt(&p, pos(o, 613.0, 248.0), Align2::CENTER_CENTER, &folder_name, semibold(15.0), col::text(), col::bg());
    if folder_click.clicked() && age > 0.3 {
        actions.push(Action::Install);
    }

    let verb = if update.is_some() { " to update it (or press Enter)." } else { " to install it (or press Enter)." };
    rich(
        &p,
        pos(o, 380.0, 304.0),
        Align2::CENTER_CENTER,
        &[
            ("Drag ", regular(13.5), col::text2()),
            (&pkg.name, semibold(13.5), col::text()),
            (" to ", regular(13.5), col::text2()),
            (&folder_name, semibold(13.5), col::text()),
            (verb, regular(13.5), col::text2()),
        ],
        col::bg(),
    );

    // Footer
    p.hline(win.x_range().shrink(1.0), o.y + 338.0, Stroke::new(1.0, col::sep()));
    let cy = o.y + 369.0;
    let mut x = o.x + 20.0;
    let mut info = vec![pkg.format.label().trim_start_matches('.').to_owned(), human_size(pkg.size)];
    if let Some(a) = &pkg.arch {
        info.push(a.clone());
    }
    x += chip(&p, Pos2::new(x, cy), &info.join(" · "), mono(12.0), col::text(), col::chip(), col::chip_border()) + 8.0;
    if pkg.arch_mismatch() {
        let t = format!("Built for {}, this PC is {}", pkg.arch.as_deref().unwrap_or("?"), std::env::consts::ARCH);
        x += chip(&p, Pos2::new(x, cy), &t, regular(12.5), col::red(), col::red_bg(), col::red_border()) + 8.0;
    } else {
        let w = chip(&p, Pos2::new(x, cy), "     Integrity checked", regular(12.5), col::green(), col::green_bg(), col::green_border());
        check(&p, Pos2::new(x + 15.0, cy), 0.9, col::green());
        x += w + 8.0;
    }
    let dest = match pkg.format {
        Format::Deb => "Asks for your password · apt".to_owned(),
        _ => format!("No sudo · {}", tilde(&install::apps_dir())),
    };
    chip(&p, Pos2::new(x, cy), &dest, regular(12.5), col::text2(), col::chip(), col::chip_border());

    let opt = Rect::from_center_size(Pos2::new(o.x + 708.0, cy), vec2(76.0, 26.0));
    if button(ui, opt, "options", "Details…", Btn::Link).clicked() {
        actions.push(Action::ToggleOptions);
    }
    if options_open {
        details_popover(ui, win, pkg, opt, actions);
    }

    // Installing needs a deliberate press: not a key repeat, not input that arrived with the
    // window (X11 replays held keys on focus), not something typed before this screen appeared.
    let enter = ctx.input(|i| {
        i.focused && i.events.iter().any(|e| matches!(e, egui::Event::Key { key: Key::Enter, pressed: true, repeat: false, .. }))
    });
    if enter && age > 0.6 && !options_open {
        actions.push(Action::Install);
    }
    if ctx.input(|i| i.key_pressed(Key::Escape)) {
        actions.push(if options_open { Action::ToggleOptions } else { Action::Home });
    }

    if dragging {
        if let (Some(ptr), Some(origin)) = (pointer, ctx.input(|i| i.pointer.press_origin())) {
            let shrink = ctx.animate_bool_with_time(Id::unique("ghost-over"), over, dur(0.15));
            let ghost = home_tile.translate(ptr - origin).scale_from_center(0.9 - 0.25 * shrink);
            let fg = ctx.layer_painter(LayerId::new(Order::Foreground, Id::unique("ghost")));
            app_tile(ui, &fg, ghost, pkg.icon.as_ref(), 0.95);
        }
    }
}

fn details_popover(ui: &mut Ui, win: Rect, pkg: &Package, anchor: Rect, actions: &mut Vec<Action>) {
    let o = win.min;
    let panel = Rect::from_min_max(pos(o, 330.0, 100.0), Pos2::new(o.x + 744.0, anchor.top() - 12.0));
    let fg = ui.ctx().layer_painter(LayerId::new(Order::Foreground, Id::unique("details")));
    let pbg = mix(col::bg(), col::text(), 0.03);
    fg.rect(panel, 10, pbg, Stroke::new(1.0, col::chip_border()), StrokeKind::Inside);
    let mut y = panel.top() + 16.0;
    let x = panel.left() + 16.0;
    let mut row = |label: &str, value: &str, mono_value: bool| {
        txt(&fg, Pos2::new(x, y), Align2::LEFT_TOP, label, semibold(11.0), col::text3(), pbg);
        y += 16.0;
        let font = if mono_value { mono(11.5) } else { regular(12.5) };
        let r = wrapped(&fg, Pos2::new(x, y), Align2::LEFT_TOP, value, font, col::text(), pbg, panel.width() - 32.0, false);
        y += r.height() + 9.0;
    };
    row("SHA-256", &pkg.sha256, true);
    match pkg.format {
        Format::Deb => row("Install", "System-wide with apt-get (asks for your password once).", false),
        _ => {
            row("Installs to", &tilde(&install::target_dir(pkg)), true);
            row("Menu entry", &tilde(&install::launcher_path(pkg)), true);
        }
    }
    if let (Some(e), Some(root)) = (&pkg.exec, &pkg.tree_root) {
        row("Executable", &e.strip_prefix(root).unwrap_or(e).display().to_string(), true);
    }
    if let Some(e) = &pkg.existing {
        let note = match (&e.origin, pkg.format) {
            (_, Format::Deb) => format!("apt replaces {}.", e.describe()),
            (Origin::Unbox(_), _) => "The previous version is swapped for this one; if anything fails, it comes back.".to_owned(),
            _ => format!("{} stays installed, but its menu entry will open this version.", capitalize(&e.describe())),
        };
        row("Update", &note, false);
    }
    let clicked_outside = ui.input(|i| i.pointer.primary_clicked())
        && ui.ctx().pointer_interact_pos().is_some_and(|p| !panel.contains(p) && !anchor.contains(p));
    if clicked_outside {
        actions.push(Action::ToggleOptions);
    }
}

// ---------------------------------------------------------------- 03 installing

fn installing(ui: &mut Ui, win: Rect, job: &Job, actions: &mut Vec<Action>) {
    let p = ui.painter().clone();
    let o = win.min;
    let (step, fraction, cancellable) = {
        let pr = job.progress.lock().unwrap();
        (pr.step, pr.fraction, pr.cancellable)
    };
    let n = job.steps.len() as f32;
    let target = ((step as f32 + fraction) / n).clamp(0.0, 1.0);
    // The bar glides to each new value instead of jumping.
    let progress = ui.ctx().animate_value_with_time(Id::unique("progress"), target, dur(0.35));
    let t = ui.input(|i| i.time);
    ui.ctx().request_repaint();

    // The app sinks into the folder as the install advances.
    let folder = Rect::from_min_max(pos(o, 57.0, 132.0), pos(o, 188.0, 238.0));
    folder_back(&p, folder);
    let bob = if animate() { 2.0 * (t * 2.0).sin() as f32 } else { 0.0 };
    let tile = Rect::from_center_size(pos(o, 122.0, 132.0 + 18.0 * progress + bob), Vec2::splat(66.0));
    app_tile(ui, &p, tile, job.icon.as_ref(), 1.0);
    folder_front(&p, folder, false);

    let user = job.format.is_user_install();
    let title = match (job.updated, user) {
        (true, _) => format!("Updating {}", job.name),
        (false, true) => format!("Moving {} to {}", job.name, folder_label()),
        (false, false) => format!("Installing {}", job.name),
    };
    txt(&p, pos(o, 242.0, 97.0), Align2::LEFT_CENTER, title, semibold(20.0), col::text(), col::bg());
    let elapsed = job.started.elapsed().as_secs_f32();
    let sub = if user && target > 0.08 && elapsed > 0.5 {
        let left = (elapsed * (1.0 - target) / target).ceil().max(1.0) as u32;
        if left == 1 { "About 1 second left".to_owned() } else { format!("About {left} seconds left") }
    } else if !user && step == 1 {
        "Waiting for your password and apt…".to_owned()
    } else {
        format!("Step {} of {}", step + 1, job.steps.len())
    };
    txt(&p, pos(o, 242.0, 121.0), Align2::LEFT_CENTER, sub, regular(13.5), col::text2(), col::bg());

    let bar = Rect::from_min_max(pos(o, 242.0, 147.0), pos(o, 712.0, 153.0));
    p.rect_filled(bar, 3, mix(col::bg(), col::text(), 0.1));
    let fill = Rect::from_min_size(bar.min, vec2(bar.width() * progress, bar.height()));
    p.rect_filled(fill, 3, col::accent());
    // A highlight sweeps along the filled part.
    if fill.width() > 30.0 && animate() {
        let x = fill.left() + ((t * 0.9).fract() as f32) * (fill.width() + 60.0) - 30.0;
        let sheen = Rect::from_min_max(Pos2::new((x - 30.0).max(fill.left()), fill.top()), Pos2::new((x + 30.0).min(fill.right()), fill.bottom()));
        if sheen.width() > 0.0 {
            p.rect_filled(sheen, 3, Color32::from_white_alpha(40));
        }
    }

    for (i, s) in job.steps.iter().enumerate() {
        let y = o.y + 179.0 + 25.0 * i as f32;
        let ic = Pos2::new(o.x + 249.0, y);
        let finished = ui.ctx().animate_bool_with_time(Id::unique(("step-done", i)), i < step, dur(0.3));
        let color = if i < step {
            // Each check pops in with a small overshoot.
            check(&p, ic, 0.4 + 0.6 * ease_out_back(finished), col::green());
            col::text2()
        } else if i == step {
            spinner(&p, ic, 6.0, t, col::accent());
            col::text()
        } else {
            p.circle_stroke(ic, 6.0, Stroke::new(1.5, mix(col::bg(), col::text(), 0.3)));
            col::text3()
        };
        let mut parts = vec![(s.label.as_str(), regular(14.0), color)];
        if let Some(m) = &s.mono {
            parts.push(("  ", regular(14.0), color));
            parts.push((m.as_str(), mono(12.5), if i <= step { col::text() } else { col::text3() }));
        }
        rich(&p, Pos2::new(o.x + 266.0, y), Align2::LEFT_CENTER, &parts, col::bg());
    }

    p.hline(win.x_range().shrink(1.0), o.y + 298.0, Stroke::new(1.0, col::sep()));
    let dir = tilde(&install::apps_dir());
    let footer: Vec<Run> = match job.format {
        Format::Deb => vec![
            ("With ", regular(12.5), col::text2()),
            (".deb", mono(12.0), col::text()),
            (", dependencies come from apt and your password is asked only for this step.", regular(12.5), col::text2()),
        ],
        Format::AppImage => vec![
            ("AppImages run as they are: nothing goes outside ", regular(12.5), col::text2()),
            (dir.as_str(), mono(12.0), col::text()),
            (" and the menu.", regular(12.5), col::text2()),
        ],
        Format::Tarball => vec![
            ("The ", regular(12.5), col::text2()),
            (".tar.gz", mono(12.0), col::text()),
            (" is extracted into ", regular(12.5), col::text2()),
            (dir.as_str(), mono(12.0), col::text()),
            (", no sudo.", regular(12.5), col::text2()),
        ],
    };
    rich(&p, pos(o, 20.0, 330.0), Align2::LEFT_CENTER, &footer, col::bg());

    let cancelling = job.cancel.load(Ordering::Relaxed);
    let b = Rect::from_min_max(pos(o, 654.0, 313.0), pos(o, 740.0, 347.0));
    let enabled = cancellable && !cancelling;
    let label = if cancelling { "Cancelling…" } else { "Cancel" };
    let b = if cancelling { b.with_min_x(b.min.x - 24.0) } else { b };
    if button(ui, b, "cancel", label, if enabled { Btn::Dark } else { Btn::Disabled }).clicked() && enabled {
        actions.push(Action::Cancel);
    }
    if enabled && ui.input(|i| i.key_pressed(Key::Escape)) {
        actions.push(Action::Cancel);
    }
}

// ---------------------------------------------------------------- 04 done

fn done(ui: &mut Ui, win: Rect, d: &Done, age: f32, actions: &mut Vec<Action>) {
    let p = ui.painter().clone();
    let o = win.min;
    let inst = &d.inst;
    if age < 1.2 {
        ui.ctx().request_repaint();
    }
    let center = pos(o, 280.0, 129.0);
    // A ring ripples out as the icon lands.
    let ring = (age / 0.7).min(1.0);
    if ring < 1.0 {
        let r = 45.0 + 50.0 * ease_out(ring);
        p.circle_stroke(center, r, Stroke::new(2.0, col::accent().gamma_multiply(0.6 * (1.0 - ring))));
    }
    let tile = Rect::from_center_size(center, Vec2::splat(90.0 * (0.6 + 0.4 * ease_out_back((age / 0.5).min(1.0)))));
    app_tile(ui, &p, tile, inst.icon.as_ref(), 1.0);
    let b = ease_out_back(((age - 0.3) / 0.35).clamp(0.0, 1.0));
    if b > 0.0 {
        let badge = pos(o, 316.0, 164.0);
        p.circle_filled(badge, 16.5 * b, col::bg());
        p.circle_filled(badge, 14.0 * b, Color32::from_rgb(0x22, 0xc5, 0x5e));
        check(&p, badge, b, Color32::from_rgb(0x05, 0x2e, 0x16));
    }

    let user = inst.format.is_user_install();
    let title = match (inst.updated, user) {
        (true, _) => format!("{} was updated", inst.name),
        (false, true) => format!("{} is in {}", inst.name, folder_label()),
        (false, false) => format!("{} was installed", inst.name),
    };
    txt(&p, pos(o, 280.0, 207.0), Align2::CENTER_CENTER, title, semibold(20.0), col::text(), col::bg());
    let mut sub = Vec::new();
    if let Some(v) = &inst.version {
        sub.push(format!("Version {v}"));
    }
    sub.push(match (&inst.launcher, inst.updated) {
        (Some(_), true) => "the menu entry opens the new version".into(),
        (Some(_), false) => format!("added to the {} menu", desktop_name()),
        (None, _) => "the package has no menu entry".into(),
    });
    txt(&p, pos(o, 280.0, 241.0), Align2::CENTER_CENTER, sub.join(" · "), regular(14.0), col::text2(), col::bg());

    // Trash checkbox
    let file = d.source.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    let file = ellipsize(&file, 42);
    let parts = [("Move ", regular(13.5), col::text()), (file.as_str(), mono(12.0), col::text()), (" to the Trash", regular(13.5), col::text())];
    let text_w = text::measure(ui.ctx(), &parts, None).x;
    let total = 16.0 + 9.0 + text_w;
    let left = o.x + 280.0 - total / 2.0;
    let row = Rect::from_min_size(Pos2::new(left - 4.0, o.y + 267.0), vec2(total + 8.0, 24.0));
    let resp = ui.interact(row, Id::unique("trash"), Sense::click());
    resp.widget_info(|| WidgetInfo::selected(Role::CheckBox, true, d.trash, format!("Move {file} to the Trash")));
    focus_ring(&p, &resp, row, 6);
    let bx = Rect::from_min_size(Pos2::new(left, o.y + 271.0), Vec2::splat(16.0));
    if d.trash {
        p.rect_filled(bx, 4, col::accent());
        check(&p, bx.center(), 0.85, Color32::from_rgb(0x1a, 0x0d, 0x00));
    } else {
        p.rect(bx, 4, Color32::TRANSPARENT, Stroke::new(1.5, mix(col::bg(), col::text(), 0.35)), StrokeKind::Inside);
    }
    rich(&p, Pos2::new(left + 25.0, bx.center().y), Align2::LEFT_CENTER, &parts, col::bg());
    if resp.clicked() {
        actions.push(Action::ToggleTrash);
    }

    let lb = Rect::from_min_max(pos(o, 40.0, 313.0), pos(o, 276.0, 351.0));
    let rb = Rect::from_min_max(pos(o, 286.0, 313.0), pos(o, 520.0, 351.0));
    if inst.location.is_some() {
        if button(ui, lb, "show", "Show in folder", Btn::Dark).clicked() {
            actions.push(Action::ShowFolder);
        }
    } else if button(ui, lb, "another", "Install another", Btn::Dark).clicked() {
        actions.push(Action::Home);
    }
    if inst.launcher.is_some() {
        if button(ui, rb, "launch", &format!("Open {}", inst.name), Btn::Accent).clicked() {
            actions.push(Action::Launch);
        }
    } else if button(ui, rb, "finish", "Done", Btn::Accent).clicked() {
        actions.push(Action::Close);
    }
    if ui.input(|i| i.key_pressed(Key::Escape)) {
        actions.push(Action::Home);
    }
}

// ---------------------------------------------------------------- settings

impl App {
    fn settings(&self, ui: &mut Ui, win: Rect, actions: &mut Vec<Action>) {
        let p = ui.painter().clone();
        let o = win.min;
        let cfg = &self.cfg;
        let left = o.x + 32.0;
        let right = o.x + 728.0;
        let mut y = o.y + 64.0;

        let mut row = |ui: &mut Ui, id: &str, title: &str, detail: &str, detail_mono: bool| -> Rect {
            let r = Rect::from_min_max(Pos2::new(left - 10.0, y), Pos2::new(right + 10.0, y + 54.0));
            txt(&p, Pos2::new(left, y + 18.0), Align2::LEFT_CENTER, title, regular(14.5), col::text(), col::bg());
            let font = if detail_mono { mono(11.5) } else { regular(12.5) };
            txt(&p, Pos2::new(left, y + 37.0), Align2::LEFT_CENTER, detail, font, col::text3(), col::bg());
            p.hline(Rect::from_x_y_ranges(left..=right, 0.0..=0.0).x_range(), y + 54.0, Stroke::new(1.0, col::sep()));
            let _ = (ui, id);
            y += 54.0;
            r
        };

        let r = row(ui, "dir", "Install folder", &tilde(&cfg.install_dir), true);
        let b = Rect::from_min_size(Pos2::new(right - 96.0, r.center().y - 14.0), vec2(96.0, 28.0));
        if button(ui, b, "pick-dir", "Change…", Btn::Dark).clicked() {
            actions.push(Action::PickInstallDir);
        }

        let toggles: [(&str, &str, bool, fn(bool) -> Action); 5] = [
            ("Move the package to the Trash", "Checked by default on the final screen", cfg.trash_package, |b| Action::Set(Setting::TrashPackage(b))),
            ("Keep running in the panel", "Closing the window leaves Unbox in the tray", cfg.close_to_tray, |b| Action::Set(Setting::CloseToTray(b))),
            ("Start with the session", "Unbox waits in the panel after you log in", self.autostart, Action::Autostart),
            ("Animations", "Floating icons, marching arrows, pops", cfg.animations, |b| Action::Set(Setting::Animations(b))),
            ("Window buttons on the right", "Off puts them on the left, macOS style", cfg.buttons_right, |b| Action::Set(Setting::ButtonsRight(b))),
        ];
        for (i, (title, detail, on, make)) in toggles.into_iter().enumerate() {
            let r = row(ui, title, title, detail, false);
            let hit = ui.interact(r, Id::unique(("setting", i)), Sense::click());
            hit.widget_info(|| WidgetInfo::selected(Role::Switch, true, on, title));
            if hit.hovered() {
                p.rect_filled(r.shrink2(vec2(0.0, 2.0)), 8, Color32::from_white_alpha(4));
                ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
            }
            focus_ring(&p, &hit, r, 8);
            toggle(ui, &p, Pos2::new(right - 18.0, r.center().y), on, i);
            if hit.clicked() {
                actions.push(make(!on));
            }
        }

        if let Some(problem) = self.cfg_problems.first() {
            y += 8.0;
            wrapped(&p, Pos2::new(left, y), Align2::LEFT_TOP, &format!("unbox.toml: {problem}"), regular(12.5), col::red(), col::bg(), right - left, false);
        }

        // Footer: everything else lives in the file.
        let fy = win.bottom() - 62.0;
        p.hline(win.x_range().shrink(1.0), fy, Stroke::new(1.0, col::sep()));
        let path = tilde(&config::path());
        rich(
            &p,
            Pos2::new(left - 12.0, fy + 31.0),
            Align2::LEFT_CENTER,
            &[("Colors and fonts: ", regular(12.5), col::text2()), (path.as_str(), mono(12.0), col::text())],
            col::bg(),
        );
        let done = Rect::from_min_size(Pos2::new(o.x + 740.0 - 84.0, fy + 14.0), vec2(84.0, 34.0));
        let edit = Rect::from_min_size(Pos2::new(done.left() - 8.0 - 96.0, fy + 14.0), vec2(96.0, 34.0));
        if button(ui, edit, "edit-config", "Edit file", Btn::Dark).clicked() {
            actions.push(Action::EditConfig);
        }
        if button(ui, done, "settings-done", "Done", Btn::Light).clicked() || ui.input(|i| i.key_pressed(Key::Escape)) {
            actions.push(Action::Home);
        }
    }
}

// ---------------------------------------------------------------- installed apps

fn apps_screen(ui: &mut Ui, win: Rect, v: &AppsView, actions: &mut Vec<Action>) {
    let p = ui.painter().clone();
    let o = win.min;
    let (left, right) = (o.x + 32.0, o.x + 728.0);
    let list_rect = Rect::from_min_max(Pos2::new(o.x, o.y + TITLE_H + 6.0), Pos2::new(win.right(), win.bottom() - 70.0));

    if v.list.is_empty() {
        let c = list_rect.center();
        cube(&p, c - vec2(0.0, 38.0), 18.0, col::text3(), 2.0);
        txt(&p, c + vec2(0.0, 6.0), Align2::CENTER_CENTER, "Nothing installed with Unbox yet", semibold(16.0), col::text(), col::bg());
        txt(&p, c + vec2(0.0, 30.0), Align2::CENTER_CENTER, "Apps you install show up here, ready to remove.", regular(13.5), col::text2(), col::bg());
    } else {
        let row_h = 62.0;
        ui.scope_builder(egui::UiBuilder::new().max_rect(list_rect), |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
                let (area, _) = ui.allocate_exact_size(vec2(list_rect.width(), row_h * v.list.len() as f32), Sense::hover());
                let p = ui.painter().clone();
                for (i, app) in v.list.iter().enumerate() {
                    let key = app.key();
                    let row = Rect::from_min_size(Pos2::new(area.left(), area.top() + row_h * i as f32), vec2(area.width(), row_h));
                    let cy = row.center().y;
                    if i > 0 {
                        p.hline(left..=right, row.top(), Stroke::new(1.0, col::sep()));
                    }
                    app_tile(ui, &p, Rect::from_center_size(Pos2::new(left + 20.0, cy), Vec2::splat(40.0)), app.icon.as_ref(), 1.0);
                    txt(&p, Pos2::new(left + 54.0, cy - 9.0), Align2::LEFT_CENTER, &app.name, semibold(14.5), col::text(), col::bg());
                    let place = match &app.kind {
                        apps::Kind::User { location, .. } => tilde(location),
                        apps::Kind::Deb { package } => format!("system package {package}"),
                    };
                    let mut detail = vec![app.format.trim_start_matches('.').to_owned()];
                    if let Some(ver) = &app.version {
                        detail.insert(0, ver.clone());
                    }
                    detail.push(place);
                    txt(&p, Pos2::new(left + 54.0, cy + 11.0), Align2::LEFT_CENTER, ellipsize(&detail.join(" · "), 70), regular(12.5), col::text3(), col::bg());

                    let busy = v.busy.as_ref().is_some_and(|(k, _)| *k == key);
                    if busy {
                        spinner(&p, Pos2::new(right - 80.0, cy), 7.0, ui.input(|i| i.time), col::accent());
                        txt(&p, Pos2::new(right - 64.0, cy), Align2::LEFT_CENTER, "Removing…", regular(13.0), col::text2(), col::bg());
                        ui.ctx().request_repaint();
                    } else if v.confirm.as_deref() == Some(key.as_str()) {
                        let label = if matches!(app.kind, apps::Kind::Deb { .. }) { "Remove" } else { "Move to Trash" };
                        let ok = Rect::from_min_size(Pos2::new(right - 120.0, cy - 15.0), vec2(120.0, 30.0));
                        let cancel = Rect::from_min_size(Pos2::new(ok.left() - 80.0, cy - 15.0), vec2(74.0, 30.0));
                        if button(ui, cancel, &format!("cancel-{key}"), "Cancel", Btn::Link).clicked() {
                            actions.push(Action::CancelUninstall);
                        }
                        if button(ui, ok, &format!("ok-{key}"), label, Btn::Danger).clicked() {
                            actions.push(Action::Uninstall(key.clone()));
                        }
                    } else {
                        let b = Rect::from_min_size(Pos2::new(right - 96.0, cy - 15.0), vec2(96.0, 30.0));
                        let kind = if v.busy.is_some() { Btn::Disabled } else { Btn::Dark };
                        if button(ui, b, &format!("rm-{key}"), "Uninstall", kind).clicked() && v.busy.is_none() {
                            actions.push(Action::AskUninstall(key.clone()));
                        }
                    }
                }
            });
        });
    }

    // Footer: what uninstalling means, or the last result.
    let fy = win.bottom() - 62.0;
    p.hline(win.x_range().shrink(1.0), fy, Stroke::new(1.0, col::sep()));
    let (msg, color) = match &v.note {
        Some((m, true)) => (m.clone(), col::red()),
        Some((m, false)) => (m.clone(), col::green()),
        None => ("AppImages and tarballs go to the Trash; .deb packages are removed with apt.".to_owned(), col::text2()),
    };
    wrapped(&p, Pos2::new(left - 12.0, fy + 31.0), Align2::LEFT_CENTER, &msg, regular(12.5), color, col::bg(), 560.0, false);
    let done = Rect::from_min_size(Pos2::new(o.x + 740.0 - 84.0, fy + 14.0), vec2(84.0, 34.0));
    if button(ui, done, "apps-done", "Done", Btn::Light).clicked() {
        actions.push(Action::Home);
    }
    if ui.input(|i| i.key_pressed(Key::Escape)) {
        actions.push(if v.confirm.is_some() { Action::CancelUninstall } else { Action::Home });
    }
}

// ---------------------------------------------------------------- drawing helpers

fn pos(o: Pos2, x: f32, y: f32) -> Pos2 {
    Pos2::new(o.x + x, o.y + y)
}

/// One line of text in one font, over `bg` (needed for subpixel antialiasing).
fn txt(p: &Painter, at: Pos2, anchor: Align2, s: impl AsRef<str>, font: Font, color: Color32, bg: Color32) -> Rect {
    text::paint(p, at, anchor, &[(s.as_ref(), font, color)], bg, None, false)
}

/// Mixed fonts and colors on one line.
fn rich(p: &Painter, at: Pos2, anchor: Align2, parts: &[Run], bg: Color32) -> Rect {
    text::paint(p, at, anchor, parts, bg, None, false)
}

/// Text wrapped to `width` points.
#[allow(clippy::too_many_arguments)]
fn wrapped(p: &Painter, at: Pos2, anchor: Align2, s: &str, font: Font, color: Color32, bg: Color32, width: f32, center: bool) -> Rect {
    text::paint(p, at, anchor, &[(s, font, color)], bg, Some(width), center)
}

fn text_width(p: &Painter, s: &str, font: Font) -> f32 {
    text::measure(p.ctx(), &[(s, font, Color32::WHITE)], None).x
}

/// Pill with text; `left_center` is its left edge. Returns its width.
fn chip(p: &Painter, left_center: Pos2, text: &str, font: Font, fg: Color32, bg: Color32, border: Color32) -> f32 {
    let w = text_width(p, text, font) + 22.0;
    let r = Rect::from_min_size(left_center - vec2(0.0, 13.0), vec2(w, 26.0));
    p.rect(r, 13, bg, Stroke::new(1.0, border), StrokeKind::Inside);
    txt(p, Pos2::new(r.left() + 11.0, r.center().y), Align2::LEFT_CENTER, text, font, fg, bg);
    w
}

#[derive(Clone, Copy)]
enum Btn {
    Light,
    Dark,
    Accent,
    Link,
    Disabled,
    Danger,
}

fn button(ui: &mut Ui, rect: Rect, id: &str, label: &str, kind: Btn) -> Response {
    let resp = ui.interact(rect, Id::unique(("btn", id)), Sense::click());
    resp.widget_info(|| WidgetInfo::labeled(Role::Button, !matches!(kind, Btn::Disabled), label));
    let h = resp.hovered() && !matches!(kind, Btn::Disabled);
    let (fill, fg, stroke) = match kind {
        Btn::Light => (if h { Color32::WHITE } else { Color32::from_rgb(0xec, 0xec, 0xee) }, Color32::from_rgb(0x12, 0x12, 0x14), Stroke::NONE),
        Btn::Dark => (
            mix(col::bg(), col::text(), if h { 0.09 } else { 0.05 }),
            col::text(),
            Stroke::new(1.0, col::chip_border()),
        ),
        Btn::Accent => (
            if h { mix(col::accent(), Color32::WHITE, 0.12) } else { col::accent() },
            if luminance(col::accent()) > 0.45 { Color32::from_rgb(0x1a, 0x0d, 0x00) } else { Color32::WHITE },
            Stroke::NONE,
        ),
        Btn::Link => (if h { Color32::from_white_alpha(8) } else { Color32::TRANSPARENT }, if h { col::text() } else { col::text2() }, Stroke::NONE),
        Btn::Disabled => (mix(col::bg(), col::text(), 0.03), col::text3(), Stroke::new(1.0, col::sep())),
        Btn::Danger => (if h { mix(col::red(), Color32::WHITE, 0.12) } else { col::red() }, Color32::from_rgb(0x2a, 0x08, 0x08), Stroke::NONE),
    };
    let p = ui.painter();
    p.rect(rect, 8, fill, stroke, StrokeKind::Inside);
    let font = if matches!(kind, Btn::Link) { regular(13.0) } else { semibold(13.5) };
    txt(p, rect.center(), Align2::CENTER_CENTER, label, font, fg, text::over(fill, col::bg()));
    focus_ring(p, &resp, rect, 8);
    if h {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }
    resp
}

/// iOS/macOS-style switch; the knob slides.
fn toggle(ui: &Ui, p: &Painter, right_center: Pos2, on: bool, id: usize) {
    let k = ui.ctx().animate_bool_with_time(Id::unique(("switch", id)), on, dur(0.16));
    let track = Rect::from_center_size(right_center, vec2(36.0, 22.0));
    p.rect_filled(track, 11, lerp_color(mix(col::bg(), col::text(), 0.18), col::accent(), k));
    let knob = Pos2::new(track.left() + 11.0 + 14.0 * k, track.center().y);
    p.circle_filled(knob, 9.0, Color32::WHITE);
}

fn focus_ring(p: &Painter, resp: &Response, rect: Rect, radius: u8) {
    if resp.has_focus() {
        p.rect_stroke(rect.expand(2.0), radius + 2, Stroke::new(2.0, col::accent().gamma_multiply(0.8)), StrokeKind::Outside);
    }
}

fn app_tile(ui: &Ui, p: &Painter, r: Rect, icon: Option<&PathBuf>, alpha: f32) {
    // macOS app icons: a squircle-ish rounded square, radius ≈ 22% of the side.
    let radius = (r.width() * 0.22) as u8;
    p.rect(r, radius, col::tile().gamma_multiply(alpha), Stroke::new(1.0, col::border().gamma_multiply(alpha)), StrokeKind::Inside);
    match icon.filter(|i| i.exists()) {
        Some(path) => {
            let img = egui::Image::new(format!("file://{}", path.display()));
            let inner = r.shrink(r.width() * 0.15);
            if let Ok(egui::load::TexturePoll::Ready { texture }) = img.load_for_size(ui.ctx(), inner.size()) {
                let scale = (inner.width() / texture.size.x).min(inner.height() / texture.size.y);
                let dst = Rect::from_center_size(inner.center(), texture.size * scale);
                p.image(texture.id, dst, Rect::from_min_max(Pos2::ZERO, Pos2::new(1.0, 1.0)), Color32::WHITE.gamma_multiply(alpha));
            } else {
                ui.ctx().request_repaint();
            }
        }
        None => cube(p, r.center(), r.width() * 0.22, col::accent().gamma_multiply(alpha), (r.width() / 40.0).max(1.8)),
    }
}

/// Isometric box outline (the "package" glyph).
fn cube(p: &Painter, c: Pos2, s: f32, color: Color32, width: f32) {
    let h = s * 0.866;
    let top = c + vec2(0.0, -s);
    let ur = c + vec2(h, -s * 0.5);
    let lr = c + vec2(h, s * 0.5);
    let bottom = c + vec2(0.0, s);
    let ll = c + vec2(-h, s * 0.5);
    let ul = c + vec2(-h, -s * 0.5);
    let stroke = Stroke::new(width, color);
    p.add(Shape::closed_line(vec![top, ur, lr, bottom, ll, ul], stroke));
    p.line(vec![ul, c, ur], stroke);
    p.line_segment([c, bottom], stroke);
}

fn gear_icon(p: &Painter, c: Pos2, color: Color32) {
    let stroke = Stroke::new(1.6, color);
    for i in 0..8 {
        let a = i as f32 * std::f32::consts::TAU / 8.0;
        let d = vec2(a.cos(), a.sin());
        p.line_segment([c + d * 5.2, c + d * 7.6], Stroke::new(2.4, color));
    }
    p.circle_stroke(c, 5.2, stroke);
    p.circle_stroke(c, 2.0, stroke);
}

fn folder_back(p: &Painter, r: Rect) {
    p.rect_filled(Rect::from_min_size(r.min, vec2(r.width() * 0.42, 22.0)), 6, col::FOLDER_BACK);
    p.rect_filled(Rect::from_min_max(r.min + vec2(0.0, 9.0), r.max), 9, col::FOLDER_BACK);
}

fn folder_front(p: &Painter, r: Rect, with_apps: bool) {
    let front = Rect::from_min_max(r.min + vec2(0.0, r.height() * 0.24), r.max);
    p.rect_filled(front, 9, col::FOLDER_FRONT);
    p.rect_filled(Rect::from_min_size(front.min, vec2(front.width(), 5.0)), CornerRadius { nw: 9, ne: 9, sw: 0, se: 0 }, col::FOLDER_LIP);
    if with_apps {
        let colors = [Color32::from_rgb(0x6c, 0x70, 0x7d), Color32::from_rgb(0xe6, 0xe6, 0xea), Color32::from_rgb(0x6c, 0x70, 0x7d), col::accent()];
        let s = 13.0;
        let start = Pos2::new(front.right() - 2.0 * s - 22.0, front.center().y - s - 1.0);
        for (i, c) in colors.iter().enumerate() {
            let at = start + vec2((i % 2) as f32 * (s + 5.0), (i / 2) as f32 * (s + 5.0));
            p.rect_filled(Rect::from_min_size(at, Vec2::splat(s)), 3, *c);
        }
    }
}

fn check(p: &Painter, c: Pos2, scale: f32, color: Color32) {
    let pts = [c + vec2(-4.5, 0.2) * scale, c + vec2(-1.4, 3.3) * scale, c + vec2(4.6, -3.4) * scale];
    p.line(pts.to_vec(), Stroke::new(2.0 * scale.max(0.9), color));
}

fn spinner(p: &Painter, c: Pos2, r: f32, t: f64, color: Color32) {
    p.circle_stroke(c, r, Stroke::new(1.6, color.gamma_multiply(0.18)));
    let start = (t * 5.0) as f32;
    let pts: Vec<Pos2> = (0..=24)
        .map(|i| {
            let a = start + i as f32 / 24.0 * 4.2;
            c + vec2(a.cos(), a.sin()) * r
        })
        .collect();
    p.line(pts, Stroke::new(1.8, color));
}

fn ease_out(x: f32) -> f32 {
    1.0 - (1.0 - x).powi(3)
}

/// Overshoots slightly past 1 before settling: a "pop".
fn ease_out_back(x: f32) -> f32 {
    let (c1, c3) = (1.70158, 2.70158);
    1.0 + c3 * (x - 1.0).powi(3) + c1 * (x - 1.0).powi(2)
}

fn lerp_color(a: Color32, b: Color32, t: f32) -> Color32 {
    let l = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t).round() as u8;
    Color32::from_rgb(l(a.r(), b.r()), l(a.g(), b.g()), l(a.b(), b.b()))
}

fn mix(a: Color32, b: Color32, t: f32) -> Color32 {
    lerp_color(a, b, t)
}

fn luminance(c: Color32) -> f32 {
    (0.2126 * c.r() as f32 + 0.7152 * c.g() as f32 + 0.0722 * c.b() as f32) / 255.0
}

fn rounded_path(r: Rect, rad: f32) -> Vec<Pos2> {
    let corners = [
        (r.right_top() + vec2(-rad, rad), -90.0f32),
        (r.right_bottom() + vec2(-rad, -rad), 0.0),
        (r.left_bottom() + vec2(rad, -rad), 90.0),
        (r.left_top() + vec2(rad, rad), 180.0),
    ];
    let mut pts = Vec::new();
    for (c, start) in corners {
        for i in 0..=8 {
            let a = (start + 90.0 * i as f32 / 8.0).to_radians();
            pts.push(c + vec2(a.cos(), a.sin()) * rad);
        }
    }
    pts.push(pts[0]);
    pts
}

fn human_size(bytes: u64) -> String {
    let mb = bytes as f64 / 1_048_576.0;
    if mb >= 1024.0 {
        format!("{:.1} GB", mb / 1024.0)
    } else if mb >= 10.0 {
        format!("{mb:.0} MB")
    } else if mb >= 1.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{} KB", (bytes / 1024).max(1))
    }
}

fn ellipsize(s: &str, max: usize) -> String {
    let chars: Vec<char> = s.chars().collect();
    if chars.len() <= max {
        return s.to_owned();
    }
    let half = (max - 1) / 2;
    format!("{}…{}", chars[..half].iter().collect::<String>(), chars[chars.len() - half..].iter().collect::<String>())
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
}

/// The install folder's own name ("Applications", or whatever the user picked).
fn folder_label() -> String {
    install::apps_dir().file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| "Applications".into())
}

fn desktop_name() -> String {
    let d = std::env::var("XDG_CURRENT_DESKTOP").unwrap_or_default();
    let first = d.split(':').next().unwrap_or("").trim_start_matches("X-");
    if first.is_empty() { "system".into() } else { first.into() }
}
