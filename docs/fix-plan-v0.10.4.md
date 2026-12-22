# Fix plan — v0.10.4 (runtime tray toggle + safe close-to-tray)

> Status: executed and verified. Release:
> [`v0.10.4`](https://github.com/docg1701/dicom-watch/releases/tag/v0.10.4)
> (previous `v0.10.3`). Incident report and verification record for the tray
> toggle regression.

## 1. Incident

On Debian 13 + GNOME 48 (Wayland) with `gnome-shell-extension-appindicator`
enabled, a user upgraded to `v0.10.3`, turned on **Minimize to system tray**,
and clicked the window's X button. The app logged
`Window hidden to system tray...` and hid the window, but **no tray icon
appeared**, leaving the running app unreachable.

## 2. Root cause

`v0.10.3` created the tray only in the `iced::application()` init closure and
only when `config.tray.enabled` was already `true` at startup:

```rust
if config.tray.enabled {
    match tray::init_tray() { Ok(ids) => TRAY_IDS.set(ids), ... }
}
```

`Message::TrayEnabledChanged` only updated `AppState.tray_enabled` and saved
`config.toml`; it never called `tray::init_tray()`. Therefore, when the toggle
was enabled at runtime:

1. `tray_enabled` became `true` and `config.toml` was written with
   `enabled = true`;
2. `TRAY_IDS` stayed `None`, so no SNI item was registered and the tray
   subscription was never created;
3. closing the window saw `tray_enabled == true` and hid it
   (`Window hidden to system tray...`) — with no tray icon to restore it.

Reproduced with the released `v0.10.3` Linux binary in the Debian 13 sandbox:
start with `tray.enabled = false`, click the UI toggle, then close the window.
The fake `org.kde.StatusNotifierWatcher` recorded zero registrations, config
changed to `enabled = true`, the window became `IsUnMapped`, and the process
stayed alive.

The same review found related lifecycle gaps:
- closing was gated on the config flag, not on tray readiness or watcher
  availability (so a failed tray init or missing watcher also hid the window);
- tray errors went only to stderr, invisible when launched from the desktop;
- the tray subscription was tied to `tray_enabled`, so disabling the toggle
  would have left an icon whose menu actions were no longer delivered.

## 3. Plan

### P1 — Initialize the tray when the toggle is enabled at runtime

- Add idempotent `initialize_tray()` in `src/main.rs` (sets `TRAY_IDS` once).
- Call it from the startup closure when config enables the tray **and** from
  `Message::TrayEnabledChanged(true)`, including the Windows backend.
- On failure: keep `tray_enabled = false`, save that state, and surface the
  error in the activity log (localized) in addition to stderr.
- Keep the tray subscription alive whenever `TRAY_IDS` exists (not only while
  `tray_enabled`), so menu actions/watcher events continue to work if the
  toggle is turned off; re-enabling does not need to recreate the icon.

### P2 — Never hide the window without a usable tray

- Track `tray_watcher_ok` in `AppState` (starts `true`; `WatcherOffline` sets
  it false, `WatcherOnline` sets it true).
- Close request hides only when `tray_enabled && TRAY_IDS.is_some() &&
  tray_watcher_ok`; otherwise it closes/quits the app.
- If the watcher disappears while the window is hidden, restore the window
  (`Mode::Windowed`) so the app cannot be stranded.

### P3 — Visible tray diagnostics

- Add `TrayAction::WatcherOffline` / `TrayAction::WatcherOnline`; the Linux
  `ksni` callbacks emit them, and `main.rs` appends localized activity-log
  lines (including the exact extension name and a hint when no watcher exists).
- Log tray enable/disable/init-failure/close-block status in the activity log,
  with English and pt-BR strings in `locales/{en,pt-BR}.toml`.
- Update the runtime `offline_message` hint to the exact extension name
  **AppIndicator and KStatusNotifierItem Support**.

### P4 — Version bump, tests and release

1. Bump `0.10.3 -> 0.10.4`, sync `Cargo.lock`, update README/config example/
   architecture/AGENTS.
2. Unit tests: add tray watcher-status event test (20 tests total).
3. UI E2E on Xvfb with the real binary + fake watcher:
   - A: config off -> UI toggle on -> SNI registers -> close hides -> Activate
     restores -> toggle off -> close exits.
   - B: config on at startup -> SNI registers -> close hides -> Quit exits.
   - C1: no watcher -> close exits instead of hiding.
   - C2: no watcher -> late watcher registers -> close hides -> Activate restores.
   - D: watcher disappears while hidden -> window restored.
   - E: D-Bus unavailable -> toggle reverts to off, error logged, close exits.
4. Re-run existing exam E2E and SNI harness; PR, CI, lightweight tag `v0.10.4`,
   release assets (Linux + Windows), download-and-smoke-test release binary.

## 4. Verification

- [x] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
      `cargo test` (20 tests).
- [x] UI E2E scenarios A, B, C1, C2, D, E against the built binary.
      (A reproduces the reported flow: config off -> toggle on -> SNI
      registered -> close hides -> Activate restores -> toggle off -> close
      exits. C1/D/E verify the safe fallbacks; screenshots confirm the
      activity-log messages and toggle state.)
- [x] Existing exam E2E and tray harness (full en, late watcher) against the
      release binary.
- [x] Windows cross-build (`.exe` with `.rsrc`, `0x20b48` bytes).
- [x] PR check, master push check, tag `v0.10.4` release creation.
      PR run `51072675266` (`check` pass, `release` skipped); master push
      `51073652948` (`check` pass); tag `v0.10.4` run `51073740972`
      (`check` + `release` pass).
- [x] Linux/Windows zips uploaded and validated; downloaded Linux asset tested
      with all scenarios A/B/C1/C2/D/E and exam E2E.

## 6. Release record

| Item | Result |
|---|---|
| PR | [#6](https://github.com/docg1701/dicom-watch/pull/6) (squash merge `cee5703`) |
| Tag | `v0.10.4` (lightweight) on `cee5703` |
| Release | <https://github.com/docg1701/dicom-watch/releases/tag/v0.10.4> |
| Linux asset | `dicom-watch-v0.10.4-linux-x86_64.zip` — 6,720,618 bytes, 8 files; SHA-256 `ef4845bfe2241ead3cefc11c836756c8a2eed0a691a17ba582d849745f0328c9` |
| Windows asset | `dicom-watch-v0.10.4-windows-x86_64.zip` — 5,255,895 bytes, 5 files; exe `.rsrc` `0x20b48`; SHA-256 `716bd79c9365097582808058c643500f330f704f9540e441d786db51c439a6d6` |
| Downloaded asset smoke test | Scenario A (config off → toggle on → SNI registered → close hides → Activate restores → toggle off → close exits) plus B/C1/C2/D/E, exam E2E and SNI full/late harness: all passed; loader deps only libc/libm |

## 5. Residual notes

- Real GNOME Shell 48/Wayland still cannot be launched in the sandbox; GNOME
  compatibility is verified against Debian's extension v59-4 and upstream
  extension sources plus protocol-level emulation. The v0.10.4 fix addresses
  the runtime-enable flow and adds visible watcher diagnostics for startup
  flows.
- The tray icon remains available for the rest of the session after being
  created once; toggling **Minimize to system tray** off disables hide-on-close
  (closing quits) without removing the icon. A fresh launch with
  `tray.enabled = false` starts without an icon.
- A very slow direct write that is still incomplete after the 500 ms settle
  delay is kept for retry (pre-existing; browser rename-style downloads are
  handled).
