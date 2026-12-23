# Fix plan — v0.10.6 (duplicate watcher events / phantom "File vanished" log)

> Status: executed and verified. Release:
> [`v0.10.6`](https://github.com/docg1701/dicom-watch/releases/tag/v0.10.6)
> (previous `v0.10.5`). Incident report for the spurious
> `File vanished before processing` activity-log line after every extraction.

## 1. Incident

After v0.10.5 was confirmed working, the Activity Log showed:

```text
File vanished before processing: <archive>.zip
```

immediately after a successful extraction. The exam itself was extracted
correctly and the original archive was removed; the line was harmless noise,
but it appeared on every extraction and looked like an error.

## 2. Root cause

The watcher processes only one event at a time and waits 500 ms per candidate
for the writer to finish. `event_path()` accepts both `Create` and
`Modify(Name(RenameMode::To))`, deliberately supporting direct downloads and
browser-style temporary-file renames. A single download can produce **both**
accepted events — for example when a save dialog/portal creates a placeholder
target file and the downloader then renames the completed temporary archive
over it:

1. `Create(File)` for `browser.zip` (placeholder) arrives and sleeps 500 ms.
2. While it waits, the downloader writes a temporary zip and renames it over
   `browser.zip`, producing `Modify(Name(To))` for the same path.
3. The first event extracts the finished archive and removes `browser.zip`.
4. The queued second event waits 500 ms, finds the path gone, and logs
   `File vanished before processing: browser.zip`.

Direct creations and simple temp-to-final renames emit only one accepted event
each (verified with an inotify probe), which is why the log did not appear in
all environments. A unit/integration reproduction using the placeholder +
rename sequence produced the exact log line on v0.10.5.

## 3. Fix

- Add a small `FileIdentity` (length, modification time, plus inode on Unix)
  and a `processed: HashMap<PathBuf, ProcessedArchive>` in the watcher loop,
  retained for 60 seconds.
- Before the 500 ms settle delay, `already_processed()` ignores an event when:
  - the path is absent (stale event for an archive we already removed), or
  - the path still exists with the same identity (duplicate event for an
    archive we already handled; e.g. source cleanup failed).
- After extraction succeeds, `remember_processed()` records the archive path
  and identity captured before extraction. This happens whether or not
  removing the source archive succeeded, preventing a re-extraction of the
  same file.
- A file present at the same path with a **different** identity is a new
  download and is processed normally; stale entries expire after the TTL.
- Genuine disappearance before processing (the file was removed by something
  else during the 500 ms settle) still logs the message; the duplicate-event
  path no longer triggers it.
- No config format, UI, tray or destination-layout changes.

## 4. Verification

- [x] `cargo fmt --check`, `cargo clippy --all-targets -- -D warnings`,
      `cargo test` — **24 passed** (16 watcher + 8 tray).
- [x] New unit tests: stale event after removal is skipped; duplicate while
      archive remains is skipped; new download at the same path is accepted
      and clears the stale record.
- [x] New integration test uses the real `notify` watcher and extraction:
      placeholder `browser.zip` + temp zip renamed over it; follow-up event
      produces no `File vanished` and only one exam folder. A second download at
      the same path extracts to `browser (2)`.
- [x] Real-app E2E on Xvfb (v0.10.6 build): Start watching → placeholder
      `browser.zip` + temp rename → `browser/`; later direct `browser.zip` →
      `browser (2)/`; browser-style temp rename `renamed.zip` → `renamed/`.
      Activity Log contained no `File vanished before processing`.
- [x] Same real-app E2E against the downloaded **v0.10.5** Linux asset
      reproduced the bug: the Activity Log showed `File vanished before
      processing: browser.zip` right after the first `Done.`; v0.10.6 does not.
- [x] PR check, master push check, tag `v0.10.6` release creation.
      PR run `51397705047` (`check` pass, `release` skipped); master push
      `51397855290` (`check` pass); tag `v0.10.6` run `51397892588`
      (`check` + `release` pass).
- [x] Linux/Windows release zips uploaded and validated (contents, loader
      dependencies libc/libm, Windows PE32+ with `.rsrc`).
- [x] Downloaded v0.10.6 Linux asset inspected and smoke-checked with the
      same Xvfb E2E: `browser/`, `browser (2)/` and `renamed/` extracted with
      the right payloads; source empty; Activity Log had no
      `File vanished before processing`.

## 5. Release record

| Item | Result |
|---|---|
| PR | [#9](https://github.com/docg1701/dicom-watch/pull/9) (squash merge `0ae3d33`) |
| Tag | `v0.10.6` (lightweight) on `0ae3d33` |
| Release | <https://github.com/docg1701/dicom-watch/releases/tag/v0.10.6> |
| Linux asset | `dicom-watch-v0.10.6-linux-x86_64.zip` — 6,719,904 bytes, 8 files; SHA-256 `aa6c00fe13fbf8b35da66bfab751fc427a566f8142a7fd9fbdb65e64e7173ee1` |
| Windows asset | `dicom-watch-v0.10.6-windows-x86_64.zip` — 5,254,012 bytes, 5 files; `.rsrc` `0x20b48`; SHA-256 `1bdd16fcfcceb6ceb01603f4981427e18adf23aead4fee4f5a5140fdf7e82558` |

## 6. Residual notes

- Duplicate suppression lasts 60 seconds. That covers queued events after even
  a slow extraction (the timer starts after extraction); a new download saved
  at the same path has a different identity and is always accepted.
- If a download creates a placeholder and then takes longer than 500 ms before
  renaming the final archive, the watcher may attempt to extract the empty
  placeholder and log a failed-extraction line; the later rename event still
  processes the finished archive. This is pre-existing timing behavior, not the
  phantom vanished-file log fixed here.
- The test exercises the real notify watcher and extraction thread without the
  Iced window; UI/tray code is unchanged.
