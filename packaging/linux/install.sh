#!/bin/sh
# Installs glint for the current user: the program in ~/.local/bin, plus its
# launcher and icon so it appears in the app menu and "Open with".
set -e
cd "$(dirname "$0")"
install -Dm755 glint "$HOME/.local/bin/glint"
install -Dm644 glint.desktop "$HOME/.local/share/applications/glint.desktop"
install -Dm644 glint.svg "$HOME/.local/share/icons/hicolor/scalable/apps/glint.svg"
command -v update-desktop-database >/dev/null && update-desktop-database "$HOME/.local/share/applications" || true
echo "Installed glint to ~/.local/bin (make sure it is on your PATH)."
