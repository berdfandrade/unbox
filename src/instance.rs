//! Single instance: a second `unbox <file>` hands the file to the running one and exits,
//! so opening an AppImage while Unbox sits in the tray just brings its window up.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::mpsc::Sender;

use eframe::egui;

pub enum Msg {
    Show,
    Open(PathBuf),
    Pick,
    Settings,
    Apps,
    Quit,
}

/// Only in the private per-user runtime dir; without one, every launch is independent.
fn socket_path() -> Option<PathBuf> {
    std::env::var_os("XDG_RUNTIME_DIR").map(|d| PathBuf::from(d).join("unbox.sock"))
}

/// Deliver a request to a running instance: open `file`, show the installed apps, or just show
/// the window. True if an instance took it.
pub fn forward(file: Option<&Path>, apps: bool) -> bool {
    let Some(sock) = socket_path() else { return false };
    let Ok(mut stream) = UnixStream::connect(&sock) else { return false };
    let line = match (file.and_then(|f| f.canonicalize().ok()), apps) {
        (Some(f), _) => format!("open {}\n", f.display()),
        (None, true) => "apps\n".to_owned(),
        (None, false) => "show\n".to_owned(),
    };
    stream.write_all(line.as_bytes()).is_ok()
}

/// Become the instance others forward to. Stale sockets from a crash are replaced.
pub fn listen() -> Option<UnixListener> {
    let sock = socket_path()?;
    let _ = std::fs::remove_file(&sock);
    let listener = UnixListener::bind(&sock).ok()?;
    let _ = std::fs::set_permissions(&sock, std::fs::Permissions::from_mode(0o600));
    Some(listener)
}

pub fn serve(listener: UnixListener, tx: Sender<Msg>, ctx: egui::Context) {
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut line = String::new();
            if BufReader::new(stream).read_line(&mut line).is_err() {
                continue;
            }
            let line = line.trim_end_matches('\n');
            let msg = match line.strip_prefix("open ") {
                Some(path) => Msg::Open(PathBuf::from(path)),
                None if line == "apps" => Msg::Apps,
                None => Msg::Show,
            };
            if tx.send(msg).is_err() {
                break;
            }
            ctx.request_repaint();
        }
    });
}

pub fn cleanup() {
    if let Some(sock) = socket_path() {
        let _ = std::fs::remove_file(sock);
    }
}
