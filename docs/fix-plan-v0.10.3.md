# Fix plan — v0.10.3 (exam isolation + Linux tray + release pipeline)

> Status: executed and verified. Release: [`v0.10.3`](https://github.com/docg1701/dicom-watch/releases/tag/v0.10.3)
> (previous `v0.10.2`). This document records the investigation, the plan, and
> the evidence collected for each item.

## 1. Reported bugs

1. **Sequential exams overwrite each other.** Downloading two exams for the
   same patient one after another leaves only the last exam's images in the
   destination folder.
2. **Tray icon never appears on Debian 13 (trixie) + GNOME 48**, on both Xorg
   and Wayland, even with the AppIndicator and KStatusNotifierItem Support
   extension installed and working for other apps. The tray worked on Linux
   Mint.

## 2. Root causes

### 2.1 Destination collision (`src/watcher.rs`)

`extract_zip()` joined every archive entry directly onto `dest_dir`
(`dest_dir.join(entry.enclosed_name())`). Archives from the same patient share
internal paths (for example `DICOM/IMG0001.dcm`), so a later archive
overwrote the earlier one's files. Nothing in the destination namespace
identified which archive an entry came from.

A second watcher gap surfaced during integration testing: `watcher::start()`
only accepted `EventKind::Create(_)`. Inotify reports browser-style atomic
renames (`.crdownload`/`.part` -> `.zip`, or a temp file moved into the source
directory) as `EventKind::Modify(ModifyKind::Name(RenameMode::To))`, and
Windows `FILE_ACTION_RENAMED_NEW_NAME` maps to the same variant; renamed-in
archives were ignored. `event_path()` now accepts both.

### 2.2 Linux tray (`src/tray.rs` + Linux dependency graph)

- `tray-icon` 0.19.3 on Linux uses the `libappindicator` backend, which
  `dlopen`s `libayatana-appindicator3.so.1` / `libappindicator3.so.1` and
  **panics** when neither is present (`libappindicator-sys-0.9.0/src/lib.rs:41`).
  The panic happens on the dedicated GTK thread, so `init_tray()` only returns
  `Err("tray thread panicked before sending IDs")`; `main.rs` prints it to
  stderr and continues without a tray.
- Debian GNOME does not install `libayatana-appindicator3-1` by default. It
  was absent in the Debian 13 sandbox (`ldconfig`/`dpkg` and `LD_LIBRARY_PATH`
  checks); `gnome-shell-extension-appindicator` 59-4 does not depend on it.
  Linux Mint ships the library, which is why the tray worked there.
- Reproduced with the released `v0.10.2` Linux binary in Debian 13:

  ```text
  thread '<unnamed>' panicked at .../libappindicator-sys-0.9.0/src/lib.rs:41:5:
  Failed to load ayatana-appindicator3 or appindicator3 dynamic library
  ...
  DicomWatch: tray creation failed: tray thread panicked before sending IDs
  ```

  With the library extracted into `LD_LIBRARY_PATH`, the same binary registers
  `:1.x/org/ayatana/NotificationItem/tray_icon_tray_app` with a watcher — so
  the missing shared library is the immediate cause.
- Secondary limitations of the old Linux backend: `tray-icon` hardcodes the
  AppIndicator id `"tray-icon tray app"`, uses a GTK menu, and never emits
  click events on Linux (`tauri-apps/tray-icon#104`). The GTK thread and
  native GTK library were only needed by this backend.

### 2.3 CI / release pipeline gaps (needed for the requested bugfix release)

- `.github/workflows/ci.yml` triggered `push`/`pull_request` on `branches:
  [main]`, but the only/default branch is `master`. All 44 historical runs
  were tag pushes; no branch push or pull request ever ran the `check` job.
- `scripts/release.sh` omitted `assets/LICENSE-Obsidian-icon.txt` from the
  Linux zip even though `AGENTS.md` requires it (the Windows zip included it).
- `build.rs` emitted `cargo:rustc-link-lib=static=resource` via `winres`.
  `resource.o` contains only a `.rsrc` section (no symbols), so GNU ld did not
  pull the archive member; the Windows executable had no `.rsrc` section.

## 3. Plan

### P1 — Isolate each exam in its own destination folder

- Add a per-archive extraction directory under `dest_dir`, named from the
  archive filename stem and sanitized (separators, control and Windows-invalid
  characters mapped to `_`; trailing spaces/dots stripped; capped at 120 bytes
  without splitting UTF-8; empty, `.`/`..` and Windows reserved device names
  fall back to `exam`).
- Accept both `EventKind::Create` and
  `EventKind::Modify(ModifyKind::Name(RenameMode::To))` so archives renamed
  or moved into the source directory (browser download completion) are
  detected, while `From`/`Both`/`Data`/`Remove` are ignored.
- Allocate the directory atomically with `fs::create_dir`, trying `name`,
  `name (2)`, `name (3)`, … so directories, files and symlinks all collide
  safely without a check-then-create race.
- Keep `enclosed_name()` for zip-slip safety; skip unsafe entries. Open/parse
  the archive before creating the folder. If an entry fails, or no file could
  be extracted, remove the partial folder and return the error (archive is
  kept for retry). Log the exact per-exam output directory.
- No config format change; `Delete All` already removes directories
  recursively.

### P2 — Pure-Rust Linux StatusNotifierItem tray

- Replace the Linux tray backend with `ksni` 0.3.9 (`blocking` + `async-io`
  features): native `org.kde.StatusNotifierItem` + `com.canonical.dbusmenu`
  over the session D-Bus. No GTK, no `libayatana-appindicator3`, no display
  server dependency (works identically on X11 and Wayland, GNOME 48 extension
  v59+ reads the same protocol).
- Move `tray-icon` to a Windows-only dependency and drop `gtk`. Windows keeps
  its existing backend unchanged.
- Tray item: id `dicom-watch`, title `DicomWatch`, status Active, localized
  menu items (`Restore`, `Start/Stop Watching`, `Delete All Files`, `Quit`)
  wired to the existing `TrayAction` channel; `Activate` restores the window.
- Icon: decode embedded `assets/icon.png` once and expose `IconPixmap` entries
  at 16/22/24/32/48/64/128/256 px in ARGB32 network byte order (Cogl
  `ARGB_8888` memory order `A,R,G,B`; GNOME panel picks the smallest pixmap ≥
  panel size).
- Startup robustness: `assume_sni_available(true)`; actionable stderr
  diagnostic when `org.kde.StatusNotifierWatcher` is absent, automatic
  registration when the watcher appears later. Keep `init_tray()`/`start()`
  signatures and `main.rs` unchanged.
- Bonus (build.rs): pass `resource.o` directly to the linker for
  `target_env = gnu`, so the Windows `.exe` actually contains the icon.

### P3 — CI and release scripts

- Fix triggers to `master` for both `push` and `pull_request`.
- Add a release-job guard that fails unless the tag is exactly
  `v<Cargo.toml package version>`.
- Pass tag/repository via environment variables, quote ranges/paths, fail
  fast, and anchor previous-tag exclusion (`grep -Fxv`).
- Include `assets/LICENSE-Obsidian-icon.txt` in the Linux zip.
- Keep CI format-only and local binary builds/uploads per `AGENTS.md`.

### P4 — Version bump, PR and release

1. Bump `Cargo.toml` to `0.10.3`, sync `Cargo.lock` with `cargo build`.
2. Run `cargo fmt --check && cargo clippy -- -D warnings && cargo test`.
3. Update README, `config.toml.example`, `docs/architecture.md`, `AGENTS.md`.
4. Commit, open PR to `master`, verify the PR `check` run on GitHub, merge.
5. Verify the post-merge push CI run on `master`.
6. Create lightweight tag `v0.10.3` on the merge commit and push it.
7. Verify the tag CI run creates the GitHub Release with changelog.
8. Build Linux and Windows release binaries locally, upload both zips with
   `scripts/release.sh` / `scripts/release-windows.sh`, verify asset names and
   contents, and smoke-test the released Linux binary in Debian 13.

## 4. Verification checklist

Status values are filled from actual command output during execution.

### P1 — exam isolation

- [x] Unit tests for two archives with identical internal paths.
- [x] Unit tests for same-stem suffix `(2)`, sanitization, existing file/dir
      collisions, zip-slip entries, partial failure cleanup, empty archives.
- [x] End-to-end notify watcher check: two zips dropped sequentially into a
      watched folder produce two exam folders with both payloads intact.
      (rename-based and direct-write drops; same-stem collision; 12 watcher
      tests + real binary E2E.)
- [x] `Delete All` removes exam subdirectories (existing recursive path).

### P2 — Linux tray

- [x] `cargo tree`/binary check: no `gtk`/`libappindicator`/`libayatana` on
      the Linux dependency/loader path. (`cargo tree --target
      x86_64-unknown-linux-gnu`; dynamic loader list shows only libc/libm.)
- [x] Build starts with `tray.enabled = true` in Debian 13 with no
      `libayatana-appindicator3` installed, without panic.
- [x] SNI registration observed with a fake `org.kde.StatusNotifierWatcher`.
- [x] `Id`, `Title`, `Status`, `Menu`, `IconPixmap` properties match GNOME
      extension v59 expectations; decoded icon matches `assets/icon.png`
      (ARGB order, dimensions, pixel values).
- [x] DBusMenu menu path matches the GNOME extension: `GetLayout(0, -1,
      ['type', 'children-display'])` returns the root, child IDs and submenu
      flag; `GetGroupProperties(ids, [])` returns the localized labels (ksni
      omits default `type`/`label` properties per the DBusMenu spec, and the
      extension's `PropertyStore` supplies the defaults). `Event('clicked')`
      for Restore/Start-Stop/Delete All/Quit produces the expected app
      action; `Activate` restores the window.
- [x] Missing watcher: app starts, clear diagnostic, no crash; late watcher is
      registered automatically.
- [x] Windows branch still compiles (cross-build) and tray code unchanged.
      (`cargo check` + `cargo clippy` for `x86_64-pc-windows-gnu`, full release
      build, `.rsrc` section embedded.)

### P3 — CI/release

- [x] YAML and shell syntax validation; simulated release-notes generation
      for `v0.10.3` (`PREV_TAG=v0.10.2`), matching and mismatching version.
- [x] PR `check` run succeeds on GitHub (previously impossible).
      Runs [51057392889](https://github.com/docg1701/dicom-watch/actions/runs/51057392889)
      and [51060171652](https://github.com/docg1701/dicom-watch/actions/runs/51060171652):
      `event=pull_request`, `check=success`, `release=skipped`.
- [x] Post-merge `master` push `check` run succeeds
      ([51060952693](https://github.com/docg1701/dicom-watch/actions/runs/51060952693)).
- [x] Tag `v0.10.3` run creates release; title/body/changelog correct
      ([51061050877](https://github.com/docg1701/dicom-watch/actions/runs/51061050877):
      `check=success`, `release=success`; version guard and release notes ran).
      Release: `v0.10.3: fix: isolate exam folders and fix Linux tray + CI
      release (0.10.2 -> 0.10.3) (#5)`; body has `### Fixed` + Full Changelog.
- [x] Linux zip contains binary, `install.sh`, `uninstall.sh`, `icon.png`,
      `LICENSE-Obsidian-icon.txt`, `config.toml.example`, `alarm.wav`,
      `delete.wav`.
- [x] Windows zip contains exe with `.rsrc` icon section, example config,
      license, and both sounds.
- [x] Released Linux binary from the GitHub asset smoke-tested in Debian 13
      with tray enabled and fake watcher (no `libayatana-appindicator3`).

## 5. Residual risks / notes

- The sandbox is Debian 13 with LXQt on X11, so GNOME Shell 48 itself cannot
  be launched; GNOME compatibility is verified against Debian's packaged
  **AppIndicator and KStatusNotifierItem Support** extension source
  (`gnome-shell-extension-appindicator` 59-4, `shell-version` includes 48) and
  a protocol-level watcher harness. The SNI/D-Bus code path does not touch
  X11/Wayland APIs, so it is display-server agnostic; the iced/winit Wayland
  feature still compiles.
- The Windows binary is cross-compiled and inspected (PE section/resource and
  contents), not executed on Windows in this environment.
- Close-to-tray still keys off `tray.enabled` rather than tray-init success
  (pre-existing), so if `init_tray()` failed completely (e.g. no session D-Bus)
  closing the window would hide it without an icon. The new backend only needs
  the session bus and prints an actionable diagnostic + auto-registers when a
  watcher appears; tying close-to-tray to init success is a possible follow-up.
- After upgrading, previously extracted flat files remain in the destination
  root; new archives land in per-exam subfolders. `Delete All` cleans both.

## 6. Release record

| Item | Result |
|---|---|
| Tag | `v0.10.3` (lightweight) on merge commit `d6bdb61` |
| Release | <https://github.com/docg1701/dicom-watch/releases/tag/v0.10.3> |
| Linux asset | `dicom-watch-v0.10.3-linux-x86_64.zip` — 6,718,584 bytes, 8 files (incl. `LICENSE-Obsidian-icon.txt`) |
| Windows asset | `dicom-watch-v0.10.3-windows-x86_64.zip` — 5,253,972 bytes, 5 files; `dicom-watch.exe` has `.rsrc` (`0x20b48` bytes) |
| CI | PR check + master push check + tag `check`/`release` all green |
| Asset smoke test | Downloaded Linux zip binary: loader deps only `libc`/`libm`; E2E + tray full + late-watcher harness all passed in Debian 13 without `libayatana-appindicator3` |
| Independent review | No blockers/majors; real extension-path emulation (GetLayout + GetGroupProperties + Event/Activate) and edge-case E2E (zip-slip, empty/corrupt zips, unicode/space names, pre-existing file collision) passed against the downloaded release binary |
