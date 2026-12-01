#!/bin/sh
# Builds Unbox and installs it for the current user: menu entry, icon, handler for
# .AppImage / .deb / tarballs, and a tray icon started with the session.
set -e
cd "$(dirname "$0")"
cargo build --release

data="${XDG_DATA_HOME:-$HOME/.local/share}"
config="${XDG_CONFIG_HOME:-$HOME/.config}"
mkdir -p "$HOME/.local/bin" "$data/applications" "$data/icons/hicolor/scalable/apps" "$config/autostart"

# Replace a running copy so the tray picks up the new build.
pkill -x unbox 2>/dev/null || true
install -m 755 target/release/unbox "$HOME/.local/bin/unbox"
install -m 644 assets/unbox.svg "$data/icons/hicolor/scalable/apps/unbox.svg"

cat > "$data/applications/unbox.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Unbox
Comment=Install AppImage, .deb and .tar.gz apps by dragging them into Applications
Exec="$HOME/.local/bin/unbox" %f
Icon=unbox
Terminal=false
StartupWMClass=unbox
Categories=System;PackageManager;
MimeType=application/vnd.appimage;application/x-iso9660-appimage;application/vnd.debian.binary-package;application/x-compressed-tar;application/x-xz-compressed-tar;application/x-bzip-compressed-tar;application/x-zstd-compressed-tar;
EOF

cat > "$config/autostart/unbox.desktop" <<EOF
[Desktop Entry]
Type=Application
Name=Unbox
Exec="$HOME/.local/bin/unbox" --tray
Icon=unbox
NoDisplay=true
X-GNOME-Autostart-enabled=true
EOF

update-desktop-database "$data/applications" 2>/dev/null || true
gtk-update-icon-cache -q -t "$data/icons/hicolor" 2>/dev/null || true

# Start in the tray now, detached from this terminal.
setsid -f "$HOME/.local/bin/unbox" --tray >/dev/null 2>&1 < /dev/null

echo "Unbox is installed and running in the panel."
echo "Open any .AppImage, .deb or .tar.gz (or use Open With > Unbox) and the window comes up."
