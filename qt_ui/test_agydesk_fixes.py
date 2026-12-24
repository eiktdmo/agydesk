import json
import sys
import tempfile
import unittest
from pathlib import Path

from PyQt6.QtCore import Qt
from PyQt6.QtNetwork import QLocalSocket
from PyQt6.QtWidgets import QApplication

_UI_DIR = str(Path(__file__).resolve().parent)
if _UI_DIR not in sys.path:
    sys.path.insert(0, _UI_DIR)

import agydesk_qt


class TestAgyDeskFixes(unittest.TestCase):
    @classmethod
    def setUpClass(cls) -> None:
        cls.app = QApplication.instance() or QApplication([])

    def test_wildcard_query_no_nameerror(self) -> None:
        win = agydesk_qt.AgyDeskWindow("/tmp")
        try:
            win._on_query_text_changed("*.py")
            self.assertNotIn("name 're' is not defined", win.statusBar().currentMessage())
        finally:
            win.close()

    def test_dup_pagination_and_select_recommended(self) -> None:
        groups = [
            {
                "size": 100,
                "hash": f"hash{i:04d}abcdef",
                "files": [f"/tmp/keep_{i}.txt", f"/tmp/del_{i}.txt"],
                "entries": [
                    {"path": f"/tmp/keep_{i}.txt", "recommended_keep": True, "suggestion_reason": "Primary"},
                    {"path": f"/tmp/del_{i}.txt", "recommended_keep": False, "suggestion_reason": "Dup"},
                ],
            }
            for i in range(65)
        ]
        win = agydesk_qt.AgyDeskWindow("/tmp")
        try:
            win._populate_duplicates({"groups": groups, "stats": {"cache_hits": 0}})
            self.assertEqual(win.dup_tree.topLevelItemCount(), 50)
            self.assertEqual(win.lbl_dup_page.text(), "Page 1/2")
            win._set_dup_page(1)
            self.assertEqual(win.dup_tree.topLevelItemCount(), 15)
            self.assertEqual(win.lbl_dup_page.text(), "Page 2/2")

            win._select_recommended_deletions()
            top = win.dup_tree.topLevelItem(0)
            self.assertEqual(top.child(0).checkState(0), Qt.CheckState.Unchecked)
            self.assertEqual(top.child(1).checkState(0), Qt.CheckState.Checked)
        finally:
            win.close()

    def test_trash_selected_dups_guards_last_copy(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            f1 = Path(tmp) / "a.txt"
            f2 = Path(tmp) / "b.txt"
            f1.write_text("same", encoding="utf-8")
            f2.write_text("same", encoding="utf-8")
            win = agydesk_qt.AgyDeskWindow(tmp)
            try:
                win._populate_duplicates(
                    {
                        "groups": [
                            {
                                "size": 4,
                                "hash": "1234567890abcdef",
                                "files": [str(f1), str(f2)],
                                "entries": [
                                    {"path": str(f1), "recommended_keep": True, "suggestion_reason": "Primary"},
                                    {"path": str(f2), "recommended_keep": False, "suggestion_reason": "Dup"},
                                ],
                            }
                        ],
                        "stats": {"cache_hits": 0},
                    }
                )
                top = win.dup_tree.topLevelItem(0)
                top.child(0).setCheckState(0, Qt.CheckState.Checked)
                top.child(1).setCheckState(0, Qt.CheckState.Checked)
                win._trash_selected_dups()
                # First child must be unchecked by guard so at least 1 copy survives
                self.assertEqual(top.child(0).checkState(0), Qt.CheckState.Unchecked)
            finally:
                win.close()

    def test_populate_search_stores_line_num(self) -> None:
        win = agydesk_qt.AgyDeskWindow("/tmp")
        try:
            win._populate_search([{"path": "/tmp/foo.py", "size": 12, "match_kind": "Content", "line_num": 42, "snippet": "x=1"}])
            item = win.search_tree.topLevelItem(0)
            self.assertEqual(item.data(0, Qt.ItemDataRole.UserRole + 1), 42)
        finally:
            win.close()

    def test_companion_ipc_search_roundtrip(self) -> None:
        win = agydesk_qt.AgyDeskWindow("/tmp")
        try:
            if win._companion_server is not None:
                s = QLocalSocket()
                s.connectToServer(agydesk_qt.AgyDeskWindow._ipc_server_name("agydesk_companion_ipc"))
                self.assertTrue(s.waitForConnected(200))
                s.write((json.dumps({"action": "search", "root": "/tmp", "tab": "bloat", "query": "abc"}) + "\n").encode())
                s.flush()
                s.waitForBytesWritten(200)
                s.disconnectFromServer()
                for _ in range(10):
                    QApplication.processEvents()
                self.assertEqual(win.tabs.currentIndex(), 2)
                self.assertEqual(win.query_edit.text(), "abc")
        finally:
            win.close()


if __name__ == "__main__":
    unittest.main()
