# Rustopy

A fast, compact file copy/move manager for Windows, written in Rust.
It aims to replace Explorer's default transfer dialog with something quicker,
pausable and friendlier.

> Status: early development. See the roadmap below.

## Goals

- Very high throughput (adaptive buffers, pipelined read/write, parallel small files)
- Pause / resume, add files to a running transfer by drag & drop
- One compact window per destination, queued one-at-a-time by default
- Per-media-type icons and progress colours, speed graph, ETA
- Smart conflict resolution: Replace, Skip, Rename, Keep Both, Compare
- Error recovery with automatic retry and "retry failed only"
- Duplicate detection by name, size and optional hash
- Windows integration: tray icon, context menu, clipboard paste, autostart, notifications

## Layout

| Crate | Purpose |
| --- | --- |
| `crates/rustopy-core` | UI-free transfer engine (scan, copy, conflicts, retry, tuning) |
| `crates/rustopy-app` | Slint-based desktop app, tray, IPC, settings |

## Building

```sh
cargo build --release -p rustopy-app
```

The UI is built with [Slint](https://slint.dev), which is why the project is
licensed under GPL-3.0-only.
