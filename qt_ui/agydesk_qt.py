#!/usr/bin/env python3
"""AgyDesk — 100% Native KDE Plasma 6 Breeze Qt6 Frontend powered by the Rust agydesk engine."""

from __future__ import annotations

import json
import os
import shutil
import stat
import subprocess
import sys
import threading
import time
from datetime import datetime
from pathlib import Path
from typing import Any

from PyQt6 import QtCore
from PyQt6.QtCore import QEvent, QRectF, Qt, QThread, QTimer, QUrl, pyqtSignal
from PyQt6.QtGui import (
    QAction,
    QColor,
    QDesktopServices,
    QFont,
    QIcon,
    QKeySequence,
    QPainter,
    QPalette,
    QPen,
    QPixmap,
    QShortcut,
)
from PyQt6.QtWidgets import (
    QApplication,
    QCheckBox,
    QComboBox,
    QDialog,
    QDialogButtonBox,
    QFileDialog,
    QFileIconProvider,
    QFormLayout,
    QHBoxLayout,
    QSizePolicy,
    QLabel,
    QLineEdit,
    QMainWindow,
    QMenu,
    QMessageBox,
    QPlainTextEdit,
    QPushButton,
    QSpinBox,
    QSplitter,
    QTabWidget,
    QToolBar,
    QTreeWidget,
    QTreeWidgetItem,
    QVBoxLayout,
    QWidget,
)

ROOT_DIR = Path(__file__).resolve().parent.parent
CONFIG_PATH = Path.home() / ".config" / "agydesk" / "qt_settings.json"
ICON_PATH = ROOT_DIR / "assets" / "icon-256.png"

DEFAULT_BAD_EXTENSIONS = [".tmp", ".bak", ".part", ".crdownload", "~", ".dmp", ".chk"]

DEFAULT_SETTINGS = {
    "theme": "system",
    "default_root": str(Path.home()),
    "max_results": 500,
    "bad_extensions": ", ".join(DEFAULT_BAD_EXTENSIONS),
    "shortcut_search": "Ctrl+K",
    "shortcut_preview": "Space",
    "shortcut_open": "Return",
    "shortcut_trash": "Delete",
    "shortcut_settings": "Ctrl+,",
}

IMAGE_EXTS = {".png", ".jpg", ".jpeg", ".webp", ".bmp", ".gif", ".svg"}


def resolve_agydesk_bin() -> Path | None:
    """Resolve Rust binary: AGYDESK_BIN -> target/release/agydesk -> sibling -> PATH."""
    exe_name = "agydesk.exe" if sys.platform.startswith("win") else "agydesk"
    env_bin = os.environ.get("AGYDESK_BIN", "").strip()
    if env_bin:
        p = Path(env_bin)
        if p.is_file():
            return p
    rel = ROOT_DIR / "target" / "release" / exe_name
    if rel.is_file():
        return rel
    sibling = Path(__file__).resolve().parent / exe_name
    if sibling.is_file():
        return sibling
    which = shutil.which("agydesk")
    if which:
        return Path(which)
    return None


RUST_BIN = resolve_agydesk_bin() or (ROOT_DIR / "target" / "release" / "agydesk")


def human_size(num: int) -> str:
    val = float(num)
    for unit in ("B", "KB", "MB", "GB", "TB"):
        if val < 1024.0 or unit == "TB":
            return f"{int(val)} B" if unit == "B" else f"{val:.1f} {unit}"
        val /= 1024.0
    return f"{num} B"


def load_settings() -> dict:
    data = dict(DEFAULT_SETTINGS)
    try:
        if CONFIG_PATH.is_file():
            loaded = json.loads(CONFIG_PATH.read_text(encoding="utf-8"))
            if isinstance(loaded, dict):
                data.update(loaded)
    except Exception:
        pass
    return data


def save_settings(data: dict) -> None:
    try:
        CONFIG_PATH.parent.mkdir(parents=True, exist_ok=True)
        CONFIG_PATH.write_text(json.dumps(data, indent=2), encoding="utf-8")
    except Exception:
        pass


def apply_native_palette(app: QApplication, mode: str) -> None:
    """Apply pure QPalette (ZERO global QSS) so KDE Breeze paints natively."""
    from native_style import apply_native_style

    apply_native_style(app, mode=mode)


def move_to_trash(path: str) -> bool:
    for cmd in (["gio", "trash", path], ["kioclient", "move", path, "trash:/"], ["trash-put", path]):
        if shutil.which(cmd[0]):
            res = subprocess.run(cmd, capture_output=True)
            if res.returncode == 0:
                return True
    try:
        res = QtCore.QFile.moveToTrash(str(path))
        ok = res[0] if isinstance(res, tuple) else bool(res)
        if ok:
            return True
    except Exception:
        pass
    p = Path(path)
    if p.is_symlink():
        try:
            p.unlink()
            return True
        except Exception:
            return False
    return False


def open_path_native(path: str) -> None:
    if not path:
        return
    QDesktopServices.openUrl(QUrl.fromLocalFile(path))


class PersistentWorker:
    """Manages ONE long-lived `agydesk --worker` JSON-RPC stdio subprocess."""

    def __init__(self, bin_path: Path | None = None) -> None:
        self._bin_path = bin_path or resolve_agydesk_bin()
        self._proc: subprocess.Popen[str] | None = None
        self._lock = threading.Lock()
        self._next_id = 1

    def _ensure_started(self) -> subprocess.Popen[str]:
        if self._proc is not None and self._proc.poll() is None:
            return self._proc
        bin_path = self._bin_path or resolve_agydesk_bin()
        if not bin_path or not bin_path.is_file():
            raise FileNotFoundError(f"Rust engine not found: {bin_path}")
        self._bin_path = bin_path
        self._proc = subprocess.Popen(
            [str(bin_path), "--worker"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            encoding="utf-8",
            bufsize=1,
        )
        return self._proc

    def is_running(self) -> bool:
        return self._proc is not None and self._proc.poll() is None

    def is_busy(self) -> bool:
        return self._lock.locked()

    def request(self, method: str, params: dict[str, Any] | None = None) -> Any:
        with self._lock:
            proc = self._ensure_started()
            req_id = self._next_id
            self._next_id += 1
            payload = json.dumps({"id": req_id, "method": method, "params": params or {}})
            assert proc.stdin is not None and proc.stdout is not None
            try:
                proc.stdin.write(payload + "\n")
                proc.stdin.flush()
                line = proc.stdout.readline()
            except BrokenPipeError:
                self._proc = None
                proc = self._ensure_started()
                assert proc.stdin is not None and proc.stdout is not None
                proc.stdin.write(payload + "\n")
                proc.stdin.flush()
                line = proc.stdout.readline()

            if not line:
                err = proc.stderr.read() if proc.stderr else "Worker closed unexpectedly"
                self._proc = None
                raise RuntimeError(err.strip() or "Empty response from agydesk worker")
            resp = json.loads(line)
            if not resp.get("ok", False):
                raise RuntimeError(resp.get("error", "Unknown worker error"))
            return resp.get("result")

    def shutdown(self) -> None:
        with self._lock:
            if self._proc is None:
                return
            proc = self._proc
            self._proc = None
            try:
                if proc.poll() is None and proc.stdin is not None:
                    proc.stdin.write(json.dumps({"id": 0, "method": "shutdown", "params": {}}) + "\n")
                    proc.stdin.flush()
                    proc.wait(timeout=1.5)
            except Exception:
                pass
            if proc.poll() is None:
                proc.terminate()
                try:
                    proc.wait(timeout=1.5)
                except Exception:
                    proc.kill()
                    proc.wait(timeout=1.0)
            for stream in (proc.stdin, proc.stdout, proc.stderr):
                if stream is not None:
                    try:
                        stream.close()
                    except Exception:
                        pass


class TrashBatchThread(QThread):
    finished_trash = pyqtSignal(object)

    def __init__(self, paths: list[str], trash_fn) -> None:
        super().__init__()
        self._paths = list(paths)
        self._trash_fn = trash_fn

    def run(self) -> None:
        trashed = self._trash_fn(self._paths)
        self.finished_trash.emit(trashed)


class WorkerCallThread(QThread):
    finished_result = pyqtSignal(object)
    failed = pyqtSignal(str)

    def __init__(self, worker: PersistentWorker, method: str, params: dict[str, Any]) -> None:
        super().__init__()
        self.worker = worker
        self.method = method
        self.params = params

    def run(self) -> None:
        try:
            res = self.worker.request(self.method, self.params)
            self.finished_result.emit(res)
        except Exception as exc:
            self.failed.emit(str(exc))


def squarify_rects(items: list[tuple[int, int]], rect: QRectF) -> list[tuple[int, QRectF]]:
    total = sum(sz for _, sz in items)
    if total <= 0 or rect.width() <= 2 or rect.height() <= 2:
        return []
    out: list[tuple[int, QRectF]] = []
    cx, cy, cw, ch = rect.x(), rect.y(), rect.width(), rect.height()
    i = 0
    while i < len(items) and cw > 2 and ch > 2:
        rem_total = sum(sz for _, sz in items[i:])
        if rem_total <= 0:
            break
        horizontal = cw >= ch
        side = ch if horizontal else cw
        area = cw * ch
        row: list[tuple[int, int]] = []
        row_sum = 0
        best_ratio = float("inf")
        while i < len(items):
            cand = items[i]
            next_sum = row_sum + cand[1]
            row_area = area * (next_sum / rem_total)
            row_thick = max(row_area / max(side, 1.0), 1.0)
            worst = 0.0
            for _, s in (*row, cand):
                item_area = area * (s / rem_total)
                item_len = max(item_area / row_thick, 1.0)
                ratio = max(row_thick / item_len, item_len / row_thick)
                if ratio > worst:
                    worst = ratio
            if row and worst > best_ratio:
                break
            best_ratio = worst
            row.append(cand)
            row_sum = next_sum
            i += 1

        frac = min(max(row_sum / rem_total, 0.0), 1.0)
        if horizontal:
            strip_w = cw * frac
            ry = cy
            for idx, s in row:
                rh = ch * (s / row_sum) if row_sum > 0 else 0.0
                out.append((idx, QRectF(cx, ry, strip_w, rh)))
                ry += rh
            cx += strip_w
            cw -= strip_w
        else:
            strip_h = ch * frac
            rx = cx
            for idx, s in row:
                rw = cw * (s / row_sum) if row_sum > 0 else 0.0
                out.append((idx, QRectF(rx, cy, rw, strip_h)))
                rx += rw
            cy += strip_h
            ch -= strip_h
    return out


class TreemapWidget(QWidget):
    """Interactive clickable squarified treemap using QPainter with KDE Breeze palette."""

    node_drilled = pyqtSignal(dict)
    file_selected = pyqtSignal(str)
    path_trashed = pyqtSignal(str)

    BREEZE_COLORS = (
        QColor("#3daee9"),
        QColor("#2ecc71"),
        QColor("#9b59b6"),
        QColor("#f39c12"),
        QColor("#1abc9c"),
        QColor("#e67e22"),
        QColor("#2980b9"),
        QColor("#16a085"),
    )

    def __init__(self, parent=None) -> None:
        super().__init__(parent)
        self.setMouseTracking(True)
        self.setMinimumHeight(180)
        self._node: dict[str, Any] | None = None
        self._tiles: list[tuple[QRectF, dict[str, Any], QColor]] = []
        self._hover_idx: int = -1

    def set_node(self, node: dict[str, Any] | None) -> None:
        self._node = node
        self._hover_idx = -1
        self._recompute_tiles()
        self.update()

    def resizeEvent(self, event) -> None:
        super().resizeEvent(event)
        self._recompute_tiles()

    def _recompute_tiles(self) -> None:
        self._tiles = []
        if not self._node:
            return
        children = [c for c in self._node.get("children", []) if c.get("size", 0) > 0]
        if not children:
            return
        items = [(idx, int(c["size"])) for idx, c in enumerate(children)]
        rects = squarify_rects(items, QRectF(2, 2, max(10, self.width() - 4), max(10, self.height() - 4)))
        for idx, r in rects:
            color = self.BREEZE_COLORS[idx % len(self.BREEZE_COLORS)]
            self._tiles.append((r, children[idx], color))

    def _tile_at(self, pos) -> int:
        for i, (r, _, _) in enumerate(self._tiles):
            if r.contains(pos.x(), pos.y()):
                return i
        return -1

    def mouseMoveEvent(self, event) -> None:
        idx = self._tile_at(event.position())
        if idx != self._hover_idx:
            self._hover_idx = idx
            self.update()
        if idx >= 0 and self._node:
            _, child, _ = self._tiles[idx]
            parent_sz = max(1, int(self._node.get("size", 1)))
            pct = (int(child.get("size", 0)) / parent_sz) * 100.0
            self.setToolTip(f"{child.get('path', '')}\n{human_size(int(child.get('size', 0)))} ({pct:.1f}%)")
        else:
            self.setToolTip("")

    def mousePressEvent(self, event) -> None:
        idx = self._tile_at(event.position())
        if idx < 0:
            return
        _, child, _ = self._tiles[idx]
        if event.button() == Qt.MouseButton.LeftButton:
            if child.get("is_dir") and child.get("children"):
                self.node_drilled.emit(child)
            elif child.get("path"):
                self.file_selected.emit(child["path"])
        elif event.button() == Qt.MouseButton.RightButton:
            self._show_context_menu(event.globalPosition().toPoint(), child)

    def _show_context_menu(self, global_pos, child: dict[str, Any]) -> None:
        path = child.get("path", "")
        if not path:
            return
        menu = QMenu(self)
        act_open = menu.addAction(QIcon.fromTheme("document-open"), "Open")
        act_folder = menu.addAction(QIcon.fromTheme("folder-open"), "Open Containing Folder")
        act_copy = menu.addAction(QIcon.fromTheme("edit-copy"), "Copy Path")
        act_trash = menu.addAction(QIcon.fromTheme("user-trash"), "Move to Trash")
        chosen = menu.exec(global_pos)
        if chosen == act_open:
            open_path_native(path)
        elif chosen == act_folder:
            open_path_native(str(Path(path).parent))
        elif chosen == act_copy:
            QApplication.clipboard().setText(path)
        elif chosen == act_trash and move_to_trash(path):
            self.path_trashed.emit(path)

    def paintEvent(self, event) -> None:
        painter = QPainter(self)
        painter.setRenderHint(QPainter.RenderHint.Antialiasing, False)
        pal = self.palette()
        painter.fillRect(self.rect(), pal.color(QPalette.ColorRole.Base))

        if not self._tiles:
            painter.setPen(pal.color(QPalette.ColorRole.PlaceholderText))
            painter.drawText(self.rect(), Qt.AlignmentFlag.AlignCenter, "Run Disk Bloat scan to view interactive treemap")
            return

        border_col = pal.color(QPalette.ColorRole.Window)
        for i, (r, child, base_col) in enumerate(self._tiles):
            col = base_col.lighter(118) if i == self._hover_idx else base_col
            painter.fillRect(r, col)
            painter.setPen(QPen(border_col, 1.0))
            painter.drawRect(r)
            if r.width() > 54 and r.height() > 24:
                painter.setPen(QColor("#ffffff"))
                inner = r.adjusted(4, 3, -4, -3)
                label = f"{child.get('name', '')}\n{human_size(int(child.get('size', 0)))}"
                painter.drawText(inner, Qt.AlignmentFlag.AlignLeft | Qt.AlignmentFlag.AlignTop, label)


class PreviewPane(QWidget):
    """Collapsible right-hand Instant Preview Pane (metadata, 16KB text snippet, scaled QPixmap)."""

    def __init__(self, parent=None) -> None:
        super().__init__(parent)
        self.current_path: str | None = None
        vbox = QVBoxLayout(self)
        vbox.setContentsMargins(6, 6, 6, 6)

        hdr = QHBoxLayout()
        title = QLabel("Instant Preview")
        f = title.font()
        f.setBold(True)
        title.setFont(f)
        hdr.addWidget(title)
        hdr.addStretch(1)
        self.btn_open = QPushButton(QIcon.fromTheme("document-open"), "Open")
        self.btn_open.clicked.connect(lambda: open_path_native(self.current_path or ""))
        hdr.addWidget(self.btn_open)
        vbox.addLayout(hdr)

        self.meta_label = QLabel("Select a file to inspect metadata and preview contents.")
        self.meta_label.setWordWrap(True)
        self.meta_label.setTextInteractionFlags(Qt.TextInteractionFlag.TextSelectableByMouse)
        vbox.addWidget(self.meta_label)

        self.image_label = QLabel()
        self.image_label.setAlignment(Qt.AlignmentFlag.AlignCenter)
        self.image_label.setVisible(False)
        self.image_label.setMinimumHeight(140)
        vbox.addWidget(self.image_label)

        self.text_view = QPlainTextEdit()
        self.text_view.setReadOnly(True)
        self.text_view.setFont(QFont("Monospace", 9))
        vbox.addWidget(self.text_view, 1)

    def preview_file(self, path_str: str | None) -> None:
        self.current_path = path_str
        self.image_label.setVisible(False)
        self.image_label.clear()
        if not path_str:
            self.meta_label.setText("Select a file to inspect metadata and preview contents.")
            self.text_view.clear()
            return

        p = Path(path_str)
        try:
            st = p.lstat()
            kind = "Symlink" if p.is_symlink() else ("Directory" if p.is_dir() else "File")
            mtime = datetime.fromtimestamp(st.st_mtime).strftime("%Y-%m-%d %H:%M:%S")
            perms = stat.filemode(st.st_mode)
            self.meta_label.setText(
                f"Name: {p.name}\nType: {kind}  |  Size: {human_size(st.st_size)}\n"
                f"Modified: {mtime}  |  Perms: {perms}\nPath: {p}"
            )
        except Exception as exc:
            self.meta_label.setText(f"Path: {path_str}\nMetadata unavailable: {exc}")
            self.text_view.clear()
            return

        if p.is_dir():
            try:
                children = sorted(x.name for x in p.iterdir())[:100]
                self.text_view.setPlainText("\n".join(children) if children else "[Empty directory]")
            except Exception as exc:
                self.text_view.setPlainText(f"[Cannot list directory: {exc}]")
            return

        if p.suffix.lower() in IMAGE_EXTS and p.is_file():
            pix = QPixmap(str(p))
            if not pix.isNull():
                scaled = pix.scaled(320, 260, Qt.AspectRatioMode.KeepAspectRatio, Qt.TransformationMode.SmoothTransformation)
                self.image_label.setPixmap(scaled)
                self.image_label.setVisible(True)
                self.text_view.setPlainText(f"Image dimensions: {pix.width()} x {pix.height()} px")
                return

        if p.is_file():
            try:
                with p.open("rb") as fh:
                    chunk = fh.read(16 * 1024)
                if b"\x00" in chunk[:512]:
                    self.text_view.setPlainText(f"[Binary file — {human_size(p.stat().st_size)}]")
                else:
                    self.text_view.setPlainText(chunk.decode("utf-8", errors="replace"))
            except Exception as exc:
                self.text_view.setPlainText(f"[Cannot read file: {exc}]")
        else:
            self.text_view.setPlainText("[Broken symlink or special file]")


class SettingsDialog(QDialog):
    def __init__(self, settings: dict, parent=None) -> None:
        super().__init__(parent)
        self.setWindowTitle("AgyDesk Settings")
        self.resize(480, 360)
        self.settings = dict(settings)

        layout = QVBoxLayout(self)
        form = QFormLayout()

        self.theme_combo = QComboBox()
        self.theme_combo.addItems(["system", "dark", "light"])
        self.theme_combo.setCurrentText(self.settings.get("theme", "system"))
        form.addRow("Theme:", self.theme_combo)

        self.root_edit = QLineEdit(self.settings.get("default_root", str(Path.home())))
        form.addRow("Default Root:", self.root_edit)

        self.max_spin = QSpinBox()
        self.max_spin.setRange(50, 10000)
        self.max_spin.setValue(int(self.settings.get("max_results", 500)))
        form.addRow("Max Results:", self.max_spin)

        self.bad_exts_edit = QLineEdit(self.settings.get("bad_extensions", DEFAULT_SETTINGS["bad_extensions"]))
        form.addRow("Junk Extensions:", self.bad_exts_edit)

        self.sc_search = QLineEdit(self.settings.get("shortcut_search", "Ctrl+K"))
        form.addRow("Focus Search Shortcut:", self.sc_search)

        self.sc_preview = QLineEdit(self.settings.get("shortcut_preview", "Space"))
        form.addRow("Toggle Preview Shortcut:", self.sc_preview)

        self.sc_open = QLineEdit(self.settings.get("shortcut_open", "Return"))
        form.addRow("Open Selected Shortcut:", self.sc_open)

        self.sc_trash = QLineEdit(self.settings.get("shortcut_trash", "Delete"))
        form.addRow("Trash Selected Shortcut:", self.sc_trash)

        self.sc_settings = QLineEdit(self.settings.get("shortcut_settings", "Ctrl+,"))
        form.addRow("Settings Shortcut:", self.sc_settings)

        layout.addLayout(form)
        buttons = QDialogButtonBox(
            QDialogButtonBox.StandardButton.Ok
            | QDialogButtonBox.StandardButton.Cancel
            | QDialogButtonBox.StandardButton.RestoreDefaults
        )
        buttons.accepted.connect(self.accept)
        buttons.rejected.connect(self.reject)
        buttons.button(QDialogButtonBox.StandardButton.RestoreDefaults).clicked.connect(self._reset)
        layout.addWidget(buttons)

    def _reset(self) -> None:
        self.theme_combo.setCurrentText(DEFAULT_SETTINGS["theme"])
        self.root_edit.setText(DEFAULT_SETTINGS["default_root"])
        self.max_spin.setValue(int(DEFAULT_SETTINGS["max_results"]))
        self.bad_exts_edit.setText(DEFAULT_SETTINGS["bad_extensions"])
        self.sc_search.setText(DEFAULT_SETTINGS["shortcut_search"])
        self.sc_preview.setText(DEFAULT_SETTINGS["shortcut_preview"])
        self.sc_open.setText(DEFAULT_SETTINGS["shortcut_open"])
        self.sc_trash.setText(DEFAULT_SETTINGS["shortcut_trash"])
        self.sc_settings.setText(DEFAULT_SETTINGS["shortcut_settings"])

    def result_settings(self) -> dict:
        out = dict(self.settings)
        out["theme"] = self.theme_combo.currentText()
        out["default_root"] = self.root_edit.text().strip() or str(Path.home())
        out["max_results"] = self.max_spin.value()
        out["bad_extensions"] = self.bad_exts_edit.text().strip() or DEFAULT_SETTINGS["bad_extensions"]
        out["shortcut_search"] = self.sc_search.text().strip() or "Ctrl+K"
        out["shortcut_preview"] = self.sc_preview.text().strip() or "Space"
        out["shortcut_open"] = self.sc_open.text().strip() or "Return"
        out["shortcut_trash"] = self.sc_trash.text().strip() or "Delete"
        out["shortcut_settings"] = self.sc_settings.text().strip() or "Ctrl+,"
        return out


class AgyDeskWindow(QMainWindow):
    def __init__(self, initial_root: str | None = None) -> None:
        super().__init__()
        self.settings = load_settings()
        self.icon_provider = QFileIconProvider()
        self.persistent_worker = PersistentWorker()
        self._active_threads: list[WorkerCallThread] = []
        self._bloat_tree_root: dict[str, Any] | None = None
        self._bloat_drill_stack: list[dict[str, Any]] = []
        self._dup_groups: list[dict[str, Any]] = []
        self._dup_page: int = 0
        self._dup_page_size: int = 50
        self._protected_folders: list[str] = []
        self._shortcuts: list[QShortcut] = []

        self.setWindowTitle("AgyDesk")
        self.resize(1160, 700)
        if ICON_PATH.is_file():
            self.setWindowIcon(QIcon(str(ICON_PATH)))

        self._build_menus_and_toolbar()
        self._build_ui(initial_root or self.settings.get("default_root", str(Path.home())))
        self._apply_shortcuts()
        apply_native_palette(QApplication.instance(), self.settings.get("theme", "system"))

        self._init_index_timer = QTimer(self)
        self._init_index_timer.setSingleShot(True)
        self._init_index_timer.timeout.connect(self._warm_initial_index)
        self._init_index_timer.start(50)

    def _warm_initial_index(self) -> None:
        bin_path = resolve_agydesk_bin()
        root = self.root_edit.text().strip()
        if bin_path and bin_path.is_file() and root and os.path.isdir(root):
            self._ensure_index(force_rebuild=False)

    def _build_menus_and_toolbar(self) -> None:
        mb = self.menuBar()
        m_file = mb.addMenu("&File")
        act_browse = QAction(QIcon.fromTheme("folder-open"), "&Browse Folder...", self)
        act_browse.triggered.connect(self._browse_root)
        m_file.addAction(act_browse)

        act_reindex = QAction(QIcon.fromTheme("view-refresh"), "&Rebuild File Index", self)
        act_reindex.triggered.connect(lambda: self._ensure_index(force_rebuild=True))
        m_file.addAction(act_reindex)

        act_quit = QAction(QIcon.fromTheme("application-exit"), "&Quit", self)
        act_quit.setShortcut(QKeySequence("Ctrl+Q"))
        act_quit.triggered.connect(self.close)
        m_file.addAction(act_quit)

        m_view = mb.addMenu("&View")
        self.act_preview = QAction(QIcon.fromTheme("view-preview"), "Toggle &Preview Pane", self)
        self.act_preview.setCheckable(True)
        self.act_preview.setShortcut(QKeySequence("F11"))
        self.act_preview.triggered.connect(self._toggle_preview)
        m_view.addAction(self.act_preview)

        m_tools = mb.addMenu("&Settings")
        self.act_settings = QAction(QIcon.fromTheme("configure"), "&Preferences...", self)
        self.act_settings.setShortcut(QKeySequence(self.settings.get("shortcut_settings", "Ctrl+,")))
        self.act_settings.triggered.connect(self._open_settings)
        m_tools.addAction(self.act_settings)

        tb = QToolBar("Main Toolbar", self)
        tb.setMovable(False)
        self.addToolBar(tb)
        tb.addAction(act_browse)
        tb.addAction(act_reindex)
        tb.addSeparator()
        for idx, (icon_name, label) in enumerate([
            ("edit-find", "Search"),
            ("edit-copy", "Duplicates"),
            ("drive-harddisk", "Disk Bloat"),
            ("image-x-generic", "Similar Images"),
        ]):
            act = QAction(QIcon.fromTheme(icon_name), label, self)
            act.triggered.connect(lambda _c=False, i=idx: self.tabs.setCurrentIndex(i))
            tb.addAction(act)
        tb.addSeparator()
        tb.addAction(self.act_preview)
        tb.addAction(self.act_settings)

    def _build_ui(self, root_path: str) -> None:
        central = QWidget(self)
        self.setCentralWidget(central)
        vbox = QVBoxLayout(central)
        vbox.setContentsMargins(6, 6, 6, 6)

        root_row = QHBoxLayout()
        root_row.addWidget(QLabel("Root:"))
        self.root_edit = QLineEdit(root_path)
        btn_browse = QPushButton(QIcon.fromTheme("folder-open"), "Browse...")
        btn_browse.clicked.connect(self._browse_root)
        root_row.addWidget(self.root_edit, 1)
        root_row.addWidget(btn_browse)
        vbox.addLayout(root_row)

        self.main_splitter = QSplitter(Qt.Orientation.Horizontal)
        vbox.addWidget(self.main_splitter, 1)

        self.tabs = QTabWidget()
        self.main_splitter.addWidget(self.tabs)

        self.preview_pane = PreviewPane()
        self.preview_pane.setVisible(False)
        self.main_splitter.addWidget(self.preview_pane)
        self.main_splitter.setStretchFactor(0, 3)
        self.main_splitter.setStretchFactor(1, 1)

        # 1. Search Tab
        w_search = QWidget()
        sv = QVBoxLayout(w_search)
        srow = QHBoxLayout()
        self.query_edit = QLineEdit()
        self.query_edit.setPlaceholderText("Type for <20ms instant filename search, or press Enter for content search...")
        self.query_edit.textChanged.connect(self._on_query_text_changed)
        self.query_edit.returnPressed.connect(self._run_search)
        self.mode_combo = QComboBox()
        self.mode_combo.addItems(["both", "name", "content"])
        self.chk_instant = QCheckBox("Instant Index")
        self.chk_instant.setChecked(True)
        self.chk_case = QCheckBox("Case")
        self.chk_hidden = QCheckBox("Hidden")
        btn_go = QPushButton(QIcon.fromTheme("edit-find"), "Search")
        btn_go.clicked.connect(self._run_search)
        btn_search_trash = QPushButton(QIcon.fromTheme("user-trash"), "Trash Selected")
        btn_search_trash.setToolTip("Move selected search result(s) to Trash (Delete)")
        btn_search_trash.clicked.connect(self._trash_selected_search_hits)
        srow.addWidget(self.query_edit, 1)
        srow.addWidget(self.mode_combo)
        srow.addWidget(self.chk_instant)
        srow.addWidget(self.chk_case)
        srow.addWidget(self.chk_hidden)
        srow.addWidget(btn_go)
        srow.addWidget(btn_search_trash)
        sv.addLayout(srow)

        self.search_tree = QTreeWidget()
        self.search_tree.setHeaderLabels(["Name", "Folder", "Size", "Match", "Snippet"])
        self.search_tree.setAlternatingRowColors(True)
        self.search_tree.setRootIsDecorated(False)
        self.search_tree.setSelectionMode(QTreeWidget.SelectionMode.ExtendedSelection)
        self.search_tree.setContextMenuPolicy(Qt.ContextMenuPolicy.CustomContextMenu)
        self.search_tree.customContextMenuRequested.connect(lambda pos: self._context_menu(self.search_tree, pos))
        self.search_tree.currentItemChanged.connect(lambda cur, _prev: self._on_tree_selection_changed(cur))
        self.search_tree.installEventFilter(self)
        sv.addWidget(self.search_tree, 1)
        self.tabs.addTab(w_search, QIcon.fromTheme("edit-find"), "Search")

        # 2. Duplicates Tab
        w_dup = QWidget()
        dv = QVBoxLayout(w_dup)
        dup_guide = QLabel(
            "How to clean synced duplicates:  1) Pick your Home or root folder above.  "
            "2) (Optional) Click 'Keep Folder...' to protect your main folder (e.g. Documents).  "
            "3) Click 'Find Duplicates' (build/cache folders like target, .venv, .git are skipped).  "
            "4) Click 'Check Suggested' then 'Move Checked to Trash' (safe, reversible via Trash)."
        )
        dup_guide.setWordWrap(True)
        dv.addWidget(dup_guide)
        drow = QHBoxLayout()
        self.chk_same_name = QCheckBox("Same filename only")
        drow.addWidget(self.chk_same_name)
        drow.addWidget(QLabel("Keep:"))
        self.dup_rule_combo = QComboBox()
        self.dup_rule_combo.addItems(["Keep Best Copy (Recommended)", "Keep Newest", "Keep Oldest", "Keep Shortest Path"])
        self.dup_rule_combo.currentIndexChanged.connect(self._reapply_dup_rules)
        drow.addWidget(self.dup_rule_combo)
        btn_protect = QPushButton(QIcon.fromTheme("folder-locked"), "Keep Folder...")
        btn_protect.setToolTip("Protect a primary folder so copies in other folders are marked for removal")
        btn_protect.clicked.connect(self._add_protected_folder)
        drow.addWidget(btn_protect)
        drow.addStretch(1)
        btn_dup = QPushButton(QIcon.fromTheme("edit-copy"), "Find Duplicates")
        btn_dup.clicked.connect(self._run_duplicates)
        drow.addWidget(btn_dup)
        dv.addLayout(drow)

        self.protected_label = QLabel("Protected keep folders: (none)")
        self.protected_label.setWordWrap(True)
        dv.addWidget(self.protected_label)

        d_actions = QHBoxLayout()
        btn_sel_rec = QPushButton("Check Suggested")
        btn_sel_rec.clicked.connect(self._select_recommended_deletions)
        btn_keep_first = QPushButton("Keep 1st & Check Rest")
        btn_keep_first.setToolTip("In every group, keep the 1st file unchecked and check all other copies")
        btn_keep_first.clicked.connect(self._keep_first_check_rest)
        btn_keep_this = QPushButton("Keep This & Trash Rest")
        btn_keep_this.setToolTip("Keep the currently highlighted file and move all other copies in its group to Trash")
        btn_keep_this.clicked.connect(self._keep_selected_trash_rest)
        btn_trash_dups = QPushButton(QIcon.fromTheme("user-trash"), "Move Checked to Trash")
        btn_trash_dups.clicked.connect(self._trash_selected_dups)
        btn_hardlink = QPushButton(QIcon.fromTheme("insert-link"), "Replace with Hardlinks")
        btn_hardlink.clicked.connect(self._replace_selected_with_hardlinks)
        btn_export = QPushButton(QIcon.fromTheme("document-save"), "Export Cleanup Script")
        btn_export.clicked.connect(self._export_cleanup_script)
        d_actions.addWidget(btn_sel_rec)
        d_actions.addWidget(btn_keep_first)
        d_actions.addWidget(btn_keep_this)
        d_actions.addWidget(btn_trash_dups)
        d_actions.addStretch(1)
        d_actions2 = QHBoxLayout()
        d_actions2.addWidget(btn_hardlink)
        d_actions2.addWidget(btn_export)
        d_actions2.addStretch(1)
        self.btn_dup_prev = QPushButton("◀ Prev")
        self.btn_dup_prev.clicked.connect(lambda: self._set_dup_page(self._dup_page - 1))
        self.lbl_dup_page = QLabel("Page 1/1")
        self.btn_dup_next = QPushButton("Next ▶")
        self.btn_dup_next.clicked.connect(lambda: self._set_dup_page(self._dup_page + 1))
        d_actions2.addWidget(self.btn_dup_prev)
        d_actions2.addWidget(self.lbl_dup_page)
        d_actions2.addWidget(self.btn_dup_next)
        dv.addLayout(d_actions)
        dv.addLayout(d_actions2)
        d_actions.addWidget(self.btn_dup_prev)
        d_actions.addWidget(self.lbl_dup_page)
        d_actions.addWidget(self.btn_dup_next)
        dv.addLayout(d_actions)

        self.dup_tree = QTreeWidget()
        self.dup_tree.setHeaderLabels(["Group / File", "Size", "Status / Hash", "One-Click"])
        self.dup_tree.header().setStretchLastSection(False)
        self.dup_tree.header().setSectionResizeMode(0, self.dup_tree.header().ResizeMode.Stretch)
        self.dup_tree.setColumnWidth(1, 90)
        self.dup_tree.setColumnWidth(2, 130)
        self.dup_tree.setColumnWidth(3, 145)
        self.dup_tree.setAlternatingRowColors(True)
        self.dup_tree.currentItemChanged.connect(lambda cur, _prev: self._on_tree_selection_changed(cur))
        self.dup_tree.itemClicked.connect(self._on_dup_tree_clicked)
        self.dup_tree.installEventFilter(self)
        dv.addWidget(self.dup_tree, 1)
        self.tabs.addTab(w_dup, QIcon.fromTheme("edit-copy"), "Duplicates")

        # 3. Disk Bloat Tab (DESK-3 Treemap + DESK-4 Smart Junk)
        w_bloat = QWidget()
        bv = QVBoxLayout(w_bloat)
        brow = QHBoxLayout()
        btn_bloat = QPushButton(QIcon.fromTheme("drive-harddisk"), "Scan Disk Bloat")
        btn_bloat.clicked.connect(self._run_bloat)
        brow.addWidget(btn_bloat)
        self.btn_tm_root = QPushButton(QIcon.fromTheme("go-home"), "Root")
        self.btn_tm_root.clicked.connect(self._treemap_root)
        self.btn_tm_up = QPushButton(QIcon.fromTheme("go-up"), "Up")
        self.btn_tm_up.clicked.connect(self._treemap_up)
        self.treemap_crumbs = QLabel("Path: /")
        brow.addWidget(self.btn_tm_root)
        brow.addWidget(self.btn_tm_up)
        brow.addWidget(self.treemap_crumbs, 1)
        btn_sel_junk = QPushButton("Select All Junk")
        btn_sel_junk.clicked.connect(self._select_all_junk)
        btn_trash_junk = QPushButton(QIcon.fromTheme("user-trash"), "Trash Selected Junk")
        btn_trash_junk.clicked.connect(self._trash_selected_junk)
        brow.addWidget(btn_sel_junk)
        brow.addWidget(btn_trash_junk)
        bv.addLayout(brow)

        bloat_split = QSplitter(Qt.Orientation.Vertical)
        self.treemap_widget = TreemapWidget()
        self.treemap_widget.node_drilled.connect(self._on_treemap_drilled)
        self.treemap_widget.file_selected.connect(self._preview_if_visible)
        self.treemap_widget.path_trashed.connect(lambda _p: self._run_bloat())
        bloat_split.addWidget(self.treemap_widget)

        self.bloat_tree = QTreeWidget()
        self.bloat_tree.setHeaderLabels(["Category / Path", "Size"])
        self.bloat_tree.setAlternatingRowColors(True)
        self.bloat_tree.currentItemChanged.connect(lambda cur, _prev: self._on_tree_selection_changed(cur))
        self.bloat_tree.installEventFilter(self)
        bloat_split.addWidget(self.bloat_tree)
        bloat_split.setSizes([240, 300])
        bv.addWidget(bloat_split, 1)
        self.tabs.addTab(w_bloat, QIcon.fromTheme("drive-harddisk"), "Disk Bloat")

        # 4. Similar Images Tab
        w_sim = QWidget()
        iv = QVBoxLayout(w_sim)
        irow = QHBoxLayout()
        irow.addWidget(QLabel("Max Hamming Distance:"))
        self.sim_dist = QSpinBox()
        self.sim_dist.setRange(0, 16)
        self.sim_dist.setValue(8)
        btn_sim = QPushButton(QIcon.fromTheme("image-x-generic"), "Scan Similar Images")
        btn_sim.clicked.connect(self._run_similar)
        irow.addWidget(self.sim_dist)
        irow.addStretch(1)
        irow.addWidget(btn_sim)
        iv.addLayout(irow)
        self.sim_tree = QTreeWidget()
        self.sim_tree.setHeaderLabels(["Image Group / Path"])
        self.sim_tree.setAlternatingRowColors(True)
        self.sim_tree.currentItemChanged.connect(lambda cur, _prev: self._on_tree_selection_changed(cur))
        self.sim_tree.installEventFilter(self)
        iv.addWidget(self.sim_tree, 1)
        self.tabs.addTab(w_sim, QIcon.fromTheme("image-x-generic"), "Similar Images")

        self.statusBar().showMessage("Ready (KDE Breeze Native)")

    def _apply_shortcuts(self) -> None:
        for sc in self._shortcuts:
            sc.setParent(None)
            sc.deleteLater()
        self._shortcuts.clear()

        sc_search = QShortcut(QKeySequence(self.settings.get("shortcut_search", "Ctrl+K")), self)
        sc_search.setObjectName("shortcut_search")
        sc_search.activated.connect(self._focus_search)
        self._shortcuts.append(sc_search)

        self.act_settings.setShortcut(QKeySequence(self.settings.get("shortcut_settings", "Ctrl+,")))

        preview_seq = self.settings.get("shortcut_preview", "Space").strip() or "Space"
        if preview_seq.lower() == "space":
            self.act_preview.setShortcuts([QKeySequence("F11")])
        else:
            self.act_preview.setShortcuts([QKeySequence(preview_seq), QKeySequence("F11")])

        open_seq = self.settings.get("shortcut_open", "Return").strip() or "Return"
        trash_seq = self.settings.get("shortcut_trash", "Delete").strip() or "Delete"

        trees = (self.search_tree, self.dup_tree, self.bloat_tree, self.sim_tree)
        if open_seq.lower() in ("return", "enter"):
            for tree in trees:
                sc = QShortcut(QKeySequence("Return"), tree, context=Qt.ShortcutContext.WidgetWithChildrenShortcut)
                sc.setObjectName("shortcut_open")
                sc.activated.connect(lambda t=tree: self._open_selected_in_tree(t))
                self._shortcuts.append(sc)
        else:
            sc_open = QShortcut(QKeySequence(open_seq), self, context=Qt.ShortcutContext.WindowShortcut)
            sc_open.setObjectName("shortcut_open")
            sc_open.activated.connect(self._open_active_selected)
            self._shortcuts.append(sc_open)

        if trash_seq.lower() in ("del", "delete", "backspace"):
            for tree in trees:
                sc = QShortcut(QKeySequence(trash_seq), tree, context=Qt.ShortcutContext.WidgetWithChildrenShortcut)
                sc.setObjectName("shortcut_trash")
                sc.activated.connect(lambda t=tree: self._trash_selected_in_tree(t))
                self._shortcuts.append(sc)
        else:
            sc_trash = QShortcut(QKeySequence(trash_seq), self, context=Qt.ShortcutContext.WindowShortcut)
            sc_trash.setObjectName("shortcut_trash")
            sc_trash.activated.connect(self._trash_active_selected)
            self._shortcuts.append(sc_trash)

        self.installEventFilter(self)

    def _trash_highlighted_in_tree(self, tree: QTreeWidget) -> None:
        item = tree.currentItem()
        if item is None:
            return
        path = item.data(0, Qt.ItemDataRole.UserRole)
        if not isinstance(path, str) or not path:
            return
        if move_to_trash(path):
            parent = item.parent()
            if parent is not None:
                parent.removeChild(item)
            else:
                idx = tree.indexOfTopLevelItem(item)
                if idx >= 0:
                    tree.takeTopLevelItem(idx)
            self.statusBar().showMessage(f"Moved to Trash: {Path(path).name}", 3000)

    def _open_selected_in_tree(self, tree: QTreeWidget) -> None:
        path = self._selected_path_from_tree(tree)
        if path:
            open_path_native(path)

    def _open_active_selected(self) -> None:
        tree = self._active_tree()
        if tree is not None:
            self._open_selected_in_tree(tree)

    def _trash_active_selected(self) -> None:
        tree = self._active_tree()
        if tree is not None:
            self._trash_selected_in_tree(tree)

    def eventFilter(self, obj, event) -> bool:
        if event.type() == QEvent.Type.KeyPress:
            focus_w = QApplication.focusWidget()
            is_text_input = isinstance(focus_w, (QLineEdit, QPlainTextEdit, QSpinBox))
            key = event.key()
            prev_seq = self.settings.get("shortcut_preview", "Space").lower()
            if not is_text_input and prev_seq == "space" and key == Qt.Key.Key_Space and event.modifiers() == Qt.KeyboardModifier.NoModifier:
                self._toggle_preview()
                return True
            if obj in (self.search_tree, self.dup_tree, self.bloat_tree, self.sim_tree):
                open_seq = self.settings.get("shortcut_open", "Return").lower()
                if key == Qt.Key.Key_Enter and open_seq in ("return", "enter"):
                    self._open_selected_in_tree(obj)
                    return True
                if key == Qt.Key.Key_Delete:
                    self._trash_highlighted_in_tree(obj)
                    return True
        return super().eventFilter(obj, event)

    def _focus_search(self) -> None:
        self.tabs.setCurrentIndex(0)
        self.query_edit.setFocus()
        self.query_edit.selectAll()

    def _toggle_preview(self) -> None:
        visible = not self.preview_pane.isVisible()
        self.preview_pane.setVisible(visible)
        self.act_preview.setChecked(visible)
        if visible:
            tree = self._active_tree()
            if tree:
                path = self._selected_path_from_tree(tree)
                if path:
                    self.preview_pane.preview_file(path)

    def _active_tree(self) -> QTreeWidget | None:
        idx = self.tabs.currentIndex()
        return [self.search_tree, self.dup_tree, self.bloat_tree, self.sim_tree][idx] if idx < 4 else None

    def _selected_path_from_tree(self, tree: QTreeWidget) -> str | None:
        cur = tree.currentItem()
        if not cur:
            return None
        val = cur.data(0, Qt.ItemDataRole.UserRole)
        if isinstance(val, str) and val:
            return val
        txt = cur.text(0)
        if os.path.exists(txt):
            return txt
        return None

    def _on_tree_selection_changed(self, item: QTreeWidgetItem | None) -> None:
        if not item:
            return
        path = item.data(0, Qt.ItemDataRole.UserRole)
        if not isinstance(path, str) or not path:
            t = item.text(0)
            path = t if os.path.exists(t) else None
        if path and self.preview_pane.isVisible():
            self.preview_pane.preview_file(path)

    def _preview_if_visible(self, path: str) -> None:
        if not self.preview_pane.isVisible():
            self.preview_pane.setVisible(True)
            self.act_preview.setChecked(True)
        self.preview_pane.preview_file(path)

    def _trash_selected_in_tree(self, tree: QTreeWidget) -> None:
        item = tree.currentItem()
        if not item:
            return
        path = self._selected_path_from_tree(tree)
        if path and move_to_trash(path):
            parent = item.parent()
            if parent:
                parent.removeChild(item)
            else:
                idx = tree.indexOfTopLevelItem(item)
                if idx >= 0:
                    tree.takeTopLevelItem(idx)
            self.statusBar().showMessage(f"Moved to Trash: {path}")

    def _browse_root(self) -> None:
        folder = QFileDialog.getExistingDirectory(self, "Select Search Root", self.root_edit.text())
        if folder:
            self.root_edit.setText(folder)
            self._ensure_index(force_rebuild=False)

    def _open_settings(self) -> None:
        dlg = SettingsDialog(self.settings, self)
        if dlg.exec() == QDialog.DialogCode.Accepted:
            self.settings = dlg.result_settings()
            save_settings(self.settings)
            apply_native_palette(QApplication.instance(), self.settings.get("theme", "system"))
            self._apply_shortcuts()

    def _start_worker(self, method: str, params: dict[str, Any], on_done) -> None:
        self.statusBar().showMessage("Working...")
        th = WorkerCallThread(self.persistent_worker, method, params)
        self._active_threads.append(th)

        def _cleanup_done(res: object) -> None:
            if th in self._active_threads:
                self._active_threads.remove(th)
            on_done(res)

        def _cleanup_err(err: str) -> None:
            if th in self._active_threads:
                self._active_threads.remove(th)
            self.statusBar().showMessage(f"Error: {err}")

        th.finished_result.connect(_cleanup_done)
        th.failed.connect(_cleanup_err)
        th.start()

    def _ensure_index(self, force_rebuild: bool = False) -> None:
        self._start_worker(
            "index_ensure",
            {
                "root": self.root_edit.text(),
                "include_hidden": self.chk_hidden.isChecked(),
                "respect_gitignore": True,
                "force_rebuild": force_rebuild,
            },
            lambda res: self.statusBar().showMessage(
                f"Index ready: {res.get('count', 0)} entries ({'cached' if res.get('from_cache') else 'built'} in {res.get('elapsed_ms', 0)} ms)"
            ),
        )

    def query_index_sync(self, query: str, root: str | None = None, cache_path: str | None = None) -> tuple[list[dict], float]:
        """Query the persistent Rust worker's in-memory FileIndex and return (hits, elapsed_ms)."""
        if self.persistent_worker.is_busy():
            return [], 0.0
        t0 = time.perf_counter()
        res = self.persistent_worker.request(
            "index_search",
            {
                "root": root or self.root_edit.text(),
                "query": query,
                "limit": int(self.settings.get("max_results", 500)),
                "include_hidden": self.chk_hidden.isChecked(),
                "respect_gitignore": True,
                **({"cache_path": cache_path} if cache_path else {}),
            },
        )
        wall_ms = (time.perf_counter() - t0) * 1000.0
        return res.get("hits", []), wall_ms

    def _filter_instant_hits(self, q: str, hits: list) -> list:
        import fnmatch

        case_sens = self.chk_case.isChecked()
        inc_hidden = self.chk_hidden.isChecked()
        has_wildcard = "*" in q or "?" in q
        pat = q if case_sens else q.lower()
        is_ext = (not has_wildcard) and q.startswith(".") and " " not in q and "/" not in q
        out = []
        for h in hits:
            p = Path(h["path"])
            if not inc_hidden and any(part.startswith(".") for part in p.parts):
                continue
            name = p.name if case_sens else p.name.lower()
            if has_wildcard:
                if not fnmatch.fnmatchcase(name, pat):
                    continue
            elif is_ext:
                if not name.endswith(pat):
                    continue
            out.append(h)
        return out

    def _on_query_text_changed(self, text: str) -> None:
        q = text.strip()
        if not q:
            self.search_tree.clear()
            return
        if not self.chk_instant.isChecked() or self.mode_combo.currentText() == "content":
            return
        try:
            parts = [p for p in re.split(r"[*?]+", q) if p] if ("*" in q or "?" in q) else [q]
            seed = max(parts, key=len) if parts else ""
            hits, wall_ms = self.query_index_sync(seed)
            hits = self._filter_instant_hits(q, hits)
            self._populate_search(hits, elapsed_ms=wall_ms)
        except Exception as exc:
            self.statusBar().showMessage(f"Index search note: {exc}")

    def _run_search(self) -> None:
        q = self.query_edit.text().strip()
        if not q:
            return
        mode = self.mode_combo.currentText()
        has_wildcard = "*" in q or "?" in q
        if mode == "name" and self.chk_instant.isChecked():
            try:
                parts = [p for p in re.split(r"[*?]+", q) if p] if has_wildcard else [q]
                seed = max(parts, key=len) if parts else ""
                hits, wall_ms = self.query_index_sync(seed)
                hits = self._filter_instant_hits(q, hits)
                self._populate_search(hits, elapsed_ms=wall_ms)
                return
            except Exception:
                pass
        self._start_worker(
            "search",
            {
                "root": self.root_edit.text(),
                "query": q,
                "mode": mode,
                "case_sensitive": self.chk_case.isChecked(),
                "include_hidden": self.chk_hidden.isChecked(),
                "max_results": int(self.settings.get("max_results", 500)),
            },
            self._populate_search,
        )

    def _populate_search(self, hits: list, elapsed_ms: float | None = None) -> None:
        self.search_tree.clear()
        for h in hits:
            p = Path(h["path"])
            item = QTreeWidgetItem([
                p.name,
                str(p.parent),
                human_size(int(h.get("size", 0))),
                h.get("match_kind", "Index"),
                h.get("snippet") or "",
            ])
            item.setData(0, Qt.ItemDataRole.UserRole, str(p))
            self.search_tree.addTopLevelItem(item)
        if self.search_tree.topLevelItemCount() > 0:
            self.search_tree.setCurrentItem(self.search_tree.topLevelItem(0))
        if elapsed_ms is not None:
            self.statusBar().showMessage(f"Found {len(hits)} result(s) in {elapsed_ms:.2f} ms.")
        else:
            self.statusBar().showMessage(f"Found {len(hits)} result(s).")

    def _trash_selected_search_hits(self) -> None:
        selected = self.search_tree.selectedItems()
        if not selected:
            cur = self.search_tree.currentItem()
            if cur is not None:
                selected = [cur]
        items_paths = [
            (it, it.data(0, Qt.ItemDataRole.UserRole))
            for it in selected
            if isinstance(it.data(0, Qt.ItemDataRole.UserRole), str) and it.data(0, Qt.ItemDataRole.UserRole)
        ]
        if not items_paths:
            self.statusBar().showMessage("Select one or more search results first.", 3000)
            return
        missing = {p for _, p in items_paths if not Path(p).exists()}
        paths = [p for _, p in items_paths if p not in missing]
        self.statusBar().showMessage(f"Moving {len(paths)} search result(s) to Trash...", 0)
        thread = TrashBatchThread(paths, self._batch_trash_paths)
        if not hasattr(self, "_trash_threads"):
            self._trash_threads: list[QThread] = []
        self._trash_threads.append(thread)

        def _on_done(trashed_set: set[str]) -> None:
            if thread in self._trash_threads:
                self._trash_threads.remove(thread)
            to_remove = trashed_set | missing
            self.search_tree.setUpdatesEnabled(False)
            try:
                for it, p in items_paths:
                    if p in to_remove:
                        idx = self.search_tree.indexOfTopLevelItem(it)
                        if idx >= 0:
                            self.search_tree.takeTopLevelItem(idx)
            except RuntimeError:
                pass
            finally:
                self.search_tree.setUpdatesEnabled(True)
            msg = f"Moved {len(trashed_set)} search result(s) to Trash."
            if missing:
                msg += f" ({len(missing)} already missing—rebuild index to refresh.)"
            self.statusBar().showMessage(msg, 4500)

        thread.finished_trash.connect(_on_done)
        thread.finished.connect(thread.deleteLater)
        thread.start()

    def _dup_rule_key(self) -> str:
        mapping = {
            0: "smart",
            1: "keep_newest",
            2: "keep_oldest",
            3: "keep_shortest_path",
        }
        return mapping.get(self.dup_rule_combo.currentIndex(), "smart")

    def _add_protected_folder(self) -> None:
        from PyQt6.QtWidgets import QListView, QTreeView

        dlg = QFileDialog(self, "Protect Reference Folders", self.root_edit.text())
        dlg.setFileMode(QFileDialog.FileMode.Directory)
        dlg.setOption(QFileDialog.Option.ShowDirsOnly, True)
        dlg.setOption(QFileDialog.Option.DontUseNativeDialog, True)
        for view_cls in (QListView, QTreeView):
            for view in dlg.findChildren(view_cls):
                view.setSelectionMode(QTreeWidget.SelectionMode.ExtendedSelection)
        if dlg.exec() != QDialog.DialogCode.Accepted:
            return
        added = False
        for folder in dlg.selectedFiles():
            if folder and folder not in self._protected_folders:
                self._protected_folders.append(folder)
                added = True
        if added:
            self.protected_label.setText("Protected reference folders: " + ", ".join(self._protected_folders))
            if self._dup_groups:
                self._run_duplicates()

    def _run_duplicates(self) -> None:
        self._start_worker(
            "duplicates",
            {
                "root": self.root_edit.text(),
                "same_name": self.chk_same_name.isChecked(),
                "include_hidden": self.chk_hidden.isChecked(),
                "rule": self._dup_rule_key(),
                "protected_roots": list(self._protected_folders),
                "excluded_dirs": self.settings.get(
                    "excluded_dirs", ["target", ".venv", "node_modules", ".git", ".cache", "__pycache__"]
                ),
            },
            self._populate_duplicates,
        )

    def _reapply_dup_rules(self) -> None:
        if self._dup_groups:
            self._run_duplicates()

    def _populate_duplicates(self, payload: Any) -> None:
        self.dup_tree.clear()
        if isinstance(payload, dict):
            groups = payload.get("groups", [])
            stats = payload.get("stats", {})
        else:
            groups = payload or []
            stats = {}
        self._dup_groups = groups
        self.dup_tree.setUpdatesEnabled(False)
        for idx, g in enumerate(groups[:50], 1):
            top = QTreeWidgetItem([
                f"Group {idx} ({len(g['files'])} files)",
                human_size(int(g.get("size", 0))),
                g["hash"][:12],
            ])
            entries = g.get("entries") or [{"path": f, "recommended_keep": i == 0, "suggestion_reason": ""} for i, f in enumerate(g["files"])]
            self.dup_tree.addTopLevelItem(top)
            for ent in entries:
                fpath = ent["path"]
                keep = bool(ent.get("recommended_keep"))
                reason = ent.get("suggestion_reason", "")
                badge = "PROTECTED/KEEP" if ent.get("protected") else ("KEEP" if keep else "DELETE")
                child = QTreeWidgetItem([fpath, "", f"{badge} — {reason}"])
                child.setData(0, Qt.ItemDataRole.UserRole, fpath)
                child.setFlags(child.flags() | Qt.ItemFlag.ItemIsUserCheckable)
                child.setCheckState(0, Qt.CheckState.Unchecked)
                top.addChild(child)
                if idx <= 50:
                    btn_row_keep = QPushButton("Keep & Trash Rest")
                    btn_row_keep.setToolTip("Keep this file and move all other copies in this group to Trash")
                    btn_row_keep.clicked.connect(lambda _=False, it=child: self._keep_item_trash_rest(it))
                    self.dup_tree.setItemWidget(child, 3, btn_row_keep)
        self.dup_tree.expandAll()
        self.dup_tree.setUpdatesEnabled(True)
        hits = stats.get("cache_hits", 0)
        self._dup_has_more = len(groups) > 50
        self.statusBar().showMessage(f"Found {len(groups)} duplicate group(s) (BLAKE3 cache hits: {hits}).")

    def _on_dup_tree_clicked(self, item: QTreeWidgetItem, col: int) -> None:
        if col == 3 and item is not None and item.parent() is not None:
            self._keep_item_trash_rest(item)

    def _keep_item_trash_rest(self, item: QTreeWidgetItem) -> None:
        if item is None or item.parent() is None:
            self.statusBar().showMessage("Select a file inside a duplicate group first.", 3000)
            return
        grp = item.parent()
        keep_path = item.data(0, Qt.ItemDataRole.UserRole)
        others = [
            grp.child(j)
            for j in range(grp.childCount())
            if grp.child(j) is not None and grp.child(j) is not item
        ]
        if not others:
            return
        paths = [
            ch.data(0, Qt.ItemDataRole.UserRole)
            for ch in others
            if isinstance(ch.data(0, Qt.ItemDataRole.UserRole), str) and ch.data(0, Qt.ItemDataRole.UserRole)
        ]
        self.statusBar().showMessage(f"Moving {len(paths)} duplicate(s) to Trash...", 0)
        thread = TrashBatchThread(paths, self._batch_trash_paths)
        if not hasattr(self, "_trash_threads"):
            self._trash_threads: list[QThread] = []
        self._trash_threads.append(thread)

        def _on_done(trashed_set: set[str]) -> None:
            if thread in self._trash_threads:
                self._trash_threads.remove(thread)
            try:
                for ch in others:
                    p = ch.data(0, Qt.ItemDataRole.UserRole)
                    if p in trashed_set:
                        grp.removeChild(ch)
                if grp.childCount() <= 1:
                    idx = self.dup_tree.indexOfTopLevelItem(grp)
                    if idx >= 0:
                        self.dup_tree.takeTopLevelItem(idx)
            except RuntimeError:
                pass
            self.statusBar().showMessage(
                f"Kept {Path(str(keep_path)).name}; moved {len(trashed_set)} other(s) to Trash", 3500
            )
            if self.dup_tree.topLevelItemCount() == 0 and getattr(self, "_dup_has_more", False):
                self._dup_has_more = False
                QTimer.singleShot(100, self._run_duplicates)

        thread.finished_trash.connect(_on_done)
        thread.finished.connect(thread.deleteLater)
        thread.start()

    def _batch_trash_paths(self, paths: list[str]) -> set[str]:
        trashed_set: set[str] = set()
        if not paths:
            return trashed_set
        fallback: list[str] = []
        for p in paths:
            try:
                res = QtCore.QFile.moveToTrash(str(p))
                ok = res[0] if isinstance(res, tuple) else bool(res)
                if ok:
                    trashed_set.add(p)
                    continue
            except Exception:
                pass
            fallback.append(p)
        if not fallback:
            return trashed_set
        if shutil.which("gio"):
            for k in range(0, len(fallback), 100):
                chunk = fallback[k : k + 100]
                try:
                    res = subprocess.run(
                        ["gio", "trash", *chunk],
                        stdout=subprocess.DEVNULL,
                        stderr=subprocess.DEVNULL,
                        timeout=30,
                    )
                    if res.returncode == 0:
                        trashed_set.update(chunk)
                        continue
                except subprocess.TimeoutExpired:
                    pass
                for p in chunk:
                    if move_to_trash(p):
                        trashed_set.add(p)
        else:
            for p in fallback:
                if move_to_trash(p):
                    trashed_set.add(p)
        return trashed_set

    def _keep_selected_trash_rest(self) -> None:
        item = self.dup_tree.currentItem()
        if item is None or item.parent() is None:
            self.statusBar().showMessage("Select a file inside a duplicate group first.", 3000)
            return
        self._keep_item_trash_rest(item)

    def _keep_first_check_rest(self) -> None:
        for i in range(self.dup_tree.topLevelItemCount()):
            grp = self.dup_tree.topLevelItem(i)
            if grp is None:
                continue
            for j in range(grp.childCount()):
                ch = grp.child(j)
                if ch is not None:
                    ch.setCheckState(0, Qt.CheckState.Unchecked if j == 0 else Qt.CheckState.Checked)

    def _select_recommended_deletions(self) -> None:
        count = 0
        for i in range(self.dup_tree.topLevelItemCount()):
            top = self.dup_tree.topLevelItem(i)
            for j in range(top.childCount()):
                child = top.child(j)
                status = child.text(2)
                if status.startswith("DELETE"):
                    child.setCheckState(0, Qt.CheckState.Unchecked)
                    count += 1
                else:
                    child.setCheckState(0, Qt.CheckState.Unchecked)
        self.statusBar().showMessage(f"Selected {count} recommended duplicate(s) for deletion.")

    def _trash_selected_dups(self) -> None:
        checked_items: list[tuple[QTreeWidgetItem, QTreeWidgetItem, str]] = []
        for i in range(self.dup_tree.topLevelItemCount()):
            top = self.dup_tree.topLevelItem(i)
            for j in range(top.childCount()):
                child = top.child(j)
                if child.checkState(0) == Qt.CheckState.Checked:
                    path = child.data(0, Qt.ItemDataRole.UserRole)
                    if isinstance(path, str) and path:
                        checked_items.append((top, child, path))
        if not checked_items:
            return

        paths = [p for _, _, p in checked_items]
        self.statusBar().showMessage(f"Moving {len(paths)} checked duplicate(s) to Trash...", 0)
        thread = TrashBatchThread(paths, self._batch_trash_paths)
        if not hasattr(self, "_trash_threads"):
            self._trash_threads: list[QThread] = []
        self._trash_threads.append(thread)

        def _on_done(trashed_set: set[str]) -> None:
            if thread in self._trash_threads:
                self._trash_threads.remove(thread)
            try:
                for top, child, p in reversed(checked_items):
                    if p in trashed_set:
                        top.removeChild(child)
                for i in range(self.dup_tree.topLevelItemCount() - 1, -1, -1):
                    top = self.dup_tree.topLevelItem(i)
                    if top is not None and top.childCount() <= 1:
                        self.dup_tree.takeTopLevelItem(i)
            except RuntimeError:
                pass
            self.statusBar().showMessage(f"Moved {len(trashed_set)} duplicate(s) to Trash.", 3500)
            if self.dup_tree.topLevelItemCount() == 0 and getattr(self, "_dup_has_more", False):
                self._dup_has_more = False
                QTimer.singleShot(100, self._run_duplicates)

        thread.finished_trash.connect(_on_done)
        thread.finished.connect(thread.deleteLater)
        thread.start()

    def _replace_selected_with_hardlinks(self) -> None:
        linked = 0
        for i in range(self.dup_tree.topLevelItemCount()):
            top = self.dup_tree.topLevelItem(i)
            orig = None
            for j in range(top.childCount()):
                child = top.child(j)
                if not child.text(2).startswith("DELETE"):
                    orig = child.data(0, Qt.ItemDataRole.UserRole)
                    break
            if not orig and top.childCount() > 0:
                orig = top.child(0).data(0, Qt.ItemDataRole.UserRole)
            if not orig:
                continue
            for j in range(top.childCount()):
                child = top.child(j)
                if child.checkState(0) == Qt.CheckState.Checked:
                    dup = child.data(0, Qt.ItemDataRole.UserRole)
                    if dup and dup != orig:
                        if self.persistent_worker.is_busy():
                            self.statusBar().showMessage("Worker is busy, please wait...")
                            return
                        try:
                            self.persistent_worker.request("replace_hardlink", {"original": orig, "duplicate": dup})
                            linked += 1
                        except Exception as exc:
                            self.statusBar().showMessage(f"Hardlink failed: {exc}")
        self.statusBar().showMessage(f"Replaced {linked} duplicate(s) with hardlinks.")

    def _export_cleanup_script(self) -> None:
        if not self._dup_groups:
            return
        out_path, _ = QFileDialog.getSaveFileName(self, "Export Cleanup Script", str(Path.home() / "agydesk_cleanup.sh"), "Shell Script (*.sh)")
        if not out_path:
            return
        groups_payload = []
        for g in self._dup_groups:
            entries = g.get("entries") or []
            keeps = [e["path"] for e in entries if e.get("recommended_keep")]
            dels = [e["path"] for e in entries if not e.get("recommended_keep")]
            if keeps and dels:
                groups_payload.append([keeps[0], *dels])
            elif len(g.get("files", [])) >= 2:
                groups_payload.append(g["files"])
        if self.persistent_worker.is_busy():
            self.statusBar().showMessage("Worker is busy, please wait...")
            return
        try:
            self.persistent_worker.request("export_cleanup_script", {"groups": groups_payload, "out_path": out_path})
            self.statusBar().showMessage(f"Exported cleanup script to {out_path}")
        except Exception as exc:
            QMessageBox.warning(self, "Export Failed", str(exc))

    def _run_bloat(self) -> None:
        bad_raw = self.settings.get("bad_extensions", DEFAULT_SETTINGS["bad_extensions"])
        bad_exts = [s.strip() for s in bad_raw.split(",") if s.strip()]
        self._start_worker(
            "bloat",
            {"root": self.root_edit.text(), "top": 50, "bad_extensions": bad_exts},
            self._populate_bloat,
        )

    def _populate_bloat(self, rep: dict) -> None:
        self.bloat_tree.clear()
        self._bloat_tree_root = rep.get("tree")
        self._bloat_drill_stack = [self._bloat_tree_root] if self._bloat_tree_root else []
        self._refresh_treemap_view()

        top_files = QTreeWidgetItem([f"Largest Files ({len(rep.get('largest_files', []))})", ""])
        for p, sz in rep.get("largest_files", []):
            child = QTreeWidgetItem([p, human_size(int(sz))])
            child.setData(0, Qt.ItemDataRole.UserRole, p)
            top_files.addChild(child)
        self.bloat_tree.addTopLevelItem(top_files)

        junk_sections = [
            ("Empty Directories", rep.get("empty_dirs", [])),
            ("Zero-Byte Files", rep.get("zero_byte_files", [])),
            ("Broken Symlinks", rep.get("broken_symlinks", [])),
            ("Bad Extensions", rep.get("bad_extensions", [])),
        ]
        for label, paths in junk_sections:
            cat = QTreeWidgetItem([f"{label} ({len(paths)})", ""])
            for p in paths:
                child = QTreeWidgetItem([p, "Junk"])
                child.setData(0, Qt.ItemDataRole.UserRole, p)
                child.setFlags(child.flags() | Qt.ItemFlag.ItemIsUserCheckable)
                child.setCheckState(0, Qt.CheckState.Unchecked)
                cat.addChild(child)
            self.bloat_tree.addTopLevelItem(cat)

        self.bloat_tree.expandAll()
        self.statusBar().showMessage("Disk bloat scan complete.")

    def _refresh_treemap_view(self) -> None:
        if not self._bloat_drill_stack:
            self.treemap_widget.set_node(None)
            self.treemap_crumbs.setText("Path: /")
            return
        cur = self._bloat_drill_stack[-1]
        self.treemap_widget.set_node(cur)
        crumbs = " > ".join(n.get("name", "") for n in self._bloat_drill_stack)
        self.treemap_crumbs.setText(f"{crumbs} ({human_size(int(cur.get('size', 0)))})")

    def _on_treemap_drilled(self, node: dict) -> None:
        self._bloat_drill_stack.append(node)
        self._refresh_treemap_view()

    def _treemap_root(self) -> None:
        if self._bloat_tree_root:
            self._bloat_drill_stack = [self._bloat_tree_root]
            self._refresh_treemap_view()

    def _treemap_up(self) -> None:
        if len(self._bloat_drill_stack) > 1:
            self._bloat_drill_stack.pop()
            self._refresh_treemap_view()

    def _select_all_junk(self) -> None:
        count = 0
        for i in range(1, self.bloat_tree.topLevelItemCount()):
            cat = self.bloat_tree.topLevelItem(i)
            for j in range(cat.childCount()):
                child = cat.child(j)
                child.setCheckState(0, Qt.CheckState.Checked)
                count += 1
        self.statusBar().showMessage(f"Selected {count} junk item(s).")

    def _trash_selected_junk(self) -> None:
        trashed = 0
        for i in range(1, self.bloat_tree.topLevelItemCount()):
            cat = self.bloat_tree.topLevelItem(i)
            for j in range(cat.childCount() - 1, -1, -1):
                child = cat.child(j)
                if child.checkState(0) == Qt.CheckState.Checked:
                    path = child.data(0, Qt.ItemDataRole.UserRole)
                    if path and move_to_trash(path):
                        cat.removeChild(child)
                        trashed += 1
        self.statusBar().showMessage(f"Moved {trashed} junk item(s) to Trash.")

    def _run_similar(self) -> None:
        self._start_worker(
            "similar_images",
            {"root": self.root_edit.text(), "dist": self.sim_dist.value()},
            self._populate_similar,
        )

    def _populate_similar(self, groups: list) -> None:
        self.sim_tree.clear()
        for idx, g in enumerate(groups, 1):
            top = QTreeWidgetItem([f"Group {idx} ({len(g['files'])} images)"])
            for f in g["files"]:
                child = QTreeWidgetItem([f])
                child.setData(0, Qt.ItemDataRole.UserRole, f)
                top.addChild(child)
                if idx <= 50:
                    btn_row_keep = QPushButton("Keep & Trash Rest")
                    btn_row_keep.setToolTip("Keep this file and move all other copies in this group to Trash")
                    btn_row_keep.clicked.connect(lambda _=False, it=child: self._keep_item_trash_rest(it))
                    self.dup_tree.setItemWidget(child, 3, btn_row_keep)
            self.sim_tree.addTopLevelItem(top)
        self.sim_tree.expandAll()
        self.statusBar().showMessage(f"Found {len(groups)} similar image group(s).")

    def _context_menu(self, tree: QTreeWidget, pos) -> None:
        item = tree.itemAt(pos)
        if not item:
            return
        path = item.data(0, Qt.ItemDataRole.UserRole) or item.text(0)
        menu = QMenu(self)
        act_open = menu.addAction(QIcon.fromTheme("document-open"), "Open")
        act_preview = menu.addAction(QIcon.fromTheme("view-preview"), "Preview")
        act_copy = menu.addAction(QIcon.fromTheme("edit-copy"), "Copy Path")
        act_trash = menu.addAction(QIcon.fromTheme("user-trash"), "Move to Trash")
        chosen = menu.exec(tree.viewport().mapToGlobal(pos))
        if chosen == act_open:
            open_path_native(path)
        elif chosen == act_preview:
            self._preview_if_visible(path)
        elif chosen == act_copy:
            QApplication.clipboard().setText(path)
        elif chosen == act_trash and move_to_trash(path):
            tree.takeTopLevelItem(tree.indexOfTopLevelItem(item))

    def closeEvent(self, event) -> None:
        self._init_index_timer.stop()
        self.removeEventFilter(self)
        for tree in (self.search_tree, self.dup_tree, self.bloat_tree, self.sim_tree):
            tree.removeEventFilter(self)
        for th in list(self._active_threads):
            th.wait(2000)
        self.persistent_worker.shutdown()
        super().closeEvent(event)


def main() -> int:
    from native_style import configure_platform_env, polish_kde_hig_window

    configure_platform_env()
    app = QApplication(sys.argv)
    app.setApplicationName("agydesk")
    app.setDesktopFileName("agydesk")
    win = AgyDeskWindow(sys.argv[1] if len(sys.argv) > 1 and os.path.isdir(sys.argv[1]) else None)
    polish_kde_hig_window(win)
    win.show()
    return app.exec()


if __name__ == "__main__":
    raise SystemExit(main())
