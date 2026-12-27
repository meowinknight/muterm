#!/bin/sh
# Build and install for the current user; no root needed. Rerun to update.
set -e
cd "$(dirname "$0")"
cargo build --release
bin="$HOME/.local/bin/muterm"
data="$HOME/.local/share"
icon="$data/icons/hicolor/scalable/apps/muterm.svg"
install -Dm755 target/release/muterm "$bin"
install -Dm644 muterm.svg "$icon"
mkdir -p "$data/applications" "$data/xfce4/helpers"
# Full paths: the desktop session may not have ~/.local/bin in PATH, and a running
# panel does not notice new icon folders.
sed "s|^Exec=.*|Exec=$bin|; s|^Icon=.*|Icon=$icon|" muterm.desktop > "$data/applications/muterm.desktop"
# Lets XFCE offer it as the default terminal.
sed "s|^X-XFCE-Binaries=.*|X-XFCE-Binaries=$bin;|; s|^Icon=.*|Icon=$icon|" muterm-helper.desktop > "$data/xfce4/helpers/muterm.desktop"
echo "installed $bin"
