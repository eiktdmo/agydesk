Name:           agydesk
Version:        0.1.0
Release:        1%{?dist}
Summary:        Fast KDE-styled desktop file search, disk bloat treemap, and duplicate finder
License:        MIT
URL:            https://github.com/agyapps/agydesk

Requires:       mesa-libGL, libxkbcommon, libwayland-client
Recommends:     python3, python3-pyqt6

%description
AgyDesk pairs a high-speed Rust incremental file index and BLAKE3 duplicate cache
with a native KDE Breeze Qt6 desktop UI and optional lightweight egui fallback.

%install
rm -rf %{buildroot}
mkdir -p %{buildroot}/usr/bin \
         %{buildroot}/usr/share/agydesk/bin \
         %{buildroot}/usr/share/agydesk/qt_ui \
         %{buildroot}/usr/share/agydesk/assets \
         %{buildroot}/usr/share/applications \
         %{buildroot}/usr/share/metainfo \
         %{buildroot}/usr/share/icons/hicolor/256x256/apps

install -m755 %{_sourcedir}/target/release/agydesk %{buildroot}/usr/share/agydesk/bin/agydesk
for f in %{_sourcedir}/qt_ui/*.py; do
  case "$(basename "$f")" in
    test_*) continue ;;
  esac
  install -m644 "$f" %{buildroot}/usr/share/agydesk/qt_ui/
done
install -m644 %{_sourcedir}/assets/icon-256.png %{buildroot}/usr/share/agydesk/assets/icon-256.png
install -m644 %{_sourcedir}/assets/icon-64.png %{buildroot}/usr/share/agydesk/assets/icon-64.png
install -m644 %{_sourcedir}/assets/icon-256.png %{buildroot}/usr/share/icons/hicolor/256x256/apps/org.agyapps.AgyDesk.png
install -m644 %{_sourcedir}/assets/icon-256.png %{buildroot}/usr/share/icons/hicolor/256x256/apps/agydesk.png
install -m644 %{_sourcedir}/packaging/desktop/org.agyapps.AgyDesk.desktop %{buildroot}/usr/share/applications/org.agyapps.AgyDesk.desktop
install -m644 %{_sourcedir}/packaging/desktop/org.agyapps.AgyDesk.metainfo.xml %{buildroot}/usr/share/metainfo/org.agyapps.AgyDesk.metainfo.xml

cat > %{buildroot}/usr/bin/agydesk <<'EOF'
#!/usr/bin/env bash
SHARE_DIR="/usr/share/agydesk"
RUST_BIN="$SHARE_DIR/bin/agydesk"
export AGYDESK_BIN="$RUST_BIN"
case "${1:-}" in
  --egui) shift; exec "$RUST_BIN" "$@" ;;
  --worker|--cli-*) exec "$RUST_BIN" "$@" ;;
esac
PY_BIN="${AGYDESK_PYTHON:-/usr/bin/python3}"
if ! command -v "$PY_BIN" >/dev/null 2>&1; then PY_BIN="$(command -v python3 || true)"; fi
if [ -n "$PY_BIN" ] && "$PY_BIN" -c "import PyQt6" >/dev/null 2>&1; then
  export QT_QPA_PLATFORMTHEME="${QT_QPA_PLATFORMTHEME:-kde}"
  exec "$PY_BIN" "$SHARE_DIR/qt_ui/agydesk_qt.py" "$@"
fi
exec "$RUST_BIN" "$@"
EOF
chmod 755 %{buildroot}/usr/bin/agydesk

%files
/usr/bin/agydesk
/usr/share/agydesk
/usr/share/applications/org.agyapps.AgyDesk.desktop
/usr/share/metainfo/org.agyapps.AgyDesk.metainfo.xml
/usr/share/icons/hicolor/256x256/apps/org.agyapps.AgyDesk.png
/usr/share/icons/hicolor/256x256/apps/agydesk.png
