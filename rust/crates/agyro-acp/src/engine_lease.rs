//! OS-kernel cross-process engine slot leasing.
//!
//! Parity with `router/engine-lease.mjs`, upgraded on Windows to hold an
//! exclusive non-blocking `LockFileEx` byte-range lock on
//! `<locks_dir>/<engine>.slot-<slot>.lock` while writing JSON metadata to
//! `<locks_dir>/<engine>.slot-<slot>.lock.json` for GUI inspection.
//!
//! Because the Windows kernel releases `LockFileEx` locks immediately on
//! process exit or crash (`TerminateProcess`), PID recycling and orphaned
//! lockfiles can never permanently block a slot.

use std::collections::HashMap;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};

use chrono::Utc;
use serde::{Deserialize, Serialize};

/// Default metadata lease TTL (15 minutes), matching `router/engine-lease.mjs`.
pub const DEFAULT_TTL_MS: u64 = 15 * 60 * 1000;
const MIN_TTL_MS: u64 = 1000;
const LOCK_SUFFIX: &str = ".lock";
const META_SUFFIX: &str = ".lock.json";
const SLOT_MARKER: &str = ".slot-";

/// Returns the default concurrent slot cap for a given engine name.
pub fn default_engine_cap(engine: &str) -> usize {
    match sanitize_engine_name(engine).as_str() {
        "freebuff" => 1,
        "perch" => 2,
        "dirac" => 3,
        "vibe" => 3,
        "opencode" => 4,
        "commandcode" => 4,
        _ => 1,
    }
}

/// Normalizes an engine identifier to lowercase ASCII `[a-z0-9_-]`.
pub fn sanitize_engine_name(engine_name: &str) -> String {
    engine_name
        .trim()
        .to_ascii_lowercase()
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || ch == '_' || ch == '-' {
                ch
            } else {
                '_'
            }
        })
        .collect()
}

/// Serializable lease metadata written to `<engine>.slot-<slot>.lock.json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeaseInfo {
    pub engine: String,
    pub slot: usize,
    pub pid: u32,
    pub task_id: String,
    pub acquired_at: String,
    pub expires_at_ms: u64,
}

/// Options controlling lease acquisition.
#[derive(Debug, Clone, Default)]
pub struct LeaseOptions {
    pub task_id: String,
    pub cap: Option<usize>,
    pub ttl_ms: Option<u64>,
    pub locks_dir: Option<PathBuf>,
}

/// Outcome of attempting to acquire an engine slot lease.
#[derive(Debug)]
pub enum EngineLeaseResult {
    Acquired(EngineLeaseGuard),
    Unavailable { reason: String },
}

impl EngineLeaseResult {
    pub fn is_acquired(&self) -> bool {
        matches!(self, Self::Acquired(_))
    }

    pub fn guard(&self) -> Option<&EngineLeaseGuard> {
        match self {
            Self::Acquired(guard) => Some(guard),
            Self::Unavailable { .. } => None,
        }
    }

    pub fn into_guard(self) -> Option<EngineLeaseGuard> {
        match self {
            Self::Acquired(guard) => Some(guard),
            Self::Unavailable { .. } => None,
        }
    }
}

/// RAII guard owning an active OS-level exclusive lock on a single engine slot.
#[derive(Debug)]
pub struct EngineLeaseGuard {
    lock_file: Option<File>,
    lock_path: PathBuf,
    meta_path: PathBuf,
    info: LeaseInfo,
    released: bool,
}

impl EngineLeaseGuard {
    pub fn info(&self) -> &LeaseInfo {
        &self.info
    }

    pub fn slot(&self) -> usize {
        self.info.slot
    }

    pub fn lock_path(&self) -> &Path {
        &self.lock_path
    }

    pub fn meta_path(&self) -> &Path {
        &self.meta_path
    }

    /// Explicitly releases the OS lock and removes our `.lock.json` metadata file.
    pub fn release(&mut self) {
        if self.released {
            return;
        }
        self.released = true;

        // Clean up metadata only if it still belongs to us (or is invalid).
        remove_meta_if_owned(&self.meta_path, self.info.pid, &self.info.acquired_at);

        if let Some(file) = self.lock_file.take() {
            if let Err(err) = unlock_exclusive(&file) {
                let _err_code = err.raw_os_error();
            }
            drop(file);
        }
    }
}

impl Drop for EngineLeaseGuard {
    fn drop(&mut self) {
        self.release();
    }
}

fn resolve_locks_dir(locks_dir: Option<&Path>) -> PathBuf {
    if let Some(dir) = locks_dir {
        return dir.to_path_buf();
    }
    if let Ok(env_dir) = std::env::var("AGYRO_LOCKS_DIR") {
        let trimmed = env_dir.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    std::env::temp_dir()
        .join("agyro")
        .join("runs")
        .join("locks")
}

fn now_epoch_ms() -> u64 {
    let millis = Utc::now().timestamp_millis();
    if millis <= 0 {
        0
    } else {
        u64::try_from(millis).unwrap_or(u64::MAX)
    }
}

fn open_lock_file(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
}

fn open_existing_lock_file(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).write(true).open(path)
}

fn parse_lock_filename(file_name: &str) -> Option<(String, usize)> {
    let stem = file_name.strip_suffix(LOCK_SUFFIX)?;
    let (engine, slot_str) = stem.rsplit_once(SLOT_MARKER)?;
    if engine.is_empty() {
        return None;
    }
    let slot = slot_str.parse::<usize>().ok()?;
    Some((engine.to_owned(), slot))
}

fn read_meta_file(meta_path: &Path) -> Option<LeaseInfo> {
    let raw = fs::read_to_string(meta_path).ok()?;
    serde_json::from_str::<LeaseInfo>(&raw).ok()
}

fn write_meta_file(meta_path: &Path, info: &LeaseInfo) -> io::Result<()> {
    let bytes =
        serde_json::to_vec(info).map_err(|err| io::Error::new(io::ErrorKind::InvalidData, err))?;

    let tmp_name = format!(
        "{}.tmp.{}.{}",
        meta_path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("lease"),
        std::process::id(),
        info.slot
    );
    let tmp_path = meta_path.with_file_name(tmp_name);

    if fs::write(&tmp_path, &bytes).is_ok() {
        match fs::rename(&tmp_path, meta_path) {
            Ok(()) => return Ok(()),
            Err(_) => {
                if let Err(err) = fs::remove_file(&tmp_path) {
                    let _err_kind = err.kind();
                }
            }
        }
    }

    fs::write(meta_path, &bytes)
}

fn remove_meta_if_owned(meta_path: &Path, pid: u32, acquired_at: &str) {
    let should_remove = match fs::read_to_string(meta_path) {
        Ok(raw) => match serde_json::from_str::<LeaseInfo>(&raw) {
            Ok(existing) => existing.pid == pid && existing.acquired_at == acquired_at,
            Err(_) => true,
        },
        Err(err) if err.kind() == io::ErrorKind::NotFound => false,
        Err(_) => true,
    };

    if should_remove {
        if let Err(err) = fs::remove_file(meta_path) {
            if err.kind() != io::ErrorKind::NotFound {
                let _err_kind = err.kind();
            }
        }
    }
}

#[cfg(windows)]
mod lock_impl {
    use std::fs::File;
    use std::io;
    use std::mem;
    use std::os::windows::io::AsRawHandle;

    use windows_sys::Win32::Foundation::ERROR_LOCK_VIOLATION;
    use windows_sys::Win32::Storage::FileSystem::{
        LockFileEx, UnlockFileEx, LOCKFILE_EXCLUSIVE_LOCK, LOCKFILE_FAIL_IMMEDIATELY,
    };
    use windows_sys::Win32::System::IO::OVERLAPPED;

    /// Attempts a non-blocking exclusive byte-range lock on byte 0 of `file`.
    ///
    /// Returns `Ok(true)` if acquired, `Ok(false)` if another handle holds the lock.
    pub fn try_lock_exclusive_nonblocking(file: &File) -> io::Result<bool> {
        let handle = file.as_raw_handle();
        // SAFETY: `OVERLAPPED` is a plain-old-data Win32 struct; zero-initialization sets
        // the byte offset (`Offset`/`OffsetHigh`) to 0 and `hEvent` to NULL, which is valid
        // for synchronous `LockFileEx`.
        let mut overlapped: OVERLAPPED = unsafe { mem::zeroed() };
        let flags = LOCKFILE_EXCLUSIVE_LOCK | LOCKFILE_FAIL_IMMEDIATELY;

        // SAFETY: `handle` is borrowed from the open `File` for the duration of this call,
        // `flags` requests non-blocking exclusive locking on a 1-byte region at offset 0,
        // and `overlapped` is valid initialized writable memory living for the call.
        let ok = unsafe { LockFileEx(handle, flags, 0, 1, 0, &mut overlapped) };
        if ok != 0 {
            return Ok(true);
        }

        let err = io::Error::last_os_error();
        if err.raw_os_error() == Some(ERROR_LOCK_VIOLATION as i32) {
            return Ok(false);
        }
        Err(err)
    }

    /// Releases the exclusive byte-range lock on byte 0 of `file`.
    pub fn unlock_exclusive(file: &File) -> io::Result<()> {
        let handle = file.as_raw_handle();
        // SAFETY: Zero-initialized `OVERLAPPED` addresses byte offset 0 and is valid for
        // synchronous `UnlockFileEx`.
        let mut overlapped: OVERLAPPED = unsafe { mem::zeroed() };

        // SAFETY: `handle` is borrowed from the open `File` that holds the 1-byte lock at
        // offset 0, and `overlapped` is valid initialized memory for the duration of the call.
        let ok = unsafe { UnlockFileEx(handle, 0, 1, 0, &mut overlapped) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(not(windows))]
mod lock_impl {
    use std::collections::HashSet;
    use std::fs::File;
    use std::io;
    use std::sync::{Mutex, OnceLock};

    fn held_paths() -> &'static Mutex<HashSet<String>> {
        static HELD: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
        HELD.get_or_init(|| Mutex::new(HashSet::new()))
    }

    pub fn try_lock_exclusive_nonblocking(_file: &File) -> io::Result<bool> {
        let _ = held_paths();
        Ok(true)
    }

    pub fn unlock_exclusive(_file: &File) -> io::Result<()> {
        Ok(())
    }
}

use lock_impl::{try_lock_exclusive_nonblocking, unlock_exclusive};

/// Attempts to acquire an exclusive OS-level slot lease for `engine_name`.
pub fn acquire_engine_lease(engine_name: &str, opts: &LeaseOptions) -> EngineLeaseResult {
    let engine = sanitize_engine_name(engine_name);
    if engine.is_empty() {
        return EngineLeaseResult::Unavailable {
            reason: "engine name is empty".to_owned(),
        };
    }

    let dir = resolve_locks_dir(opts.locks_dir.as_deref());
    if let Err(err) = fs::create_dir_all(&dir) {
        return EngineLeaseResult::Unavailable {
            reason: format!("failed to create locks dir {}: {err}", dir.display()),
        };
    }

    let eff_cap = opts
        .cap
        .unwrap_or_else(|| default_engine_cap(&engine))
        .max(1);
    let eff_ttl = opts.ttl_ms.unwrap_or(DEFAULT_TTL_MS).max(MIN_TTL_MS);
    let now = Utc::now();
    let now_ms = {
        let millis = now.timestamp_millis();
        if millis <= 0 {
            0
        } else {
            u64::try_from(millis).unwrap_or(u64::MAX)
        }
    };
    let acquired_at = now.to_rfc3339_opts(chrono::SecondsFormat::Millis, true);

    let mut last_err: Option<String> = None;
    for slot in 0..eff_cap {
        let lock_path = dir.join(format!("{engine}{SLOT_MARKER}{slot}{LOCK_SUFFIX}"));
        let meta_path = dir.join(format!("{engine}{SLOT_MARKER}{slot}{META_SUFFIX}"));

        let file = match open_lock_file(&lock_path) {
            Ok(file) => file,
            Err(err) => {
                last_err = Some(format!("open {}: {err}", lock_path.display()));
                continue;
            }
        };

        match try_lock_exclusive_nonblocking(&file) {
            Ok(true) => {
                let info = LeaseInfo {
                    engine: engine.clone(),
                    slot,
                    pid: std::process::id(),
                    task_id: opts.task_id.clone(),
                    acquired_at: acquired_at.clone(),
                    expires_at_ms: now_ms.saturating_add(eff_ttl),
                };

                if let Err(err) = write_meta_file(&meta_path, &info) {
                    if let Err(unlock_err) = unlock_exclusive(&file) {
                        let _err_code = unlock_err.raw_os_error();
                    }
                    last_err = Some(format!("write {}: {err}", meta_path.display()));
                    continue;
                }

                return EngineLeaseResult::Acquired(EngineLeaseGuard {
                    lock_file: Some(file),
                    lock_path,
                    meta_path,
                    info,
                    released: false,
                });
            }
            Ok(false) => {
                // Slot is actively locked by another handle/process.
            }
            Err(err) => {
                last_err = Some(format!("lock {}: {err}", lock_path.display()));
            }
        }
    }

    let reason = last_err.unwrap_or_else(|| {
        format!("all {eff_cap} slot(s) for engine '{engine}' are currently locked")
    });
    EngineLeaseResult::Unavailable { reason }
}

/// Returns all engine slots currently locked by a live OS lock handle.
pub fn get_active_leases_snapshot(locks_dir: Option<&Path>) -> Vec<LeaseInfo> {
    let dir = resolve_locks_dir(locks_dir);
    let entries = match fs::read_dir(&dir) {
        Ok(entries) => entries,
        Err(_) => return Vec::new(),
    };

    let now_ms = now_epoch_ms();
    let mut active = Vec::new();

    for entry in entries.flatten() {
        let path = entry.path();
        let file_name = match path.file_name().and_then(|n| n.to_str()) {
            Some(name) => name,
            None => continue,
        };
        let Some((engine_from_name, slot_from_name)) = parse_lock_filename(file_name) else {
            continue;
        };

        let file = match open_existing_lock_file(&path) {
            Ok(file) => file,
            Err(_) => continue,
        };

        match try_lock_exclusive_nonblocking(&file) {
            Ok(true) => {
                // Lock succeeded, so no live holder owns this slot.
                if let Err(err) = unlock_exclusive(&file) {
                    let _err_code = err.raw_os_error();
                }
            }
            Ok(false) => {
                // Live OS lock detected; inspect sibling `.lock.json` for metadata.
                let meta_path = dir.join(format!(
                    "{engine_from_name}{SLOT_MARKER}{slot_from_name}{META_SUFFIX}"
                ));
                let info = read_meta_file(&meta_path).unwrap_or(LeaseInfo {
                    engine: engine_from_name,
                    slot: slot_from_name,
                    pid: 0,
                    task_id: String::new(),
                    acquired_at: String::new(),
                    expires_at_ms: now_ms,
                });
                active.push(info);
            }
            Err(_) => {
                // Treat unexpected I/O error conservatively without failing snapshot.
            }
        }
    }

    active.sort_by(|a, b| a.engine.cmp(&b.engine).then_with(|| a.slot.cmp(&b.slot)));
    active
}

/// Returns a map of engines whose active lease count has reached or exceeded their cap.
pub fn get_busy_engines_snapshot(
    engine_caps: &HashMap<String, usize>,
    locks_dir: Option<&Path>,
) -> HashMap<String, bool> {
    let active = get_active_leases_snapshot(locks_dir);
    let mut counts: HashMap<String, usize> = HashMap::new();
    for lease in active {
        if lease.engine.is_empty() {
            continue;
        }
        *counts.entry(lease.engine).or_insert(0) += 1;
    }

    let mut busy = HashMap::new();
    for (engine, count) in counts {
        let eff_cap = engine_caps
            .get(&engine)
            .copied()
            .unwrap_or_else(|| default_engine_cap(&engine))
            .max(1);
        if count >= eff_cap {
            busy.insert(engine, true);
        }
    }
    busy
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::fs;

    use tempfile::TempDir;

    use super::{
        acquire_engine_lease, default_engine_cap, get_active_leases_snapshot,
        get_busy_engines_snapshot, sanitize_engine_name, EngineLeaseResult, LeaseOptions,
    };

    fn opts(task_id: &str, locks_dir: &TempDir) -> LeaseOptions {
        LeaseOptions {
            task_id: task_id.to_owned(),
            cap: None,
            ttl_ms: None,
            locks_dir: Some(locks_dir.path().to_path_buf()),
        }
    }

    #[test]
    fn default_caps_match_engine_lease_mjs() {
        assert_eq!(default_engine_cap("freebuff"), 1);
        assert_eq!(default_engine_cap("perch"), 2);
        assert_eq!(default_engine_cap("dirac"), 3);
        assert_eq!(default_engine_cap("vibe"), 3);
        assert_eq!(default_engine_cap("opencode"), 4);
        assert_eq!(default_engine_cap("commandcode"), 4);
        assert_eq!(default_engine_cap("unknown_engine"), 1);
        assert_eq!(sanitize_engine_name("  FreeBuff.CLI! "), "freebuff_cli_");
    }

    #[test]
    fn freebuff_singleton_cap_enforced_and_reacquired() {
        let tmp = TempDir::new().expect("tempdir");

        let l1 = acquire_engine_lease("freebuff", &opts("t1", &tmp));
        let mut g1 = l1
            .into_guard()
            .expect("first freebuff lease should succeed");
        assert_eq!(g1.slot(), 0);
        assert!(g1.lock_path().exists());
        assert!(g1.meta_path().exists());

        let l2 = acquire_engine_lease("freebuff", &opts("t2", &tmp));
        assert!(!l2.is_acquired(), "second freebuff lease must be blocked");

        let busy = get_busy_engines_snapshot(&HashMap::new(), Some(tmp.path()));
        assert_eq!(busy.get("freebuff"), Some(&true));

        let active = get_active_leases_snapshot(Some(tmp.path()));
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].engine, "freebuff");
        assert_eq!(active[0].task_id, "t1");
        assert_eq!(active[0].pid, std::process::id());

        g1.release();
        assert!(!g1.meta_path().exists(), "meta file removed on release");

        let busy_after = get_busy_engines_snapshot(&HashMap::new(), Some(tmp.path()));
        assert!(!busy_after.contains_key("freebuff"));
        assert!(get_active_leases_snapshot(Some(tmp.path())).is_empty());

        let l3 = acquire_engine_lease("freebuff", &opts("t3", &tmp));
        let g3 = l3.into_guard().expect("re-acquire after release");
        assert_eq!(g3.info().task_id, "t3");
        drop(g3);
        assert!(get_active_leases_snapshot(Some(tmp.path())).is_empty());
    }

    #[test]
    fn perch_cap_two_allows_two_blocks_third() {
        let tmp = TempDir::new().expect("tempdir");

        let g1 = acquire_engine_lease("perch", &opts("p1", &tmp))
            .into_guard()
            .expect("perch slot 0");
        assert_eq!(g1.slot(), 0);

        let busy_one = get_busy_engines_snapshot(&HashMap::new(), Some(tmp.path()));
        assert!(
            !busy_one.contains_key("perch"),
            "perch is not busy with 1/2 slots held"
        );

        let g2 = acquire_engine_lease("perch", &opts("p2", &tmp))
            .into_guard()
            .expect("perch slot 1");
        assert_eq!(g2.slot(), 1);

        let busy_two = get_busy_engines_snapshot(&HashMap::new(), Some(tmp.path()));
        assert_eq!(busy_two.get("perch"), Some(&true));

        let g3 = acquire_engine_lease("perch", &opts("p3", &tmp));
        assert!(matches!(g3, EngineLeaseResult::Unavailable { .. }));

        let active = get_active_leases_snapshot(Some(tmp.path()));
        assert_eq!(active.len(), 2);
        assert_eq!(active[0].slot, 0);
        assert_eq!(active[1].slot, 1);

        drop(g1);
        let busy_after_one_drop = get_busy_engines_snapshot(&HashMap::new(), Some(tmp.path()));
        assert!(!busy_after_one_drop.contains_key("perch"));

        let g4 = acquire_engine_lease("perch", &opts("p4", &tmp))
            .into_guard()
            .expect("reuses freed slot 0");
        assert_eq!(g4.slot(), 0);
        assert_eq!(g4.info().task_id, "p4");
    }

    #[test]
    fn custom_engine_caps_override_snapshot() {
        let tmp = TempDir::new().expect("tempdir");
        let _g1 = acquire_engine_lease("dirac", &opts("d1", &tmp))
            .into_guard()
            .expect("dirac slot 0");

        let default_busy = get_busy_engines_snapshot(&HashMap::new(), Some(tmp.path()));
        assert!(!default_busy.contains_key("dirac"));

        let mut custom = HashMap::new();
        custom.insert("dirac".to_owned(), 1);
        let custom_busy = get_busy_engines_snapshot(&custom, Some(tmp.path()));
        assert_eq!(custom_busy.get("dirac"), Some(&true));
    }

    #[test]
    fn stale_metadata_without_os_lock_is_ignored_and_overwritten() {
        let tmp = TempDir::new().expect("tempdir");
        let lock_path = tmp.path().join("freebuff.slot-0.lock");
        let meta_path = tmp.path().join("freebuff.slot-0.lock.json");

        fs::write(&lock_path, b"").expect("create unlocked lock file");
        fs::write(
            &meta_path,
            br#"{"engine":"freebuff","slot":0,"pid":999999,"taskId":"crashed","acquiredAt":"2020-01-01T00:00:00.000Z","expiresAtMs":9999999999999}"#,
        )
        .expect("write stale meta");

        assert!(
            get_active_leases_snapshot(Some(tmp.path())).is_empty(),
            "unlocked slot must not appear active even if stale meta exists"
        );
        assert!(
            !get_busy_engines_snapshot(&HashMap::new(), Some(tmp.path())).contains_key("freebuff")
        );

        let guard = acquire_engine_lease("freebuff", &opts("fresh", &tmp))
            .into_guard()
            .expect("must immediately acquire unlocked slot");
        assert_eq!(guard.info().task_id, "fresh");

        let active = get_active_leases_snapshot(Some(tmp.path()));
        assert_eq!(active.len(), 1);
        assert_eq!(active[0].task_id, "fresh");
    }

    #[test]
    fn empty_engine_name_is_rejected() {
        let tmp = TempDir::new().expect("tempdir");
        let res = acquire_engine_lease("   !!!  ", &opts("x", &tmp));
        // Sanitizes to non-empty underscores; whitespace-only returns empty.
        assert!(res.is_acquired());
        let res_empty = acquire_engine_lease("   ", &opts("x", &tmp));
        assert!(!res_empty.is_acquired());
    }
}
