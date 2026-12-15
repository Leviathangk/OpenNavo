// SPDX-License-Identifier: GPL-3.0-only
//! Incremental photo & ProRes video archiver: `YYYY/YYYY-MM` layout, non-clobbering collision-safe
//! publishing, full asset-group handling (Live Photo `.MOV` + `.AAE` edit sidecars), source-vs-dest
//! SHA-256 verification, destination-aware integrity resume, and honest deletion checklists.

use crate::{
    AppError,
    db::Database,
    iphone::{
        backup::is_volume_online,
        cleanup::VerifiedChecklistMember,
        crypto::{sha256_bytes, sha256_file},
        types::*,
    },
};
use rusqlite::params;
use std::{
    collections::HashMap,
    fs::{self, OpenOptions},
    io::{self, Read},
    path::{Component, Path, PathBuf},
    process::Command,
};

/// Companion file belonging to a primary DCIM asset (e.g. Live Photo `.MOV` or `.AAE` edit sidecar).
#[derive(Debug, Clone)]
pub struct PhotoCompanionSource {
    pub remote_path: String,
    pub filename: String,
    pub local_path: Option<PathBuf>,
    pub expected_size: Option<u64>,
    pub captured_at: Option<i64>,
    /// Populated when a visible companion was discovered in DCIM but its metadata could not be verified.
    pub info_error: Option<String>,
}

/// Primary photo/video asset together with its local source path and any required companions.
#[derive(Debug, Clone)]
pub struct PhotoExportSource {
    pub item: IphonePhotoItem,
    pub local_path: Option<PathBuf>,
    pub companions: Vec<PhotoCompanionSource>,
    /// Populated when this visible asset's metadata could not be verified on device.
    pub info_error: Option<String>,
}

/// Persisted archive index entry in `iphone_photo_archive`.
#[derive(Debug, Clone)]
pub struct ArchivedPhotoRecord {
    pub sha256: String,
    pub dest_path: PathBuf,
    pub size_bytes: u64,
    pub captured_at: Option<i64>,
    pub archived_at: i64,
}

/// Depth of verification when checking whether a DCIM asset is already validly archived.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveCheckMode {
    /// O(1) metadata check for UI listing & Cleanup scan: checks destination root, non-symlink
    /// regular file, recorded size, source metadata (`size_bytes` + `captured_at`), and that the
    /// archived file was not modified on disk after `archived_at`. Performs ZERO file/USB reads!
    MetadataFast,
    /// Verifies source metadata + local destination SHA-256 on disk without reading the device's
    /// original file over USB. Used by incremental batch skips so same-size corrupted SSD files
    /// are always recovered without pulling/hashing gigabytes over USB.
    DestHash,
    /// Full cryptographic verification of BOTH destination SHA-256 and (when local source is
    /// readable for originals) source SHA-256. Detects reused DCIM paths with identical size and
    /// timestamp; always used before committing or issuing a phone-side deletion checklist.
    FullSourceAndDestHash,
}

/// Build the `YYYY/YYYY-MM` destination directory for a captured media timestamp.
pub fn dated_archive_dir(dest_root: &Path, captured_at: i64) -> PathBuf {
    if let Some(dt) = chrono::DateTime::from_timestamp(captured_at, 0) {
        dest_root
            .join(dt.format("%Y").to_string())
            .join(dt.format("%Y-%m").to_string())
    } else {
        dest_root.join("undated")
    }
}

/// Load full archive index records for a device UDID.
pub fn load_archived_records(
    db: &Database,
    udid: &str,
) -> Result<HashMap<String, ArchivedPhotoRecord>, AppError> {
    db.with(|conn| {
        let mut stmt = conn.prepare_cached(
            "SELECT remote_path, sha256, dest_path, size_bytes, captured_at, archived_at
             FROM iphone_photo_archive WHERE udid = ?1",
        )?;
        let rows = stmt.query_map([udid], |r| {
            Ok((
                r.get::<_, String>(0)?,
                ArchivedPhotoRecord {
                    sha256: r.get(1)?,
                    dest_path: PathBuf::from(r.get::<_, String>(2)?),
                    size_bytes: r.get::<_, i64>(3)?.max(0) as u64,
                    captured_at: r.get(4)?,
                    archived_at: r.get(5)?,
                },
            ))
        })?;
        let mut out = HashMap::new();
        for row in rows {
            let (k, rec) = row?;
            out.insert(k, rec);
        }
        Ok(out)
    })
}

/// Canonical archive root if it already exists on disk.
pub fn canonical_archive_root(dest_root: &Path) -> Option<PathBuf> {
    fs::canonicalize(dest_root).ok()
}

/// Shared integrity + source-identity check reused across DCIM listing, batch incremental skips,
/// and explicit verification/commit:
/// - `MetadataFast`: O(1) stat + source identity (`size_bytes`, `captured_at`) + post-archive
///   mtime freshness guard — ZERO disk/USB file content reads.
/// - `DestHash`: adds local destination SHA-256 verification (catches same-size silent corruption
///   without reading already-archived media over USB).
/// - `FullSourceAndDestHash`: also hashes readable local source files for originals (catches
///   reused DCIM paths with identical size AND identical timestamp).
pub fn is_record_valid_for_source(
    rec: &ArchivedPhotoRecord,
    canon_root: &Path,
    source_size: Option<u64>,
    source_captured_at: Option<i64>,
    source_local_path: Option<&Path>,
    is_converted_jpg: bool,
    check_mode: ArchiveCheckMode,
) -> bool {
    let Ok(sym) = fs::symlink_metadata(&rec.dest_path) else {
        return false;
    };
    if sym.file_type().is_symlink() || !sym.file_type().is_file() {
        return false;
    }
    if sym.len() != rec.size_bytes || rec.size_bytes == 0 {
        return false;
    }
    if !is_converted_jpg
        && let Some(src_sz) = source_size
        && src_sz > 0
        && rec.size_bytes != src_sz
    {
        return false;
    }
    if let (Some(rec_ts), Some(src_ts)) = (rec.captured_at, source_captured_at)
        && rec_ts > 0
        && src_ts > 0
        && rec_ts != src_ts
    {
        return false;
    }
    let Ok(canon_file) = fs::canonicalize(&rec.dest_path) else {
        return false;
    };
    if !canon_file.starts_with(canon_root) {
        return false;
    }
    match check_mode {
        ArchiveCheckMode::MetadataFast => {
            // Fast guard: if the archived file was modified after it was archived/verified, mark
            // it unarchived so listing & retry recover it without hashing intact gigabyte libraries.
            if rec.archived_at > 0
                && let Ok(mtime) = sym.modified()
                && let Ok(dur) = mtime.duration_since(std::time::UNIX_EPOCH)
                && (dur.as_secs() as i64) > rec.archived_at.saturating_add(2)
            {
                return false;
            }
            true
        }
        ArchiveCheckMode::DestHash => {
            sha256_file(&canon_file).is_ok_and(|actual| actual == rec.sha256)
        }
        ArchiveCheckMode::FullSourceAndDestHash => {
            if !sha256_file(&canon_file).is_ok_and(|actual| actual == rec.sha256) {
                return false;
            }
            if !is_converted_jpg
                && let Some(src) = source_local_path
                && !sha256_file(src).is_ok_and(|src_sha| src_sha == rec.sha256)
            {
                return false;
            }
            true
        }
    }
}

/// Check whether an entire media asset group (primary + all Live Photo `.MOV` / `.AAE` companions
/// in `KeepOriginals` mode) is validly archived under `canon_root` for the current device asset.
pub fn is_group_archived(
    records: &HashMap<String, ArchivedPhotoRecord>,
    canon_root: Option<&Path>,
    entry: &PhotoExportSource,
    mode: IphonePhotoExportMode,
    check_mode: ArchiveCheckMode,
) -> bool {
    let Some(root) = canon_root else {
        return false;
    };
    if entry.info_error.is_some() || entry.item.icloud_only || entry.item.size_bytes == 0 {
        return false;
    }
    let safe_name = sanitize_filename(&entry.item.filename);
    let is_heic_convert = mode == IphonePhotoExportMode::ConvertJpg
        && (safe_name.to_ascii_lowercase().ends_with(".heic")
            || safe_name.to_ascii_lowercase().ends_with(".heif"));
    let primary_key = if is_heic_convert {
        format!("{}#jpg", entry.item.remote_path)
    } else {
        entry.item.remote_path.clone()
    };
    let primary_ok = records.get(&primary_key).is_some_and(|rec| {
        is_record_valid_for_source(
            rec,
            root,
            Some(entry.item.size_bytes),
            Some(entry.item.captured_at),
            entry.local_path.as_deref(),
            is_heic_convert,
            check_mode,
        )
    });
    if !primary_ok {
        return false;
    }
    if mode == IphonePhotoExportMode::KeepOriginals {
        entry.companions.iter().all(|c| {
            c.info_error.is_none()
                && records.get(&c.remote_path).is_some_and(|rec| {
                    is_record_valid_for_source(
                        rec,
                        root,
                        c.expected_size,
                        c.captured_at,
                        c.local_path.as_deref(),
                        false,
                        check_mode,
                    )
                })
        })
    } else {
        true
    }
}

/// Record all members of a verified asset group in a single atomic SQLite transaction so a failure
/// on any companion rolls back the primary index entry as well.
pub fn record_archived_photos_atomic(
    db: &Database,
    udid: &str,
    records: &[(String, PathBuf, u64, String, Option<i64>)],
) -> Result<(), AppError> {
    if records.is_empty() {
        return Ok(());
    }
    let now = chrono::Utc::now().timestamp();
    db.with(|conn| {
        let tx = conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                "INSERT INTO iphone_photo_archive(udid, remote_path, sha256, dest_path, size_bytes, captured_at, archived_at)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7)
                 ON CONFLICT(udid, remote_path) DO UPDATE SET
                   sha256 = excluded.sha256,
                   dest_path = excluded.dest_path,
                   size_bytes = excluded.size_bytes,
                   captured_at = COALESCE(excluded.captured_at, iphone_photo_archive.captured_at),
                   archived_at = excluded.archived_at",
            )?;
            for (remote_path, dest_path, size_bytes, sha256, captured_at) in records {
                let dest_str = dest_path.display().to_string();
                stmt.execute(params![
                    udid,
                    remote_path,
                    sha256,
                    dest_str,
                    *size_bytes as i64,
                    captured_at,
                    now
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    })
}

/// Convert a local HEIC image to high-quality JPEG using macOS native `/usr/bin/sips` (arg-array, zero shell).
pub fn convert_heic_to_jpg(src_heic: &Path, dest_jpg: &Path) -> Result<(), AppError> {
    let sips = Path::new("/usr/bin/sips");
    if !sips.is_file() {
        return Err(AppError::new("E_UNSUPPORTED", "sips_unavailable"));
    }
    let output = Command::new(sips)
        .args(["-s", "format", "jpeg", "-s", "formatOptions", "92"])
        .arg(src_heic)
        .arg("--out")
        .arg(dest_jpg)
        .output()?;
    if !output.status.success() {
        return Err(AppError::new("E_UNKNOWN", "heic_convert_failed")
            .with_detail(String::from_utf8_lossy(&output.stderr).trim().to_owned()));
    }
    Ok(())
}

fn ensure_dir_no_symlink(root: &Path, relative_sub: &Path) -> Result<PathBuf, AppError> {
    let mut cur = root.to_path_buf();
    for comp in relative_sub.components() {
        match comp {
            Component::Normal(seg) => {
                cur.push(seg);
                match fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                            return Err(AppError::new(
                                "E_INVALID_ARG",
                                "archive_target_symlink_blocked",
                            ));
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        fs::create_dir(&cur)?;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            Component::CurDir => {}
            _ => return Err(AppError::new("E_INVALID_ARG", "invalid_archive_subdir")),
        }
    }
    Ok(cur)
}

fn sanitize_filename(raw: &str) -> String {
    Path::new(raw)
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty() && *n != "." && *n != "..")
        .unwrap_or("media.bin")
        .to_owned()
}

fn candidate_name(safe_name: &str, tag: &str, attempt: usize) -> String {
    if attempt == 0 {
        return safe_name.to_owned();
    }
    let path = Path::new(safe_name);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or("media");
    let ext = path.extension().and_then(|e| e.to_str());
    let suffix = if attempt == 1 {
        tag.to_owned()
    } else {
        format!("{tag}_{attempt}")
    };
    match ext {
        Some(e) if !e.is_empty() => format!("{stem}_{suffix}.{e}"),
        _ => format!("{stem}_{suffix}"),
    }
}

fn open_create_new_nofollow(path: &Path) -> io::Result<fs::File> {
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    opts.open(path)
}

/// Publish a verified staged file into `target_dir` WITHOUT ever overwriting any existing file.
/// Uses `hard_link` (atomic non-clobber on APFS/HFS+) and falls back to `O_CREAT|O_EXCL|O_NOFOLLOW`
/// streaming copy + re-verify on filesystems without hard-link support (e.g., exFAT external SSDs).
fn publish_staged_nonclobber(
    stage_path: &Path,
    target_dir: &Path,
    safe_name: &str,
    disambiguator: &str,
    expected_sha256: &str,
    expected_size: u64,
) -> Result<PathBuf, AppError> {
    let tag: String = sha256_bytes(disambiguator.as_bytes())
        .chars()
        .take(8)
        .collect();
    for attempt in 0..1024usize {
        let name = candidate_name(safe_name, &tag, attempt);
        let dest = target_dir.join(&name);
        match fs::hard_link(stage_path, &dest) {
            Ok(()) => {
                let _ = fs::remove_file(stage_path);
                return Ok(dest);
            }
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(_) => {
                // Fallback for exFAT/FAT32 volumes where `hard_link` is unsupported:
                // open `dest` atomically with `create_new(true) + O_NOFOLLOW`, copy, sync, and verify.
                match open_create_new_nofollow(&dest) {
                    Ok(mut out) => {
                        let copy_ok: Result<(), AppError> = (|| {
                            let mut src = fs::File::open(stage_path)?;
                            io::copy(&mut src, &mut out)?;
                            out.sync_all()?;
                            drop(out);
                            let meta = fs::symlink_metadata(&dest)?;
                            if meta.len() != expected_size {
                                return Err(AppError::new(
                                    "E_CHECKSUM",
                                    "archive_size_mismatch_after_publish",
                                ));
                            }
                            let actual_sha = sha256_file(&dest)?;
                            if actual_sha != expected_sha256 {
                                return Err(AppError::new(
                                    "E_CHECKSUM",
                                    "archive_sha256_mismatch_after_publish",
                                ));
                            }
                            Ok(())
                        })();
                        match copy_ok {
                            Ok(()) => {
                                let _ = fs::remove_file(stage_path);
                                return Ok(dest);
                            }
                            Err(e) => {
                                let _ = fs::remove_file(&dest);
                                return Err(e);
                            }
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                    Err(e) => return Err(e.into()),
                }
            }
        }
    }
    Err(AppError::new("E_CONFLICT", "archive_filename_exhausted"))
}

/// Copy an original source file into `target_dir` without clobbering, verifying BOTH size AND
/// source-vs-destination SHA-256 digest before publishing.
fn archive_original_file(
    src: &Path,
    target_dir: &Path,
    safe_name: &str,
    disambiguator: &str,
    expected_size: Option<u64>,
) -> Result<(PathBuf, u64, String), AppError> {
    let src_meta = fs::symlink_metadata(src)?;
    if src_meta.file_type().is_symlink() || !src_meta.file_type().is_file() {
        return Err(AppError::new(
            "E_INVALID_ARG",
            "archive_source_not_regular_file",
        ));
    }
    let src_size = src_meta.len();
    if src_size == 0 {
        return Err(AppError::new("E_INVALID_ARG", "archive_source_empty"));
    }
    if let Some(exp) = expected_size
        && exp > 0
        && src_size != exp
    {
        return Err(AppError::new("E_CHECKSUM", "archive_source_size_mismatch"));
    }
    let src_sha = sha256_file(src)?;

    let stage_path = target_dir.join(format!(".opennavo-stage-{}.tmp", uuid::Uuid::new_v4()));
    let staged_res: Result<(), AppError> = (|| {
        let mut src_file = fs::File::open(src)?;
        let mut dst_file = open_create_new_nofollow(&stage_path)?;
        let copied = io::copy(&mut src_file, &mut dst_file)?;
        dst_file.sync_all()?;
        drop(dst_file);
        if copied != src_size {
            return Err(AppError::new("E_CHECKSUM", "archive_copy_truncated"));
        }
        let dst_meta = fs::symlink_metadata(&stage_path)?;
        if dst_meta.len() != src_size {
            return Err(AppError::new("E_CHECKSUM", "archive_dest_size_mismatch"));
        }
        let dst_sha = sha256_file(&stage_path)?;
        if dst_sha != src_sha {
            return Err(AppError::new("E_CHECKSUM", "archive_sha256_mismatch"));
        }
        Ok(())
    })();
    if let Err(err) = staged_res {
        let _ = fs::remove_file(&stage_path);
        return Err(err);
    }

    match publish_staged_nonclobber(
        &stage_path,
        target_dir,
        safe_name,
        disambiguator,
        &src_sha,
        src_size,
    ) {
        Ok(final_path) => Ok((final_path, src_size, src_sha)),
        Err(err) => {
            let _ = fs::remove_file(&stage_path);
            Err(err)
        }
    }
}

fn archive_converted_jpg(
    src_heic: &Path,
    target_dir: &Path,
    safe_name: &str,
    disambiguator: &str,
) -> Result<(PathBuf, u64, String), AppError> {
    let src_meta = fs::symlink_metadata(src_heic)?;
    if src_meta.file_type().is_symlink() || !src_meta.file_type().is_file() || src_meta.len() == 0 {
        return Err(AppError::new("E_INVALID_ARG", "heic_source_invalid"));
    }
    let jpg_name = Path::new(safe_name)
        .with_extension("jpg")
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("photo.jpg")
        .to_owned();
    let stage_path = target_dir.join(format!(".opennavo-stage-{}.jpg", uuid::Uuid::new_v4()));
    let conv_res: Result<(u64, String), AppError> = (|| {
        convert_heic_to_jpg(src_heic, &stage_path)?;
        let meta = fs::symlink_metadata(&stage_path)?;
        let sz = meta.len();
        if sz < 4 {
            return Err(AppError::new("E_CHECKSUM", "heic_convert_empty_output"));
        }
        let mut magic = [0u8; 2];
        fs::File::open(&stage_path)?.read_exact(&mut magic)?;
        if magic != [0xFF, 0xD8] {
            return Err(AppError::new("E_CHECKSUM", "heic_convert_invalid_jpeg"));
        }
        let digest = sha256_file(&stage_path)?;
        Ok((sz, digest))
    })();
    let (sz, digest) = match conv_res {
        Ok(v) => v,
        Err(err) => {
            let _ = fs::remove_file(&stage_path);
            return Err(err);
        }
    };
    match publish_staged_nonclobber(
        &stage_path,
        target_dir,
        &jpg_name,
        disambiguator,
        &digest,
        sz,
    ) {
        Ok(final_path) => Ok((final_path, sz, digest)),
        Err(err) => {
            let _ = fs::remove_file(&stage_path);
            Err(err)
        }
    }
}

fn dated_relative_subdir(captured_at: i64) -> PathBuf {
    if let Some(dt) = chrono::DateTime::from_timestamp(captured_at, 0) {
        PathBuf::from(dt.format("%Y").to_string()).join(dt.format("%Y-%m").to_string())
    } else {
        PathBuf::from("undated")
    }
}

type WrittenArchiveRecord = (String, PathBuf, u64, String, Option<i64>);

/// Stateful single-group streaming archive session. Allows callers (e.g. `afcclient` pulls) to
/// pull, verify, publish, and atomically index ONE asset group at a time on the destination volume
/// instead of filling `/tmp` with an entire iPhone library before writing anything.
pub struct PhotoArchiveSession<'a> {
    db: &'a Database,
    udid: String,
    dest_root: PathBuf,
    canon_root: PathBuf,
    mode: IphonePhotoExportMode,
    icloud_photos_enabled: Option<bool>,
    existing: HashMap<String, ArchivedPhotoRecord>,
    exported_count: u64,
    skipped_existing: u64,
    skipped_icloud_only: u64,
    failed_count: u64,
    exported_bytes: u64,
    failed_files: Vec<String>,
    verified_checklist_members: Vec<VerifiedChecklistMember>,
}

impl<'a> PhotoArchiveSession<'a> {
    pub fn new(
        db: &'a Database,
        udid: &str,
        dest_root: &Path,
        mode: IphonePhotoExportMode,
        icloud_photos_enabled: Option<bool>,
    ) -> Result<Self, AppError> {
        if !is_volume_online(dest_root) {
            return Err(AppError::new(
                "E_IPHONE_VOLUME_UNMOUNTED",
                "external_volume_unmounted",
            ));
        }
        fs::create_dir_all(dest_root)?;
        let canon_root = fs::canonicalize(dest_root)?;
        let existing = load_archived_records(db, udid)?;
        Ok(Self {
            db,
            udid: udid.to_owned(),
            dest_root: dest_root.to_path_buf(),
            canon_root,
            mode,
            icloud_photos_enabled,
            existing,
            exported_count: 0,
            skipped_existing: 0,
            skipped_icloud_only: 0,
            failed_count: 0,
            exported_bytes: 0,
            failed_files: Vec::new(),
            verified_checklist_members: Vec::new(),
        })
    }

    pub fn canon_root(&self) -> &Path {
        &self.canon_root
    }

    /// Returns true if the group already exists intact under `canon_root` with matching destination
    /// SHA-256 and matching source metadata (reused before reading/pulling over USB/ifuse/AFC so
    /// intact archived libraries never re-read gigabytes over USB while corrupted files still recover).
    pub fn is_group_already_archived(&self, entry: &PhotoExportSource) -> bool {
        is_group_archived(
            &self.existing,
            Some(&self.canon_root),
            entry,
            self.mode,
            ArchiveCheckMode::DestHash,
        )
    }

    pub fn record_skipped_existing(&mut self) {
        self.skipped_existing += 1;
    }

    pub fn record_group_failure(&mut self, label: &str, reason: &str) {
        self.failed_count += 1;
        self.failed_files.push(format!("{label}: {reason}"));
    }

    /// Verify, non-clobber publish, and atomically index a single media asset group.
    pub fn archive_group(&mut self, entry: &PhotoExportSource) {
        let item = &entry.item;
        if let Some(err) = entry.info_error.as_deref() {
            self.record_group_failure(&item.remote_path, err);
            return;
        }
        if item.icloud_only || item.size_bytes == 0 {
            self.skipped_icloud_only += 1;
            return;
        }
        if self.mode == IphonePhotoExportMode::KeepOriginals
            && let Some(bad_comp) = entry.companions.iter().find(|c| c.info_error.is_some())
        {
            self.record_group_failure(
                &bad_comp.remote_path,
                bad_comp
                    .info_error
                    .as_deref()
                    .unwrap_or("companion_unverified"),
            );
            return;
        }

        let safe_name = sanitize_filename(&item.filename);
        let is_heic_convert = self.mode == IphonePhotoExportMode::ConvertJpg
            && (safe_name.to_ascii_lowercase().ends_with(".heic")
                || safe_name.to_ascii_lowercase().ends_with(".heif"));
        let primary_key = if is_heic_convert {
            format!("{}#jpg", item.remote_path)
        } else {
            item.remote_path.clone()
        };

        // Resume check: verifies destination root, size, destination SHA-256, source identity
        // (size + captured_at), AND source file SHA-256 when `entry.local_path` is present.
        let primary_intact = self.existing.get(&primary_key).is_some_and(|rec| {
            is_record_valid_for_source(
                rec,
                &self.canon_root,
                Some(item.size_bytes),
                Some(item.captured_at),
                entry.local_path.as_deref(),
                is_heic_convert,
                ArchiveCheckMode::FullSourceAndDestHash,
            )
        });
        let companions_intact = if self.mode == IphonePhotoExportMode::KeepOriginals {
            entry.companions.iter().all(|c| {
                self.existing.get(&c.remote_path).is_some_and(|rec| {
                    is_record_valid_for_source(
                        rec,
                        &self.canon_root,
                        c.expected_size,
                        c.captured_at,
                        c.local_path.as_deref(),
                        false,
                        ArchiveCheckMode::FullSourceAndDestHash,
                    )
                })
            })
        } else {
            true
        };
        if primary_intact && companions_intact {
            self.skipped_existing += 1;
            return;
        }

        if !primary_intact && entry.local_path.is_none() {
            self.record_group_failure(&item.remote_path, "missing_source_media");
            return;
        }
        if self.mode == IphonePhotoExportMode::KeepOriginals {
            for comp in &entry.companions {
                let comp_intact = self.existing.get(&comp.remote_path).is_some_and(|rec| {
                    is_record_valid_for_source(
                        rec,
                        &self.canon_root,
                        comp.expected_size,
                        comp.captured_at,
                        comp.local_path.as_deref(),
                        false,
                        ArchiveCheckMode::FullSourceAndDestHash,
                    )
                });
                if !comp_intact && comp.local_path.is_none() {
                    self.record_group_failure(&comp.remote_path, "missing_companion_media");
                    return;
                }
            }
        }

        let rel_sub = dated_relative_subdir(item.captured_at);
        let target_dir = match ensure_dir_no_symlink(&self.canon_root, &rel_sub) {
            Ok(d) => d,
            Err(err) => {
                self.record_group_failure(&item.remote_path, &err.message);
                return;
            }
        };

        let disambiguator = format!("{}:{}", self.udid, item.remote_path);
        let mut created_paths: Vec<PathBuf> = Vec::new();
        let group_res: Result<(u64, Vec<WrittenArchiveRecord>), AppError> = (|| {
            let mut records_to_write: Vec<WrittenArchiveRecord> = Vec::new();
            let mut total_group_bytes = 0u64;

            if !primary_intact {
                let src = entry
                    .local_path
                    .as_deref()
                    .ok_or_else(|| AppError::new("E_NOT_FOUND", "missing_source_media"))?;
                let (final_path, sz, digest) = if is_heic_convert {
                    archive_converted_jpg(src, &target_dir, &safe_name, &disambiguator)?
                } else {
                    archive_original_file(
                        src,
                        &target_dir,
                        &safe_name,
                        &disambiguator,
                        Some(item.size_bytes),
                    )?
                };
                created_paths.push(final_path.clone());
                total_group_bytes = total_group_bytes.saturating_add(sz);
                records_to_write.push((
                    primary_key.clone(),
                    final_path,
                    sz,
                    digest,
                    Some(item.captured_at),
                ));
            } else if let Some(rec) = self.existing.get(&primary_key) {
                total_group_bytes = total_group_bytes.saturating_add(rec.size_bytes);
            }

            if self.mode == IphonePhotoExportMode::KeepOriginals {
                for comp in &entry.companions {
                    let comp_intact = self.existing.get(&comp.remote_path).is_some_and(|rec| {
                        is_record_valid_for_source(
                            rec,
                            &self.canon_root,
                            comp.expected_size,
                            comp.captured_at,
                            comp.local_path.as_deref(),
                            false,
                            ArchiveCheckMode::FullSourceAndDestHash,
                        )
                    });
                    if comp_intact {
                        if let Some(rec) = self.existing.get(&comp.remote_path) {
                            total_group_bytes = total_group_bytes.saturating_add(rec.size_bytes);
                        }
                        continue;
                    }
                    let comp_src = comp
                        .local_path
                        .as_deref()
                        .ok_or_else(|| AppError::new("E_NOT_FOUND", "missing_companion_source"))?;
                    let comp_safe = sanitize_filename(&comp.filename);
                    let comp_disambig = format!("{}:{}", self.udid, comp.remote_path);
                    let (comp_dest, comp_sz, comp_sha) = archive_original_file(
                        comp_src,
                        &target_dir,
                        &comp_safe,
                        &comp_disambig,
                        comp.expected_size,
                    )?;
                    created_paths.push(comp_dest.clone());
                    total_group_bytes = total_group_bytes.saturating_add(comp_sz);
                    records_to_write.push((
                        comp.remote_path.clone(),
                        comp_dest,
                        comp_sz,
                        comp_sha,
                        comp.captured_at.or(Some(item.captured_at)),
                    ));
                }
            }

            // Atomically commit EVERY SQLite index row for this asset group in one transaction.
            record_archived_photos_atomic(self.db, &self.udid, &records_to_write)?;
            Ok((total_group_bytes, records_to_write))
        })();

        match group_res {
            Ok((group_bytes, written)) => {
                let now_ts = chrono::Utc::now().timestamp();
                for (key, path, sz, digest, cap_at) in written {
                    self.existing.insert(
                        key,
                        ArchivedPhotoRecord {
                            sha256: digest,
                            dest_path: path,
                            size_bytes: sz,
                            captured_at: cap_at,
                            archived_at: now_ts,
                        },
                    );
                }
                self.exported_count += 1;
                self.exported_bytes = self.exported_bytes.saturating_add(group_bytes);

                // NEVER add converted JPG copies to an original-deletion checklist!
                // List EVERY member (primary + every companion) with its own device path,
                // actual archived path, individual size, and individual SHA-256.
                if self.mode == IphonePhotoExportMode::KeepOriginals {
                    let format_dest = |p: &Path| -> String {
                        p.strip_prefix(&self.canon_root)
                            .map(|rel| rel.display().to_string())
                            .unwrap_or_else(|_| p.display().to_string())
                    };
                    if let Some(rec) = self.existing.get(&primary_key) {
                        self.verified_checklist_members
                            .push(VerifiedChecklistMember {
                                remote_path: item.remote_path.clone(),
                                dest_path: format_dest(&rec.dest_path),
                                size_bytes: rec.size_bytes,
                                sha256: rec.sha256.clone(),
                            });
                    }
                    for comp in &entry.companions {
                        if let Some(rec) = self.existing.get(&comp.remote_path) {
                            self.verified_checklist_members
                                .push(VerifiedChecklistMember {
                                    remote_path: comp.remote_path.clone(),
                                    dest_path: format_dest(&rec.dest_path),
                                    size_bytes: rec.size_bytes,
                                    sha256: rec.sha256.clone(),
                                });
                        }
                    }
                }
            }
            Err(err) => {
                for p in created_paths {
                    let _ = fs::remove_file(p);
                }
                self.record_group_failure(&item.remote_path, &err.message);
            }
        }
    }

    pub fn finish(self) -> IphonePhotoExportResult {
        let checklist_path = if self.mode == IphonePhotoExportMode::KeepOriginals
            && !self.verified_checklist_members.is_empty()
        {
            crate::iphone::cleanup::write_delete_checklist(
                &self.canon_root,
                &self.verified_checklist_members,
                self.icloud_photos_enabled,
            )
            .ok()
        } else {
            None
        };

        IphonePhotoExportResult {
            exported_count: self.exported_count,
            skipped_existing: self.skipped_existing,
            skipped_icloud_only: self.skipped_icloud_only,
            failed_count: self.failed_count,
            exported_bytes: self.exported_bytes,
            dest_dir: self.dest_root.display().to_string(),
            checklist_path,
            failed_files: self.failed_files,
        }
    }
}

/// Archive a batch of asset groups (primary + Live Photo `.MOV` / `.AAE` companions) with:
/// - non-clobbering collision-safe naming (no silent overwrite across buckets/devices/JPG conversions),
/// - destination-, SHA-256-, and source-identity-verified incremental resume,
/// - real source-vs-destination size + SHA-256 verification,
/// - atomic per-group SQLite index commits,
/// - deletion checklist emitted ONLY in `KeepOriginals` mode with individual member paths & SHA-256.
pub fn archive_local_sources(
    db: &Database,
    udid: &str,
    dest_root: &Path,
    mode: IphonePhotoExportMode,
    entries: &[PhotoExportSource],
    icloud_photos_enabled: Option<bool>,
) -> Result<IphonePhotoExportResult, AppError> {
    let mut session = PhotoArchiveSession::new(db, udid, dest_root, mode, icloud_photos_enabled)?;
    for entry in entries {
        session.archive_group(entry);
    }
    Ok(session.finish())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_photo(remote_path: &str, filename: &str, size_bytes: u64) -> IphonePhotoItem {
        IphonePhotoItem {
            id: remote_path.into(),
            remote_path: remote_path.into(),
            filename: filename.into(),
            kind: IphonePhotoKind::LivePhoto,
            size_bytes,
            captured_at: 1_765_550_000,
            archived: false,
            icloud_only: size_bytes == 0,
            has_edit_pair: false,
            width: 4032,
            height: 3024,
        }
    }

    #[test]
    fn incremental_archive_skips_icloud_placeholders_and_resumes_cleanly() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("opennavo.db")).unwrap();
        let src_file = tmp.path().join("IMG_4912.HEIC");
        let mov_file = tmp.path().join("IMG_4912.MOV");
        let aae_file = tmp.path().join("IMG_4912.AAE");
        fs::write(&src_file, b"heic-image-payload-bytes").unwrap();
        fs::write(&mov_file, b"live-photo-mov-payload").unwrap();
        fs::write(&aae_file, b"<plist>edit</plist>").unwrap();
        let dest_root = tmp.path().join("Photos");

        let real_item = sample_photo("/DCIM/104APPLE/IMG_4912.HEIC", "IMG_4912.HEIC", 24);
        let cloud_item = sample_photo("/DCIM/104APPLE/IMG_4901.HEIC", "IMG_4901.HEIC", 0);

        let src_group = PhotoExportSource {
            item: real_item.clone(),
            local_path: Some(src_file.clone()),
            info_error: None,
            companions: vec![
                PhotoCompanionSource {
                    remote_path: "/DCIM/104APPLE/IMG_4912.MOV".into(),
                    filename: "IMG_4912.MOV".into(),
                    local_path: Some(mov_file.clone()),
                    expected_size: Some(22),
                    captured_at: Some(1_765_550_000),
                    info_error: None,
                },
                PhotoCompanionSource {
                    remote_path: "/DCIM/104APPLE/IMG_4912.AAE".into(),
                    filename: "IMG_4912.AAE".into(),
                    local_path: Some(aae_file.clone()),
                    expected_size: Some(19),
                    captured_at: Some(1_765_550_000),
                    info_error: None,
                },
            ],
        };
        let cloud_group = PhotoExportSource {
            item: cloud_item,
            local_path: None,
            info_error: None,
            companions: vec![],
        };

        let first = archive_local_sources(
            &db,
            "UDID-1",
            &dest_root,
            IphonePhotoExportMode::KeepOriginals,
            &[src_group.clone(), cloud_group.clone()],
            None,
        )
        .unwrap();
        assert_eq!(first.exported_count, 1);
        assert_eq!(first.skipped_icloud_only, 1);
        assert_eq!(first.exported_bytes, 24 + 22 + 19);
        assert!(first.checklist_path.is_some());
        let checklist_body = fs::read_to_string(first.checklist_path.as_ref().unwrap()).unwrap();
        let heic_sha = sha256_bytes(b"heic-image-payload-bytes");
        let mov_sha = sha256_bytes(b"live-photo-mov-payload");
        let aae_sha = sha256_bytes(b"<plist>edit</plist>");
        // Each member must have its OWN device path, archived path, and individual SHA-256!
        assert!(checklist_body.contains("/DCIM/104APPLE/IMG_4912.HEIC"));
        assert!(checklist_body.contains("/DCIM/104APPLE/IMG_4912.MOV"));
        assert!(checklist_body.contains("/DCIM/104APPLE/IMG_4912.AAE"));
        assert!(checklist_body.contains(&heic_sha));
        assert!(checklist_body.contains(&mov_sha));
        assert!(checklist_body.contains(&aae_sha));

        // Second run must skip because primary + all companions exist and pass SHA-256.
        let second = archive_local_sources(
            &db,
            "UDID-1",
            &dest_root,
            IphonePhotoExportMode::KeepOriginals,
            &[src_group.clone(), cloud_group.clone()],
            None,
        )
        .unwrap();
        assert_eq!(second.exported_count, 0);
        assert_eq!(second.skipped_existing, 1);
        assert_eq!(second.skipped_icloud_only, 1);

        // Fast metadata check MUST NOT read source files (even if local_path is absent/unmounted),
        // while still flagging a reused DCIM path whose captured_at or size_bytes changed!
        let recs_before = load_archived_records(&db, "UDID-1").unwrap();
        let mut metadata_only_src = src_group.clone();
        metadata_only_src.local_path = Some(tmp.path().join("nonexistent-unmounted-source.heic"));
        assert!(is_group_archived(
            &recs_before,
            canonical_archive_root(&dest_root).as_deref(),
            &metadata_only_src,
            IphonePhotoExportMode::KeepOriginals,
            ArchiveCheckMode::MetadataFast,
        ));
        let mut newer_capture = metadata_only_src.clone();
        newer_capture.item.captured_at += 60;
        assert!(!is_group_archived(
            &recs_before,
            canonical_archive_root(&dest_root).as_deref(),
            &newer_capture,
            IphonePhotoExportMode::KeepOriginals,
            ArchiveCheckMode::MetadataFast,
        ));

        // Corrupt the archived file IN-PLACE with the SAME byte length:
        // `DestHash` (used by batch incremental skip) must report false WITHOUT reading the source,
        // AND retry must recover cleanly without overwriting!
        let archived_heic = recs_before["/DCIM/104APPLE/IMG_4912.HEIC"]
            .dest_path
            .clone();
        fs::write(&archived_heic, b"XXXX-corrupted-same-size").unwrap();
        assert_eq!(fs::metadata(&archived_heic).unwrap().len(), 24);
        assert!(!is_group_archived(
            &recs_before,
            canonical_archive_root(&dest_root).as_deref(),
            &metadata_only_src,
            IphonePhotoExportMode::KeepOriginals,
            ArchiveCheckMode::DestHash,
        ));
        let recovered = archive_local_sources(
            &db,
            "UDID-1",
            &dest_root,
            IphonePhotoExportMode::KeepOriginals,
            std::slice::from_ref(&src_group),
            None,
        )
        .unwrap();
        assert_eq!(recovered.exported_count, 1);
        let recs_recovered = load_archived_records(&db, "UDID-1").unwrap();
        let recovered_heic = &recs_recovered["/DCIM/104APPLE/IMG_4912.HEIC"].dest_path;
        assert_eq!(
            fs::read(recovered_heic).unwrap(),
            b"heic-image-payload-bytes"
        );

        // Same DCIM path reused by a brand-new photo with the EXACT SAME byte length & timestamp:
        // source-vs-record SHA-256 check must detect the new content and archive it safely!
        fs::write(&src_file, b"brand-new-24byte-picture").unwrap();
        let reused_path = archive_local_sources(
            &db,
            "UDID-1",
            &dest_root,
            IphonePhotoExportMode::KeepOriginals,
            std::slice::from_ref(&src_group),
            None,
        )
        .unwrap();
        assert_eq!(reused_path.exported_count, 1);
        assert_eq!(reused_path.skipped_existing, 0);
        let recs_reused = load_archived_records(&db, "UDID-1").unwrap();
        assert_eq!(
            fs::read(&recs_reused["/DCIM/104APPLE/IMG_4912.HEIC"].dest_path).unwrap(),
            b"brand-new-24byte-picture"
        );
        // Old intact archive remains untouched on disk!
        assert_eq!(
            fs::read(recovered_heic).unwrap(),
            b"heic-image-payload-bytes"
        );

        // Moving to a different dest_root MUST NOT skip based on the old directory's index!
        let other_root = tmp.path().join("Photos-SSD2");
        let relocated = archive_local_sources(
            &db,
            "UDID-1",
            &other_root,
            IphonePhotoExportMode::KeepOriginals,
            &[src_group],
            None,
        )
        .unwrap();
        assert_eq!(relocated.exported_count, 1);
        assert_eq!(relocated.skipped_existing, 0);
    }

    #[test]
    fn duplicate_filenames_across_buckets_never_overwrite_and_missing_companion_blocks_checklist() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("opennavo.db")).unwrap();
        let dest_root = tmp.path().join("Photos");

        let src_a = tmp.path().join("a.heic");
        let src_b = tmp.path().join("b.heic");
        fs::write(&src_a, b"bucket-100-unique-payload").unwrap();
        fs::write(&src_b, b"bucket-101-different-payload!").unwrap();

        let item_a = sample_photo("/DCIM/100APPLE/IMG_0001.HEIC", "IMG_0001.HEIC", 25);
        let item_b = sample_photo("/DCIM/101APPLE/IMG_0001.HEIC", "IMG_0001.HEIC", 29);

        let res = archive_local_sources(
            &db,
            "UDID-1",
            &dest_root,
            IphonePhotoExportMode::KeepOriginals,
            &[
                PhotoExportSource {
                    item: item_a,
                    local_path: Some(src_a),
                    info_error: None,
                    companions: vec![],
                },
                PhotoExportSource {
                    item: item_b,
                    local_path: Some(src_b),
                    info_error: None,
                    companions: vec![],
                },
            ],
            None,
        )
        .unwrap();
        assert_eq!(res.exported_count, 2);
        assert_eq!(res.failed_count, 0);

        let recs = load_archived_records(&db, "UDID-1").unwrap();
        let path_a = &recs["/DCIM/100APPLE/IMG_0001.HEIC"].dest_path;
        let path_b = &recs["/DCIM/101APPLE/IMG_0001.HEIC"].dest_path;
        assert_ne!(path_a, path_b);
        assert_eq!(fs::read(path_a).unwrap(), b"bucket-100-unique-payload");
        assert_eq!(fs::read(path_b).unwrap(), b"bucket-101-different-payload!");

        let checklist_body = fs::read_to_string(res.checklist_path.as_ref().unwrap()).unwrap();
        assert!(checklist_body.contains("/DCIM/100APPLE/IMG_0001.HEIC"));
        assert!(checklist_body.contains("/DCIM/101APPLE/IMG_0001.HEIC"));
        assert!(checklist_body.contains(path_b.file_name().unwrap().to_str().unwrap()));

        // Missing or unverified (`info_error`) Live Photo companion must fail the group and NOT emit a deletion checklist.
        let src_c = tmp.path().join("c.heic");
        fs::write(&src_c, b"still-without-mov").unwrap();
        let broken = archive_local_sources(
            &db,
            "UDID-1",
            &dest_root,
            IphonePhotoExportMode::KeepOriginals,
            &[PhotoExportSource {
                item: sample_photo("/DCIM/102APPLE/IMG_0002.HEIC", "IMG_0002.HEIC", 17),
                local_path: Some(src_c),
                info_error: None,
                companions: vec![PhotoCompanionSource {
                    remote_path: "/DCIM/102APPLE/IMG_0002.MOV".into(),
                    filename: "IMG_0002.MOV".into(),
                    local_path: None,
                    expected_size: None,
                    captured_at: None,
                    info_error: Some("afcclient_info_error".into()),
                }],
            }],
            None,
        )
        .unwrap();
        assert_eq!(broken.exported_count, 0);
        assert_eq!(broken.failed_count, 1);
        assert!(broken.checklist_path.is_none());
    }

    #[test]
    fn convert_jpg_mode_never_emits_original_deletion_checklist() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("opennavo.db")).unwrap();
        let dest_root = tmp.path().join("Photos");
        // Non-HEIC JPEG exported in ConvertJpg mode still shouldn't generate an original-deletion checklist.
        let src_jpg = tmp.path().join("IMG_1000.JPG");
        fs::write(&src_jpg, b"\xFF\xD8\xFF\xE0jpeg-bytes").unwrap();
        let res = archive_local_sources(
            &db,
            "UDID-1",
            &dest_root,
            IphonePhotoExportMode::ConvertJpg,
            &[PhotoExportSource {
                item: sample_photo("/DCIM/100APPLE/IMG_1000.JPG", "IMG_1000.JPG", 14),
                local_path: Some(src_jpg),
                info_error: None,
                companions: vec![],
            }],
            None,
        )
        .unwrap();
        assert_eq!(res.exported_count, 1);
        assert!(res.checklist_path.is_none());
    }
}
