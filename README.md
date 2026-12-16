# Rustopy

A fast, compact file copy/move manager for Windows, written in Rust. It replaces
Explorer's transfer dialog with a small window that is quicker, pausable and
shows what is going on.

## Install

Download from the [Releases](https://github.com/imhamiddev/Rustopy/releases) page:

- `Rustopy-Setup-<version>.exe` – per-user installer (no admin rights), optional "start with Windows"
- `Rustopy-<version>-windows-x64.zip` – portable `rustopy.exe`

## Features

- **Speed**: pipelined read/write, adaptive buffer sizes and worker counts for
  SSD → SSD, HDD → HDD, SSD → USB, network and small-file-heavy jobs
- **Pause / resume**, cancel with confirmation, drag more files onto a running transfer
- **One compact window per destination**; transfers queue one at a time by default
  (configurable: 2, 3 or all at once)
- Per-type icons and **progress colours** (images yellow, audio blue, video violet, …)
- Live speed, ETA, per-file progress, speed graph, resource usage, start/end time
- **Conflict handling**: Replace, Skip, Rename, Keep Both, Compare (content hash), "apply to all"
- **Error recovery**: automatic retries, healthy files keep going, failed files are
  listed and can be retried on their own
- **Duplicate detection** by name, size and date, optionally by content (BLAKE3)
- Auto-close when finished (optional), native notification, tray icon, dark/light mode
- Same-volume moves are instant renames

## Using it

| What | How |
| --- | --- |
| Copy or move from a script | `rustopy copy <files…> --to <folder>` / `rustopy move <files…> --to <folder>` |
| Paste what Explorer copied or cut | `rustopy paste --to <folder>` |
| Explorer right-click | Settings → **Right-click menu** adds "Paste with Rustopy" (under *Show more options* on Windows 11) |
| Replace Explorer's Ctrl+V | Settings → **Take over Ctrl+V in Explorer** (experimental, off by default) |
| Settings | the gear in any transfer window, or the tray menu |

Rustopy keeps running in the tray; later launches hand their work to the running
instance.

## Known limitations

- Windows' own drag-and-drop between Explorer windows cannot be intercepted
  without a shell extension; use Ctrl+V or the context menu.
- The Windows 11 modern context menu needs a packaged app identity; the classic
  registry entries are used instead.
- Pause/resume works while Rustopy is running; transfers do not survive a restart.
- The Ctrl+V takeover and the window styling are young; if anything misbehaves,
  turn the toggle off in Settings.

## Project layout

| Crate | Purpose |
| --- | --- |
| `crates/rustopy-core` | UI-free transfer engine (scan, copy, conflicts, retry, tuning, hashing) |
| `crates/rustopy-app` | Slint UI, tray, settings, single-instance IPC, Explorer integration |
| `installer/` | Inno Setup script |

## Building

```sh
cargo test --workspace
cargo build --release -p rustopy-app     # target/release/rustopy.exe
```

`cargo run -p rustopy-app --example screenshot -- <dir>` renders every UI state
to image files with the software renderer, handy for design review on any OS.

## License

GPL-3.0-only (the UI toolkit, [Slint](https://slint.dev), is used under GPLv3).
