//! Detects a package's format and reads what we need to show and install it,
//! without executing anything from inside the package.

use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use sha2::{Digest, Sha256};
use tempfile::TempDir;

use crate::desktop::DesktopFile;
use crate::existing::{self, Existing};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Format {
    AppImage,
    Deb,
    Tarball,
}

impl Format {
    pub fn label(self) -> &'static str {
        match self {
            Format::AppImage => "AppImage",
            Format::Deb => ".deb",
            Format::Tarball => ".tar.gz",
        }
    }

    /// Installs into the user's home, without root.
    pub fn is_user_install(self) -> bool {
        self != Format::Deb
    }
}

pub struct Package {
    pub path: PathBuf,
    pub format: Format,
    pub name: String,
    pub version: Option<String>,
    pub arch: Option<String>,
    pub size: u64,
    pub sha256: String,
    /// The package's own launcher, if it ships one.
    pub desktop: Option<DesktopFile>,
    /// File name of the shipped launcher (deb: it lands in /usr/share/applications).
    pub desktop_name: Option<String>,
    /// Icon copied out of the package as `icon.png` / `icon.svg` inside `meta`.
    pub icon: Option<PathBuf>,
    /// Scratch space for extracted metadata.
    pub meta: TempDir,
    /// Tarball only: the extracted tree (in the apps dir, so install is a rename).
    pub tree: Option<TempDir>,
    /// Tarball only: application root inside `tree`.
    pub tree_root: Option<PathBuf>,
    /// Tarball only: executable to launch, absolute path inside `tree_root`.
    pub exec: Option<PathBuf>,
    /// .deb only: the `Package:` field.
    pub deb_package: Option<String>,
    /// The same app, already installed: installing this is an update.
    pub existing: Option<Existing>,
}

impl Package {
    pub fn file_name(&self) -> String {
        self.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    }

    /// Folder name under ~/Aplicativos.
    pub fn folder_name(&self) -> String {
        let cleaned: String = self
            .name
            .chars()
            .map(|c| if c == '/' || c.is_control() { '-' } else { c })
            .collect();
        let cleaned = cleaned.trim().trim_start_matches('.').to_owned();
        if cleaned.is_empty() { "App".into() } else { cleaned }
    }

    /// Stable id for the launcher file: `unbox-<id>.desktop`.
    pub fn id(&self) -> String {
        let mut id = String::new();
        for c in self.name.to_lowercase().chars() {
            if c.is_ascii_alphanumeric() {
                id.push(c);
            } else if !id.ends_with('-') {
                id.push('-');
            }
        }
        let id = id.trim_matches('-').to_owned();
        if id.is_empty() { "app".into() } else { id }
    }

    /// "Atualiza 1.140.0 → 1.142.0", or None for a fresh install.
    pub fn update_label(&self) -> Option<String> {
        let e = self.existing.as_ref()?;
        // Compare what users know as "the version": no Debian epoch or packaging revision.
        let short = |v: &String| {
            let v = v.split_once(':').map_or(v.as_str(), |(_, r)| r);
            v.rsplit_once('-').map_or(v, |(u, _)| u).to_owned()
        };
        Some(match (&e.version.as_ref().map(short), &self.version.as_ref().map(short)) {
            (Some(old), Some(new)) => match existing::compare_versions(old, new) {
                Some(std::cmp::Ordering::Less) => format!("Updates {old} → {new}"),
                Some(std::cmp::Ordering::Equal) => format!("Reinstalls {new}"),
                Some(std::cmp::Ordering::Greater) => format!("Goes back from {old} to {new}"),
                None => format!("Replaces version {old}"),
            },
            (Some(old), None) => format!("Replaces version {old}"),
            _ => format!("Replaces {}", e.describe()),
        })
    }

    pub fn arch_mismatch(&self) -> bool {
        match &self.arch {
            Some(a) => a != "all" && normalize_arch(a) != normalize_arch(std::env::consts::ARCH),
            None => false,
        }
    }
}

pub fn inspect(path: &Path) -> Result<Package, String> {
    let path = path.canonicalize().map_err(|e| format!("Could not open the file: {e}"))?;
    let format = detect(&path)?;
    let size = fs::metadata(&path).map_err(|e| e.to_string())?.len();
    let sha256 = sha256_file(&path)?;
    let meta = tempfile::Builder::new().prefix("unbox-").tempdir().map_err(|e| e.to_string())?;
    let (fname, fversion, farch) = parse_filename(&path);

    let mut pkg = Package {
        path,
        format,
        name: fname,
        version: fversion,
        arch: farch,
        size,
        sha256,
        desktop: None,
        desktop_name: None,
        icon: None,
        meta,
        tree: None,
        tree_root: None,
        exec: None,
        deb_package: None,
        existing: None,
    };
    match format {
        Format::AppImage => inspect_appimage(&mut pkg)?,
        Format::Deb => inspect_deb(&mut pkg)?,
        Format::Tarball => inspect_tarball(&mut pkg)?,
    }
    if let Some(d) = &pkg.desktop {
        if let Some(n) = d.get("Name") {
            pkg.name = n;
        }
        if pkg.version.is_none() {
            pkg.version = d.get("X-AppImage-Version");
        }
    }
    pkg.existing = existing::find(&pkg);
    if let (None, Some(e)) = (&pkg.desktop, &pkg.existing) {
        // No launcher in the package (typical tarball): the installed app knows its real name and icon.
        pkg.name = e.name.clone();
        if let Some(icon) = e.desktop.as_ref().and_then(|d| d.get("Icon")).and_then(|i| existing::resolve_icon(&i)) {
            pkg.icon = normalize_icon(&icon, pkg.meta.path()).or(pkg.icon.take());
        }
    }
    Ok(pkg)
}

fn detect(path: &Path) -> Result<Format, String> {
    let mut head = [0u8; 72];
    let n = File::open(path).and_then(|mut f| f.read(&mut head)).map_err(|e| e.to_string())?;
    let head = &head[..n];
    let lower = path.to_string_lossy().to_lowercase();

    if head.starts_with(b"!<arch>\n") && head.windows(13).any(|w| w == b"debian-binary") {
        return Ok(Format::Deb);
    }
    if head.starts_with(b"\x7fELF") {
        if head.get(8..11) == Some(b"AI\x01") {
            return Err("Type 1 AppImages (the old format) are not supported.".into());
        }
        if head.get(8..11) == Some(b"AI\x02") || lower.ends_with(".appimage") {
            return Ok(Format::AppImage);
        }
        return Err("This is a bare executable, not a package.".into());
    }
    let compressed = head.starts_with(&[0x1f, 0x8b])
        || head.starts_with(&[0xfd, b'7', b'z', b'X', b'Z', 0])
        || head.starts_with(b"BZh")
        || head.starts_with(&[0x28, 0xb5, 0x2f, 0xfd]);
    let plain_tar = head.len() >= 72 && lower.ends_with(".tar");
    if compressed || plain_tar {
        return Ok(Format::Tarball);
    }
    Err("Unrecognized format. Use .AppImage, .deb or .tar.gz.".into())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    let mut f = File::open(path).map_err(|e| e.to_string())?;
    let mut h = Sha256::new();
    let mut buf = vec![0u8; 1 << 20];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

// ---------------------------------------------------------------- AppImage

fn inspect_appimage(pkg: &mut Package) -> Result<(), String> {
    use backhand::{FilesystemReader, InnerNode};

    let mut file = File::open(&pkg.path).map_err(|e| e.to_string())?;
    if pkg.arch.is_none() {
        pkg.arch = elf_arch(&pkg.path);
    }
    let offset = elf_end(&mut file).ok_or("Damaged AppImage: invalid ELF header.")?;
    let fs = FilesystemReader::from_reader_with_offset(std::io::BufReader::new(file), offset)
        .map_err(|e| format!("Damaged AppImage: {e}"))?;

    let dest = pkg.meta.path().join("root");
    fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
    let mut has_apprun = false;
    for node in fs.files() {
        let rel = node.fullpath.strip_prefix("/").unwrap_or(&node.fullpath);
        if rel.as_os_str().is_empty() || !is_metadata_path(rel) {
            has_apprun |= rel == Path::new("AppRun");
            continue;
        }
        let out = dest.join(rel);
        match &node.inner {
            InnerNode::Dir(_) => fs::create_dir_all(&out).map_err(|e| e.to_string())?,
            InnerNode::File(f) => {
                if let Some(p) = out.parent() {
                    fs::create_dir_all(p).map_err(|e| e.to_string())?;
                }
                let mut r = fs.file(f).reader().take(32 << 20);
                let mut w = File::create(&out).map_err(|e| e.to_string())?;
                std::io::copy(&mut r, &mut w).map_err(|e| format!("Damaged AppImage: {e}"))?;
            }
            InnerNode::Symlink(s) => {
                if let Some(p) = out.parent() {
                    fs::create_dir_all(p).map_err(|e| e.to_string())?;
                }
                let _ = std::os::unix::fs::symlink(&s.link, &out);
            }
            _ => {}
        }
    }
    if !has_apprun {
        return Err("Invalid AppImage: it has no AppRun.".into());
    }
    if let Some((name, d)) = find_desktop(&dest, 1) {
        pkg.desktop_name = Some(name);
        pkg.desktop = Some(d);
    }
    let icon_name = pkg.desktop.as_ref().and_then(|d| d.get("Icon"));
    let icon = find_icon(&dest, icon_name.as_deref())
        .or_else(|| safe_resolve(&dest, &dest.join(".DirIcon")));
    pkg.icon = icon.and_then(|i| normalize_icon(&i, pkg.meta.path()));
    Ok(())
}

fn is_metadata_path(rel: &Path) -> bool {
    let s = rel.to_string_lossy();
    if rel.components().count() == 1 {
        return s == ".DirIcon"
            || [".desktop", ".png", ".svg", ".svgz"].iter().any(|e| s.ends_with(e));
    }
    ["usr", "usr/share", "usr/share/icons", "usr/share/pixmaps", "usr/share/applications"]
        .iter()
        .any(|p| s == *p)
        || ["usr/share/icons/", "usr/share/pixmaps/", "usr/share/applications/"]
            .iter()
            .any(|p| s.starts_with(p))
}

/// End of the ELF runtime = start of the embedded squashfs.
fn elf_end(f: &mut File) -> Option<u64> {
    let mut h = [0u8; 64];
    f.seek(SeekFrom::Start(0)).ok()?;
    f.read_exact(&mut h).ok()?;
    let le = h[5] == 1;
    let u16_at = |o: usize| {
        let b = [h[o], h[o + 1]];
        if le { u16::from_le_bytes(b) } else { u16::from_be_bytes(b) }
    };
    let (shoff, entsize, num) = if h[4] == 2 {
        let b: [u8; 8] = h[0x28..0x30].try_into().ok()?;
        let off = if le { u64::from_le_bytes(b) } else { u64::from_be_bytes(b) };
        (off, u16_at(0x3a), u16_at(0x3c))
    } else {
        let b: [u8; 4] = h[0x20..0x24].try_into().ok()?;
        let off = if le { u32::from_le_bytes(b) } else { u32::from_be_bytes(b) } as u64;
        (off, u16_at(0x2e), u16_at(0x30))
    };
    let end = shoff + entsize as u64 * num as u64;
    let mut magic = [0u8; 4];
    f.seek(SeekFrom::Start(end)).ok()?;
    f.read_exact(&mut magic).ok()?;
    (&magic == b"hsqs").then_some(end)
}

fn elf_arch(path: &Path) -> Option<String> {
    let mut h = [0u8; 20];
    File::open(path).ok()?.read_exact(&mut h).ok()?;
    if !h.starts_with(b"\x7fELF") {
        return None;
    }
    let m = if h[5] == 1 { u16::from_le_bytes([h[18], h[19]]) } else { u16::from_be_bytes([h[18], h[19]]) };
    Some(
        match m {
            0x3e => "x86_64",
            0xb7 => "aarch64",
            0x03 => "i386",
            0x28 => "armhf",
            0xf3 => "riscv64",
            _ => return None,
        }
        .into(),
    )
}

pub fn normalize_arch(a: &str) -> &str {
    match a {
        "amd64" | "x86_64" | "x64" => "x86_64",
        "arm64" | "aarch64" => "aarch64",
        "i386" | "i686" | "x86" => "i386",
        "armhf" | "armv7l" | "arm" => "armhf",
        other => other,
    }
}

// ---------------------------------------------------------------- .deb

fn inspect_deb(pkg: &mut Package) -> Result<(), String> {
    let out = Command::new("dpkg-deb")
        .arg("-f")
        .arg(&pkg.path)
        .args(["Package", "Version", "Architecture"])
        .output()
        .map_err(|e| format!("dpkg-deb not found: {e}"))?;
    if !out.status.success() {
        return Err(format!("Damaged .deb package: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let field = |k: &str| {
        text.lines()
            .find_map(|l| l.strip_prefix(&format!("{k}: ")).map(|v| v.trim().to_owned()))
    };
    let package = field("Package").ok_or(".deb package without a name.")?;
    pkg.name = package.clone();
    pkg.deb_package = Some(package.clone());
    pkg.version = field("Version");
    pkg.arch = field("Architecture");

    let dest = pkg.meta.path().join("root");
    fs::create_dir_all(&dest).map_err(|e| e.to_string())?;
    deb_extract(&pkg.path, &dest, &["./usr/share/applications/*", "./usr/share/icons/*", "./usr/share/pixmaps/*"])?;

    if let Some((name, d)) = find_desktop(&dest.join("usr/share/applications"), 1) {
        pkg.desktop_name = Some(name);
        pkg.desktop = Some(d);
    }
    let icon_name = pkg.desktop.as_ref().and_then(|d| d.get("Icon"));
    if let Some(abs) = icon_name.as_deref().filter(|i| i.starts_with('/')) {
        let _ = deb_extract(&pkg.path, &dest, &[&format!(".{abs}")]);
    }
    pkg.icon = find_icon(&dest, icon_name.as_deref().or(Some(&package)))
        .and_then(|i| normalize_icon(&i, pkg.meta.path()));
    Ok(())
}

/// Extract members matching `patterns` from the deb's data archive. Validates the archive.
fn deb_extract(deb: &Path, dest: &Path, patterns: &[&str]) -> Result<(), String> {
    let mut dpkg = Command::new("dpkg-deb")
        .arg("--fsys-tarfile")
        .arg(deb)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let tar = Command::new("tar")
        .args(["-x", "--no-same-owner", "--wildcards", "-C"])
        .arg(dest)
        .args(patterns)
        .stdin(dpkg.stdout.take().unwrap())
        .stderr(Stdio::null())
        .status()
        .map_err(|e| e.to_string())?;
    let out = dpkg.wait_with_output().map_err(|e| e.to_string())?;
    // tar exits 2 when a pattern matched nothing, which is fine here.
    if !out.status.success() || tar.code().is_none_or(|c| c > 2) {
        return Err(format!("Damaged .deb package: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(())
}

// ---------------------------------------------------------------- tarball

fn inspect_tarball(pkg: &mut Package) -> Result<(), String> {
    let apps = crate::install::apps_dir();
    fs::create_dir_all(&apps).map_err(|e| format!("Could not create {}: {e}", apps.display()))?;
    let tree = tempfile::Builder::new().prefix(".unbox-").tempdir_in(&apps).map_err(|e| e.to_string())?;
    let out = Command::new("tar")
        .args(["-x", "--no-same-owner", "-f"])
        .arg(&pkg.path)
        .arg("-C")
        .arg(tree.path())
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!("Damaged archive: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }

    let entries: Vec<_> = fs::read_dir(tree.path()).map_err(|e| e.to_string())?.flatten().collect();
    let root = match entries.as_slice() {
        [only] if only.file_type().is_ok_and(|t| t.is_dir()) => only.path(),
        _ => tree.path().to_path_buf(),
    };

    if let Some((name, d)) = find_desktop(&root, 4) {
        pkg.desktop_name = Some(name);
        pkg.desktop = Some(d);
    }
    let wanted = pkg.desktop.as_ref().and_then(|d| d.exec_program());
    let source = ["configure", "Makefile", "CMakeLists.txt", "meson.build", "setup.py", "Cargo.toml"]
        .iter()
        .any(|f| root.join(f).exists());
    let exec = find_executable(&root, wanted.as_deref(), &pkg.name, source);
    let Some(exec) = exec else {
        return Err(if source {
            "This looks like source code: there is no ready-made program to install.".into()
        } else {
            "No executable found in this archive.".into()
        });
    };
    if pkg.arch.is_none() {
        pkg.arch = elf_arch(&exec);
    }
    // Electron apps (VS Code, …) carry their real version; tarball names often carry a build stamp.
    if let Some(v) = fs::read(root.join("resources/app/package.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .and_then(|j| j["version"].as_str().map(str::to_owned))
    {
        pkg.version = Some(v);
    }
    let icon_name = pkg.desktop.as_ref().and_then(|d| d.get("Icon"));
    let stem = exec.file_name().map(|s| s.to_string_lossy().into_owned());
    pkg.icon = find_icon(&root, icon_name.as_deref().or(stem.as_deref()))
        .or_else(|| find_icon_loose(&root))
        .and_then(|i| normalize_icon(&i, pkg.meta.path()));
    pkg.exec = Some(exec);
    pkg.tree_root = Some(root);
    pkg.tree = Some(tree);
    Ok(())
}

/// `source_tree`: the archive has build files, so only accept compiled programs (not `configure`).
fn find_executable(root: &Path, wanted: Option<&str>, name: &str, source_tree: bool) -> Option<PathBuf> {
    let mut files = Vec::new();
    walk(root, 3, &mut files);
    let norm = |s: &str| s.to_lowercase().chars().filter(|c| c.is_ascii_alphanumeric()).collect::<String>();
    let want_name = wanted.and_then(|w| Path::new(w).file_name()).map(|n| n.to_string_lossy().into_owned());
    let pkg_norm = norm(name);

    files
        .into_iter()
        .filter(|p| is_executable(p))
        .filter_map(|p| {
            let file = p.file_name()?.to_string_lossy().into_owned();
            if file.contains(".so") || file.ends_with(".sh") && want_name.as_deref() != Some(&file) {
                return None;
            }
            if ["chrome-sandbox", "crashpad_handler", "chrome_crashpad_handler"].contains(&file.as_str()) {
                return None;
            }
            let elf = is_elf(&p);
            let mut score = 0i64;
            if want_name.as_deref() == Some(file.as_str()) {
                score += 1000;
            }
            if !pkg_norm.is_empty() && norm(&file) == pkg_norm {
                score += 100;
            } else if !pkg_norm.is_empty() && norm(&file).starts_with(&pkg_norm) {
                score += 40;
            }
            let parent = p.parent()?;
            if parent == root {
                score += 20;
            } else if parent.file_name().is_some_and(|n| n == "bin") {
                score += 15;
            }
            if elf {
                score += 10;
            } else if source_tree || !starts_with(&p, b"#!") {
                return None;
            }
            Some((score, p))
        })
        .max_by_key(|(s, _)| *s)
        .map(|(_, p)| p)
}

fn is_executable(p: &Path) -> bool {
    fs::symlink_metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

fn is_elf(p: &Path) -> bool {
    starts_with(p, b"\x7fELF")
}

fn starts_with(p: &Path, magic: &[u8]) -> bool {
    let mut buf = vec![0u8; magic.len()];
    File::open(p).and_then(|mut f| f.read_exact(&mut buf)).is_ok() && buf == magic
}

// ---------------------------------------------------------------- shared lookups

/// Regular files (not following symlinked dirs) up to `depth` levels below `dir`.
fn walk(dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(dir) else { return };
    for e in rd.flatten() {
        let Ok(t) = e.file_type() else { continue };
        if t.is_dir() {
            if depth > 0 {
                walk(&e.path(), depth - 1, out);
            }
        } else {
            out.push(e.path());
        }
    }
}

fn find_desktop(dir: &Path, depth: usize) -> Option<(String, DesktopFile)> {
    let mut files = Vec::new();
    walk(dir, depth.saturating_sub(1), &mut files);
    files.sort_by_key(|p| p.components().count());
    files.into_iter().filter(|p| p.extension().is_some_and(|e| e == "desktop")).find_map(|p| {
        let real = safe_resolve(dir, &p)?;
        let text = fs::read_to_string(real).ok()?;
        let d = DesktopFile::parse(&text);
        d.is_launchable_app().then(|| (p.file_name().unwrap().to_string_lossy().into_owned(), d))
    })
}

/// Best icon called `name` (or at path `name`) inside `root`.
fn find_icon(root: &Path, name: Option<&str>) -> Option<PathBuf> {
    let name = name?;
    if name.contains('/') {
        let p = root.join(name.trim_start_matches('/'));
        return safe_resolve(root, &p).filter(|p| icon_kind(p).is_some());
    }
    let stem = name.strip_suffix(".png").or(name.strip_suffix(".svg")).unwrap_or(name).to_lowercase();
    let mut files = Vec::new();
    walk(root, 8, &mut files);
    files
        .into_iter()
        .filter(|p| p.file_stem().is_some_and(|s| s.to_string_lossy().to_lowercase() == stem))
        .filter(|p| !is_bundled_asset(root, p))
        .filter_map(|p| safe_resolve(root, &p))
        .filter_map(|p| Some((icon_score(&p)?, p)))
        .max_by_key(|(s, _)| *s)
        .map(|(_, p)| p)
}

/// Tarballs without a launcher: any shallow image that looks like an icon.
fn find_icon_loose(root: &Path) -> Option<PathBuf> {
    let mut files = Vec::new();
    walk(root, 3, &mut files);
    files
        .into_iter()
        .filter(|p| p.file_stem().is_some_and(|s| s.to_string_lossy().to_lowercase().contains("icon")))
        .filter(|p| !is_bundled_asset(root, p))
        .filter_map(|p| safe_resolve(root, &p))
        .filter_map(|p| Some((icon_score(&p)?, p)))
        .max_by_key(|(s, _)| *s)
        .map(|(_, p)| p)
}

/// Images inside an app's code (UI glyphs, dependencies) are not its icon.
fn is_bundled_asset(root: &Path, p: &Path) -> bool {
    p.strip_prefix(root).unwrap_or(p).components().any(|c| {
        let c = c.as_os_str().to_string_lossy();
        c == "node_modules" || c == "out" || c == "dist" || c == "extensions"
    })
}

/// Bigger is better; SVG counts as large.
fn icon_score(p: &Path) -> Option<u32> {
    match icon_kind(p)? {
        "svg" => Some(1024),
        _ => {
            let mut h = [0u8; 24];
            File::open(p).ok()?.read_exact(&mut h).ok()?;
            Some(u32::from_be_bytes(h[16..20].try_into().ok()?).min(1023))
        }
    }
}

fn icon_kind(p: &Path) -> Option<&'static str> {
    let mut h = [0u8; 256];
    let n = File::open(p).ok()?.read(&mut h).ok()?;
    let h = &h[..n];
    if h.starts_with(b"\x89PNG") {
        return Some("png");
    }
    let text = String::from_utf8_lossy(h);
    let t = text.trim_start();
    (t.starts_with("<svg") || (t.starts_with("<?xml") && text.contains("<svg")) || t.starts_with("<!--") && text.contains("<svg"))
        .then_some("svg")
}

/// Follow symlinks but refuse anything that escapes `root`.
fn safe_resolve(root: &Path, p: &Path) -> Option<PathBuf> {
    let root = root.canonicalize().ok()?;
    let real = p.canonicalize().ok()?;
    (real.starts_with(&root) && real.is_file()).then_some(real)
}

fn normalize_icon(src: &Path, meta: &Path) -> Option<PathBuf> {
    let dest = meta.join(format!("icon.{}", icon_kind(src)?));
    fs::copy(src, &dest).ok()?;
    Some(dest)
}

/// `Lumen-2.4.1-x86_64.AppImage` -> ("Lumen", Some("2.4.1"), Some("x86_64")).
fn parse_filename(path: &Path) -> (String, Option<String>, Option<String>) {
    let file = path.file_name().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
    let lower = file.to_lowercase();
    let exts = [".appimage", ".deb", ".tar.gz", ".tgz", ".tar.xz", ".txz", ".tar.bz2", ".tbz2", ".tar.zst", ".tar"];
    let stem = exts
        .iter()
        .find(|e| lower.ends_with(*e))
        .map_or(file.as_str(), |e| &file[..file.len() - e.len()]);

    const ARCHES: [&str; 10] = ["x86_64", "amd64", "x64", "aarch64", "arm64", "i386", "i686", "armhf", "armv7l", "x86"];
    let mut name = Vec::new();
    let mut version = None;
    let mut arch = None;
    // Join `x86_64` back together before splitting on '_'.
    let stem = stem.replace("x86_64", "x86\u{1}64");
    for tok in stem.split(['-', '_', ' ']).map(|t| t.replace('\u{1}', "_")) {
        let tl = tok.to_lowercase();
        if ARCHES.contains(&tl.as_str()) {
            arch.get_or_insert(tl);
        } else if version.is_none()
            && (tok.starts_with(|c: char| c.is_ascii_digit())
                || (tl.starts_with('v') && tl[1..].starts_with(|c: char| c.is_ascii_digit())))
        {
            version = Some(tok.trim_start_matches(['v', 'V']).to_owned());
        } else if version.is_none() && !tok.is_empty() && tl != "linux" {
            name.push(tok);
        }
    }
    let mut name = name.join(" ");
    if name.chars().all(|c| !c.is_uppercase()) {
        let mut cs = name.chars();
        name = cs.next().map(|f| f.to_uppercase().chain(cs).collect()).unwrap_or_default();
    }
    if name.is_empty() {
        name = "App".into();
    }
    (name, version, arch)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_filenames() {
        let p = |s: &str| parse_filename(Path::new(s));
        assert_eq!(p("Lumen-2.4.1-x86_64.AppImage"), ("Lumen".into(), Some("2.4.1".into()), Some("x86_64".into())));
        assert_eq!(p("kiln-terminal_v0.9_linux_amd64.tar.gz"), ("Kiln terminal".into(), Some("0.9".into()), Some("amd64".into())));
        assert_eq!(p("quill_1.2.0_amd64.deb"), ("Quill".into(), Some("1.2.0".into()), Some("amd64".into())));
        assert_eq!(p("firefox-120.0.tar.bz2"), ("Firefox".into(), Some("120.0".into()), None));
    }
}
