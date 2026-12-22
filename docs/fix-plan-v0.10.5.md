# Fix plan — v0.10.5 (Wayland close-to-tray + icon diagnostics)

> Status: executed and verified. Release:
> [`v0.10.5`](https://github.com/docg1701/dicom-watch/releases/tag/v0.10.5)
> (previous `v0.10.4`). Incident report for the GNOME 48 Wayland close-to-tray
> failure.

## 1. Incident

On GNOME 48 **Wayland** with the AppIndicator and KStatusNotifierItem Support
extension, clicking the window's X button with **Minimize to system tray**
enabled did not close the window, and no tray icon appeared to restore it.
The activity log claimed `Window hidden to system tray...`, but the window
stayed on screen. In v0.10.3 the icon was also missing because the runtime
toggle never initialized the tray (fixed in v0.10.4); v0.10.4 still could not
close the window on Wayland.

## 2. Root causes

### 2.1 `Mode::Hidden` is a no-op on Wayland

`v0.10.4` implemented close-to-tray with
`window::set_mode(id, window::Mode::Hidden)`. Iced translates that to
`winit::window::Window::set_visible(false)`. In `winit` 0.30.13, the Wayland
backend is explicit:

```rust
pub fn set_visible(&self, _visible: bool) {
    // Not possible on Wayland.
}
```

The X11 backend implements it (`XMapWindow`/`XUnmapWindow`), which is why the
Xvfb/X11 E2E tests passed while the real GNOME Wayland window never
disappeared. The compositor does allow clients to **close/destroy** their
window, and winit implements minimize on Wayland (`xdg_toplevel.set_minimized`)
but cannot unminimize it (`set_minimized(false)` is ignored). Hiding and later
restoring the same window is therefore not portable to Wayland.

### 2.2 Runtime tray toggle (fixed in v0.10.4)

`v0.10.3` only created the tray at startup when `tray.enabled` was already
true; enabling the toggle at runtime saved the config and hid the window
without ever creating an SNI item. `v0.10.4` added `initialize_tray()` on the
toggle and safety checks so the window is never hidden without a working
tray; those changes are kept.

### 2.3 Quit reply race introduced by closing windows asynchronously

When a daemon calls `iced::exit()` directly from a tray menu `Quit` callback,
the process can tear down its D-Bus connection before ksni sends the reply to
`DBusMenu.Event('clicked')`, producing a `NoReply` error in the host. A short
delay before exiting fixes the ordering.

## 3. Plan

### P1 — Run as an Iced daemon and close/reopen the window

- Replace `iced::application` with `iced::daemon` (the daemon stays alive with
  zero windows; `window::close` destroys a window without exiting).
- Boot opens the initial window with `window::open(window_settings())`
  (750×700, resizable, embedded icon, `exit_on_close_request = false`); title
  stays `TITLE` through the daemon `.title(TITLE)`.
- Track `window_id: Option<window::Id>` in `AppState`.
- On `WindowCloseRequested(id)`:
  - tray enabled + initialized + watcher available → clear `window_id` and
    `window::close(id)`; daemon keeps running and tray icon stays registered.
  - otherwise → `iced::exit()` (covers toggle off, tray init failure, missing
    watcher).
- On tray `Restore`/`Activate`/`WatcherOffline`: `restore_window()` focuses the
  open window (`window::gain_focus`) or opens a fresh window when closed to
  tray; AppState (settings, activity log, running watcher) is preserved.
- Keep the runtime tray initialization, close gating, and watcher status
  diagnostics from v0.10.4; gate the Linux-only watcher `TrayAction` variants
  and match arms with `#[cfg(target_os = "linux")]` to remove a Windows
  dead-code warning.

### P2 — Graceful tray Quit

- Add `Message::ExitRequested`; tray `Quit` schedules it after 120 ms so the
  D-Bus `Event('clicked')` reply is sent before `iced::exit()`.

### P3 — Verification and release

1. Bump `0.10.4 -> 0.10.5`, sync `Cargo.lock`, update README/config example/
   architecture/AGENTS.
2. `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
   `cargo test` (20 tests).
3. UI E2E on Xvfb (real binary + fake watcher):
   - A: config off → toggle on → SNI registered → X closes window (window gone)
     → SNI `Activate` reopens a visible 750×700 window → toggle off → X exits.
   - B: tray enabled at startup → X closes window → menu `Restore` reopens →
     X closes → menu `Quit` exits 0.
   - C1: no watcher → X exits instead of leaving an unreachable app.
   - C2: no watcher → late watcher registers → X closes → `Activate` reopens.
   - D: watcher disappears while window is closed → window auto-reopens.
   - E: no session D-Bus → toggle reverts to off, error logged, X exits.
   - F: watcher runs while window is closed; two exams are extracted in the
     background; reopening restores the UI/log; `Quit` exits.
4. Extension-path verification with `Gio.DBusProxy` against extension v60 XML
   (`StatusNotifierItem.xml`, `DBusMenu.xml`): cached SNI properties and
   `IconPixmap` types, `GetLayout(0, -1, ['type','children-display'])`,
   `GetGroupProperties` labels, `Introspect` `Activate`, window close/reopen,
   and `DBusMenu.Event('clicked')` Quit.
5. Re-run existing exam E2E and adapted SNI harness (close destroys window;
   Restore/Activate reopen it).
6. PR, CI, lightweight tag `v0.10.5`, release assets, download-and-smoke-test.

## 4. Verification

- [x] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
      `cargo test` (20 tests).
- [x] UI E2E scenarios A, B, C1, C2, D, E, F against the built and released
      binaries (X closes/destroys the window, Activate/Restore opens a new
      750×700 window, state/log survives; background exam extraction while
      closed; Quit exits 0).
- [x] `Gio.DBusProxy` extension v60 emulation and SNI harness (full + late).
- [x] Exam E2E against the release binary.
- [x] Windows cross-build (`.exe` with `.rsrc`; no dead-code warnings).
- [x] PR check, master push check, tag `v0.10.5` release creation.
      PR run `51077917741` (`check` pass, `release` skipped); master push
      `51078743030` (`check` pass); tag `v0.10.5` run `51078844014`
      (`check` + `release` pass).
- [x] Linux/Windows zips uploaded and validated; downloaded Linux asset
      smoke-tested with scenarios A–F and exam E2E.

## 6. Release record

| Item | Result |
|---|---|
| PR | [#7](https://github.com/docg1701/dicom-watch/pull/7) (squash merge `3bf2ba1`) |
| Tag | `v0.10.5` (lightweight) on `3bf2ba1` |
| Release | <https://github.com/docg1701/dicom-watch/releases/tag/v0.10.5> |
| Linux asset | `dicom-watch-v0.10.5-linux-x86_64.zip` — 6,717,337 bytes, 8 files; SHA-256 `0703567605544f1f5d4489446b12af89a22797ba5455f995666389e91ec78e66` |
| Windows asset | `dicom-watch-v0.10.5-windows-x86_64.zip` — 5,253,920 bytes, 5 files; `.rsrc` `0x20b48`; SHA-256 `2e804f71c4d7a22dee66b01d2052ea6b36e432bbec2666344ceb7861d0213dde` |
| Downloaded asset smoke test | Scenarios A–F, `Gio.DBusProxy` extension-v60 emulation, exam E2E and SNI full/late harness all passed; loader deps only libc/libm |

## 5. Residual notes

- A real GNOME Shell 48 + Wayland session cannot be launched in the sandbox.
  The fix no longer depends on hiding a window (impossible on Wayland):
  close-to-tray destroys the window and Restore opens a new one, both supported
  by winit's Wayland backend. The SNI/menu path was verified against the
  extension v60 XML with `Gio.DBusProxy`, the same proxy type the extension
  uses.
- The tray icon's visibility still depends on the extension/StatusNotifier
  watcher. If the icon does not appear, the activity log now reports tray init
  failures and `StatusNotifierWatcher` availability explicitly.
- When a window is closed to the tray and reopened, the new window uses the
  default 750×700 geometry; application state, settings, log and watcher keep
  running.
- The tray icon remains for the rest of the session after being created once;
  toggling minimize-to-tray off disables close-to-tray (X exits) without
  removing the icon. A fresh launch with `tray.enabled = false` starts without
  an icon.
