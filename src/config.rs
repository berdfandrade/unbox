//! `~/.config/unbox/unbox.toml`, in the spirit of Alacritty: optional, commented, reloaded live.
//! The settings panel edits the same file with `toml_edit`, so user comments survive.

use std::path::PathBuf;
use std::sync::RwLock;
use std::time::SystemTime;

use eframe::egui::Color32;
use toml_edit::{value, DocumentMut};

use crate::install::{home, write_atomic};

#[derive(Clone)]
pub struct Config {
    pub install_dir: PathBuf,
    pub trash_package: bool,
    pub close_to_tray: bool,
    pub animations: bool,
    pub buttons_right: bool,
    pub font: String,
    pub mono_font: String,
    pub colors: Colors,
}

#[derive(Clone, Copy)]
pub struct Colors {
    pub accent: Color32,
    pub background: Color32,
    pub titlebar: Color32,
    pub border: Color32,
    pub text: Color32,
    pub text_dim: Color32,
    pub text_faint: Color32,
    pub success: Color32,
    pub error: Color32,
}

/// Written when the user first opens the file from the settings panel.
pub const TEMPLATE: &str = r##"# Unbox configuration. Every key is optional; changes apply as soon as you save.

[general]
# Where AppImages and tarballs are installed. `~` is your home folder.
install_dir = "~/Applications"
# Offer to move the package file to the Trash once it is installed.
trash_package_after_install = true
# Closing the window keeps Unbox in the panel, ready for the next package.
close_to_tray = true
# Floating icons, marching arrows, pops. Off keeps only what shows progress.
animations = true

[window]
# Window buttons: "right" (Linux) or "left" (macOS).
buttons = "right"

[font]
# Any fontconfig pattern, e.g. "Inter", "Ubuntu", "sans-serif".
family = "Inter"
mono = "JetBrains Mono"

[colors]
accent = "#ff7a1a"
background = "#141416"
titlebar = "#18181a"
border = "#2c2c30"
text = "#eeeeef"
text_dim = "#a3a3aa"
text_faint = "#808088"
success = "#4ade80"
error = "#f87171"
"##;

impl Default for Config {
    fn default() -> Self {
        parse(TEMPLATE).0
    }
}

static CURRENT: RwLock<Option<(Config, Option<SystemTime>)>> = RwLock::new(None);

pub fn path() -> PathBuf {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(".config"))
        .join("unbox/unbox.toml")
}

fn mtime() -> Option<SystemTime> {
    std::fs::metadata(path()).and_then(|m| m.modified()).ok()
}

/// The active configuration (loaded on first use).
pub fn get() -> Config {
    if let Some((c, _)) = CURRENT.read().unwrap().as_ref() {
        return c.clone();
    }
    reload().0
}

/// Re-read the file. Returns the config and any problems found in it.
pub fn reload() -> (Config, Vec<String>) {
    let stamp = mtime();
    let (cfg, problems) = match std::fs::read_to_string(path()) {
        Ok(text) => parse(&text),
        Err(_) => (parse(TEMPLATE).0, vec![]),
    };
    for p in &problems {
        eprintln!("unbox: {}: {p}", path().display());
    }
    *CURRENT.write().unwrap() = Some((cfg.clone(), stamp));
    (cfg, problems)
}

/// True (after reloading) when the file changed on disk since it was last read.
pub fn reload_if_changed() -> bool {
    let known = CURRENT.read().unwrap().as_ref().map(|(_, t)| *t);
    if known == Some(mtime()) {
        return false;
    }
    reload();
    true
}

/// Wake the UI when the file changes on disk, so edits apply live even while idle.
pub fn watch(ctx: eframe::egui::Context) {
    std::thread::spawn(move || {
        let mut last = mtime();
        loop {
            std::thread::sleep(std::time::Duration::from_secs(1));
            let now = mtime();
            if now != last {
                last = now;
                ctx.request_repaint();
            }
        }
    });
}

fn parse(text: &str) -> (Config, Vec<String>) {
    let mut problems = Vec::new();
    let doc: DocumentMut = match text.parse() {
        Ok(d) => d,
        Err(e) => {
            problems.push(format!("invalid TOML, using defaults: {e}"));
            TEMPLATE.parse().unwrap()
        }
    };
    let defaults: DocumentMut = TEMPLATE.parse().unwrap();
    let item = |table: &str, key: &str| doc.get(table).and_then(|t| t.get(key)).or_else(|| defaults[table].get(key));
    let boolean = |table: &str, key: &str, problems: &mut Vec<String>| match item(table, key).and_then(|i| i.as_bool()) {
        Some(b) => b,
        None => {
            problems.push(format!("[{table}] {key} should be true or false"));
            defaults[table][key].as_bool().unwrap()
        }
    };
    let string = |table: &str, key: &str| {
        item(table, key).and_then(|i| i.as_str()).unwrap_or_else(|| defaults[table][key].as_str().unwrap()).to_owned()
    };
    let color = |key: &str, problems: &mut Vec<String>| {
        let s = string("colors", key);
        parse_color(&s).unwrap_or_else(|| {
            problems.push(format!("[colors] {key} = \"{s}\" is not a #rrggbb color"));
            parse_color(defaults["colors"][key].as_str().unwrap()).unwrap()
        })
    };

    let cfg = Config {
        install_dir: expand(&string("general", "install_dir")),
        trash_package: boolean("general", "trash_package_after_install", &mut problems),
        close_to_tray: boolean("general", "close_to_tray", &mut problems),
        animations: boolean("general", "animations", &mut problems),
        buttons_right: string("window", "buttons") != "left",
        font: string("font", "family"),
        mono_font: string("font", "mono"),
        colors: Colors {
            accent: color("accent", &mut problems),
            background: color("background", &mut problems),
            titlebar: color("titlebar", &mut problems),
            border: color("border", &mut problems),
            text: color("text", &mut problems),
            text_dim: color("text_dim", &mut problems),
            text_faint: color("text_faint", &mut problems),
            success: color("success", &mut problems),
            error: color("error", &mut problems),
        },
    };
    (cfg, problems)
}

fn expand(p: &str) -> PathBuf {
    match p.strip_prefix("~/") {
        Some(rest) => home().join(rest),
        None if p == "~" => home(),
        None => PathBuf::from(p),
    }
}

/// `/home/me/x` -> `~/x`, for writing paths back to the file.
fn contract(p: &std::path::Path) -> String {
    match p.strip_prefix(home()) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

fn parse_color(s: &str) -> Option<Color32> {
    let hex = s.strip_prefix('#')?;
    if hex.len() != 6 {
        return None;
    }
    let n = u32::from_str_radix(hex, 16).ok()?;
    Some(Color32::from_rgb((n >> 16) as u8, (n >> 8) as u8, n as u8))
}

/// Make sure the file exists (from the commented template) and return its path.
pub fn ensure_file() -> Result<PathBuf, String> {
    let p = path();
    if !p.exists() {
        write_atomic(&p, TEMPLATE.as_bytes())?;
    }
    Ok(p)
}

pub enum Setting {
    InstallDir(PathBuf),
    TrashPackage(bool),
    CloseToTray(bool),
    Animations(bool),
    ButtonsRight(bool),
}

/// Change one key in the file, keeping everything else (comments included) as it was.
pub fn set(setting: Setting) -> Result<(), String> {
    let p = ensure_file()?;
    let text = std::fs::read_to_string(&p).map_err(|e| e.to_string())?;
    let mut doc: DocumentMut = text.parse().map_err(|e| format!("{} has a syntax error: {e}", p.display()))?;
    let (table, key, v) = match setting {
        Setting::InstallDir(d) => ("general", "install_dir", value(contract(&d))),
        Setting::TrashPackage(b) => ("general", "trash_package_after_install", value(b)),
        Setting::CloseToTray(b) => ("general", "close_to_tray", value(b)),
        Setting::Animations(b) => ("general", "animations", value(b)),
        Setting::ButtonsRight(b) => ("window", "buttons", value(if b { "right" } else { "left" })),
    };
    if doc.get(table).is_none() {
        doc[table] = toml_edit::table();
    }
    doc[table][key] = v;
    write_atomic(&p, doc.to_string().as_bytes())?;
    reload();
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_file_falls_back_to_defaults_and_reports_bad_values() {
        let (c, problems) = parse("[general]\nanimations = false\n[colors]\naccent = \"#00ff00\"\ntext = \"blue\"\n");
        assert!(!c.animations && c.trash_package);
        assert_eq!(c.colors.accent, Color32::from_rgb(0, 255, 0));
        assert_eq!(c.colors.text, Color32::from_rgb(0xee, 0xee, 0xef));
        assert_eq!(problems.len(), 1, "{problems:?}");
    }

    #[test]
    fn broken_toml_uses_defaults() {
        let (c, problems) = parse("[general\n");
        assert!(c.buttons_right && c.animations);
        assert_eq!(problems.len(), 1);
    }
}
