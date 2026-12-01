//! Is this package an app that is already installed? Then installing it is an update:
//! same folder for an Unbox copy, same menu entry (by desktop id) for anything else,
//! so the menu never ends up with two entries for one app.

use std::cmp::Ordering;
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::desktop::DesktopFile;
use crate::install::{data_home, tilde};
use crate::package::{Format, Package};

pub enum Origin {
    /// Installed by Unbox into this folder.
    Unbox(PathBuf),
    /// Owned by this Debian package.
    System(String),
    Flatpak,
    /// Some other launcher, e.g. one the user wrote.
    Other,
}

pub struct Existing {
    pub name: String,
    pub version: Option<String>,
    pub origin: Origin,
    /// Its launcher file (may be under /usr).
    pub launcher: Option<PathBuf>,
    pub desktop: Option<DesktopFile>,
}

impl Existing {
    pub fn describe(&self) -> String {
        match &self.origin {
            Origin::Unbox(loc) => format!("the copy in {}", tilde(loc)),
            Origin::System(p) => format!("the system package {p}"),
            Origin::Flatpak => "the Flatpak version".into(),
            Origin::Other => match &self.launcher {
                Some(l) => format!("the launcher {}", tilde(l)),
                None => "the installed version".into(),
            },
        }
    }
}

/// Programs whose name says nothing about the app.
const GENERIC: &[&str] = &["sh", "bash", "env", "python", "python3", "java", "flatpak", "snap", "electron", "AppRun", "wine", "node", "run"];

fn launcher_dirs() -> Vec<PathBuf> {
    vec![
        data_home().join("applications"),
        PathBuf::from("/usr/local/share/applications"),
        PathBuf::from("/usr/share/applications"),
        data_home().join("flatpak/exports/share/applications"),
        PathBuf::from("/var/lib/flatpak/exports/share/applications"),
    ]
}

pub fn find(pkg: &Package) -> Option<Existing> {
    if pkg.format == Format::Deb {
        return find_deb(pkg);
    }
    let exe = match pkg.format {
        Format::Tarball => pkg.exec.as_deref().and_then(base_name),
        _ => pkg.desktop.as_ref().and_then(|d| d.exec_program()).as_deref().map(Path::new).and_then(base_name),
    }
    .filter(|e| !GENERIC.contains(&e.as_str()));
    // A name only identifies the app when it comes from the package's own launcher.
    let name = pkg.desktop.as_ref().map(|_| pkg.name.to_lowercase());

    let mut seen = HashSet::new();
    let mut best: Option<(u8, PathBuf, DesktopFile)> = None;
    for dir in launcher_dirs() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        let mut files: Vec<_> = rd.flatten().map(|e| e.path()).collect();
        files.sort();
        for path in files {
            let Some(file) = path.file_name().map(|f| f.to_string_lossy().into_owned()) else { continue };
            // A user launcher hides a system one with the same id; the hidden one doesn't count.
            if !file.ends_with(".desktop") || file == "unbox.desktop" || !seen.insert(file.clone()) {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else { continue };
            let d = DesktopFile::parse(&text);
            if !d.is_launchable_app() {
                continue;
            }
            let prog = d.exec_program().as_deref().map(Path::new).and_then(base_name);
            let hit = pkg.desktop_name.as_deref() == Some(file.as_str())
                || (exe.is_some() && prog == exe)
                || (name.is_some() && d.get("Name").map(|n| n.to_lowercase()) == name);
            let rank = if d.get("X-Unbox-Location").is_some() { 2 } else { 1 };
            if hit && best.as_ref().is_none_or(|b| rank > b.0) {
                best = Some((rank, path, d));
            }
        }
    }

    let (_, path, d) = best?;
    let (origin, version) = match d.get("X-Unbox-Location") {
        Some(loc) => (Origin::Unbox(PathBuf::from(loc)), d.get("X-Unbox-Version")),
        None if path.starts_with("/usr") => match dpkg_owner(&path) {
            Some(p) => {
                let v = dpkg_version(&p);
                (Origin::System(p), v)
            }
            None => (Origin::Other, None),
        },
        None if path.to_string_lossy().contains("/flatpak/") => (Origin::Flatpak, None),
        None => (Origin::Other, None),
    };
    Some(Existing { name: d.get("Name").unwrap_or_else(|| pkg.name.clone()), version, origin, launcher: Some(path), desktop: Some(d) })
}

fn find_deb(pkg: &Package) -> Option<Existing> {
    let package = pkg.deb_package.as_ref()?;
    let version = dpkg_version(package)?;
    let launcher = pkg
        .desktop_name
        .as_ref()
        .map(|n| PathBuf::from("/usr/share/applications").join(n))
        .filter(|p| p.exists());
    Some(Existing {
        name: pkg.name.clone(),
        version: Some(version),
        origin: Origin::System(package.clone()),
        launcher,
        desktop: None,
    })
}

/// File for an `Icon=` value: an absolute path, or a theme name looked up in hicolor and pixmaps.
pub fn resolve_icon(icon: &str) -> Option<PathBuf> {
    if icon.starts_with('/') {
        return Path::new(icon).is_file().then(|| PathBuf::from(icon));
    }
    let bases = [data_home().join("icons/hicolor"), PathBuf::from("/usr/local/share/icons/hicolor"), PathBuf::from("/usr/share/icons/hicolor")];
    let sizes = ["512x512", "256x256", "scalable", "192x192", "128x128", "96x96", "64x64", "48x48"];
    for base in &bases {
        for size in sizes {
            for ext in ["png", "svg"] {
                let p = base.join(size).join("apps").join(format!("{icon}.{ext}"));
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    ["png", "svg"].iter().map(|ext| PathBuf::from(format!("/usr/share/pixmaps/{icon}.{ext}"))).find(|p| p.is_file())
}

fn base_name(p: &Path) -> Option<String> {
    p.file_name().map(|n| n.to_string_lossy().into_owned())
}

fn dpkg_owner(path: &Path) -> Option<String> {
    let out = Command::new("dpkg-query").arg("-S").arg(path).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let pkg = text.lines().next()?.split(':').next()?.trim();
    (out.status.success() && !pkg.is_empty()).then(|| pkg.to_owned())
}

/// Installed version of a Debian package, if it is installed.
pub fn dpkg_version(package: &str) -> Option<String> {
    let out = Command::new("dpkg-query").args(["-W", "-f=${db:Status-Abbrev}|${Version}", package]).output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    let (status, version) = text.split_once('|')?;
    (status.starts_with("ii") && !version.is_empty()).then(|| version.to_owned())
}

/// Debian version ordering (handles epochs, `~`, mixed digits), via dpkg itself.
pub fn compare_versions(a: &str, b: &str) -> Option<Ordering> {
    let check = |op: &str| Command::new("dpkg").args(["--compare-versions", a, op, b]).status().ok().map(|s| s.success());
    if check("eq")? {
        Some(Ordering::Equal)
    } else if check("lt")? {
        Some(Ordering::Less)
    } else {
        Some(Ordering::Greater)
    }
}
