use crate::config::FilterMode;
use chrono::Local;
use notify::Event;
use notify::event::{ModifyKind, RenameMode};
use notify::{EventKind, RecursiveMode, Watcher};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};
use zip::ZipArchive;
use zip::read::ZipFile;

/// Start a background watcher on `source_dir` that filters files matching
/// `pattern` (glob or regex), extracts each zip archive into its own folder
/// under `dest_dir`, plays `sound_file` on success, and pushes status lines to
/// `event_sender`.
///
/// Pass `running` to signal stop; the watcher loop checks this flag.
#[allow(clippy::too_many_arguments)]
pub fn start(
    source_dir: PathBuf,
    dest_dir: PathBuf,
    filter_mode: FilterMode,
    pattern: String,
    sound_enabled: bool,
    sound_file: PathBuf,
    log_sender: iced::futures::channel::mpsc::UnboundedSender<String>,
    running: Arc<AtomicBool>,
) {
    thread::spawn(move || {
        let log = |msg: &str| {
            let ts = Local::now().format("%H:%M:%S");
            let line = format!("[{}] {}", ts, msg);
            let _ = log_sender.unbounded_send(line);
        };

        // Compile the filter once.
        let matcher: Box<dyn Fn(&str) -> bool + Send> = match filter_mode {
            FilterMode::Glob => {
                let pat = match glob::Pattern::new(&pattern) {
                    Ok(p) => p,
                    Err(e) => {
                        log(&format!("Invalid glob pattern '{}': {}", pattern, e));
                        return;
                    }
                };
                Box::new(move |name: &str| pat.matches(name))
            }
            FilterMode::Regex => {
                let re = match regex::Regex::new(&pattern) {
                    Ok(r) => r,
                    Err(e) => {
                        log(&format!("Invalid regex pattern '{}': {}", pattern, e));
                        return;
                    }
                };
                Box::new(move |name: &str| re.is_match(name))
            }
        };

        let (notify_tx, notify_rx) = std::sync::mpsc::channel();

        let mut watcher = match notify::recommended_watcher(move |event| {
            let _ = notify_tx.send(event);
        }) {
            Ok(w) => w,
            Err(e) => {
                log(&format!("Failed to create file watcher: {}", e));
                return;
            }
        };

        if let Err(e) = watcher.watch(&source_dir, RecursiveMode::NonRecursive) {
            log(&format!(
                "Failed to watch directory '{}': {}",
                source_dir.display(),
                e
            ));
            return;
        }

        log(&format!(
            "Watching '{}' -> '{}' ({}: {})",
            source_dir.display(),
            dest_dir.display(),
            match filter_mode {
                FilterMode::Glob => "glob",
                FilterMode::Regex => "regex",
            },
            pattern
        ));

        // Browsers can emit several accepted events for one download (for
        // example Create for a placeholder followed by Rename(To) for the
        // completed archive). Remember recently processed archives so
        // follow-up events don't extract twice or report a vanished file.
        let mut processed: HashMap<PathBuf, ProcessedArchive> = HashMap::new();

        // Main loop: receive filesystem events and process.
        while running.load(Ordering::Relaxed) {
            let event = match notify_rx.recv_timeout(Duration::from_millis(500)) {
                Ok(event) => event,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => break,
            };

            let event = match event {
                Ok(e) => e,
                Err(e) => {
                    log(&format!("Watch error: {}", e));
                    continue;
                }
            };

            // Process files that appear in the watched directory: direct creations
            // and files renamed into place (e.g. browser temp file -> `.zip`).
            let path = match event_path(&event) {
                Some(path) => path,
                None => continue,
            };

            let file_name = match path.file_name().and_then(|n| n.to_str()) {
                Some(n) => n,
                None => continue,
            };

            if !matcher(file_name) {
                continue;
            }

            if already_processed(&mut processed, &path) {
                continue;
            }

            // Small delay: let the writing process finish.
            thread::sleep(Duration::from_millis(500));

            // Verify the file still exists and is readable.
            if !path.exists() {
                log(&format!("File vanished before processing: {}", file_name));
                continue;
            }

            let archive_identity = FileIdentity::of(&path);
            log(&format!("New file detected: {}", file_name));

            // Extract the zip archive into its own per-exam folder.
            match extract_zip(&path, &dest_dir) {
                Ok(extracted) => {
                    log(&format!(
                        "Extracted {} file(s) to '{}'",
                        extracted.file_count,
                        extracted.dir.display()
                    ));

                    // Remove the original zip.
                    if let Err(e) = fs::remove_file(&path) {
                        log(&format!(
                            "Failed to remove original file '{}': {}",
                            path.display(),
                            e
                        ));
                    } else {
                        log("Original archive removed.");
                    }

                    remember_processed(&mut processed, &path, archive_identity);

                    // Play notification sound.
                    if sound_enabled {
                        play_sound(&sound_file);
                    }

                    log("Done.");
                }
                Err(e) => {
                    log(&format!("Failed to extract '{}': {}", path.display(), e));
                }
            }
        }

        log("Watcher stopped.");
    });
}

/// Return the target path of an event that finishes a file in `source_dir`.
///
/// `Create` covers files written directly. `Modify(Name(To))` covers files
/// renamed into place: browsers finish downloads by renaming a temporary
/// `.crdownload`/`.part` file to `.zip`, which inotify reports as `MOVED_TO`
/// and notify surfaces as `ModifyKind::Name(RenameMode::To)`, not `Create`.
fn event_path(event: &Event) -> Option<PathBuf> {
    let completes_file = matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Modify(ModifyKind::Name(RenameMode::To))
    );
    if completes_file {
        event.paths.first().cloned()
    } else {
        None
    }
}

/// How long handled archive paths suppress duplicate/stale filesystem events.
const PROCESSED_EVENT_TTL: Duration = Duration::from_secs(60);

/// Cheap identity of a file on disk, used to tell a stale event for an
/// already-handled archive from a new download saved at the same path.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FileIdentity {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: u64,
}

impl FileIdentity {
    fn of(path: &Path) -> Option<Self> {
        let meta = fs::metadata(path).ok()?;
        #[cfg(unix)]
        let inode = {
            use std::os::unix::fs::MetadataExt;
            meta.ino()
        };
        Some(Self {
            len: meta.len(),
            modified: meta.modified().ok(),
            #[cfg(unix)]
            inode,
        })
    }
}

struct ProcessedArchive {
    identity: Option<FileIdentity>,
    at: Instant,
}

/// Whether a filesystem event for `path` refers to an archive already handled.
///
/// - File absent: stale event for the archive we removed after extraction.
/// - File present with the same identity: duplicate event for the same
///   archive (e.g. source cleanup failed).
/// - File present with a different identity: a new download at the same path,
///   which must be processed normally.
fn already_processed(processed: &mut HashMap<PathBuf, ProcessedArchive>, path: &Path) -> bool {
    processed.retain(|_, entry| entry.at.elapsed() < PROCESSED_EVENT_TTL);
    let Some(entry) = processed.get(path) else {
        return false;
    };
    match FileIdentity::of(path) {
        Some(current) if Some(current) != entry.identity => {
            processed.remove(path);
            false
        }
        _ => true,
    }
}

fn remember_processed(
    processed: &mut HashMap<PathBuf, ProcessedArchive>,
    path: &Path,
    identity: Option<FileIdentity>,
) {
    processed.insert(
        path.to_path_buf(),
        ProcessedArchive {
            identity,
            at: Instant::now(),
        },
    );
}

/// Result of extracting a single exam archive into its own folder.
#[derive(Debug)]
struct ExtractedExam {
    dir: PathBuf,
    file_count: usize,
}

/// Fallback folder name when the archive stem yields no usable name.
const DEFAULT_EXAM_NAME: &str = "exam";

/// Byte budget for generated folder names: leaves room for " (N)" suffixes
/// while staying well below common 255-byte filesystem limits.
const MAX_EXAM_NAME_BYTES: usize = 120;

/// Upper bound on collision suffixes tried before giving up.
const MAX_COLLISION_ATTEMPTS: u32 = 10_000;

/// Extract a zip archive into a fresh per-exam directory under `dest_dir`.
///
/// The directory name derives from the archive filename stem, sanitized and
/// deduplicated (`exam`, `exam (2)`, ...). Entries are written relative to
/// that directory, so archives sharing internal paths never overwrite each
/// other. On failure the partially extracted directory is removed (best
/// effort) and the original error is returned.
fn extract_zip(zip_path: &Path, dest_dir: &Path) -> Result<ExtractedExam, String> {
    let mut archive = open_archive(zip_path)?;
    fs::create_dir_all(dest_dir)
        .map_err(|e| format!("cannot create destination '{}': {}", dest_dir.display(), e))?;
    let exam_dir = create_exam_dir(dest_dir, &exam_name_from_path(zip_path))?;

    let count = match extract_entries(&mut archive, &exam_dir) {
        Ok(count) if count > 0 => count,
        Ok(_) => {
            return Err(fail_and_clean_up(
                &exam_dir,
                "archive contains no extractable files".to_string(),
            ));
        }
        Err(e) => return Err(fail_and_clean_up(&exam_dir, e)),
    };

    Ok(ExtractedExam {
        dir: exam_dir,
        file_count: count,
    })
}

fn open_archive(zip_path: &Path) -> Result<ZipArchive<fs::File>, String> {
    let file = fs::File::open(zip_path).map_err(|e| format!("cannot open zip: {}", e))?;
    ZipArchive::new(file).map_err(|e| format!("cannot read zip: {}", e))
}

/// Build the safe folder name from an archive path.
fn exam_name_from_path(zip_path: &Path) -> String {
    let stem = zip_path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    sanitize_exam_name(stem)
}

/// Turn an archive stem into a safe, non-empty directory name.
///
/// Separators, control characters and Windows-invalid characters become `_`;
/// leading/trailing whitespace and trailing dots/spaces are stripped; the name
/// is capped at `MAX_EXAM_NAME_BYTES` bytes. Empty names, `.`/`..` (which
/// collapse to empty) and Windows reserved device names fall back to `exam`.
fn sanitize_exam_name(stem: &str) -> String {
    let mapped: String = stem
        .trim()
        .chars()
        .map(|c| if is_unsafe_name_char(c) { '_' } else { c })
        .collect();
    let trimmed = mapped.trim_end_matches([' ', '.']);
    let capped = truncate_name(trimmed, MAX_EXAM_NAME_BYTES);
    let cleaned = capped.trim_end_matches([' ', '.']);
    if cleaned.is_empty() || is_windows_reserved_name(cleaned) {
        return DEFAULT_EXAM_NAME.to_string();
    }
    cleaned.to_string()
}

fn is_unsafe_name_char(c: char) -> bool {
    c.is_control() || matches!(c, '/' | '\\' | '<' | '>' | ':' | '"' | '|' | '?' | '*')
}

/// Truncate to at most `max_bytes` bytes without splitting a UTF-8 character.
fn truncate_name(name: &str, max_bytes: usize) -> &str {
    if name.len() <= max_bytes {
        return name;
    }
    let mut end = 0;
    for (index, c) in name.char_indices() {
        if index + c.len_utf8() > max_bytes {
            break;
        }
        end = index + c.len_utf8();
    }
    &name[..end]
}

/// Names Windows refuses to use for files or directories.
fn is_windows_reserved_name(name: &str) -> bool {
    let base = name.split('.').next().unwrap_or(name).trim_end();
    let upper = base.to_ascii_uppercase();
    if matches!(upper.as_str(), "CON" | "PRN" | "AUX" | "NUL") {
        return true;
    }
    let bytes = upper.as_bytes();
    bytes.len() == 4
        && (bytes.starts_with(b"COM") || bytes.starts_with(b"LPT"))
        && matches!(bytes[3], b'1'..=b'9')
}

/// Create the first free directory named `base`, `base (2)`, ... under `dest_dir`.
///
/// Relies on `create_dir` failing with `AlreadyExists`, so directory, file and
/// symlink collisions are all handled without a check-then-create race.
fn create_exam_dir(dest_dir: &Path, base: &str) -> Result<PathBuf, String> {
    for attempt in 1..=MAX_COLLISION_ATTEMPTS {
        let name = if attempt == 1 {
            base.to_string()
        } else {
            format!("{} ({})", base, attempt)
        };
        let candidate = dest_dir.join(name);
        match fs::create_dir(&candidate) {
            Ok(()) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => {
                return Err(format!(
                    "cannot create exam directory '{}': {}",
                    candidate.display(),
                    e
                ));
            }
        }
    }
    Err(format!(
        "no free exam directory name for '{}' in '{}'",
        base,
        dest_dir.display()
    ))
}

fn extract_entries(archive: &mut ZipArchive<fs::File>, exam_dir: &Path) -> Result<usize, String> {
    let mut count = 0;
    for index in 0..archive.len() {
        let mut entry = archive
            .by_index(index)
            .map_err(|e| format!("cannot read entry {}: {}", index, e))?;
        // Reject absolute paths and paths escaping the archive root (zip slip).
        let Some(relative) = entry.enclosed_name() else {
            continue;
        };
        if extract_entry(&mut entry, &exam_dir.join(relative))? {
            count += 1;
        }
    }
    Ok(count)
}

/// Extract one entry below `exam_dir`; returns `true` when a file was written.
fn extract_entry(entry: &mut ZipFile<'_>, outpath: &Path) -> Result<bool, String> {
    if entry.is_dir() {
        fs::create_dir_all(outpath)
            .map_err(|e| format!("cannot create dir '{}': {}", outpath.display(), e))?;
        set_entry_permissions(entry, outpath);
        return Ok(false);
    }
    if let Some(parent) = outpath.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("cannot create parent '{}': {}", parent.display(), e))?;
    }
    let mut output = fs::File::create(outpath)
        .map_err(|e| format!("cannot create file '{}': {}", outpath.display(), e))?;
    std::io::copy(entry, &mut output)
        .map_err(|e| format!("cannot write '{}': {}", outpath.display(), e))?;
    set_entry_permissions(entry, outpath);
    Ok(true)
}

/// Preserve safe executable/read bits from the archive entry (Unix only).
#[cfg(unix)]
fn set_entry_permissions(entry: &ZipFile<'_>, outpath: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let Some(mode) = entry.unix_mode() else {
        return;
    };
    let Ok(metadata) = fs::metadata(outpath) else {
        return;
    };
    let mut permissions = metadata.permissions();
    permissions.set_mode(if mode & 0o111 != 0 { 0o755 } else { 0o644 });
    // Best effort: permission errors must not abort the exam extraction.
    let _ = fs::set_permissions(outpath, permissions);
}

#[cfg(not(unix))]
fn set_entry_permissions(_entry: &ZipFile<'_>, _outpath: &Path) {}

/// Remove a failed exam directory (best effort), keeping the primary error.
fn fail_and_clean_up(exam_dir: &Path, error: String) -> String {
    match fs::remove_dir_all(exam_dir) {
        Ok(()) => error,
        Err(clean_err) => format!(
            "{} (failed to clean up '{}': {})",
            error,
            exam_dir.display(),
            clean_err
        ),
    }
}

/// Play an audio file.
#[cfg(unix)]
pub fn play_sound(path: &Path) {
    let path_copy = path.to_path_buf();
    std::thread::spawn(move || {
        let path_str = path_copy.to_string_lossy().to_string();
        let result = std::process::Command::new("paplay")
            .arg(&path_str)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
        if result.is_err() {
            let _ = std::process::Command::new("aplay")
                .arg(&path_str)
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn();
        }
    });
}

#[cfg(windows)]
pub fn play_sound(path: &Path) {
    use std::os::windows::ffi::OsStrExt;
    use winapi::um::playsoundapi::{PlaySoundW, SND_ASYNC, SND_FILENAME};

    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    unsafe {
        PlaySoundW(
            wide.as_ptr(),
            std::ptr::null_mut(),
            SND_FILENAME | SND_ASYNC,
        )
    };
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, DataChange, RemoveKind};
    use std::io::Write;
    use std::sync::atomic::{AtomicU64, Ordering};
    use zip::ZipWriter;
    use zip::write::SimpleFileOptions;

    static NEXT_TEMP_ID: AtomicU64 = AtomicU64::new(0);

    /// Unique temporary directory removed on drop.
    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let id = NEXT_TEMP_ID.fetch_add(1, Ordering::Relaxed);
            let name = format!("dicom-watch-test-{}-{}-{}", label, std::process::id(), id);
            let path = std::env::temp_dir().join(name);
            fs::create_dir_all(&path).expect("create test temp dir");
            Self { path }
        }

        fn path(&self) -> &Path {
            &self.path
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            // Best-effort cleanup of test artifacts.
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    /// Write a zip archive containing the given entries (stored uncompressed).
    fn write_zip(zip_path: &Path, entries: &[(&str, &[u8])]) {
        let file = fs::File::create(zip_path).expect("create zip file");
        let mut writer = ZipWriter::new(file);
        let options =
            SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        for (name, data) in entries {
            writer.start_file(*name, options).expect("start zip entry");
            writer.write_all(data).expect("write zip entry");
        }
        writer.finish().expect("finish zip archive");
    }

    #[test]
    fn test_event_path_accepts_create_and_rename_to() {
        let created =
            Event::new(EventKind::Create(CreateKind::File)).add_path(PathBuf::from("/in/exam.zip"));
        assert_eq!(event_path(&created), Some(PathBuf::from("/in/exam.zip")));

        let renamed = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::To)))
            .add_path(PathBuf::from("/in/exam.zip"));
        assert_eq!(event_path(&renamed), Some(PathBuf::from("/in/exam.zip")));
    }

    #[test]
    fn test_event_path_ignores_other_events() {
        let rename_from = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::From)))
            .add_path(PathBuf::from("/in/exam.zip"));
        assert_eq!(event_path(&rename_from), None);

        let rename_both = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
            .add_path(PathBuf::from("/in/old.zip"))
            .add_path(PathBuf::from("/in/new.zip"));
        assert_eq!(event_path(&rename_both), None);

        let data_changed = Event::new(EventKind::Modify(ModifyKind::Data(DataChange::Content)))
            .add_path(PathBuf::from("/in/exam.zip"));
        assert_eq!(event_path(&data_changed), None);

        let removed =
            Event::new(EventKind::Remove(RemoveKind::File)).add_path(PathBuf::from("/in/exam.zip"));
        assert_eq!(event_path(&removed), None);

        let without_path = Event::new(EventKind::Create(CreateKind::File));
        assert_eq!(event_path(&without_path), None);
    }

    #[test]
    fn test_extract_zip_isolates_archives_with_identical_entry_paths() {
        let temp = TempDir::new("isolate");
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        fs::create_dir_all(&source).expect("create source dir");

        let first_zip = source.join("patient_a.zip");
        write_zip(&first_zip, &[("DICOM/IMG0001.dcm", b"first exam")]);
        let second_zip = source.join("patient_b.zip");
        write_zip(&second_zip, &[("DICOM/IMG0001.dcm", b"second exam")]);

        let first = extract_zip(&first_zip, &dest).expect("extract first archive");
        let second = extract_zip(&second_zip, &dest).expect("extract second archive");

        assert_eq!(first.dir, dest.join("patient_a"));
        assert_eq!(second.dir, dest.join("patient_b"));
        assert_eq!(first.file_count, 1);
        assert_eq!(second.file_count, 1);
        assert_eq!(
            fs::read(first.dir.join("DICOM/IMG0001.dcm")).expect("read first image"),
            b"first exam"
        );
        assert_eq!(
            fs::read(second.dir.join("DICOM/IMG0001.dcm")).expect("read second image"),
            b"second exam"
        );
    }

    #[test]
    fn test_extract_zip_same_stem_allocates_numbered_directory() {
        let temp = TempDir::new("same-stem");
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        fs::create_dir_all(&source).expect("create source dir");
        let zip_path = source.join("exam.zip");

        write_zip(&zip_path, &[("image.dcm", b"first")]);
        let first = extract_zip(&zip_path, &dest).expect("extract first archive");
        write_zip(&zip_path, &[("image.dcm", b"second")]);
        let second = extract_zip(&zip_path, &dest).expect("extract second archive");

        assert_eq!(first.dir, dest.join("exam"));
        assert_eq!(second.dir, dest.join("exam (2)"));
        assert_eq!(
            fs::read(dest.join("exam/image.dcm")).expect("read first image"),
            b"first"
        );
        assert_eq!(
            fs::read(dest.join("exam (2)/image.dcm")).expect("read second image"),
            b"second"
        );
    }

    #[test]
    fn test_sanitize_exam_name_replaces_unsafe_chars() {
        assert_eq!(sanitize_exam_name("CT_2024-01-01"), "CT_2024-01-01");
        assert_eq!(
            sanitize_exam_name("a/b\\c:d*e?f\"g<h>i|j"),
            "a_b_c_d_e_f_g_h_i_j"
        );
        assert_eq!(sanitize_exam_name("exam\u{0007}name"), "exam_name");
        assert_eq!(sanitize_exam_name("exam\nname"), "exam_name");
        assert_eq!(sanitize_exam_name("  report.. "), "report");
        assert_eq!(sanitize_exam_name("..."), "exam");
    }

    #[test]
    fn test_sanitize_exam_name_falls_back_and_caps_length() {
        assert_eq!(sanitize_exam_name(""), "exam");
        assert_eq!(sanitize_exam_name("   "), "exam");
        assert_eq!(sanitize_exam_name(".."), "exam");
        assert_eq!(sanitize_exam_name("CON"), "exam");
        assert_eq!(sanitize_exam_name("lpt1.dcm"), "exam");
        assert_eq!(sanitize_exam_name("COM0"), "COM0");

        let long_ascii = "a".repeat(300);
        assert_eq!(sanitize_exam_name(&long_ascii).len(), MAX_EXAM_NAME_BYTES);
        let long_unicode = "é".repeat(100);
        let sanitized = sanitize_exam_name(&long_unicode);
        assert_eq!(sanitized.len(), MAX_EXAM_NAME_BYTES);
        assert_eq!(sanitized.chars().count(), MAX_EXAM_NAME_BYTES / 2);
    }

    #[test]
    fn test_exam_name_from_path_uses_sanitized_stem() {
        assert_eq!(exam_name_from_path(Path::new("/in/CT_2024.zip")), "CT_2024");
        assert_eq!(
            exam_name_from_path(Path::new("/in/CT:2024?.zip")),
            "CT_2024_"
        );
        assert_eq!(exam_name_from_path(Path::new("/in/..zip")), "exam");
        assert_eq!(exam_name_from_path(Path::new("")), "exam");
    }

    #[test]
    fn test_create_exam_dir_skips_existing_file_and_directory() {
        let temp = TempDir::new("existing");
        let dest = temp.path();
        fs::write(dest.join("exam"), b"blocking file").expect("write blocking file");
        fs::create_dir(dest.join("exam (2)")).expect("create existing dir");

        let allocated = create_exam_dir(dest, "exam").expect("allocate exam directory");

        assert_eq!(allocated, dest.join("exam (3)"));
        assert!(allocated.is_dir());
    }

    #[test]
    fn test_extract_zip_ignores_unsafe_entry_paths() {
        let temp = TempDir::new("unsafe");
        let dest = temp.path().join("dest");
        let zip_path = temp.path().join("exam.zip");
        write_zip(
            &zip_path,
            &[
                ("safe/image.dcm", b"safe"),
                ("../escape.txt", b"escape"),
                ("/absolute.txt", b"absolute"),
            ],
        );

        let extracted = extract_zip(&zip_path, &dest).expect("extract archive");

        assert_eq!(extracted.file_count, 1);
        assert_eq!(
            fs::read(extracted.dir.join("safe/image.dcm")).expect("read safe entry"),
            b"safe"
        );
        assert!(!dest.join("escape.txt").exists());
        assert!(!temp.path().join("escape.txt").exists());
        assert!(!dest.join("absolute.txt").exists());
    }

    #[test]
    fn test_extract_zip_cleans_up_partial_extraction() {
        let temp = TempDir::new("partial");
        let dest = temp.path().join("dest");
        let zip_path = temp.path().join("partial.zip");
        write_zip(
            &zip_path,
            &[("conflict", b"file"), ("conflict/nested.dcm", b"nested")],
        );

        let error = extract_zip(&zip_path, &dest).expect_err("extraction should fail");

        assert!(error.contains("cannot create parent"), "error: {}", error);
        assert!(
            fs::read_dir(&dest).expect("read dest").next().is_none(),
            "partial exam directory should be removed"
        );
    }

    #[test]
    fn test_extract_zip_invalid_archive_leaves_destination_untouched() {
        let temp = TempDir::new("invalid");
        let dest = temp.path().join("dest");
        let zip_path = temp.path().join("broken.zip");
        fs::write(&zip_path, b"not a zip archive").expect("write invalid archive");

        let error = extract_zip(&zip_path, &dest).expect_err("invalid archive should fail");

        assert!(error.contains("cannot read zip"), "error: {}", error);
        assert!(
            !dest.exists(),
            "invalid archive must not create an exam folder"
        );
    }

    #[test]
    fn test_extract_zip_archive_without_files_cleans_up_directory() {
        let temp = TempDir::new("no-files");
        let dest = temp.path().join("dest");
        let empty_zip = temp.path().join("empty.zip");
        write_zip(&empty_zip, &[]);

        let error = extract_zip(&empty_zip, &dest).expect_err("empty archive should fail");
        assert!(error.contains("no extractable files"), "error: {}", error);
        assert!(fs::read_dir(&dest).expect("read dest").next().is_none());

        let unsafe_only = temp.path().join("unsafe_only.zip");
        write_zip(&unsafe_only, &[("../escape.txt", b"escape")]);
        let error = extract_zip(&unsafe_only, &dest).expect_err("unsafe-only archive should fail");
        assert!(error.contains("no extractable files"), "error: {}", error);
        assert!(fs::read_dir(&dest).expect("read dest").next().is_none());
    }

    fn wait_for_log(
        rx: &mut iced::futures::channel::mpsc::UnboundedReceiver<String>,
        needle: &str,
        timeout: Duration,
    ) -> Vec<String> {
        let deadline = Instant::now() + timeout;
        let mut lines = Vec::new();
        while Instant::now() < deadline {
            match rx.try_recv() {
                Ok(line) => {
                    let found = line.contains(needle);
                    lines.push(line);
                    if found {
                        return lines;
                    }
                }
                Err(_) => thread::sleep(Duration::from_millis(20)),
            }
        }
        panic!("timed out waiting for log containing {needle:?}; got: {lines:#?}");
    }

    #[test]
    fn test_already_processed_skips_stale_event_after_removal() {
        let temp = TempDir::new("processed-removed");
        let path = temp.path().join("browser.zip");
        write_zip(&path, &[("IMG.dcm", b"data")]);
        let mut processed = HashMap::new();
        remember_processed(&mut processed, &path, FileIdentity::of(&path));
        fs::remove_file(&path).expect("remove archived source");

        assert!(already_processed(&mut processed, &path));
    }

    #[test]
    fn test_already_processed_skips_duplicate_while_archive_remains() {
        let temp = TempDir::new("processed-present");
        let path = temp.path().join("browser.zip");
        write_zip(&path, &[("IMG.dcm", b"data")]);
        let mut processed = HashMap::new();
        remember_processed(&mut processed, &path, FileIdentity::of(&path));

        assert!(already_processed(&mut processed, &path));
    }

    #[test]
    fn test_already_processed_accepts_new_download_at_same_path() {
        let temp = TempDir::new("processed-new");
        let path = temp.path().join("browser.zip");
        write_zip(&path, &[("IMG.dcm", b"first")]);
        let mut processed = HashMap::new();
        remember_processed(&mut processed, &path, FileIdentity::of(&path));

        fs::remove_file(&path).expect("remove first download");
        write_zip(
            &path,
            &[("IMG.dcm", b"second-download-with-different-length")],
        );

        assert!(!already_processed(&mut processed, &path));
        assert!(!processed.contains_key(&path));
    }

    #[test]
    fn test_watcher_ignores_duplicate_events_for_one_download() {
        let temp = TempDir::new("duplicate-events");
        let source = temp.path().join("source");
        let dest = temp.path().join("dest");
        fs::create_dir_all(&source).expect("create source dir");
        let (tx, mut rx) = iced::futures::channel::mpsc::unbounded();
        let running = Arc::new(AtomicBool::new(true));
        start(
            source.clone(),
            dest.clone(),
            FilterMode::Glob,
            "*.zip".to_string(),
            false,
            PathBuf::from("unused.wav"),
            tx,
            running.clone(),
        );
        let mut logs = wait_for_log(&mut rx, "Watching", Duration::from_secs(5));

        // Browser-style download: Create for a placeholder followed by
        // Rename(To) for the completed archive, both for `browser.zip`.
        let target = source.join("browser.zip");
        fs::write(&target, b"").expect("create placeholder");
        thread::sleep(Duration::from_millis(50));
        let part = source.join(".part");
        write_zip(&part, &[("IMG.dcm", b"first download")]);
        fs::rename(&part, &target).expect("rename over placeholder");

        logs.extend(wait_for_log(&mut rx, "Done.", Duration::from_secs(8)));
        // Let the follow-up duplicate event arrive; old code logged "vanished".
        thread::sleep(Duration::from_millis(900));
        assert_eq!(
            fs::read(dest.join("browser/IMG.dcm")).expect("read first exam"),
            b"first download"
        );
        assert!(!dest.join("browser (2)").exists());

        // A later download at the same path must not be suppressed.
        write_zip(&target, &[("IMG.dcm", b"second download")]);
        logs.extend(wait_for_log(&mut rx, "Done.", Duration::from_secs(8)));
        thread::sleep(Duration::from_millis(900));

        running.store(false, Ordering::Relaxed);
        logs.extend(wait_for_log(
            &mut rx,
            "Watcher stopped.",
            Duration::from_secs(5),
        ));
        while let Ok(line) = rx.try_recv() {
            logs.push(line);
        }

        assert!(
            !logs.iter().any(|line| line.contains("File vanished")),
            "unexpected vanished-file log:\n{}",
            logs.join("\n")
        );
        assert_eq!(
            fs::read(dest.join("browser (2)/IMG.dcm")).expect("read second exam"),
            b"second download"
        );
    }
}
