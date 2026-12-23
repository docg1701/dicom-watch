# Architecture — dicom-watch

> Blueprint for building lightweight, cross-platform desktop apps with Rust.
> Use this as a template for any file-watching, background-processing, or
> desktop utility.

---

## 1. Philosophy

- **No framework, just libraries.** The app is held together by ~20 lines of
  glue. There is no ORM, no dependency injection, no router, no service layer.
  Each module does one thing and exposes one public function.
- **State machine GUI.** The GUI is a pure function of state (`view`), a pure
  state reducer (`update`), and a side-effect manager (`subscription`). This is
  the Elm Architecture, implemented by `iced`.
- **Channels, never shared mutable state.** Background threads talk to the GUI
  through `mpsc::unbounded` channels. No `Arc<Mutex<T>>` anywhere.
- **Crash early, crash loud.** Config errors abort the process before the GUI
  opens, with human-readable messages in both `stderr` and a native OS dialog.
  No silent defaults for filesystem paths.
- **Portable by construction.** The same source compiles for Linux and Windows
  with minimal `#[cfg]` branching. Platform differences are isolated to sound
  playback and the build script.

---

## 2. Project structure

```
src/
  main.rs      — State machine: AppState, Message, update(), view(), subscription()
  watcher.rs   — Background thread: notify watcher, per-archive zip extraction, sound playback
  config.rs    — Config load/validate/save, FilterMode enum, path resolution
  tray.rs      — System tray: Linux SNI/DBusMenu (ksni) and Windows tray-icon backends, event bridge
locales/
  en.toml      — English translations (all UI strings)
  pt-BR.toml   — Brazilian Portuguese translations
scripts/
  release.sh          — Build release binary, package Linux zip, upload to GitHub
  release-windows.sh  — Cross-compile Windows .exe, package zip, upload
  install.sh          — Linux: create .desktop entry + copy icon
  uninstall.sh        — Linux: remove .desktop entry + icon
build.rs              — Windows: embed .ico into .exe as .rsrc via winres (no-op on Linux)
assets/
  icon.png            — 256×256 PNG (embedded at compile time via include_bytes!)
  icon.ico            — Multi-res Windows icon (16–256 px)
  alarm.wav           — Notification sound (WAV, cross-platform)
  delete.wav          — Delete-all sound (WAV, cross-platform)
config.toml.example   — Documented template; user copies to config.toml
docs/
  architecture.md        — This file
  fix-plan-vX.Y.Z.md     — Per-release investigation, plan and verification records
  regex-guide.md         — User-facing regex documentation
```

### Module responsibilities

| File | Responsibility |
|------|---------------|
| `main.rs` | GUI state, layout, message routing, startup, subscription orchestration |
| `watcher.rs` | Background thread: fs events, one-folder-per-archive zip extraction, sound playback |
| `config.rs` | TOML parsing, validation, path resolution, struct definitions |
| `tray.rs` | System tray: Linux StatusNotifierItem via `ksni`, Windows via `tray-icon`, icon/menu, event bridge |

Each file is self-contained. `watcher.rs` has no idea about Iced widgets.
`tray.rs` has no idea about the watcher. The only coupling is through
`UnboundedSender` channels carrying plain data.

---

## 3. State machine (Elm Architecture via Iced)

### 3.1 The loop

```
User action → Message → update(&mut AppState, Message) → Task<Message>
              ↑                                              │
              └──── view(&AppState) → Element<Message>       │
                                │                            │
                                └── subscription(&AppState) ──┘
                                   (background streams)
```

### 3.2 AppState — flat struct, no nesting

```rust
struct AppState {
    exe_dir: PathBuf,
    config_path: PathBuf,
    source_dir: String,
    dest_dir: String,
    filter_mode: FilterMode,
    filter_pattern: String,
    sound_enabled: bool,
    sound_file: String,
    delete_sound_enabled: bool,
    delete_sound_file: String,
    locale: String,           // "en" or "pt-BR"
    watching: bool,
    tray_enabled: bool,       // minimize-to-tray toggle
    tray_watcher_ok: bool,    // false while StatusNotifierWatcher is unavailable
    window_id: Option<window::Id>, // current window; None while closed to tray
    log: Vec<String>,         // ring buffer, max ~200 lines
    field_errors: Vec<String>,
}
```

All fields are owned `String`s — no lifetimes, no borrowed references.

### 3.3 Message — flat enum

```rust
enum Message {
    WatchToggled, DeleteAll,
    SourceDirChanged(String), DestDirChanged(String),
    FilterModeChanged(FilterMode), FilterPatternChanged(String),
    SoundEnabledChanged(bool), SoundFileChanged(String),
    DeleteSoundEnabledChanged(bool), DeleteSoundFileChanged(String),
    LogLine(String),
    BrowseSourceDir, BrowseDestDir, BrowseSoundFile, BrowseDeleteSoundFile,
    SourceDirPicked(Option<PathBuf>), DestDirPicked(Option<PathBuf>),
    SoundFilePicked(Option<PathBuf>), DeleteSoundFilePicked(Option<PathBuf>),
    ToggleLocale,
    TrayEnabledChanged(bool),
    TrayEvent(TrayAction),
    WindowCloseRequested(iced::window::Id),
    ExitRequested,
}
```

Three categories:
- **User actions** → mutate state, re-validate, save config.
- **Async results** (`*Picked`) → receive `PathBuf` from `rfd::AsyncFileDialog`.
- **Thread messages** (`LogLine`, `TrayEvent`) → pushed from background subscriptions.

Window lifecycle messages (`WindowCloseRequested`, `ExitRequested`) drive the
Iced daemon: close-to-tray destroys the window while the process stays alive.

### 3.4 Subscription — composed via `Subscription::batch`

```rust
fn subscription(&self) -> Subscription<Message> {
    let mut subs = Vec::new();
    // Watcher (only when watching)
    if self.watching { subs.push(run_with(config, build_watcher_stream)); }
    // Tray events whenever a tray exists (created at startup or by the toggle)
    if let Some(ids) = TRAY_IDS.get() { ... }
    // Close interception (always)
    subs.push(close_request_subscription());
    Subscription::batch(subs)
}
```

Iced diffs subscriptions on every state change. Dropping a subscription drops
its `StopGuard`, which signals the background thread to exit. No manual thread
management.

---

## 4. Thread communication

### 4.1 Watcher → GUI

```rust
let (log_tx, log_rx) = mpsc::unbounded::<String>();
watcher::start(src, dst, mode, pat, sound, file, log_tx, running);
log_rx.map(|s| Message::LogLine(s)).boxed()
```

### 4.2 Tray → GUI

```rust
let (event_tx, event_rx) = mpsc::unbounded::<TrayAction>();
tray::start(event_tx, running, ids...);
event_rx.map(|action| Message::TrayEvent(action)).boxed()
```

### 4.3 Stop signal

```rust
struct StopGuard(Arc<AtomicBool>);
impl Drop for StopGuard {
    fn drop(&mut self) { self.0.store(false, Ordering::Relaxed); }
}
```

The `StopGuard` is moved into the stream's closure. When Iced drops the
subscription, the stream drops, the guard fires, the thread's `while running`
loop exits. Zero `JoinHandle::abort()`.

---

## 5. System tray architecture

The app runs as an **Iced daemon** (`iced::daemon`) rather than a
single-window `iced::application`: the daemon stays alive with zero windows,
which is what makes close-to-tray work on **Wayland**, where
`winit::window::Window::set_visible(false)` (Iced's `Mode::Hidden`) is a
documented **no-op**. Closing to tray destroys the window with
`window::close(id)`; Restore opens a fresh window via `window::open(settings)`.
AppState (settings, log, watcher) survives across the window lifecycle.

The tray backend is selected at compile time:

| Platform | Backend | Runtime requirements |
|----------|---------|----------------------|
| Linux | `ksni` 0.3 — `org.kde.StatusNotifierItem` + `com.canonical.dbusmenu` over session D-Bus | a StatusNotifierWatcher/host (KDE/Plasma, XApp/LXQt, or the GNOME AppIndicator and KStatusNotifierItem Support extension) |
| Windows | `tray-icon` 0.19 — Win32 notification area | none |

On Linux the tray path only talks to the session D-Bus; it does not touch X11
or Wayland and has **no GTK/libappindicator runtime dependency**. That is why
the same code path works on both Xorg and Wayland and on a stock Debian GNOME
install where `libayatana-appindicator3` is not present.

### Phase 1: Platform bootstrap (`initialize_tray` / `init_tray`)

`initialize_tray()` is idempotent and stores the menu IDs in `TRAY_IDS`. It is
called from the `iced::daemon()` boot closure when `config.tray.enabled` is
true **and lazily from `Message::TrayEnabledChanged(true)`**, so turning the UI
toggle on creates the icon immediately instead of waiting for a restart.
`main.rs` only knows the backend-agnostic signature `init_tray() ->
Result<(String, String, String, String), String>`:

```rust
iced::daemon(move || {
    let mut tray_enabled = false;
    let mut initial_log = Vec::new();
    if config.tray.enabled {
        match initialize_tray() {
            Ok(()) => { tray_enabled = true; initial_log.push(tr("log.tray_enabled")); }
            Err(e) => {
                eprintln!("DicomWatch: tray creation failed: {e}");
                initial_log.push(t!("log.tray_init_failed", error = e.as_str()).to_string());
            }
        }
    }
    let mut state = AppState { ..., window_id: None };
    let open = state.open_window();
    (state, open)
}, AppState::update, AppState::view)
    .title(TITLE)
    .subscription(AppState::subscription)
    .run()
```

`window_settings()` supplies the 750×700 resizable window, embedded icon and
`exit_on_close_request = false` for both the initial window and windows
reopened from the tray.

If creation fails, `tray_enabled` stays `false`, the error appears in the
activity log (not only stderr), and closing the window quits instead of hiding
the app with no tray to restore it. The runtime toggle follows the same rule:
it reverts to off when `initialize_tray()` fails, and saves that state.

**Linux** (`#[cfg(target_os = "linux")]`): `init_tray()` decodes the embedded
`icon.png` into ARGB32 network-order `IconPixmap` entries (16/22/24/32/48/64/
128/256 px), creates a `ksni` tray (`id = "dicom-watch"`, title `DicomWatch`,
status `Active`) whose localized menu callbacks send `TrayAction` over a
`std::sync::mpsc` channel, and spawns the blocking SNI service with
`assume_sni_available(true)`. The receiver is stored in a module-level
`Mutex` (`EVENT_RX`), the tray handle in `TRAY_HANDLE`, and the placeholder
menu IDs in `TRAY_IDS` (`OnceLock`), so the shared `main.rs` plumbing stays
unchanged. `watcher_offline` prints an actionable stderr diagnostic, emits
`TrayAction::WatcherOffline` for the activity log, and returns `true` so a
watcher that starts later is registered automatically (`watcher_online` emits
`TrayAction::WatcherOnline`).

**Windows** (`#[cfg(windows)]`): creates the `tray-icon` tray on the calling
thread. Win32 tray messages are pumped by winit's event loop; menu item IDs
are returned and used by the polling thread.

### Phase 2: Icon + menu

- **Linux:** `ksni` serves `/StatusNotifierItem` and `/MenuBar`. The icon is
  delivered as `IconPixmap` entries; GNOME's AppIndicator and
  KStatusNotifierItem Support extension selects the smallest pixmap ≥ the
  panel icon size. Cogl's `ARGB_8888` format expects bytes in `A,R,G,B` memory
  order, which matches the SNI ARGB32 network-order encoding.
- **Windows:** embedded PNG is decoded to RGBA and passed to
  `tray_icon::TrayIconBuilder`.

Menu entries use localized strings from `t!("tray_menu.*")`:

- **Restore** — `t!("tray_menu.restore")`
- **Start/Stop Watching** — `t!("tray_menu.toggle_watch")`
- **Delete All Files** — `t!("tray_menu.delete_all")`
- **Quit** — `t!("tray_menu.quit")`

On GNOME, a single left-click on the icon opens this menu (Restore is the
first entry; a double-click calls `Activate`), right-click toggles the menu,
and middle-click calls `SecondaryActivate` (ignored). On XApp/LXQt hosts,
left-click calls `Activate`. Both paths restore the window.

### Phase 3: Event bridge (`start`, background thread)

A subscription spawns a thread gated by the `StopGuard`/`AtomicBool`:

- **Linux:** receives `TrayAction` from the `std::sync::mpsc` receiver stored
  by `init_tray()` (`recv_timeout` 200 ms) and forwards it to the iced
  `UnboundedSender`. This includes `WatcherOffline` / `WatcherOnline` status
  events used to keep the UI log accurate and the window reachable.
- **Windows:** polls `TrayIconEvent::receiver()` and `MenuEvent::receiver()`
  every 200 ms, maps event/menu IDs to `TrayAction`, and forwards them.

### Close interception

`window::Settings::exit_on_close_request` is set to `false`. The
`window::close_requests()` subscription fires on X button click:
- `tray_enabled && TRAY_IDS.is_some() && tray_watcher_ok` →
  `window_id = None` and `window::close(id)` — the window is destroyed and the
  daemon keeps running in the tray.
- Otherwise → `iced::exit()` — quit. This covers the toggle being off, tray
  creation failure, and a missing StatusNotifierWatcher, so the app never
  disappears without a way to restore it.

Restore (`TrayAction::MenuRestore` / `Activate` / middle-click) calls
`restore_window()`: if a window is open it gains focus; while closed to tray it
opens a new window with `window::open(window_settings())` and remembers the new
`window_id`.

If the watcher disappears while the window is closed, `TrayAction::WatcherOffline`
sets `tray_watcher_ok = false`, logs the reason, and calls `restore_window()`
so the window reopens. When the watcher returns, `TrayAction::WatcherOnline`
logs the registration and close-to-tray works again.

The "Quit" tray menu item schedules `ExitRequested` after a short delay
(120 ms) before calling `iced::exit()`, so ksni can send the D-Bus reply to the
menu `Event('clicked')` call before the process tears down its connection.

---

## 6. Cross-platform strategy

### 6.1 Platform isolation

`#[cfg]` blocks exist only in:

- `watcher.rs` — sound playback (`paplay`/`aplay` on Unix, `PlaySoundW` on Windows)
- `watcher.rs` — Unix file permissions on extracted entries
- `tray.rs` — Linux `ksni` SNI backend vs Windows `tray-icon` backend
- `build.rs` — Windows `.ico` resource embedding (extra `resource.o` link arg on GNU targets)
- `Cargo.toml` — `ksni` on Linux, `tray-icon`/`winapi` on Windows

### 6.2 Sound playback

All bundled sounds use **WAV format** — the only format that works on both
Linux (`paplay`/`aplay`) and Windows (`PlaySoundW`).

- `alarm.wav` — notification when a ZIP is extracted
- `delete.wav` — notification when Delete All removes files (only if items were actually deleted)

### 6.3 Release packaging

| Platform | Zip contents |
|----------|-------------|
| Linux | `dicom-watch` + `install.sh` + `uninstall.sh` + `icon.png` + `LICENSE-Obsidian-icon.txt` + `config.toml.example` + `alarm.wav` + `delete.wav` |
| Windows | `dicom-watch.exe` + `LICENSE-Obsidian-icon.txt` + `config.toml.example` + `alarm.wav` + `delete.wav` |

Linux binary is dynamically linked against glibc only; X11/Wayland libraries
are loaded from the desktop at runtime via `dlopen` (no GTK/AppIndicator
packages needed). Windows binary is statically linked via
`x86_64-pc-windows-gnu` with the icon embedded as a `.rsrc` section.

---

## 7. Internationalization (i18n)

### 7.1 rust-i18n — compile-time embedded

```rust
#[macro_use] extern crate rust_i18n;
i18n!("locales");
```

Translation files in `locales/{en,pt-BR}.toml` are embedded into the binary at
compile time. No runtime file loading. Switch at runtime:

```rust
rust_i18n::set_locale("pt-BR");  // instant, no recompilation
```

### 7.2 Locale file structure

```toml
[status]       # status.watching, status.idle
[button]       # button.start, button.stop, button.clear_all, button.browse
[field]        # field.source_dir, field.dest_dir, sound_alert, delete_sound_alert, ...
[placeholder]  # placeholder values for text inputs
[section]      # section.settings, section.activity_log
[log]          # log.waiting, log.watching_start, log.tray_minimized
[error]        # error.source_missing, dest_missing, regex_invalid, sound_missing, delete_sound_missing
[tray]         # tray.setting
[tray_menu]    # tray_menu.restore, toggle_watch, delete_all, quit
```

---

## 8. Configuration system

### 8.1 TOML format

```toml
[directories]
source = "/home/user/Downloads"
destination = "/home/user/dicom/studies"

[filter]
mode = "glob"
pattern = "*.zip"

[sound]
enabled = true
file = "alarm.wav"

[delete_sound]
enabled = true
file = "delete.wav"

[locale]
language = "en"

[tray]
enabled = false
```

### 8.2 Validation on startup

- **Fail loud**: directories must exist, regex must compile, sound files must
  exist if enabled.
- **Opt-in with defaults**: `[tray]`, `[delete_sound]` use `#[serde(default)]`.
  Absent = disabled, no crash. `[sound]` and `[directories]` are always required.
- All errors go to `stderr` AND a native `rfd::MessageDialog` popup.

### 8.3 Save on every change

No separate "Save" button. Every field change in the GUI immediately serializes
`AppState` back to `config.toml` via `toml::to_string_pretty`.

### 8.4 Path resolution

```rust
pub fn resolve_path(path_str: &str, exe_dir: &Path) -> PathBuf {
    if Path::new(path_str).is_absolute() { path_str.into() }
    else { exe_dir.join(path_str) }
}
```

Relative paths (like `alarm.wav`) resolve against the directory containing the
binary. No hardcoded install paths.

### 8.5 Destination layout

Every processed archive is extracted into its own subdirectory under
`directories.destination`:

```
<destination>/
  CT_2024-01-01/        ← exam zip "CT_2024-01-01.zip"
  CT_2024-01-01 (2)/    ← second archive with the same stem
  RM_2024-02-10/
```

The folder name is derived from the archive stem, sanitized for path safety
(separators/control/Windows-invalid characters replaced, trailing dots and
spaces stripped, 120-byte cap, `exam` fallback), and allocated atomically with
`fs::create_dir` (`name`, `name (2)`, …). Entries keep their in-archive relative
paths and are checked with `enclosed_name()` to prevent zip-slip. On failure
(or if no file could be extracted) the partial folder is removed and the zip is
left for retry. `Delete All` removes the subdirectories recursively.

The watcher reacts to files created in the source directory and to files
renamed into it (`EventKind::Create` and
`EventKind::Modify(ModifyKind::Name(RenameMode::To))`). Browsers commonly
finish downloads by renaming a temporary `.crdownload`/`.part` file to `.zip`,
which surfaces as `RenameMode::To` on Linux inotify and as
`FILE_ACTION_RENAMED_NEW_NAME` on Windows; both are handled.

A single download can produce both accepted events (for example a `Create` for
a placeholder or intermediate file followed by `RenameMode::To` for the
finished archive). After a successful extraction the watcher records the
archive's path and file identity (length, modification time, and inode on
Unix) for 60 seconds. Follow-up events for that archive are ignored, so the
archive is never extracted twice and the app does not log
`File vanished before processing` after removing the source archive. A later
download saved at the same path has a different identity and is processed
normally.

---

## 9. Release pipeline

### 9.1 CI (GitHub Actions)

| Trigger | Action |
|---------|--------|
| Push to `master` | `cargo fmt --check` |
| Pull request to `master` | `cargo fmt --check` |
| Push tag `v*.*.*` | `cargo fmt --check`, tag↔`Cargo.toml` version guard, then auto-create GitHub Release |

CI never compiles. All building, linting, and testing is local.

### 9.2 Version workflow

```
bump Cargo.toml → cargo build (sync Cargo.lock) → commit → PR → merge
→ git tag vX.Y.Z <merge-sha> → git push origin vX.Y.Z
→ CI creates release → cargo build --release → release.sh → release-windows.sh
```

Tags are **lightweight** (`git tag v0.10.3 <sha>`, never `-a`/`-m`). The tag
must be `v<Cargo.toml version>`; the release job fails before creating a
release if they differ.

---

## 10. Error handling patterns

| Layer | Strategy |
|-------|----------|
| **Startup config** | Crash with `stderr` message + native OS dialog (`rfd::MessageDialog`) |
| **Field validation** | Red error text in GUI on every keystroke; `Start` refuses if errors exist |
| **Watcher** | Log errors and continue; extraction failure doesn't stop watching |
| **Sound** | Fail silently — spawn and forget; missing audio system doesn't block the app |
| **Tray** | Log to stderr + activity log; creation failure leaves the toggle off and closing quits; a missing watcher auto-registers when it appears and reopens a closed window |

---

## 11. Dependency rationale

| Crate | Why |
|-------|-----|
| `iced` 0.14 | Native GUI, Elm architecture, cross-platform, GPU-accelerated |
| `notify` 8 | Cross-platform filesystem events (inotify / ReadDirectoryChangesW) |
| `toml` + `serde` | Config parsing with derive macros |
| `zip` 2 | Zip extraction (no external `unzip` binary) |
| `regex` | Pattern matching for `filter.mode = "regex"` |
| `glob` | Pattern matching for `filter.mode = "glob"` |
| `chrono` | Timestamps in log lines |
| `rfd` 0.17 | Native file/folder picker dialogs + message dialogs |
| `rust-i18n` 4 | Compile-time i18n, `set_locale` at runtime |
| `tray-icon` 0.19 (Windows) | Win32 notification-area tray backend |
| `ksni` 0.3 (Linux) | StatusNotifierItem + DBusMenu over session D-Bus; no GTK/libappindicator runtime dependency |
| `image` 0.25 | PNG decode/resize for the tray icon |
| `winapi` (Win) | `PlaySoundW` for audio |
| `winres` (build) | Embed `.ico` as `.rsrc` in Windows `.exe` |

No application-level async runtime, no HTTP client, no database. (`ksni`'s
D-Bus service uses a small internal executor from `async-io`; the GUI remains
synchronous Iced.)

---

## 12. Replication recipe

### 12.1 Skeleton

```
src/
  main.rs    — AppState, Message, update(), view(), subscription()
  worker.rs  — thread::spawn + channel send
  config.rs  — load/validate/save TOML
locales/
  en.toml
build.rs    — Windows icon embedding
assets/
  icon.png
  icon.ico
config.toml.example
```

### 12.2 Rules

1. **AppState is flat and owned.** No lifetimes, no borrowed config fields.
2. **Message is a flat enum.** One variant per action.
3. **Thread → GUI via `mpsc::unbounded`.** The thread knows nothing about the GUI.
4. **Thread lifecycle via `AtomicBool` + `StopGuard`.** No `JoinHandle::abort()`.
5. **Config is validated before the GUI opens.** Crash with `rfd::MessageDialog`.
6. **Platform differences in `#[cfg]` blocks, not in business logic.**
7. **No application-level async runtime** unless you have 10+ concurrent IO
   streams (library-internal executors, e.g. for a D-Bus tray, are fine).
8. **All strings in locale files.** Never hardcode user-visible text.
9. **Save config on every field change.** No separate save button.
10. **Release CI does format-check only.** Build + package is local.
11. **Functions ≤ 30 lines.** Keep files compact; inline `#[cfg(test)]`
    modules may push source files past the 500-line guideline.
12. **All bundled audio files use WAV** for cross-platform compatibility.
13. **Archives never write into the destination root.** Extract each archive
    into its own sanitized, collision-safe subfolder.
14. **For close-to-tray, run as an `iced::daemon`.** Destroy the window on
    close and recreate it on restore; never rely on `Mode::Hidden` /
    `set_visible` (a no-op on Wayland).

### 12.3 Cargo.toml template

```toml
[package]
name = "your-app"
version = "0.1.0"
edition = "2024"
build = "build.rs"

[dependencies]
iced = { version = "0.14", default-features = false,
         features = ["wgpu", "image", "svg", "x11", "wayland", "thread-pool"] }
notify = "8"
toml = "0.8"
serde = { version = "1", features = ["derive"] }
rfd = "0.17"
rust-i18n = "4"
chrono = "0.4"

[target.'cfg(windows)'.dependencies]
tray-icon = { version = "0.19", default-features = false }
winapi = { version = "0.3", features = [...] }

[target.'cfg(target_os = "linux")'.dependencies]
ksni = { version = "0.3", default-features = false, features = ["blocking", "async-io"] }

[build-dependencies]
winres = "0.1"

[profile.release]
opt-level = "s"
lto = true
codegen-units = 1
strip = true
```

---

## 13. What this architecture avoids

- **No `Arc<Mutex<T>>` in production code.**
- **No application-level async runtime** (only library-internal D-Bus executors).
- **No event bus, no pub/sub.**
- **No widget library wrapping.**
- **No CI build matrix.**
- **No installer.**
- **No GTK or libappindicator runtime dependency on Linux.**
- **No auto-updater.**
- **No window-hiding assumption on Wayland** (`Mode::Hidden` is a no-op there; close-to-tray destroys and reopens the window).
