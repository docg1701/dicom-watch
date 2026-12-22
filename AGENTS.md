# AGENTS.md — dicom-watch

> Workspace instructions loaded automatically by DeepSeek Harness (DSH).
> Keep ≤200 lines; update this file in the same PR as any convention change.

## Working with DSH

- Use DSH's native tools: `read`/`glob`/`grep` to inspect, `apply_patch` to edit,
  `bash` for build/test/git/gh, `todo_write` for multi-step work.
- Skills are optional and come from the active catalog via the `skill` tool.
  Load one only when its description matches the task; never hardcode legacy
  `SKILL:<name>` directives or require external skill packs for routine work.
  A project skill, if ever needed, lives in `.dsh/skills/<name>/SKILL.md`
  (or `.agents/skills/`), not here.
- With Agent Teams enabled, use the shared task board, keep write scopes
  disjoint, and let the Lead integrate and run final verification. Use
  subagents for independent research/review rather than duplicating work.
- For DSH internals, read the installed DSH docs/skills (e.g. `dsh-doc` when
  available) instead of guessing APIs.

## Facts and dependency versions

- Never rely on training memory for library or platform behavior. Check the
  versions pinned in `Cargo.lock`; when behavior matters (Iced/winit, ksni/zbus,
  notify, rfd, tray-icon), read the installed source under
  `~/.cargo/registry/src/` or upstream docs for that exact version.
- X11/Xvfb does not prove Wayland behavior, and this sandbox may not have a real
  GNOME session. State what was executed vs. source-verified or protocol-emulated.
- If this file conflicts with the code or scripts, fix this file in the same PR.

## Commands

```bash
# Development (Linux or Windows)
cargo build                         # debug binary
cargo run                           # needs config.toml next to the binary

# Mandatory local gates (before every push)
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test

# Release (LOCAL — binary compiled here, uploaded to existing GitHub Release)
cargo build --release               # target/release/dicom-watch
./scripts/release.sh vX.Y.Z         # Linux: package + upload (requires gh CLI)
```

### Windows-specific

```bash
# Cross-compile from Linux (needs mingw-w64 gcc/ar + windres + Rust target)
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
# Binary: target/x86_64-pc-windows-gnu/release/dicom-watch.exe
```

Native Windows: `cargo build --release` → `target\release\dicom-watch.exe`.
Package + upload from Linux: `./scripts/release-windows.sh vX.Y.Z`.

## Development and release routine

### Day-to-day (everything local)

```
edit → cargo fmt → cargo clippy --all-targets -- -D warnings → cargo test
     → commit → push → PR → merge        (CI runs only cargo fmt --check)
```

### Cutting a release

```
1. Bump version in Cargo.toml
2. cargo build                     # syncs Cargo.lock
3. Commit: <type>: ... (X.Y.Z -> A.B.C); PR → merge to master
4. git tag vA.B.C <merge-sha>      # LIGHTWEIGHT — NOT -a, NOT -m
5. git push origin vA.B.C          # tag CI checks version, creates release
6. LOCAL: cargo build --release
7. LOCAL: ./scripts/release.sh vA.B.C          # Linux zip → upload
8. LOCAL: ./scripts/release-windows.sh vA.B.C  # Windows zip → upload
```

Steps 6-8 are mandatory; a release is incomplete until both zips are uploaded.
Tag CI creates the changelog-only release; local steps run on the Linux build
host. For UI/tray/window changes, smoke-test the downloaded Linux asset with the
local Xvfb + fake StatusNotifierWatcher E2E harness. Record verification and
asset hashes in `docs/fix-plan-vX.Y.Z.md` (post-release record commits may go
directly to `master`).

Linux zip: `dicom-watch` + `install.sh` + `uninstall.sh` + `icon.png` + `LICENSE-Obsidian-icon.txt` + `config.toml.example` + `alarm.wav` + `delete.wav`.
Windows zip: `dicom-watch.exe` + `LICENSE-Obsidian-icon.txt` + `config.toml.example` + `alarm.wav` + `delete.wav`.

## Project structure

```
src/
  main.rs      — Iced daemon: AppState (incl. window_id), Message, update(), view(window), subscription(); tray/watcher wiring, window lifecycle
  watcher.rs   — Background thread: notify watcher, per-archive zip extraction, sounds
  config.rs    — config.toml load/validate, FilterMode, path resolution
  tray.rs      — Tray: Linux SNI/DBusMenu via ksni, Windows tray-icon; emits TrayAction to GUI
locales/       — en.toml and pt-BR.toml (all user-visible strings)
scripts/       — release.sh, release-windows.sh, install.sh, uninstall.sh
docs/          — architecture.md, per-release fix-plan-vX.Y.Z.md records, regex-guide.md
config.toml.example  — documented template; users copy it to config.toml
build.rs             — Windows: embeds icon.ico as .rsrc via winres
assets/              — icon.png (256×256), icon.ico (16–256 px)
```

`main.rs` owns the daemon/UI state machine and window lifecycle; `watcher.rs`
owns filesystem I/O; `config.rs` owns serialization; `tray.rs` owns the platform
tray backends. No module reaches into another's internals.

## Code style

**Functions ≤ 30 lines.** Extract helpers; `watcher::start()` is the approved
long-lived thread spawn.

**Archives never write into the destination root.** Extract each archive into
its own sanitized subfolder (`<stem>`, `<stem> (2)`, …) so exams never overwrite.

**Thread communication: channels, never shared mutable state.** Use
`iced::futures::channel::mpsc::unbounded()` + `StreamExt::map(rx, Message::...)`;
tray events reach the GUI through a channel.

**Iced daemon and window lifecycle.** Close-to-tray destroys the window and
Restore opens a fresh one; never use `Mode::Hidden`/`set_visible` (a no-op on
Wayland). Only close to tray when tray + watcher are ready; watcher loss must
reopen a closed window; `Quit` delays exit so the DBusMenu reply is sent. Keep
Linux-only tray actions behind `cfg(target_os = "linux")` for a clean Windows
build.

**Errors: validate early, fail loud.** `config::load_config(&exe_dir)?` at
startup; never default-fill missing paths. All user-visible text comes from
`locales/*.toml`.

## Testing (LOCAL ONLY)

- Inline `#[cfg(test)] mod tests` at the bottom of each source file; naming
  `test_<function>_<scenario>`.
- Test: config validation, regex, path resolution, archive extraction and
  destination naming, tray ARGB pixmaps/menu labels/watcher events.
- Do not unit-test Iced layout, sound playback, or notify events.
- UI/tray/window changes also need the Xvfb E2E with the real binary + fake
  StatusNotifierWatcher: closing via X must destroy the window (assert it is
  gone, not merely hidden/unmapped) and Activate/Restore must reopen a visible
  window. Run `cargo test` locally before push; for releases smoke-test the
  downloaded Linux asset too.

## Git workflow

- Branch from `master`: `feature/<name>`, `fix/<name>`, `docs/<name>`, `chore/<name>`.
- Conventional commits: `feat:`, `fix:`, `chore:`, `docs:`, `ci:`.
- PR required to merge `master` (post-release `docs/fix-plan-v*.md` records may
  be committed directly).
- Tags: lightweight only — `git tag vX.Y.Z <sha>` (never `-a` or `-m`).

## CI (`.github/workflows/ci.yml`)

| Trigger | What runs |
|---------|-----------|
| Push / PR to `master` | `cargo fmt --check` (zero compilation) |
| Push tag `v*.*.*` | `cargo fmt --check`, tag↔`Cargo.toml` version guard, then `release` job auto-creates GitHub Release |

CI never compiles, never runs clippy, and never runs tests. Lint and test are
mandatory locally before every push:

```bash
cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test
```

Release binaries are built locally and uploaded via `scripts/release.sh` /
`scripts/release-windows.sh`.

## Version — single source of truth

`Cargo.toml` → `version` field. `Cargo.lock` syncs on `cargo build`. Never edit
version numbers elsewhere. Tags are `v<version>`; tag CI rejects a mismatch.

## Boundaries

### Always (LOCAL — before push)
- `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`
- Commit `Cargo.lock` with any `Cargo.toml` change
- Validate config early; log errors with context; localize all user-visible text (en + pt-BR)
- Isolate every archive in its own destination subfolder
- Follow the daemon window lifecycle; never leave closed-to-tray users without a working tray icon
- Keep the Windows cross-build warning-free
- Every release MUST upload both Linux and Windows zips; smoke-test the downloaded Linux asset for UI/tray/window changes

### Ask first
- Adding a dependency to `Cargo.toml`, a project skill, or a DSH plugin
- Changing `config.toml` format or adding CLI arguments
- Changing Rust edition 2024 or the release toolchain baseline (currently stable Rust 1.100)

### Never
- Hardcode personal paths (`/home/...`) in source or examples
- `unwrap()` on user input or filesystem operations — use `match`/`map_err`
- Silence errors with `let _ = ...` without a comment explaining why
- `git tag -a` / `git tag -m`, manual `gh release create`/`edit`, or force-pushing a tag after CI created the release
- Commit `config.toml` (gitignored, contains user paths)
- Claim Wayland/GNOME UI behavior was tested when only X11/Xvfb, source reading, or protocol emulation was used
