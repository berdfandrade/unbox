//! Runs an installation on a worker thread, reporting step progress.
//! User installs (AppImage, tarball) are transactional: failure or cancel restores the previous state.

use std::fs::{self, File};
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use crate::desktop::{quote_exec_arg, DesktopFile};
use crate::existing::{Existing, Origin};
use crate::package::{Format, Package};

pub const CANCELLED: &str = "Installation cancelled.";

pub fn home() -> PathBuf {
    std::env::var_os("HOME").map_or_else(|| PathBuf::from("/tmp"), PathBuf::from)
}

pub fn apps_dir() -> PathBuf {
    crate::config::get().install_dir
}

pub fn data_home() -> PathBuf {
    std::env::var_os("XDG_DATA_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home().join(".local/share"))
}

/// `~/…` for display.
pub fn tilde(p: &Path) -> String {
    match p.strip_prefix(home()) {
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

#[derive(Clone)]
pub struct Installed {
    pub name: String,
    pub version: Option<String>,
    pub format: Format,
    /// Folder the app lives in (user installs).
    pub location: Option<PathBuf>,
    pub launcher: Option<PathBuf>,
    pub icon: Option<PathBuf>,
    pub updated: bool,
}

pub struct Step {
    pub label: String,
    pub mono: Option<String>,
}

#[derive(Default)]
pub struct Progress {
    pub step: usize,
    pub fraction: f32,
    pub cancellable: bool,
    pub result: Option<Result<Installed, String>>,
}

pub struct Job {
    pub name: String,
    pub updated: bool,
    /// The package's icon (stays readable while the job runs).
    pub icon: Option<PathBuf>,
    /// The package file the user dropped (the package itself moves into the worker).
    pub source: PathBuf,
    pub format: Format,
    pub steps: Vec<Step>,
    pub progress: Arc<Mutex<Progress>>,
    pub cancel: Arc<AtomicBool>,
    pub started: Instant,
}

pub fn steps_for(pkg: &Package) -> Vec<Step> {
    let s = |label: &str, mono: Option<String>| Step { label: label.into(), mono };
    let target = format!("{}/", tilde(&target_dir(pkg)));
    match pkg.format {
        Format::Deb => vec![
            s("Package and checksum verified", None),
            s("Installing with", Some("apt".into())),
            s("Checking the menu entry", Some(".desktop".into())),
            s("Registering icon and file types", None),
        ],
        _ => vec![
            s("Integrity and checksum verified", None),
            s("Copying to", Some(target)),
            s("Creating the menu entry", Some(".desktop".into())),
            s("Registering icon and file types", None),
        ],
    }
}

pub fn start(pkg: Package, ctx: eframe::egui::Context) -> Job {
    let job = Job {
        name: pkg.name.clone(),
        updated: pkg.existing.is_some(),
        icon: pkg.icon.clone(),
        source: pkg.path.clone(),
        format: pkg.format,
        steps: steps_for(&pkg),
        progress: Arc::new(Mutex::new(Progress { cancellable: true, ..Default::default() })),
        cancel: Arc::new(AtomicBool::new(false)),
        started: Instant::now(),
    };
    let rep = Reporter { progress: job.progress.clone(), cancel: job.cancel.clone(), ctx };
    std::thread::spawn(move || {
        let result = match pkg.format {
            Format::Deb => install_deb(&pkg, &rep),
            _ => install_user(&pkg, &rep),
        };
        rep.update(|p| p.result = Some(result));
    });
    job
}

struct Reporter {
    progress: Arc<Mutex<Progress>>,
    cancel: Arc<AtomicBool>,
    ctx: eframe::egui::Context,
}

impl Reporter {
    fn update(&self, f: impl FnOnce(&mut Progress)) {
        f(&mut self.progress.lock().unwrap());
        self.ctx.request_repaint();
    }
    fn step(&self, i: usize) -> Result<(), String> {
        self.update(|p| {
            p.step = i;
            p.fraction = 0.0;
        });
        self.check()
    }
    fn check(&self) -> Result<(), String> {
        if self.cancel.load(Ordering::Relaxed) { Err(CANCELLED.into()) } else { Ok(()) }
    }
}

// ---------------------------------------------------------------- user installs

fn install_user(pkg: &Package, rep: &Reporter) -> Result<Installed, String> {
    let mut txn = Txn::default();
    match install_user_steps(pkg, rep, &mut txn) {
        Ok(done) => {
            txn.commit();
            Ok(done)
        }
        Err(e) => {
            txn.rollback();
            Err(e)
        }
    }
}

/// Where a user install goes: an Unbox copy is updated in place.
pub fn target_dir(pkg: &Package) -> PathBuf {
    match pkg.existing.as_ref().map(|e| &e.origin) {
        Some(Origin::Unbox(loc)) => loc.clone(),
        _ => apps_dir().join(pkg.folder_name()),
    }
}

/// The launcher a user install writes. Updating an app installed some other way reuses its
/// desktop id: a user launcher with the same id replaces the system one in the menu.
pub fn launcher_path(pkg: &Package) -> PathBuf {
    let applications = data_home().join("applications");
    match &pkg.existing {
        Some(Existing { origin: Origin::Unbox(_), launcher: Some(l), .. }) => l.clone(),
        Some(Existing { launcher: Some(l), .. }) => applications.join(l.file_name().unwrap()),
        _ => applications.join(format!("unbox-{}.desktop", pkg.id())),
    }
}

fn install_user_steps(pkg: &Package, rep: &Reporter, txn: &mut Txn) -> Result<Installed, String> {
    let apps = apps_dir();
    fs::create_dir_all(&apps).map_err(|e| e.to_string())?;
    let target = target_dir(pkg);
    let id = pkg.id();

    rep.step(1)?;
    txn.replace_dir(&target)?;
    let program = match pkg.format {
        Format::AppImage => {
            fs::create_dir_all(&target).map_err(|e| e.to_string())?;
            let dest = target.join(format!("{}.AppImage", pkg.folder_name()));
            copy_with_progress(&pkg.path, &dest, rep)?;
            fs::set_permissions(&dest, fs::Permissions::from_mode(0o755)).map_err(|e| e.to_string())?;
            dest
        }
        Format::Tarball => {
            let (root, exec) = (pkg.tree_root.as_ref().unwrap(), pkg.exec.as_ref().unwrap());
            fs::rename(root, &target).map_err(|e| format!("Could not move it to {}: {e}", target.display()))?;
            target.join(exec.strip_prefix(root).unwrap())
        }
        Format::Deb => unreachable!(),
    };

    rep.step(2)?;
    let icon = store_icon(pkg, &id, Some(txn))?;
    // Prefer the package's launcher; else keep the installed app's (name, icon, file types, actions).
    let base = pkg.desktop.as_ref().or(pkg.existing.as_ref().and_then(|e| e.desktop.as_ref()));
    let mut desktop = match base {
        Some(d) => {
            let mut d = DesktopFile::parse(&d.to_text());
            d.retarget_exec(&program.to_string_lossy());
            d
        }
        None => DesktopFile::new_application(&pkg.name, &quote_exec_arg(&program.to_string_lossy()), None),
    };
    let keep_icon = pkg.desktop.is_none() && desktop.get("Icon").is_some();
    if let (Some(icon), false) = (&icon, keep_icon) {
        desktop.set("Icon", &icon.to_string_lossy());
    }
    desktop.remove("TryExec");
    desktop.remove("DBusActivatable");
    desktop.set("X-Unbox-Location", &target.to_string_lossy());
    match &pkg.version {
        Some(v) => desktop.set("X-Unbox-Version", v),
        None => desktop.remove("X-Unbox-Version"),
    }
    let applications = data_home().join("applications");
    let launcher = launcher_path(pkg);
    txn.write(&launcher, desktop.to_text().as_bytes())?;

    rep.step(3)?;
    let _ = Command::new("update-desktop-database").arg(&applications).status();

    Ok(Installed {
        name: pkg.name.clone(),
        version: pkg.version.clone(),
        format: pkg.format,
        location: Some(target),
        launcher: Some(launcher),
        icon,
        updated: pkg.existing.is_some(),
    })
}

fn copy_with_progress(src: &Path, dest: &Path, rep: &Reporter) -> Result<(), String> {
    let part = dest.with_extension("part");
    let result = (|| {
        let mut r = File::open(src).map_err(|e| e.to_string())?;
        let total = r.metadata().map_err(|e| e.to_string())?.len().max(1);
        let mut w = File::create(&part).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; 1 << 20];
        let mut copied = 0u64;
        loop {
            rep.check()?;
            let n = r.read(&mut buf).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            w.write_all(&buf[..n]).map_err(|e| format!("Copy failed: {e}"))?;
            copied += n as u64;
            rep.update(|p| p.fraction = copied as f32 / total as f32);
        }
        w.sync_all().map_err(|e| e.to_string())?;
        fs::rename(&part, dest).map_err(|e| e.to_string())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&part);
    }
    result
}

/// Copy the package icon to `~/.local/share/unbox/icons/<id>.<ext>`.
fn store_icon(pkg: &Package, id: &str, txn: Option<&mut Txn>) -> Result<Option<PathBuf>, String> {
    let Some(src) = &pkg.icon else { return Ok(None) };
    let ext = src.extension().map(|e| e.to_string_lossy().into_owned()).unwrap_or_default();
    let dest = data_home().join("unbox/icons").join(format!("{id}.{ext}"));
    let bytes = fs::read(src).map_err(|e| e.to_string())?;
    match txn {
        Some(t) => t.write(&dest, &bytes)?,
        None => write_atomic(&dest, &bytes)?,
    }
    Ok(Some(dest))
}

/// Records every change so a failed install leaves things as they were.
#[derive(Default)]
struct Txn {
    /// (new dir, previous version moved aside)
    dirs: Vec<(PathBuf, Option<PathBuf>)>,
    /// (file, previous contents)
    files: Vec<(PathBuf, Option<Vec<u8>>)>,
}

impl Txn {
    fn replace_dir(&mut self, dir: &Path) -> Result<(), String> {
        let backup = if dir.exists() {
            let name = dir.file_name().unwrap().to_string_lossy();
            let b = dir.with_file_name(format!(".{name}.unbox-old"));
            let _ = fs::remove_dir_all(&b);
            fs::rename(dir, &b).map_err(|e| format!("Could not replace the previous version: {e}"))?;
            Some(b)
        } else {
            None
        };
        self.dirs.push((dir.to_owned(), backup));
        Ok(())
    }

    fn write(&mut self, path: &Path, bytes: &[u8]) -> Result<(), String> {
        let prev = fs::read(path).ok();
        self.files.push((path.to_owned(), prev));
        write_atomic(path, bytes)
    }

    fn rollback(self) {
        for (path, prev) in self.files.into_iter().rev() {
            match prev {
                Some(bytes) => drop(write_atomic(&path, &bytes)),
                None => drop(fs::remove_file(&path)),
            }
        }
        for (dir, backup) in self.dirs.into_iter().rev() {
            let _ = fs::remove_dir_all(&dir);
            if let Some(b) = backup {
                let _ = fs::rename(b, &dir);
            }
        }
    }

    fn commit(self) {
        for (_, backup) in self.dirs {
            if let Some(b) = backup {
                let _ = fs::remove_dir_all(b);
            }
        }
    }
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = path.with_extension("unbox-tmp");
    fs::write(&tmp, bytes).and_then(|_| fs::rename(&tmp, path)).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        format!("Could not write {}: {e}", path.display())
    })
}

// ---------------------------------------------------------------- .deb

fn install_deb(pkg: &Package, rep: &Reporter) -> Result<Installed, String> {
    rep.step(1)?;
    rep.update(|p| p.cancellable = false);
    let out = Command::new("pkexec")
        .args(["env", "DEBIAN_FRONTEND=noninteractive", "apt-get", "install", "-y"])
        .arg(&pkg.path)
        .output()
        .map_err(|e| format!("Could not run pkexec: {e}"))?;
    if !out.status.success() {
        if matches!(out.status.code(), Some(126 | 127)) {
            return Err("The password was not confirmed; nothing was installed.".into());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<_> = err.lines().filter(|l| l.starts_with("E:")).collect();
        let msg = if lines.is_empty() { err.lines().last().unwrap_or("unknown error") } else { lines[lines.len() - 1] };
        return Err(format!("apt refused the package: {}", msg.trim_start_matches("E:").trim()));
    }

    rep.step(2)?;
    let launcher = pkg
        .desktop_name
        .as_ref()
        .map(|n| PathBuf::from("/usr/share/applications").join(n))
        .filter(|p| p.exists());
    let icon = store_icon(pkg, &pkg.id(), None).ok().flatten();
    if let Some(package) = &pkg.deb_package {
        crate::apps::record_deb(package, &pkg.name, icon.as_deref());
    }

    rep.step(3)?;
    Ok(Installed {
        name: pkg.name.clone(),
        version: pkg.version.clone(),
        format: pkg.format,
        location: None,
        launcher,
        icon,
        updated: pkg.existing.is_some(),
    })
}

// ---------------------------------------------------------------- housekeeping

/// Remove what an interrupted run left behind: staging trees, scratch dirs, and
/// backups (a backup whose app folder is gone is put back, not deleted).
/// Only call while no install is running.
pub fn sweep_leftovers() {
    let apps = apps_dir();
    if let Ok(rd) = fs::read_dir(&apps) {
        for e in rd.flatten() {
            let name = e.file_name().to_string_lossy().into_owned();
            if name.starts_with(".unbox-") {
                let _ = fs::remove_dir_all(e.path());
            } else if let Some(orig) = name.strip_prefix('.').and_then(|n| n.strip_suffix(".unbox-old")) {
                let app = apps.join(orig);
                if app.exists() {
                    let _ = fs::remove_dir_all(e.path());
                } else {
                    let _ = fs::rename(e.path(), app);
                }
            }
        }
    }
    if let Ok(rd) = fs::read_dir(std::env::temp_dir()) {
        let uid = my_uid();
        for e in rd.flatten() {
            let mine = e.metadata().is_ok_and(|m| std::os::unix::fs::MetadataExt::uid(&m) == uid);
            if mine && e.file_name().to_string_lossy().starts_with("unbox-") {
                let _ = fs::remove_dir_all(e.path());
            }
        }
    }
}

fn my_uid() -> u32 {
    // Owner of our own home is us; avoids a libc dependency for getuid().
    fs::metadata(home()).map(|m| std::os::unix::fs::MetadataExt::uid(&m)).unwrap_or(u32::MAX)
}

// ---------------------------------------------------------------- after install

/// Run without blocking the UI; a thread reaps the child.
fn spawn_detached(cmd: &mut Command) -> bool {
    match cmd.spawn() {
        Ok(mut child) => {
            std::thread::spawn(move || child.wait());
            true
        }
        Err(_) => false,
    }
}

pub fn launch(launcher: &Path) {
    if !spawn_detached(Command::new("gio").arg("launch").arg(launcher)) {
        if let Some(id) = launcher.file_name() {
            spawn_detached(Command::new("gtk-launch").arg(id));
        }
    }
}

pub fn open_folder(dir: &Path) {
    spawn_detached(Command::new("xdg-open").arg(dir));
}

pub fn trash(path: &Path) -> Result<(), String> {
    let out = Command::new("gio").arg("trash").arg(path).output().map_err(|e| e.to_string())?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_owned()) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::package::inspect;
    use std::time::Duration;

    fn run(pkg: Package) -> Result<Installed, String> {
        let job = start(pkg, eframe::egui::Context::default());
        loop {
            if let Some(r) = job.progress.lock().unwrap().result.take() {
                return r;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn write_exec(path: &Path, body: &str) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, body).unwrap();
        fs::set_permissions(path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// One test: it points HOME at a temp dir, which is process-wide.
    #[test]
    fn installs_tarball_and_appimage_into_home() {
        let home = tempfile::tempdir().unwrap();
        let work = tempfile::tempdir().unwrap();
        unsafe {
            std::env::set_var("HOME", home.path());
            std::env::remove_var("XDG_DATA_HOME");
        }
        let png = |p: &Path| image::RgbaImage::new(64, 64).save(p).unwrap();

        // --- tarball: single top dir, binary named after the app, icon next to it
        let src = work.path().join("src");
        write_exec(&src.join("Kiln-0.9/kiln"), "#!/bin/sh\necho kiln\n");
        write_exec(&src.join("Kiln-0.9/lib/helper.so"), "x");
        png(&src.join("Kiln-0.9/kiln.png"));
        let tgz = work.path().join("kiln-0.9-linux-x86_64.tar.gz");
        assert!(Command::new("tar").arg("czf").arg(&tgz).arg("-C").arg(&src).arg("Kiln-0.9").status().unwrap().success());

        // The app is already in the menu (like VS Code from a .deb); the tarball has no launcher.
        let apps_menu = home.path().join(".local/share/applications");
        let menu_entry = apps_menu.join("com.example.Kiln.desktop");
        write_atomic(&menu_entry, b"[Desktop Entry]\nType=Application\nName=Kiln Terminal\nExec=/opt/kiln/kiln %F\nIcon=kiln\nMimeType=text/plain;\n").unwrap();

        let pkg = inspect(&tgz).unwrap();
        assert_eq!((pkg.format, pkg.name.as_str(), pkg.version.as_deref()), (Format::Tarball, "Kiln Terminal", Some("0.9")));
        assert!(pkg.icon.is_some());
        assert!(pkg.update_label().is_some(), "should be seen as an update");
        let done = run(pkg).unwrap();
        assert!(done.updated);
        let exe = home.path().join("Applications/Kiln Terminal/kiln");
        assert!(exe.exists());
        // Same desktop id, so the menu keeps a single entry, now pointing at the new copy.
        assert_eq!(done.launcher.as_deref(), Some(menu_entry.as_path()));
        let launcher = fs::read_to_string(&menu_entry).unwrap();
        assert!(launcher.contains(&format!("Exec=\"{}\" %F\n", exe.display())), "{launcher}");
        assert!(launcher.contains("Icon=kiln\n") && launcher.contains("MimeType=text/plain;"), "{launcher}");
        assert_eq!(fs::read_dir(&apps_menu).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().ends_with(".desktop")).count(), 1);
        assert_eq!(fs::read_dir(home.path().join("Applications")).unwrap().count(), 1, "staging dir left behind");

        // Installing it again updates the Unbox copy in place.
        let again = inspect(&tgz).unwrap();
        assert!(matches!(again.existing.as_ref().map(|e| &e.origin), Some(Origin::Unbox(_))));
        assert_eq!(again.existing.as_ref().unwrap().version.as_deref(), Some("0.9"));
        assert_eq!(again.update_label().as_deref(), Some("Reinstalls 0.9"));
        run(again).unwrap();
        assert_eq!(fs::read_dir(home.path().join("Applications")).unwrap().count(), 1);

        // Leftovers from an interrupted run are cleaned; an orphaned backup is restored.
        fs::create_dir_all(home.path().join("Applications/.unbox-abc/x")).unwrap();
        fs::create_dir_all(home.path().join("Applications/.Lost.unbox-old")).unwrap();
        sweep_leftovers();
        let mut names: Vec<_> = fs::read_dir(home.path().join("Applications")).unwrap().flatten().map(|e| e.file_name().into_string().unwrap()).collect();
        names.sort();
        assert_eq!(names, ["Kiln Terminal", "Lost"]);
        fs::remove_dir(home.path().join("Applications/Lost")).unwrap();

        // --- source tarball is refused
        write_exec(&src.join("proj-1.0/configure"), "#!/bin/sh\n");
        let srctgz = work.path().join("proj-1.0.tar.gz");
        Command::new("tar").arg("czf").arg(&srctgz).arg("-C").arg(&src).arg("proj-1.0").status().unwrap();
        assert!(inspect(&srctgz).err().unwrap().contains("source code"));

        // --- AppImage: ELF runtime + squashfs, launcher and icon read without executing it
        if Command::new("mksquashfs").arg("-version").output().is_err() {
            return;
        }
        let root = work.path().join("AppDir");
        write_exec(&root.join("AppRun"), "#!/bin/sh\n");
        fs::write(root.join("lumen.desktop"), "[Desktop Entry]\nType=Application\nName=Lumen\nExec=lumen %U\nIcon=lumen\nTryExec=lumen\nX-AppImage-Version=2.4.1\n").unwrap();
        png(&root.join("lumen.png"));
        std::os::unix::fs::symlink("lumen.png", root.join(".DirIcon")).unwrap();
        let sqfs = work.path().join("fs.sqfs");
        assert!(Command::new("mksquashfs").arg(&root).arg(&sqfs).args(["-noappend", "-quiet", "-all-root"]).status().unwrap().success());
        let mut bytes = fs::read("/bin/true").unwrap();
        bytes[8..11].copy_from_slice(b"AI\x02");
        bytes.extend(fs::read(&sqfs).unwrap());
        let appimage = work.path().join("Lumen-2.4.1-x86_64.AppImage");
        fs::write(&appimage, bytes).unwrap();

        let pkg = inspect(&appimage).unwrap();
        assert_eq!((pkg.format, pkg.name.as_str(), pkg.version.as_deref()), (Format::AppImage, "Lumen", Some("2.4.1")));
        assert!(pkg.icon.is_some());
        let done = run(pkg).unwrap();
        let installed = home.path().join("Applications/Lumen/Lumen.AppImage");
        assert!(fs::metadata(&installed).unwrap().permissions().mode() & 0o111 != 0);
        let launcher = fs::read_to_string(done.launcher.unwrap()).unwrap();
        assert!(launcher.contains(&format!("Exec={} %U\n", installed.display())), "{launcher}");
        assert!(!launcher.contains("TryExec"));

        // --- reinstall replaces the old version and leaves no backup
        run(inspect(&appimage).unwrap()).unwrap();
        let names: Vec<_> = fs::read_dir(home.path().join("Applications")).unwrap().flatten().map(|e| e.file_name()).collect();
        assert_eq!(names.len(), 2, "{names:?}");
        assert!(names.iter().all(|n| !n.to_string_lossy().contains("unbox-old")));

        // --- the installed-apps list sees both, and uninstalling cleans up after each
        let apps = crate::apps::list();
        let listed: Vec<_> = apps.iter().map(|a| (a.name.as_str(), a.format)).collect();
        assert_eq!(listed, [("Kiln Terminal", ".tar.gz"), ("Lumen", "AppImage")]);

        // A hand-edited launcher pointing at $HOME must never get $HOME trashed.
        let evil = apps_menu.join("evil.desktop");
        write_atomic(&evil, format!("[Desktop Entry]\nType=Application\nName=Evil\nExec=/bin/true\nX-Unbox-Location={}\n", home.path().display()).as_bytes()).unwrap();
        let evil_app = crate::apps::list().into_iter().find(|a| a.name == "Evil").unwrap();
        assert!(crate::apps::uninstall(&evil_app).unwrap_err().contains("Refusing"));
        assert!(home.path().join("Applications").exists());
        fs::remove_file(&evil).unwrap();

        // Kiln overrode a "system" launcher id: removing it leaves no entry behind.
        crate::apps::uninstall(&apps[0]).unwrap();
        assert!(!home.path().join("Applications/Kiln Terminal").exists());
        assert!(!menu_entry.exists());
        // Lumen: folder to the Trash, launcher and stored icon gone.
        let lumen_icon = fs::read_to_string(apps_menu.join("unbox-lumen.desktop")).unwrap();
        let lumen_icon = DesktopFile::parse(&lumen_icon).get("Icon").unwrap();
        crate::apps::uninstall(&apps[1]).unwrap();
        assert!(!home.path().join("Applications/Lumen").exists());
        assert!(!Path::new(&lumen_icon).exists());
        assert!(crate::apps::list().is_empty());
        let trashed = fs::read_dir(home.path().join(".local/share/Trash/files")).unwrap().count();
        assert_eq!(trashed, 2, "both app folders should be recoverable from the Trash");
    }
}
