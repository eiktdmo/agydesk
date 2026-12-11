# AgyDesk (`agydesk`) Project Rules

## 1. Purpose
- **AgyDesk** is a lightweight, fast, single-binary Rust desktop app launcher and workspace utility.
- Follow the workspace `rust-desktop-app` skill (`.agents/skills/rust-desktop-app/SKILL.md`) and root `AGENTS.md`.

## 2. Invariants & Verification
- Keep binaries small, fast, and low-RAM (zero per-frame I/O or style cloning).
- Support both Dark and Light themes, keyboard-first navigation, and a dedicated Settings section for hotkeys/preferences.
- Never run `git commit`, `git push`, or build release bundles unless explicitly requested.
- Add a targeted regression test for every bug fix, and verify before reporting:
  ```bash
  cargo test
  cargo build --release
  ```
