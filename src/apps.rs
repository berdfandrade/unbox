//! Apps installed by Unbox, and uninstalling them.
//!
//! User installs are found through their launchers (`X-Unbox-Location`); .deb installs are
//! recorded in `~/.local/share/unbox/debs.json` when Unbox installs them. Uninstalling a user
//! app moves its folder to the Trash (recoverable) and removes the launcher and icon; if that
//! launcher was overriding a system one with the same id, the system entry comes back by itself.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::desktop::DesktopFile;
use crate::existing::dpkg_version;
use crate::install::{data_home, home, trash, write_atomic};
use crate::package::Format;

#[derive(Clone)]
pub enum Kind {
    /// AppImage or tarball in its own folder.
    User { location: PathBuf, launcher: PathBuf },
    /// A Debian package Unbox installed.
    Deb { package: String },
}

#[derive(Clone)]
pub struct App {
    pub name: String,
    pub version: Option<String>,
    pub format: &'static str,
    pub icon: Option<PathBuf>,
    pub kind: Kind,
}

impl App {
    /// Stable identity for the UI (rows, confirmations).
    pub fn key(&self) -> String {
        match &self.kind {
            Kind::User { launcher, .. } => launcher.display().to_string(),
            Kind::Deb { package } => format!("deb:{package}"),
        }
    }
}

#[derive(Serialize, Deserialize, Clone)]
struct DebRecord {
    package: String,
    name: String,
    icon: Option<PathBuf>,
}

fn debs_file() -> PathBuf {
    data_home().join("unbox/debs.json")
}

fn load_debs() -> Vec<DebRecord> {
    fs::read(debs_file()).ok().and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

fn save_debs(list: &[DebRecord]) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(list).map_err(|e| e.to_string())?;
    write_atomic(&debs_file(), &json)
}

/// Called after a successful .deb install.
pub fn record_deb(package: &str, name: &str, icon: Option<&Path>) {
    let mut list = load_debs();
    list.retain(|d| d.package != package);
    list.push(DebRecord { package: package.to_owned(), name: name.to_owned(), icon: icon.map(Path::to_path_buf) });
    if let Err(e) = save_debs(&list) {
        eprintln!("unbox: {e}");
    }
}

/// Everything Unbox installed that is still there, sorted by name.
pub fn list() -> Vec<App> {
    let mut apps = Vec::new();
    if let Ok(rd) = fs::read_dir(data_home().join("applications")) {
        for path in rd.flatten().map(|e| e.path()) {
            if path.extension().is_none_or(|e| e != "desktop") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else { continue };
            let d = DesktopFile::parse(&text);
            let Some(location) = d.get("X-Unbox-Location").map(PathBuf::from) else { continue };
            let is_appimage = fs::read_dir(&location).is_ok_and(|rd| rd.flatten().any(|e| e.file_name().to_string_lossy().ends_with(".AppImage")));
            let format = if is_appimage {
                Format::AppImage.label()
            } else {
                Format::Tarball.label()
            };
            apps.push(App {
                name: d.get("Name").unwrap_or_else(|| location.file_name().unwrap_or_default().to_string_lossy().into_owned()),
                version: d.get("X-Unbox-Version"),
                format,
                icon: d.get("Icon").and_then(|i| crate::existing::resolve_icon(&i)),
                kind: Kind::User { location, launcher: path },
            });
        }
    }
    for d in load_debs() {
        if let Some(version) = dpkg_version(&d.package) {
            apps.push(App {
                name: d.name,
                version: Some(version),
                format: Format::Deb.label(),
                icon: d.icon.filter(|i| i.exists()),
                kind: Kind::Deb { package: d.package },
            });
        }
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

/// The folder must be a real app folder: the launcher has to point inside it, and it can never
/// be the home folder (or contain it). A hand-edited launcher can't make Unbox trash `~`.
fn check_folder(location: &Path, launcher: &DesktopFile) -> Result<(), String> {
    let loc = location.canonicalize().map_err(|_| format!("{} no longer exists.", location.display()))?;
    let home = home().canonicalize().unwrap_or_else(|_| home());
    if !loc.is_dir() || home.starts_with(&loc) || loc.parent().is_none() {
        return Err(format!("Refusing to remove {}: it is not an app folder.", loc.display()));
    }
    let program = launcher.exec_program().map(PathBuf::from);
    let inside = program.and_then(|p| p.canonicalize().ok()).is_some_and(|p| p.starts_with(&loc));
    if !inside {
        return Err(format!("Refusing to remove {}: its menu entry does not point into it.", loc.display()));
    }
    Ok(())
}

pub fn uninstall(app: &App) -> Result<(), String> {
    match &app.kind {
        Kind::User { location, launcher } => {
            let text = fs::read_to_string(launcher).map_err(|e| e.to_string())?;
            let d = DesktopFile::parse(&text);
            if location.exists() {
                check_folder(location, &d)?;
                trash(location).map_err(|e| format!("Could not move {} to the Trash: {e}", location.display()))?;
            }
            fs::remove_file(launcher).map_err(|e| e.to_string())?;
            // Only icons Unbox stored itself; theme icons belong to someone else.
            let icons = data_home().join("unbox/icons");
            if let Some(icon) = d.get("Icon").map(PathBuf::from).filter(|i| i.starts_with(&icons)) {
                let _ = fs::remove_file(icon);
            }
            let _ = Command::new("update-desktop-database").arg(data_home().join("applications")).status();
            Ok(())
        }
        Kind::Deb { package } => {
            let out = Command::new("pkexec")
                .args(["env", "DEBIAN_FRONTEND=noninteractive", "apt-get", "remove", "-y", package])
                .output()
                .map_err(|e| format!("Could not run pkexec: {e}"))?;
            if !out.status.success() {
                if matches!(out.status.code(), Some(126 | 127)) {
                    return Err("The password was not confirmed; nothing was removed.".into());
                }
                let err = String::from_utf8_lossy(&out.stderr);
                let line = err.lines().filter(|l| l.starts_with("E:")).last().unwrap_or("unknown error");
                return Err(format!("apt could not remove {package}: {}", line.trim_start_matches("E:").trim()));
            }
            let mut list = load_debs();
            if let Some(icon) = list.iter().find(|d| &d.package == package).and_then(|d| d.icon.clone()) {
                let _ = fs::remove_file(icon);
            }
            list.retain(|d| &d.package != package);
            save_debs(&list)
        }
    }
}
