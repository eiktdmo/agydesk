#!/usr/bin/env bash
set -euo pipefail

APP_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
BIN_SRC="$APP_DIR/target/release/agydesk"
BIN_DST="$HOME/.local/bin/agydesk"
ICON_DST="$HOME/.local/share/icons/hicolor/256x256/apps/agydesk.png"
DESKTOP_DST="$HOME/.local/share/applications/agydesk.desktop"

echo "Building AgyDesk (release)..."
(cd "$APP_DIR" && cargo build --release)

mkdir -p "$HOME/.local/bin" \
         "$HOME/.local/share/icons/hicolor/256x256/apps" \
         "$HOME/.local/share/applications"

ln -sf "$BIN_SRC" "$BIN_DST"
cp "$APP_DIR/assets/icon-256.png" "$ICON_DST"

cat > "$DESKTOP_DST" <<EOF
[Desktop Entry]
Type=Application
Name=AgyDesk
Comment=Lightweight file name, content search, and duplicate file finder
Exec=$BIN_DST
Icon=agydesk
Terminal=false
StartupNotify=false
Categories=Utility;System;FileTools;
EOF

chmod +x "$BIN_SRC" "$DESKTOP_DST"
echo "Installed AgyDesk:"
echo "  CLI     : $BIN_DST"
echo "  Launcher: $DESKTOP_DST"
