# AgyDesk

A lightweight, fast, single-binary Rust desktop app for Linux that combines **instant file name search**, **full-text content search**, and **exact duplicate file detection** in one clean UI.

## Features
- **Search Tab:** Search by file name, file content, or both simultaneously (respects `.gitignore`, skips binary files, shows matching line snippets).
- **Duplicates Tab:** 3-stage parallel duplicate detector (file size → 4KB partial BLAKE3 → full BLAKE3) with safe **Move to Trash** and **Keep 1st & Trash Rest** actions.
- **Quick Actions:** Open file, open containing folder, copy path, or move to Linux Trash.
- **Settings Tab:** Customize keyboard shortcuts/hotkeys (`Ctrl+K`, `Ctrl+1`, `Ctrl+2`, `Ctrl+,`), Dark/Light theme, excluded folders, hidden files, `.gitignore` handling, and max content file size.

## Build & Test
```bash
cargo test
cargo build --release
```

## Install (CLI + Applications Menu Launcher)
```bash
chmod +x install.sh
./install.sh
```
Run `agydesk` from any terminal or launch **AgyDesk** from your desktop Applications menu.
