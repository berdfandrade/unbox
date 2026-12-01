<p align="center">
  <img src="assets/unbox.svg" width="96" alt="Unbox icon">
</p>

<h1 align="center">Unbox</h1>

<p align="center">
  Install <b>AppImage</b>, <b>.deb</b> and <b>.tar.gz</b> apps on Linux the way you do on a Mac:<br>
  drop the package, drag the app into <b>Applications</b>, done. It lands in your menu with its icon.
</p>

<p align="center">
  Rust · egui · a single 16 MB binary · no daemon besides an optional tray icon
</p>

![Drag the app into Applications](docs/screenshots/03-dragging.png)

| Drop any package | Updates are recognized |
|---|---|
| ![Drop screen](docs/screenshots/01-drop.png) | ![VS Code tarball seen as an update of the .deb install](docs/screenshots/06-update.png) |
| **Installing, with real progress** | **In the menu, ready to open** |
| ![Installing](docs/screenshots/03-installing.png) | ![Done](docs/screenshots/04-done.png) |

## Why

On Linux, "installing" an app you downloaded means something different for every format:
`chmod +x` and a hand-written `.desktop` file for an AppImage, `sudo apt install ./file.deb`
for a `.deb`, and for a tarball… extracting it somewhere and hoping you remember where.
Unbox gives all three the same three-second gesture, and the app shows up in your menu with
its real name and icon.

## What it does

- **Reads the package without running it.** AppImages are opened as squashfs images
  ([backhand](https://github.com/wcampbell0x2a/backhand)), so nothing inside executes before you
  decide to install. Unbox pulls out the launcher and the icon, checks the archive, and
  computes the SHA-256.
- **Picks the right install path for each format.**

  | Format | Where it goes | Root? |
  |---|---|---|
  | AppImage | `~/Applications/<App>/<App>.AppImage` (made executable) | no |
  | .tar.gz / .tar.xz / .tar.bz2 / .tar.zst | extracted into `~/Applications/<App>/` | no |
  | .deb | `apt-get install` via `pkexec`, so apt resolves dependencies | password asked once |

- **Writes a proper menu entry.** Unbox reuses the app's own `.desktop` file when there is one
  (keeping its actions, MIME types and translations) and points `Exec=` at the installed copy.
  When there isn't one, it finds the real executable (skipping `chrome-sandbox`, helpers and
  shared libraries) and an icon, and generates the entry.
- **Knows the difference between an install and an update.** Before installing, it looks for
  the same app among your `.desktop` files, the Debian packages and Flatpaks.
  - **The app came from Unbox:** it is replaced in place.
  - **The app came from the system** (for example VS Code from its `.deb`): Unbox writes a user
    launcher with the *same desktop id*. The menu keeps a single entry, which now opens the new
    version.
  - **In both cases** Unbox shows `Updates 1.144.0 → 1.146.0` before you drag.
- **Is transactional.** A user install either completes or leaves everything exactly as it
  was. That covers a failure halfway through, a cancel, and an update over an existing version.
  Leftovers from a crash are cleaned (or restored) on the next start.
- **Refuses what it can't install well:** source tarballs (`configure`, `Makefile`, …), bare
  executables, old type-1 AppImages, and packages built for another CPU are flagged before
  anything is copied.
- **Uninstalls what it installed.** The grid button in the title bar (or `unbox --apps`, or the
  tray menu) lists every app Unbox installed. **Uninstall** asks for confirmation in the row.
  - **AppImages and tarballs:** the app folder goes to the **Trash**, so it can be recovered,
    and the menu entry and icon are removed. If the app was an update over a system install,
    the system's menu entry is back right away.
  - **.deb packages:** removed with `apt-get remove` through `pkexec`.
  - **Safety:** Unbox only removes a folder that the app's menu entry actually points into, and
    never your home folder.

  ![Installed apps](docs/screenshots/07-apps.png)
- **Stays out of the way.** Unbox sits in the panel and runs as a single instance: opening an
  AppImage from the file manager brings its window up with that package. Closing the window
  hides it.

## Install

You need Rust (1.85+) and the Pango/Cairo headers (on Debian/Ubuntu/Mint:
`sudo apt install libpango1.0-dev libcairo2-dev`). Then:

```sh
git clone https://github.com/berdfandrade/unbox
cd unbox
./install.sh
```

`install.sh` builds a release binary and installs it for your user only:

- the binary in `~/.local/bin/unbox`;
- a menu entry and an icon;
- registration as the "Open With" handler for `.AppImage`, `.deb` and tarballs;
- a tray icon that starts with your session;
- Unbox starts in the panel right away.

```sh
unbox                    # open the window
unbox Some-App.AppImage  # open straight on the "drag to Applications" screen
unbox --tray             # start hidden in the panel
unbox --apps             # list installed apps, to uninstall
```

Keyboard: `Enter` installs, `Esc` goes back.

## Settings and customization

The gear in the title bar opens a small settings page for the everyday options:

- install folder;
- trash the package after installing;
- keep running in the panel;
- start with the session;
- animations;
- which side the window buttons go on.

Everything lives in `~/.config/unbox/unbox.toml`, in the spirit of Alacritty. The file is
optional, every key has a default, and changes apply the moment you save. The settings page
edits the same file without touching your comments.

![Settings](docs/screenshots/05-settings.png)

```toml
[general]
install_dir = "~/Applications"
trash_package_after_install = true
close_to_tray = true
animations = true

[window]
buttons = "right"        # or "left", macOS style

[font]
family = "Inter"         # any fontconfig pattern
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
```

Chips, separators and hover states are derived from these colors, so a custom palette stays
coherent. A bad value is reported on the settings page, and the rest of the file still applies.

## How it is built

| Module | Role |
|---|---|
| `package.rs` | Detects the format from magic bytes, extracts metadata (squashfs, `dpkg-deb`, `tar`), finds the executable and icon |
| `apps.rs` | The installed-apps list (launchers with `X-Unbox-Location`, recorded .deb packages) and uninstalling |
| `existing.rs` | Finds an already-installed copy of the app and its version (`dpkg-query`, `X-Unbox-*` keys) |
| `install.rs` | Runs the install on a worker thread with step progress, cancel and rollback |
| `desktop.rs` | Line-preserving `.desktop` reader/writer with spec-correct `Exec` quoting |
| `config.rs` | `unbox.toml`: defaults, validation, live reload, comment-preserving edits |
| `ui.rs` | The screens, drawn with egui's painter; every animation respects `animations = false` |
| `text.rs` | Text through Pango + Cairo with subpixel (RGB) antialiasing and hinting, so it is as sharp as GTK text; egui's own text is grayscale-only and looks soft at 96 dpi |
| `tray.rs`, `instance.rs` | StatusNotifierItem tray icon and a per-user Unix socket for single-instance handoff |
| `corners.rs` | Rounded window corners through the X11 Shape extension (no compositor alpha needed) |

The tests build a real AppImage (ELF runtime + `mksquashfs`) and real tarballs. They install
them into a throwaway `$HOME` and check the launcher, updates, rollback, cleanup and
uninstalling (including that a forged launcher can't make Unbox trash `$HOME`).

```sh
cargo test
```

## Limitations

- Rounded corners and the drag gesture are tuned for X11 (Cinnamon, MATE, XFCE, KDE on X11).
  On Wayland the window works, but its corners are square.
- `.deb` installs need a polkit agent, which every desktop session has.
- Very large tarballs take a while to read: a 400 MB VS Code archive needs about 20 s just
  to decompress.

## License

[MIT](LICENSE)
