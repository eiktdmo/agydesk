import json
import os
import subprocess
import tempfile
import time
import unittest
from pathlib import Path

from PyQt6.QtGui import QImage
from PyQt6.QtWidgets import QApplication, QStyleFactory

import agydesk_qt


class TestAgyDeskQt(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.app = QApplication.instance() or QApplication([])
        if "Breeze" in QStyleFactory.keys():
            cls.app.setStyle("Breeze")

    def test_breeze_style_and_zero_qss(self) -> None:
        win = agydesk_qt.AgyDeskWindow()
        self.assertEqual(self.app.style().objectName().lower(), "breeze")
        self.assertEqual(self.app.styleSheet(), "")
        win.close()

    def test_rust_cli_search_index_and_bloat_roundtrip(self) -> None:
        bin_path = agydesk_qt.resolve_agydesk_bin()
        if not bin_path or not bin_path.is_file():
            self.skipTest("Rust release binary not built yet")
        with tempfile.TemporaryDirectory() as tmp:
            p = Path(tmp) / "hello_kde.txt"
            p.write_text("native plasma breeze test", encoding="utf-8")
            (Path(tmp) / "empty_sub").mkdir()
            (Path(tmp) / "zero.dat").write_bytes(b"")
            (Path(tmp) / "junk.tmp").write_text("temp", encoding="utf-8")

            res = subprocess.run(
                [str(bin_path), "--cli-search", tmp, "breeze"],
                capture_output=True,
                text=True,
                check=True,
            )
            hits = json.loads(res.stdout)
            self.assertTrue(any("hello_kde.txt" in h["path"] for h in hits))

            res_idx = subprocess.run(
                [str(bin_path), "--cli-index-search", tmp, "hello_kde"],
                capture_output=True,
                text=True,
                check=True,
            )
            idx_hits = json.loads(res_idx.stdout)
            self.assertTrue(any("hello_kde.txt" in h["path"] for h in idx_hits))

            res_bloat = subprocess.run(
                [str(bin_path), "--cli-bloat", tmp],
                capture_output=True,
                text=True,
                check=True,
            )
            bloat = json.loads(res_bloat.stdout)
            self.assertIn("largest_files", bloat)
            self.assertIn("empty_dirs", bloat)
            self.assertIn("zero_byte_files", bloat)
            self.assertIn("bad_extensions", bloat)
            self.assertIn("tree", bloat)
            self.assertTrue(any(p.endswith("zero.dat") for p in bloat["zero_byte_files"]))
            self.assertTrue(any(p.endswith("junk.tmp") for p in bloat["bad_extensions"]))

    def test_persistent_worker_10k_index_under_20ms(self) -> None:
        bin_path = agydesk_qt.resolve_agydesk_bin()
        if not bin_path or not bin_path.is_file():
            self.skipTest("Rust release binary not built yet")
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp) / "corpus"
            root.mkdir()
            # Create 10,050 files across 50 subdirs
            for d in range(50):
                sub = root / f"dir_{d:02d}"
                sub.mkdir()
                for f in range(201):
                    fname = "needle_quantum_target.txt" if (d == 37 and f == 123) else f"item_{d}_{f}.log"
                    (sub / fname).touch()

            cache_bin = Path(tmp) / "test_file_index.bin"
            win = agydesk_qt.AgyDeskWindow(str(root))
            try:
                ensure = win.persistent_worker.request(
                    "index_ensure",
                    {
                        "root": str(root),
                        "include_hidden": False,
                        "respect_gitignore": False,
                        "force_rebuild": True,
                        "cache_path": str(cache_bin),
                    },
                )
                self.assertGreaterEqual(ensure["count"], 10000)
                self.assertTrue(cache_bin.is_file())
                self.assertTrue(win.persistent_worker.is_running())

                # Warm one query, then measure wall-clock IPC + Rust search latency
                hits, _ = win.query_index_sync("needle_quantum", root=str(root), cache_path=str(cache_bin))
                self.assertEqual(len(hits), 1)
                self.assertTrue(hits[0]["path"].endswith("needle_quantum_target.txt"))

                latencies = []
                for q in ("needle_quantum", "item_37_12", "quantum_target"):
                    h, ms = win.query_index_sync(q, root=str(root), cache_path=str(cache_bin))
                    self.assertGreaterEqual(len(h), 1)
                    latencies.append(ms)
                best_ms = min(latencies)
                avg_ms = sum(latencies) / len(latencies)
                print(f"[DESK-1 Benchmark] 10,050+ entries persistent IPC query latency: avg={avg_ms:.2f} ms, min={best_ms:.2f} ms")
                self.assertLess(avg_ms, 20.0, f"Expected <20ms avg query latency, got {avg_ms:.2f} ms")
            finally:
                win.close()
                self.assertFalse(win.persistent_worker.is_running())

    def test_treemap_preview_and_settings_dialog(self) -> None:
        win = agydesk_qt.AgyDeskWindow()
        try:
            with tempfile.TemporaryDirectory() as tmp:
                txt = Path(tmp) / "sample.py"
                txt.write_text("print('kde breeze preview')\n" * 10, encoding="utf-8")
                img_path = Path(tmp) / "pic.png"
                img = QImage(32, 32, QImage.Format.Format_RGBA8888)
                img.fill(0xFF3DAEE9)
                img.save(str(img_path))

                win.preview_pane.preview_file(str(txt))
                self.assertIn("sample.py", win.preview_pane.meta_label.text())
                self.assertIn("kde breeze preview", win.preview_pane.text_view.toPlainText())

                win.preview_pane.preview_file(str(img_path))
                self.assertFalse(win.preview_pane.image_label.isHidden())
                self.assertFalse(win.preview_pane.image_label.pixmap().isNull())

                tree_node = {
                    "name": "root",
                    "path": tmp,
                    "size": 3000,
                    "is_dir": True,
                    "children": [
                        {"name": "sub", "path": f"{tmp}/sub", "size": 2000, "is_dir": True, "children": []},
                        {"name": "big.bin", "path": f"{tmp}/big.bin", "size": 1000, "is_dir": False, "children": []},
                    ],
                }
                win._populate_bloat({
                    "largest_files": [[f"{tmp}/big.bin", 1000]],
                    "empty_dirs": [],
                    "zero_byte_files": [],
                    "broken_symlinks": [],
                    "bad_extensions": [],
                    "tree": tree_node,
                })
                win.treemap_widget.resize(400, 200)
                win.treemap_widget._recompute_tiles()
                self.assertEqual(len(win.treemap_widget._tiles), 2)

                dlg = agydesk_qt.SettingsDialog(agydesk_qt.DEFAULT_SETTINGS, win)
                dlg.sc_preview.setText("F9")
                dlg._reset()
                self.assertEqual(dlg.sc_preview.text(), "Space")
                self.assertEqual(dlg.sc_search.text(), "Ctrl+K")
                dlg.close()
        finally:
            win.close()

    def test_duplicates_worker_smart_rules_hardlink_and_export(self) -> None:
        bin_path = agydesk_qt.resolve_agydesk_bin()
        if not bin_path or not bin_path.is_file():
            self.skipTest("Rust release binary not built yet")
        with tempfile.TemporaryDirectory() as tmp:
            master = Path(tmp) / "master"
            dups = Path(tmp) / "Downloads"
            master.mkdir()
            dups.mkdir()
            f_keep = master / "asset.bin"
            f_dup = dups / "asset (1).bin"
            f_keep.write_bytes(b"duplicate-payload-" * 512)
            f_dup.write_bytes(b"duplicate-payload-" * 512)

            win = agydesk_qt.AgyDeskWindow(tmp)
            try:
                res = win.persistent_worker.request(
                    "duplicates",
                    {
                        "root": tmp,
                        "same_name": False,
                        "include_hidden": False,
                        "rule": "keep_newest",
                        "protected_roots": [str(master)],
                    },
                )
                groups = res["groups"]
                self.assertEqual(len(groups), 1)
                entries = groups[0]["entries"]
                by_path = {e["path"]: e for e in entries}
                self.assertTrue(by_path[str(f_keep)]["recommended_keep"])
                self.assertTrue(by_path[str(f_keep)]["protected"])
                self.assertFalse(by_path[str(f_dup)]["recommended_keep"])

                script_path = Path(tmp) / "cleanup.sh"
                win.persistent_worker.request(
                    "export_cleanup_script",
                    {"groups": [[str(f_keep), str(f_dup)]], "out_path": str(script_path)},
                )
                self.assertTrue(script_path.is_file())
                self.assertIn("# KEEP:", script_path.read_text(encoding="utf-8"))

                win.persistent_worker.request(
                    "replace_hardlink",
                    {"original": str(f_keep), "duplicate": str(f_dup)},
                )
                self.assertEqual(os.stat(f_keep).st_ino, os.stat(f_dup).st_ino)
            finally:
                win.close()

    def test_keep_and_trash_rest_button_and_selection(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            f1 = Path(tmp) / "keep_me.txt"
            f2 = Path(tmp) / "trash_me.txt"
            f1.write_text("identical content", encoding="utf-8")
            f2.write_text("identical content", encoding="utf-8")

            win = agydesk_qt.AgyDeskWindow()
            try:
                win._populate_duplicates(
                    {
                        "groups": [
                            {
                                "size": len("identical content"),
                                "hash": "abcdef1234567890",
                                "files": [str(f1), str(f2)],
                                "entries": [
                                    {"path": str(f1), "recommended_keep": True, "suggestion_reason": "Primary"},
                                    {"path": str(f2), "recommended_keep": False, "suggestion_reason": "Duplicate"},
                                ],
                            }
                        ],
                        "stats": {"cache_hits": 0},
                    }
                )
                self.assertEqual(win.dup_tree.topLevelItemCount(), 1)
                grp = win.dup_tree.topLevelItem(0)
                child_keep = grp.child(0)
                btn = win.dup_tree.itemWidget(child_keep, 3)
                self.assertIsNotNone(btn)
                btn.click()
                deadline = time.monotonic() + 5.0
                while win.dup_tree.topLevelItemCount() > 0 and time.monotonic() < deadline:
                    QApplication.processEvents()
                    time.sleep(0.02)
                self.assertTrue(f1.exists())
                self.assertFalse(f2.exists())
                self.assertEqual(win.dup_tree.topLevelItemCount(), 0)
            finally:
                win.close()


if __name__ == "__main__":
    unittest.main()
