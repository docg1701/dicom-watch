# AGENTS.md — dicom-watch

> Agent instruction set. Keep ≤200 lines. Update in the same PR that changes conventions.

## Agent behavior — documentation freshness

- Before any development, bugfix, or review cycle (and after two consecutive
  failures, or whenever <90% certain), run `SKILL:find-docs` to refresh
  knowledge of the libraries/tools involved; never rely on training memory alone.
- When analyzing code, prefer the repository's actual dependency versions over
  whatever was current at the model's training cutoff.

## Commands

```bash
# Development (Linux or Windows)
cargo build                             # debug build
cargo run                               # debug build + run (needs config.toml next to binary)

# Lint & format (LOCAL — run before every push)
cargo fmt                               # auto-format
cargo fmt --check                       # verify formatting
cargo clippy                            # lint (warnings)
cargo clippy -- -D warnings             # strict lint — all warnings = errors

# Test (LOCAL)
cargo test                              # all tests
cargo test -- --nocapture               # with stdout visible

# Release (LOCAL — binary compiled here, uploaded to existing GitHub Release)
cargo build --release                   # optimized binary at target/release/dicom-watch
./scripts/release.sh vX.Y.Z             # Linux: package + upload to GitHub Release (requires gh CLI)
```

### Windows-specific

```bash
# Cross-compile from Linux (requires mingw-w64 + windres + Rust target)
rustup target add x86_64-pc-windows-gnu
cargo build --release --target x86_64-pc-windows-gnu
# Binary at target/x86_64-pc-windows-gnu/release/dicom-watch.exe

# Or build natively on Windows
cargo build --release
# Binary at target\release\dicom-watch.exe
```

Package and upload from Linux: `./scripts/release-windows.sh vX.Y.Z`
(zip contents match the list below).

## Full development & release routine

### Day-to-day (everything local)

```
edit → cargo fmt → cargo clippy -- -D warnings → cargo test → commit → push → PR → merge
                                                                              │
                                                                   CI: cargo fmt --check only
```

CI never compiles. clippy and test are LOCAL.

### Cutting a release

```
1. Bump version in Cargo.toml
2. cargo build                     # sync Cargo.lock
3. Commit: fix: version bump X.Y.Z -> A.B.C (context)
4. PR → merge to master
5. git tag vA.B.C <merge-commit-sha>   # LIGHTWEIGHT — NOT -a, NOT -m
6. git push origin vA.B.C
7. CI fires: fmt check + tag↔Cargo.toml version guard → release job auto-creates GitHub Release with categorized changelog
8. LOCAL: cargo build --release
9. LOCAL: ./scripts/release.sh vA.B.C          # Linux zip → upload
10. LOCAL: ./scripts/release-windows.sh vA.B.C  # Windows zip → upload (cross-compile or VM)
```

**Steps 8-10 are MANDATORY.** Every release MUST have both
`dicom-watch-vX.Y.Z-linux-x86_64.zip` and `dicom-watch-vX.Y.Z-windows-x86_64.zip`
as GitHub Release assets. A release is incomplete until both are uploaded.

Steps 8-10 run on your Linux Mint machine. Step 7 is fully automatic — the
release is created with changelog only (no binaries).

Linux zip contains: `dicom-watch` + `install.sh` + `uninstall.sh` + `icon.png` + `LICENSE-Obsidian-icon.txt` + `config.toml.example` + `alarm.wav` + `delete.wav`.
Windows zip contains: `dicom-watch.exe` + `LICENSE-Obsidian-icon.txt` + `config.toml.example` + `alarm.wav` + `delete.wav`.

## Project structure

```
src/
  main.rs      — Iced GUI: AppState, Message, update(), view(), subscription()
  watcher.rs   — Background thread: notify watcher, per-archive zip extraction, sound
  config.rs    — Config load/validate from config.toml, FilterMode, path resolution
  tray.rs      — System tray: Linux SNI/DBusMenu via ksni, Windows via tray-icon, events → GUI
locales/
  en.toml      — English translations
  pt-BR.toml   — Brazilian Portuguese translations
scripts/
  release.sh          — Local build + package + upload to GitHub Release (Linux)
  release-windows.sh  — Cross-compile + package + upload to GitHub Release (Windows)
  install.sh          — Linux: installs .desktop entry + icon to application menu
  uninstall.sh        — Linux: removes the .desktop entry + icon
config.toml.example  — Documented template; user copies to config.toml
docs/
  architecture.md        — Architecture reference
  fix-plan-v0.10.3.md    — Bugfix investigation, plan and verification
  fix-plan-v0.10.4.md    — Runtime tray-toggle incident, plan and verification
  fix-plan-v0.10.5.md    — Wayland close-to-tray incident, plan and verification
  regex-guide.md         — User-facing regex documentation
build.rs             — Windows: embeds icon.ico as .rsrc in the .exe via winres
assets/
  icon.png           — App icon (256×256, embedded at compile time)
  icon.ico           — Multi-resolution Windows icon (16/32/48/256)
```

`main.rs` owns the UI state machine. `watcher.rs` owns filesystem I/O.
`config.rs` owns serialization. No module reaches into another's internals.

## Code style

**Functions ≤ 30 lines.** Extract helpers. `watcher::start()` is the exception —
one long-lived thread spawn, acceptable.

**Archives never write into the destination root.** Each archive is extracted
into its own sanitized subfolder (`<stem>`, `<stem> (2)`, …).

**Thread communication: channels, never shared mutable state.** Use
`iced::futures::channel::mpsc::unbounded()` + `StreamExt::map(rx, Message::LogLine)`
instead of `Arc<Mutex<Vec<String>>>` polled by the UI.

**Error handling: validate early, fail loud.** Call `config::load_config(&exe_dir)?`
at startup; never default-fill missing paths.

## Testing (LOCAL ONLY)

- `#[cfg(test)] mod tests` inline at the bottom of each source file
- Naming: `test_<function>_<scenario>`
- Test: config validation paths, regex compilation, path resolution, archive
  extraction and per-exam destination naming
- Do NOT test: GUI layout (Iced widgets), sound playback, notify events
- `cargo test` runs locally before push

## Git workflow

- Branch: `feature/<name>`, `fix/<name>` from `master`
- Commits: conventional — `feat:`, `fix:`, `chore:`, `docs:`, `ci:`
- PR required to merge to `master`
- Tag: **lightweight** only — `git tag vX.Y.Z <sha>` (never `-a`, never `-m`)

## CI (`.github/workflows/ci.yml`)

| Trigger | What runs |
|---------|-----------|
| Push / PR to `master` | `cargo fmt --check` (zero compilation) |
| Push tag `v*.*.*` | `cargo fmt --check`, tag↔`Cargo.toml` version guard, then `release` job auto-creates GitHub Release |

CI never compiles. Never runs clippy. Never runs tests. All of that is local.
Linting and testing are mandatory locally before every push:

```bash
cargo fmt --check && cargo clippy -- -D warnings && cargo test
```

Release binary is built locally (`cargo build --release`) and uploaded via
`scripts/release.sh`.

## Version — single source of truth

`Cargo.toml` → `version` field. `Cargo.lock` syncs on `cargo build`.
Never edit version numbers anywhere else. Release tags are `v<version>` and
the CI release job rejects a mismatch.

## Boundaries

### ✅ Always (LOCAL — before push)
- `cargo fmt --check && cargo clippy -- -D warnings && cargo test`
- Commit `Cargo.lock` together with `Cargo.toml` changes
- Validate config at startup — crash with a clear message, never default-fill
- Log errors with context (file path, pattern, error message)
- Extract each archive into its own destination subfolder — never overwrite a previous exam
- Close-to-tray destroys the window (daemon) and reopens it on restore — never `Mode::Hidden` (no-op on Wayland); only when tray + watcher are available
- **Every release MUST have both Linux AND Windows zips uploaded to GitHub Release assets**

### ⚠️ Ask first
- Adding a dependency to `Cargo.toml`
- Changing config.toml format (breaks existing user configs)
- Adding CLI arguments beyond what config.toml covers
- Changing MSRV (currently Rust 1.91)

### 🚫 Never
- Hardcode personal paths (`/home/galvani/...`) in source or examples
- `unwrap()` on user input or filesystem operations — use `match` or `.map_err()`
- Silence errors with `let _ = ...` without a comment explaining why
- `git tag -a` / `git tag -m` — annotated tags produce duplicated release titles
- `gh release create` / `gh release edit` manually — CI owns release creation
- Force-push a tag after CI created the release
- Commit `config.toml` — gitignored; contains user paths
