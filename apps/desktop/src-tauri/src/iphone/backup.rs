// SPDX-License-Identifier: GPL-3.0-only
//! External-volume-safe backup discovery, `Manifest.db` domain explorer, single-file/domain/app
//! read-only extraction (symlink-safe, non-overwriting), and streaming SHA-1/PKCS#7 verification.

use crate::{
    AppError,
    iphone::{
        crypto::{BackupKeybag, decrypt_backup_payload, decrypt_backup_stream, sha1_file},
        types::*,
    },
};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::{
    collections::BTreeMap,
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Component, Path, PathBuf},
};

/// Create and open a private `0o600` temporary file before writing any sensitive bytes.
pub fn create_private_temp_file(
    prefix: &str,
    suffix: &str,
) -> Result<(PathBuf, fs::File), AppError> {
    let tmp = std::env::temp_dir().join(format!("{prefix}{}{suffix}", uuid::Uuid::new_v4()));
    let mut opts = OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600);
    }
    let file = opts.open(&tmp)?;
    Ok((tmp, file))
}

/// Create a private temporary file with `0o600` permissions BEFORE writing sensitive bytes,
/// eliminating any TOCTOU world-readable window and cleaning up on write errors.
#[allow(dead_code)]
pub fn write_private_temp_file(
    prefix: &str,
    suffix: &str,
    bytes: &[u8],
) -> Result<PathBuf, AppError> {
    let (tmp, mut file) = create_private_temp_file(prefix, suffix)?;
    if let Err(err) = file.write_all(bytes).and_then(|()| file.flush()) {
        drop(file);
        let _ = fs::remove_file(&tmp);
        return Err(err.into());
    }
    Ok(tmp)
}

/// Open an existing SQLite database strictly read-only.
pub fn open_sqlite_readonly(path: &Path) -> Result<Connection, AppError> {
    Ok(Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?)
}

/// Default macOS Finder backup directory (protected by Full Disk Access on macOS).
pub fn finder_backup_dir(home: &Path) -> PathBuf {
    home.join("Library/Application Support/MobileSync/Backup")
}

/// Check whether `mount` is a genuine mounted filesystem distinct from `volumes_root` (or the
/// macOS boot-volume symlink pointing to `/`). A stale leftover directory created under `/Volumes`
/// on the internal boot disk shares `st_dev` with `/Volumes` and is rejected.
fn is_mounted_volume_root(mount: &Path, volumes_root: &Path) -> bool {
    let Ok(sym) = fs::symlink_metadata(mount) else {
        return false;
    };
    if sym.file_type().is_symlink() {
        return fs::canonicalize(mount).is_ok_and(|target| target == Path::new("/"));
    }
    if !sym.file_type().is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let Ok(vol_meta) = fs::metadata(volumes_root) else {
            return false;
        };
        if sym.dev() == vol_meta.dev() {
            return false;
        }
    }
    fs::read_dir(mount).is_ok()
}

/// Check whether a target path is backed by an online volume:
/// - Under `/Volumes/<name>`: requires an actual mounted volume (never falls back to an unmounted
///   stale folder on the internal SSD).
/// - Normal local paths: walks up to the nearest existing ancestor directory so multi-level
///   first-launch paths (e.g. `data_dir/iphone/backups`, `selected/extracted/<domain>`) succeed.
pub fn is_volume_online(path: &Path) -> bool {
    let mut comps = path.components();
    if let (Some(Component::RootDir), Some(Component::Normal(first)), Some(Component::Normal(vol))) =
        (comps.next(), comps.next(), comps.next())
        && first == "Volumes"
    {
        let mount = Path::new("/Volumes").join(vol);
        return is_mounted_volume_root(&mount, Path::new("/Volumes"));
    }
    for ancestor in path.ancestors() {
        if let Ok(meta) = fs::metadata(ancestor) {
            return meta.is_dir();
        }
    }
    false
}

/// Query filesystem available & total bytes using `statvfs` (safe Unix call).
pub fn volume_space(path: &Path) -> (u64, u64) {
    let probe = path
        .ancestors()
        .find(|p| p.exists())
        .unwrap_or_else(|| Path::new("/"));
    #[cfg(unix)]
    {
        if let Ok(stat) = nix::sys::statvfs::statvfs(probe) {
            let bsize = stat.fragment_size();
            let free = (stat.blocks_available() as u64).saturating_mul(bsize);
            let total = (stat.blocks() as u64).saturating_mul(bsize);
            return (free, total);
        }
    }
    (0, 0)
}

/// Guard backup target before writing: fail fast if an external `/Volumes/<name>` drive is unplugged,
/// while allowing multi-level directory creation on mounted/local paths.
pub fn ensure_backup_target_mounted(repo_path: &Path) -> Result<(), AppError> {
    if !is_volume_online(repo_path) {
        return Err(
            AppError::new("E_IPHONE_VOLUME_UNMOUNTED", "external_volume_unmounted")
                .with_detail(repo_path.display().to_string()),
        );
    }
    fs::create_dir_all(repo_path)?;
    Ok(())
}

/// Check whether a root-level macOS system symlink (`/var`, `/tmp`, `/etc`) resolves cleanly
/// under `/private/<seg>` so we permit standard macOS temp paths while blocking planted symlinks.
fn is_macos_private_system_symlink(cur: &Path, idx: usize, seg: &std::ffi::OsStr) -> bool {
    #[cfg(target_os = "macos")]
    {
        if idx == 1 && (seg == "var" || seg == "tmp" || seg == "etc") {
            let expected = Path::new("/private").join(seg);
            if let Ok(canon) = fs::canonicalize(cur) {
                return canon == expected || canon.starts_with(&expected);
            }
        }
        false
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (cur, idx, seg);
        false
    }
}

/// Verify volume mount status BEFORE creating directories, walk every path segment rejecting
/// symlinks (except genuine macOS `/var`, `/tmp`, `/etc` -> `/private/...`), create missing
/// subdirectories safely, and return the canonicalized directory path.
pub(crate) fn ensure_dir_chain_no_symlink(
    dir: &Path,
    symlink_err: &'static str,
    not_dir_err: &'static str,
) -> Result<PathBuf, AppError> {
    if !is_volume_online(dir) {
        return Err(
            AppError::new("E_IPHONE_VOLUME_UNMOUNTED", "external_volume_unmounted")
                .with_detail(dir.display().to_string()),
        );
    }
    let mut cur = PathBuf::new();
    for (idx, comp) in dir.components().enumerate() {
        match comp {
            Component::RootDir => cur.push(Path::new("/")),
            Component::Normal(seg) => {
                cur.push(seg);
                match fs::symlink_metadata(&cur) {
                    Ok(meta) => {
                        let allowed_sys = meta.file_type().is_symlink()
                            && is_macos_private_system_symlink(&cur, idx, seg);
                        if meta.file_type().is_symlink() && !allowed_sys {
                            return Err(AppError::new("E_INVALID_ARG", symlink_err));
                        }
                        if !meta.file_type().is_dir() && !allowed_sys {
                            return Err(AppError::new("E_INVALID_ARG", not_dir_err));
                        }
                    }
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {
                        fs::create_dir(&cur)?;
                    }
                    Err(e) => return Err(e.into()),
                }
            }
            Component::CurDir => {}
            _ => return Err(AppError::new("E_INVALID_ARG", "path_traversal_blocked")),
        }
    }
    Ok(fs::canonicalize(&cur)?)
}

/// Sanitize a relative path from `Manifest.db` so extracted files can never escape `dest_root`.
pub fn safe_join(dest_root: &Path, relative: &str) -> Result<PathBuf, AppError> {
    let rel = Path::new(relative);
    let mut clean = PathBuf::new();
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(AppError::new("E_INVALID_ARG", "path_traversal_blocked"));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        return Err(AppError::new("E_INVALID_ARG", "empty_relative_path"));
    }
    Ok(dest_root.join(clean))
}

/// Verify a backup's `Status.plist` reports `SnapshotState == "finished"` (matching upstream
/// libimobiledevice `idevicebackup2.c` completion semantics).
pub fn is_backup_status_finished(backup_dir: &Path) -> bool {
    let status_path = backup_dir.join("Status.plist");
    let Ok(sym) = fs::symlink_metadata(&status_path) else {
        return false;
    };
    if sym.file_type().is_symlink() || !sym.file_type().is_file() {
        return false;
    }
    let Ok(val) = plist::from_file::<_, plist::Value>(&status_path) else {
        return false;
    };
    val.as_dictionary()
        .and_then(|d| d.get("SnapshotState"))
        .and_then(|v| v.as_string())
        .is_some_and(|state| state.eq_ignore_ascii_case("finished"))
}

/// Discover completed iOS backup folders inside a repository directory (requiring both
/// `Manifest.plist` and a finished `Status.plist`).
pub fn discover_snapshots_in_repo(
    repo_path: &Path,
    source: IphoneBackupSource,
) -> Result<Vec<IphoneBackupSnapshot>, AppError> {
    if !repo_path.exists() {
        return Ok(Vec::new());
    }
    let entries = match fs::read_dir(repo_path) {
        Ok(rd) => rd,
        Err(err) if err.kind() == io::ErrorKind::PermissionDenied => {
            return Err(
                AppError::new("E_FULL_DISK_ACCESS", "full_disk_access_required")
                    .with_detail(repo_path.display().to_string()),
            );
        }
        Err(err) => return Err(err.into()),
    };

    let mut snapshots = Vec::new();
    for entry in entries.flatten() {
        let dir = entry.path();
        if !dir.is_dir() {
            continue;
        }
        let manifest_plist = dir.join("Manifest.plist");
        let manifest_db = dir.join("Manifest.db");
        let manifest_plist_ok = fs::symlink_metadata(&manifest_plist)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_file());
        let manifest_db_ok = fs::symlink_metadata(&manifest_db)
            .is_ok_and(|m| !m.file_type().is_symlink() && m.file_type().is_file() && m.len() > 0);
        if !manifest_plist_ok || !manifest_db_ok || !is_backup_status_finished(&dir) {
            continue;
        }
        if let Ok(snap) = read_snapshot_metadata(&dir, repo_path, source) {
            snapshots.push(snap);
        }
    }
    snapshots.sort_by_key(|b| std::cmp::Reverse(b.created_at));
    Ok(snapshots)
}

fn read_snapshot_metadata(
    backup_dir: &Path,
    repo_path: &Path,
    source: IphoneBackupSource,
) -> Result<IphoneBackupSnapshot, AppError> {
    let manifest_path = backup_dir.join("Manifest.plist");
    let sym = fs::symlink_metadata(&manifest_path)?;
    if sym.file_type().is_symlink() || !sym.file_type().is_file() {
        return Err(AppError::new("E_INVALID_ARG", "manifest_plist_not_regular"));
    }
    let manifest: plist::Value = plist::from_file(&manifest_path).map_err(|e| {
        AppError::new("E_INVALID_ARG", "manifest_plist_parse").with_detail(e.to_string())
    })?;
    let mdict = manifest
        .as_dictionary()
        .ok_or_else(|| AppError::new("E_INVALID_ARG", "manifest_plist_dict"))?;
    let encrypted = mdict
        .get("IsEncrypted")
        .and_then(|v| v.as_boolean())
        .unwrap_or(false);
    let lockdown = mdict.get("Lockdown").and_then(|v| v.as_dictionary());

    let info_dict = plist::from_file::<_, plist::Value>(backup_dir.join("Info.plist"))
        .ok()
        .and_then(|v| v.into_dictionary());

    let device_name = lockdown
        .and_then(|d| d.get("DeviceName"))
        .and_then(|v| v.as_string())
        .or_else(|| {
            info_dict
                .as_ref()
                .and_then(|d| d.get("Device Name"))
                .and_then(|v| v.as_string())
        })
        .unwrap_or("iPhone")
        .to_owned();
    let ios_version = lockdown
        .and_then(|d| d.get("ProductVersion"))
        .and_then(|v| v.as_string())
        .or_else(|| {
            info_dict
                .as_ref()
                .and_then(|d| d.get("Product Version"))
                .and_then(|v| v.as_string())
        })
        .unwrap_or("iOS")
        .to_owned();
    let udid = lockdown
        .and_then(|d| d.get("UniqueDeviceID"))
        .and_then(|v| v.as_string())
        .or_else(|| {
            info_dict
                .as_ref()
                .and_then(|d| d.get("Unique Identifier"))
                .and_then(|v| v.as_string())
        })
        .or_else(|| backup_dir.file_name().and_then(|n| n.to_str()))
        .unwrap_or("unknown")
        .to_owned();

    let created_at = fs::metadata(&manifest_path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);

    let disk_size = dir_size_shallow(backup_dir);
    let (file_count, size_bytes) = if !encrypted && backup_dir.join("Manifest.db").is_file() {
        match manifest_stats(&backup_dir.join("Manifest.db")) {
            Ok((count, manifest_bytes)) => (
                count,
                if manifest_bytes > 0 {
                    manifest_bytes
                } else {
                    disk_size
                },
            ),
            Err(_) => (0, disk_size),
        }
    } else {
        (0, disk_size)
    };

    let locked = encrypted;
    let id = format!(
        "{}:{}",
        match source {
            IphoneBackupSource::Opennavo => "on",
            IphoneBackupSource::Finder => "finder",
        },
        backup_dir
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(&udid)
    );

    Ok(IphoneBackupSnapshot {
        id,
        udid,
        device_name,
        ios_version,
        created_at,
        size_bytes,
        encrypted,
        locked,
        source,
        repo_path: repo_path.display().to_string(),
        backup_path: backup_dir.display().to_string(),
        file_count,
        verified_at: None,
    })
}

fn dir_size_shallow(dir: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if let Ok(meta) = fs::symlink_metadata(entry.path()) {
                if meta.file_type().is_symlink() {
                    continue;
                }
                if meta.is_file() {
                    total = total.saturating_add(meta.len());
                } else if meta.is_dir()
                    && let Ok(sub) = fs::read_dir(entry.path())
                {
                    for child in sub.flatten() {
                        if let Ok(cm) = fs::symlink_metadata(child.path())
                            && !cm.file_type().is_symlink()
                            && cm.is_file()
                        {
                            total = total.saturating_add(cm.len());
                        }
                    }
                }
            }
        }
    }
    total
}

fn manifest_stats(manifest_db: &Path) -> Result<(u64, u64), AppError> {
    let conn = open_sqlite_readonly(manifest_db)?;
    let mut stmt = conn.prepare("SELECT file FROM Files WHERE flags=1")?;
    let rows = stmt.query_map([], |r| r.get::<_, Option<Vec<u8>>>(0))?;
    let mut count = 0u64;
    let mut total_size = 0u64;
    for row in rows {
        let blob = row?;
        count += 1;
        if let Some(sz) = blob.as_deref().and_then(parse_mbfile_size) {
            total_size = total_size.saturating_add(sz);
        }
    }
    Ok((count, total_size))
}

fn ensure_regular_inside_root(candidate: &Path, canon_root: &Path) -> Result<PathBuf, AppError> {
    let sym = fs::symlink_metadata(candidate)?;
    if sym.file_type().is_symlink() || !sym.file_type().is_file() {
        return Err(AppError::new(
            "E_INVALID_ARG",
            "backup_file_symlink_blocked",
        ));
    }
    let canon = fs::canonicalize(candidate)?;
    if !canon.starts_with(canon_root) {
        return Err(AppError::new("E_INVALID_ARG", "backup_file_escape_blocked"));
    }
    Ok(canon)
}

/// Handle to an opened (and optionally decrypted) iOS backup `Manifest.db` + Keybag.
pub struct OpenedBackup {
    pub backup_dir: PathBuf,
    canonical_backup_dir: PathBuf,
    pub encrypted: bool,
    pub keybag: Option<BackupKeybag>,
    manifest_temp: Option<PathBuf>,
    pub manifest_path: PathBuf,
}

impl Drop for OpenedBackup {
    fn drop(&mut self) {
        if let Some(tmp) = &self.manifest_temp {
            let _ = fs::remove_file(tmp);
        }
    }
}

/// Escape `%`, `_`, and `\` for parameterized SQL `LIKE ... ESCAPE '\'`.
fn sql_like_pattern(needle: &str) -> String {
    let mut out = String::with_capacity(needle.len() + 2);
    out.push('%');
    for ch in needle.chars() {
        if matches!(ch, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push('%');
    out
}

impl OpenedBackup {
    pub fn open(backup_dir: &Path, passcode: Option<&str>) -> Result<Self, AppError> {
        let canonical_backup_dir = fs::canonicalize(backup_dir)
            .map_err(|_| AppError::new("E_NOT_FOUND", "backup_dir_missing"))?;
        let manifest_plist_path = ensure_regular_inside_root(
            &canonical_backup_dir.join("Manifest.plist"),
            &canonical_backup_dir,
        )
        .map_err(|_| AppError::new("E_NOT_FOUND", "backup_manifest_missing"))?;
        let manifest_db_path = ensure_regular_inside_root(
            &canonical_backup_dir.join("Manifest.db"),
            &canonical_backup_dir,
        )
        .map_err(|_| AppError::new("E_NOT_FOUND", "backup_manifest_missing"))?;

        let plist_val: plist::Value = plist::from_file(&manifest_plist_path).map_err(|e| {
            AppError::new("E_INVALID_ARG", "manifest_plist").with_detail(e.to_string())
        })?;
        let dict = plist_val
            .as_dictionary()
            .ok_or_else(|| AppError::new("E_INVALID_ARG", "manifest_plist_dict"))?;
        let encrypted = dict
            .get("IsEncrypted")
            .and_then(|v| v.as_boolean())
            .unwrap_or(false);

        if !encrypted {
            return Ok(Self {
                backup_dir: backup_dir.to_path_buf(),
                canonical_backup_dir,
                encrypted: false,
                keybag: None,
                manifest_temp: None,
                manifest_path: manifest_db_path,
            });
        }

        let pass = passcode
            .ok_or_else(|| AppError::new("E_IPHONE_BACKUP_PASSWORD", "backup_password_required"))?;
        let kb_bytes = dict
            .get("BackupKeyBag")
            .and_then(|v| v.as_data())
            .ok_or_else(|| AppError::new("E_INVALID_ARG", "backup_keybag_missing"))?;
        let mut keybag = BackupKeybag::parse(kb_bytes)?;
        keybag.unlock(pass)?;

        let manifest_key_blob = dict
            .get("ManifestKey")
            .and_then(|v| v.as_data())
            .ok_or_else(|| AppError::new("E_INVALID_ARG", "manifest_key_missing"))?;
        if manifest_key_blob.len() < 44 {
            return Err(AppError::new("E_INVALID_ARG", "manifest_key_short"));
        }
        let class = u32::from_le_bytes([
            manifest_key_blob[0],
            manifest_key_blob[1],
            manifest_key_blob[2],
            manifest_key_blob[3],
        ]);
        let unwrapped = keybag.unwrap_file_key(class, &manifest_key_blob[4..])?;
        let (tmp, mut out_file) = create_private_temp_file("opennavo-manifest-", ".db")?;
        let dec_res = (|| -> Result<(), AppError> {
            let mut src_file = fs::File::open(&manifest_db_path)?;
            decrypt_backup_stream(&unwrapped, &mut src_file, &mut out_file, None)?;
            out_file.flush()?;
            Ok(())
        })();
        if let Err(err) = dec_res {
            drop(out_file);
            let _ = fs::remove_file(&tmp);
            return Err(err);
        }

        Ok(Self {
            backup_dir: backup_dir.to_path_buf(),
            canonical_backup_dir,
            encrypted: true,
            keybag: Some(keybag),
            manifest_temp: Some(tmp.clone()),
            manifest_path: tmp,
        })
    }

    /// List domains summarized by file count and total recorded size (for the Backup Explorer table).
    /// Pushes non-empty `query` down into SQL `LIKE` to avoid full-table Rust scans on large backups.
    pub fn list_domains(
        &self,
        query: Option<&str>,
    ) -> Result<Vec<IphoneBackupDomainEntry>, AppError> {
        let conn = open_sqlite_readonly(&self.manifest_path)?;
        let needle = query
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let mut grouped: BTreeMap<String, (u64, u64, Vec<String>)> = BTreeMap::new();

        let mut push_row = |file_id: String, domain: String, rel: String, blob: Option<Vec<u8>>| {
            let size = blob
                .as_deref()
                .and_then(parse_mbfile_size)
                .unwrap_or_else(|| self.hashed_file_size(&file_id));
            let entry = grouped.entry(domain).or_insert((0, 0, Vec::new()));
            entry.0 += 1;
            entry.1 = entry.1.saturating_add(size);
            if entry.2.len() < 3 && !rel.is_empty() {
                entry.2.push(rel);
            }
        };

        if needle.is_empty() {
            let mut stmt = conn
                .prepare("SELECT fileID, domain, relativePath, file FROM Files WHERE flags = 1")?;
            let rows = stmt.query_map([], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<Vec<u8>>>(3)?,
                ))
            })?;
            for row in rows {
                let (file_id, domain, rel, blob) = row?;
                push_row(file_id, domain, rel, blob);
            }
        } else {
            let pattern = sql_like_pattern(&needle);
            let mut stmt = conn.prepare(
                "SELECT fileID, domain, relativePath, file FROM Files
                 WHERE flags = 1
                   AND (LOWER(domain) LIKE ?1 ESCAPE '\\' OR LOWER(relativePath) LIKE ?1 ESCAPE '\\')",
            )?;
            let rows = stmt.query_map([&pattern], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, Option<Vec<u8>>>(3)?,
                ))
            })?;
            for row in rows {
                let (file_id, domain, rel, blob) = row?;
                push_row(file_id, domain, rel, blob);
            }
        }

        let mut out: Vec<IphoneBackupDomainEntry> = grouped
            .into_iter()
            .map(|(domain, (item_count, size_bytes, sample_paths))| {
                let kind = classify_domain(&domain).to_owned();
                IphoneBackupDomainEntry {
                    domain,
                    kind,
                    item_count,
                    size_bytes,
                    sample_paths,
                }
            })
            .collect();
        out.sort_by_key(|b| std::cmp::Reverse(b.size_bytes));
        Ok(out)
    }

    /// List individual files inside a domain matching an optional search string (SQL-filtered).
    pub fn list_files(
        &self,
        domain: &str,
        query: Option<&str>,
        limit: u32,
    ) -> Result<Vec<IphoneBackupFileEntry>, AppError> {
        let conn = open_sqlite_readonly(&self.manifest_path)?;
        let needle = query
            .map(|s| s.trim().to_ascii_lowercase())
            .unwrap_or_default();
        let cap = i64::from(limit.clamp(1, 2000));
        let mut out = Vec::new();
        let map_row = |row: &rusqlite::Row<'_>| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, Option<Vec<u8>>>(4)?,
            ))
        };
        let collect_row =
            |(file_id, dom, rel, flags, blob): (String, String, String, i64, Option<Vec<u8>>)| {
                let size = blob
                    .as_deref()
                    .and_then(parse_mbfile_size)
                    .unwrap_or_else(|| self.hashed_file_size(&file_id));
                IphoneBackupFileEntry {
                    file_id,
                    domain: dom,
                    relative_path: rel,
                    size_bytes: size,
                    modified_at: None,
                    is_dir: flags == 2,
                }
            };
        if needle.is_empty() {
            let mut stmt = conn.prepare(
                "SELECT fileID, domain, relativePath, flags, file FROM Files
                 WHERE domain = ?1 ORDER BY relativePath ASC LIMIT ?2",
            )?;
            let rows = stmt.query_map(rusqlite::params![domain, cap], map_row)?;
            for row in rows {
                out.push(collect_row(row?));
            }
        } else {
            let pattern = sql_like_pattern(&needle);
            let mut stmt = conn.prepare(
                "SELECT fileID, domain, relativePath, flags, file FROM Files
                 WHERE domain = ?1 AND LOWER(relativePath) LIKE ?2 ESCAPE '\\'
                 ORDER BY relativePath ASC LIMIT ?3",
            )?;
            let rows = stmt.query_map(rusqlite::params![domain, pattern, cap], map_row)?;
            for row in rows {
                out.push(collect_row(row?));
            }
        }
        Ok(out)
    }

    /// Read a single file's plaintext bytes from the backup (decrypting transparently if encrypted).
    pub fn read_file_bytes(&self, domain: &str, relative_path: &str) -> Result<Vec<u8>, AppError> {
        self.read_optional_file_bytes(domain, relative_path)?
            .ok_or_else(|| AppError::new("E_NOT_FOUND", "backup_file_not_found"))
    }

    /// Read an optional file from `Manifest.db`:
    /// - Returns `Ok(None)` ONLY when the path is genuinely absent from `Manifest.db`.
    /// - If the path IS listed in `Manifest.db`, returns `Err` on missing disk blob, symlink escape,
    ///   missing metadata, or decryption failure (never silently downgraded to `None`).
    pub fn read_optional_file_bytes(
        &self,
        domain: &str,
        relative_path: &str,
    ) -> Result<Option<Vec<u8>>, AppError> {
        let conn = open_sqlite_readonly(&self.manifest_path)?;
        let row: Option<(String, Option<Vec<u8>>)> = conn
            .query_row(
                "SELECT fileID, file FROM Files WHERE domain = ?1 AND relativePath = ?2 AND flags = 1 LIMIT 1",
                rusqlite::params![domain, relative_path],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            None => Ok(None),
            Some((file_id, blob)) => self.read_by_file_id(&file_id, blob.as_deref()).map(Some),
        }
    }

    /// Stream an optional file from `Manifest.db` directly into `writer` using bounded 64 KiB memory:
    /// - Returns `Ok(None)` ONLY when the path is genuinely absent from `Manifest.db`.
    /// - If listed in `Manifest.db`, returns `Err` on missing disk blob, symlink escape, missing
    ///   metadata, or decryption failure (never silently downgraded to `None`).
    pub fn stream_optional_file_to_writer<W: Write>(
        &self,
        domain: &str,
        relative_path: &str,
        writer: &mut W,
    ) -> Result<Option<u64>, AppError> {
        let conn = open_sqlite_readonly(&self.manifest_path)?;
        let row: Option<(String, Option<Vec<u8>>)> = conn
            .query_row(
                "SELECT fileID, file FROM Files WHERE domain = ?1 AND relativePath = ?2 AND flags = 1 LIMIT 1",
                rusqlite::params![domain, relative_path],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        match row {
            None => Ok(None),
            Some((file_id, blob)) => self
                .stream_by_file_id_to_writer(&file_id, blob.as_deref(), writer)
                .map(Some),
        }
    }

    pub fn read_by_file_id(
        &self,
        file_id: &str,
        metadata_blob: Option<&[u8]>,
    ) -> Result<Vec<u8>, AppError> {
        let disk_path = self.hashed_disk_path(file_id)?;
        let raw = fs::read(&disk_path)?;
        if !self.encrypted {
            return Ok(raw);
        }
        let kb = self
            .keybag
            .as_ref()
            .ok_or_else(|| AppError::new("E_IPHONE_BACKUP_PASSWORD", "keybag_locked"))?;
        let meta = metadata_blob
            .ok_or_else(|| AppError::new("E_INVALID_ARG", "backup_file_metadata_missing"))?;
        match parse_mbfile_crypto(meta)? {
            MbFileCrypto::Encrypted {
                class,
                wrapped_key,
                size,
            } => {
                let key = kb.unwrap_file_key(class, &wrapped_key)?;
                decrypt_backup_payload(&key, &raw, size.map(|s| s as usize))
            }
            MbFileCrypto::NoKey { size } => {
                if raw.is_empty() && size.unwrap_or(0) == 0 {
                    Ok(Vec::new())
                } else {
                    Err(AppError::new("E_INVALID_ARG", "mbfile_no_key_uid"))
                }
            }
        }
    }

    /// Stream a backup file directly to `writer` using bounded 64 KiB memory (zero whole-file `Vec`
    /// allocation, safe for multi-GB videos in both unencrypted and encrypted backups).
    fn stream_by_file_id_to_writer<W: Write>(
        &self,
        file_id: &str,
        metadata_blob: Option<&[u8]>,
        writer: &mut W,
    ) -> Result<u64, AppError> {
        let disk_path = self.hashed_disk_path(file_id)?;
        let disk_len = fs::symlink_metadata(&disk_path)?.len();
        let mut src = fs::File::open(&disk_path)?;
        if !self.encrypted {
            let mut buf = [0u8; 64 * 1024];
            let mut total = 0u64;
            loop {
                let n = src.read(&mut buf)?;
                if n == 0 {
                    break;
                }
                writer.write_all(&buf[..n])?;
                total = total.saturating_add(n as u64);
            }
            return Ok(total);
        }
        let kb = self
            .keybag
            .as_ref()
            .ok_or_else(|| AppError::new("E_IPHONE_BACKUP_PASSWORD", "keybag_locked"))?;
        let meta = metadata_blob
            .ok_or_else(|| AppError::new("E_INVALID_ARG", "backup_file_metadata_missing"))?;
        match parse_mbfile_crypto(meta)? {
            MbFileCrypto::Encrypted {
                class,
                wrapped_key,
                size,
            } => {
                let key = kb.unwrap_file_key(class, &wrapped_key)?;
                decrypt_backup_stream(&key, &mut src, writer, size)
            }
            MbFileCrypto::NoKey { size } => {
                if disk_len == 0 && size.unwrap_or(0) == 0 {
                    Ok(0)
                } else {
                    Err(AppError::new("E_INVALID_ARG", "mbfile_no_key_uid"))
                }
            }
        }
    }

    /// Extract an entire domain (or single relative path) read-only into `dest_dir`:
    /// - bounded 64 KiB streaming I/O & streaming AES-256-CBC decryption (never loads multi-GB videos into RAM),
    /// - rejects symlinks on EVERY intermediate directory and target file (`O_NOFOLLOW`),
    /// - verifies every parent resolves strictly inside canonical `dest_dir`,
    /// - refuses to silently overwrite pre-existing files (`create_new(true)` -> `E_CONFLICT`),
    /// - rolls back files/directories newly created by this run on ANY error so retrying `dest_dir` stays clean.
    pub fn extract_domain(
        &self,
        domain: &str,
        relative_prefix: Option<&str>,
        dest_dir: &Path,
    ) -> Result<(u64, u64), AppError> {
        ensure_backup_target_mounted(dest_dir)?;
        let canonical_dest = fs::canonicalize(dest_dir)?;
        let conn = open_sqlite_readonly(&self.manifest_path)?;
        let mut stmt = conn.prepare(
            "SELECT fileID, relativePath, file FROM Files WHERE domain = ?1 AND flags = 1",
        )?;
        let rows = stmt.query_map([domain], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<Vec<u8>>>(2)?,
            ))
        })?;

        let prefix_clean = relative_prefix
            .map(|p| p.trim().trim_end_matches('/'))
            .filter(|p| !p.is_empty());

        let mut created_files: Vec<PathBuf> = Vec::new();
        let mut created_dirs: Vec<PathBuf> = Vec::new();
        let rollback = |files: &[PathBuf], dirs: &[PathBuf]| {
            for f in files.iter().rev() {
                let _ = fs::remove_file(f);
            }
            for d in dirs.iter().rev() {
                let _ = fs::remove_dir(d);
            }
        };

        let result: Result<(u64, u64), AppError> = (|| {
            let mut count = 0u64;
            let mut bytes = 0u64;
            for row in rows {
                let (file_id, rel, blob) = row?;
                if let Some(prefix) = prefix_clean {
                    let exact = rel == prefix;
                    let under = rel
                        .strip_prefix(prefix)
                        .is_some_and(|rest| rest.starts_with('/'));
                    if !exact && !under {
                        continue;
                    }
                }
                if rel.is_empty() {
                    continue;
                }
                let target = safe_join(&canonical_dest, &rel)?;
                let rel_clean = target
                    .strip_prefix(&canonical_dest)
                    .map_err(|_| AppError::new("E_INVALID_ARG", "path_traversal_blocked"))?;
                let components: Vec<&std::ffi::OsStr> = rel_clean
                    .components()
                    .filter_map(|c| match c {
                        Component::Normal(seg) => Some(seg),
                        _ => None,
                    })
                    .collect();
                let Some((file_name, parent_segs)) = components.split_last() else {
                    return Err(AppError::new("E_INVALID_ARG", "empty_relative_path"));
                };

                let mut cur_dir = canonical_dest.clone();
                for seg in parent_segs {
                    cur_dir.push(seg);
                    match fs::symlink_metadata(&cur_dir) {
                        Ok(meta) => {
                            if meta.file_type().is_symlink() || !meta.file_type().is_dir() {
                                return Err(AppError::new(
                                    "E_INVALID_ARG",
                                    "extract_symlink_blocked",
                                ));
                            }
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {
                            fs::create_dir(&cur_dir)?;
                            created_dirs.push(cur_dir.clone());
                        }
                        Err(e) => return Err(e.into()),
                    }
                }
                let canon_parent = fs::canonicalize(&cur_dir)?;
                if !canon_parent.starts_with(&canonical_dest) {
                    return Err(AppError::new("E_INVALID_ARG", "extract_escape_blocked"));
                }

                let final_target = canon_parent.join(file_name);
                if let Ok(existing) = fs::symlink_metadata(&final_target) {
                    if existing.file_type().is_symlink() {
                        return Err(AppError::new("E_INVALID_ARG", "extract_symlink_blocked"));
                    }
                    return Err(AppError::new("E_CONFLICT", "extract_target_exists")
                        .with_detail(final_target.display().to_string()));
                }
                let mut opts = OpenOptions::new();
                opts.write(true).create_new(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.custom_flags(libc::O_NOFOLLOW);
                }
                let mut out = opts.open(&final_target).map_err(|e| {
                    if e.kind() == io::ErrorKind::AlreadyExists {
                        AppError::new("E_CONFLICT", "extract_target_exists")
                            .with_detail(final_target.display().to_string())
                    } else {
                        AppError::from(e)
                    }
                })?;
                created_files.push(final_target.clone());

                let written =
                    self.stream_by_file_id_to_writer(&file_id, blob.as_deref(), &mut out)?;
                out.sync_all()?;
                bytes = bytes.saturating_add(written);
                count += 1;
            }
            Ok((count, bytes))
        })();

        if result.is_err() {
            rollback(&created_files, &created_dirs);
        }
        result
    }

    /// Verify every file listed in `Manifest.db` using bounded streaming I/O:
    /// - Distinguishes SHA-1 digest-verified files, size-only files, and unverifiable files (no Digest/Size).
    /// - NEVER marks `ok = true` based on mere file readability when `Manifest.db` lacks digests.
    /// - Requires `Status.plist` `SnapshotState == "finished"`, `checked > 0`, `missing == 0`,
    ///   `corrupted == 0`, AND `digest_verified_files == checked_files` for `ok == true`.
    pub fn verify(&self, snapshot_id: &str) -> Result<IphoneBackupVerifyResult, AppError> {
        let status_finished = is_backup_status_finished(&self.canonical_backup_dir);
        let conn = open_sqlite_readonly(&self.manifest_path)?;
        let mut stmt = conn.prepare("SELECT fileID, file FROM Files WHERE flags = 1")?;
        let rows = stmt.query_map([], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, Option<Vec<u8>>>(1)?))
        })?;
        let mut checked = 0u64;
        let mut digest_verified = 0u64;
        let mut size_only = 0u64;
        let mut unverifiable = 0u64;
        let mut missing = 0u64;
        let mut corrupted = 0u64;

        for row in rows {
            let (file_id, blob) = row?;
            checked += 1;
            match self.hashed_disk_path(&file_id) {
                Ok(path) => {
                    let (expected_size, expected_digest) = blob
                        .as_deref()
                        .map(parse_mbfile_verify_meta)
                        .unwrap_or((None, None));
                    let Ok(disk_size) = fs::symlink_metadata(&path).map(|m| m.len()) else {
                        corrupted += 1;
                        continue;
                    };

                    let mut has_crypto_key = false;
                    if self.encrypted {
                        let Some(meta) = blob.as_deref() else {
                            corrupted += 1;
                            continue;
                        };
                        match parse_mbfile_crypto(meta) {
                            Ok(MbFileCrypto::Encrypted {
                                class, wrapped_key, ..
                            }) => {
                                has_crypto_key = true;
                                let key_ok = self.keybag.as_ref().is_some_and(|kb| {
                                    kb.unwrap_file_key(class, &wrapped_key).is_ok()
                                });
                                if !key_ok {
                                    corrupted += 1;
                                    continue;
                                }
                            }
                            Ok(MbFileCrypto::NoKey { size }) => {
                                // Encrypted backups can legitimately contain keyless 0-byte marker files.
                                if disk_size != 0 || size.unwrap_or(0) != 0 {
                                    corrupted += 1;
                                    continue;
                                }
                            }
                            Err(_) => {
                                corrupted += 1;
                                continue;
                            }
                        }
                    }

                    if let Some(sz) = expected_size {
                        let size_ok = if self.encrypted && has_crypto_key {
                            if sz == 0 {
                                disk_size == 0 || disk_size == 16
                            } else {
                                // `MBFile.Size` is normally plaintext length (`((sz/16)+1)*16`),
                                // but some iOS entries record the padded ciphertext length directly.
                                expected_encrypted_disk_size(sz).is_some_and(|exp| disk_size == exp)
                                    || (disk_size == sz && disk_size.is_multiple_of(16))
                            }
                        } else {
                            disk_size == sz
                        };
                        if !size_ok {
                            corrupted += 1;
                            continue;
                        }
                    }

                    if let Some(expected_sha1) = expected_digest {
                        match sha1_file(&path) {
                            Ok(actual) if actual == expected_sha1 => {
                                digest_verified += 1;
                            }
                            _ => corrupted += 1,
                        }
                    } else {
                        // No recorded SHA-1 digest in `Manifest.db`: check readability only, and
                        // NEVER misrepresent readability as cryptographic integrity verification!
                        if !is_file_readable_streaming(&path) {
                            corrupted += 1;
                        } else if expected_size.is_some() {
                            size_only += 1;
                        } else {
                            unverifiable += 1;
                        }
                    }
                }
                Err(err) if err.code == "E_INVALID_ARG" => corrupted += 1,
                Err(_) => missing += 1,
            }
        }

        let level = if !status_finished || checked == 0 || missing > 0 || corrupted > 0 {
            IphoneBackupVerifyLevel::Failed
        } else if digest_verified == checked {
            IphoneBackupVerifyLevel::DigestVerified
        } else {
            IphoneBackupVerifyLevel::PartialUnverifiable
        };
        let ok = level == IphoneBackupVerifyLevel::DigestVerified;
        let now = chrono::Utc::now().timestamp();
        Ok(IphoneBackupVerifyResult {
            snapshot_id: snapshot_id.to_owned(),
            checked_files: checked,
            digest_verified_files: digest_verified,
            size_only_files: size_only,
            unverifiable_files: unverifiable,
            missing_files: missing,
            corrupted_files: corrupted,
            level,
            ok,
            verified_at: now,
        })
    }

    fn hashed_disk_path(&self, file_id: &str) -> Result<PathBuf, AppError> {
        if file_id.len() < 2 || !file_id.chars().all(|c| c.is_ascii_hexdigit()) {
            return Err(AppError::new("E_INVALID_ARG", "invalid_file_id"));
        }
        let bucket = self.canonical_backup_dir.join(&file_id[..2]);
        if let Ok(bmeta) = fs::symlink_metadata(&bucket) {
            if bmeta.file_type().is_symlink() {
                return Err(AppError::new(
                    "E_INVALID_ARG",
                    "backup_bucket_symlink_blocked",
                ));
            }
            if bmeta.file_type().is_dir() {
                let nested = bucket.join(file_id);
                if fs::symlink_metadata(&nested).is_ok() {
                    return ensure_regular_inside_root(&nested, &self.canonical_backup_dir);
                }
            }
        }
        let flat = self.canonical_backup_dir.join(file_id);
        match fs::symlink_metadata(&flat) {
            Ok(_) => ensure_regular_inside_root(&flat, &self.canonical_backup_dir),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                Err(AppError::new("E_NOT_FOUND", "backup_hashed_file_missing"))
            }
            Err(e) => Err(e.into()),
        }
    }

    fn hashed_file_size(&self, file_id: &str) -> u64 {
        self.hashed_disk_path(file_id)
            .ok()
            .and_then(|p| fs::symlink_metadata(p).ok())
            .map(|m| m.len())
            .unwrap_or(0)
    }
}

/// Compute expected AES-CBC PKCS#7 ciphertext length for a non-zero plaintext size using
/// overflow-safe checked arithmetic (returns `None` for corrupted/overflowing manifest sizes).
fn expected_encrypted_disk_size(plain_size: u64) -> Option<u64> {
    (plain_size / 16).checked_add(1)?.checked_mul(16)
}

fn is_file_readable_streaming(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let mut buf = [0u8; 64 * 1024];
    loop {
        match f.read(&mut buf) {
            Ok(0) => return true,
            Ok(_) => {}
            Err(_) => return false,
        }
    }
}

fn classify_domain(domain: &str) -> &'static str {
    if domain == "CameraRollDomain" || domain == "MediaDomain" {
        "photos"
    } else if domain == "HomeDomain" {
        "messages_and_system"
    } else if domain.contains("whatsapp") || domain.contains("WhatsApp") {
        "whatsapp"
    } else if domain.starts_with("AppDomain") {
        "app"
    } else {
        "system"
    }
}

/// Extract plaintext file size from the NSKeyedArchiver binary plist stored in `Files.file`.
fn parse_mbfile_size(blob: &[u8]) -> Option<u64> {
    parse_mbfile_verify_meta(blob).0
}

/// Extract `(Size, Digest)` from the `MBFile` NSKeyedArchiver plist stored in `Files.file`.
fn parse_mbfile_verify_meta(blob: &[u8]) -> (Option<u64>, Option<Vec<u8>>) {
    let Ok(val) = plist::from_bytes::<plist::Value>(blob) else {
        return (None, None);
    };
    let Some(objects) = val
        .as_dictionary()
        .and_then(|d| d.get("$objects"))
        .and_then(|v| v.as_array())
    else {
        return (None, None);
    };
    let mut size = None;
    let mut digest = None;
    for obj in objects {
        let Some(d) = obj.as_dictionary() else {
            continue;
        };
        if size.is_none() {
            size = d.get("Size").and_then(|v| v.as_unsigned_integer());
        }
        if digest.is_none()
            && let Some(raw_digest) = d.get("Digest")
        {
            digest = raw_digest.as_data().map(|b| b.to_vec()).or_else(|| {
                let uid = raw_digest.as_uid()?.get() as usize;
                let target = objects.get(uid)?;
                target
                    .as_dictionary()
                    .and_then(|td| td.get("NS.data"))
                    .and_then(|v| v.as_data())
                    .or_else(|| target.as_data())
                    .map(|b| b.to_vec())
            });
        }
    }
    (size, digest)
}

enum MbFileCrypto {
    Encrypted {
        class: u32,
        wrapped_key: Vec<u8>,
        size: Option<u64>,
    },
    NoKey {
        size: Option<u64>,
    },
}

/// Extract encryption metadata from `Files.file` NSKeyedArchiver plist, distinguishing legitimate
/// keyless entries (absent or `$null` `EncryptionKey`, e.g. 0-byte markers) from corrupt plists.
fn parse_mbfile_crypto(blob: &[u8]) -> Result<MbFileCrypto, AppError> {
    let val: plist::Value = plist::from_bytes(blob)
        .map_err(|e| AppError::new("E_INVALID_ARG", "mbfile_plist").with_detail(e.to_string()))?;
    let objects = val
        .as_dictionary()
        .and_then(|d| d.get("$objects"))
        .and_then(|v| v.as_array())
        .ok_or_else(|| AppError::new("E_INVALID_ARG", "mbfile_objects"))?;

    let mut class = None;
    let mut size = None;
    let mut key_uid: Option<usize> = None;

    for obj in objects {
        if let Some(d) = obj.as_dictionary() {
            if size.is_none() {
                size = d.get("Size").and_then(|v| v.as_unsigned_integer());
            }
            if let Some(c) = d
                .get("ProtectionClass")
                .and_then(|v| v.as_unsigned_integer())
            {
                class = Some(c as u32);
                if let Some(s) = d.get("Size").and_then(|v| v.as_unsigned_integer()) {
                    size = Some(s);
                }
                if let Some(uid) = d.get("EncryptionKey").and_then(|v| v.as_uid()) {
                    key_uid = Some(uid.get() as usize);
                }
            }
        }
    }

    let Some(key_idx) = key_uid else {
        return Ok(MbFileCrypto::NoKey { size });
    };
    let key_obj = objects
        .get(key_idx)
        .ok_or_else(|| AppError::new("E_INVALID_ARG", "mbfile_key_oob"))?;
    if key_obj.as_string() == Some("$null") {
        return Ok(MbFileCrypto::NoKey { size });
    }
    let cls = class.ok_or_else(|| AppError::new("E_INVALID_ARG", "mbfile_no_class"))?;
    let key_bytes = key_obj
        .as_dictionary()
        .and_then(|d| d.get("NS.data"))
        .and_then(|v| v.as_data())
        .or_else(|| key_obj.as_data())
        .ok_or_else(|| AppError::new("E_INVALID_ARG", "mbfile_key_bytes"))?;
    if key_bytes.len() < 44 {
        return Err(AppError::new("E_INVALID_ARG", "mbfile_key_short"));
    }
    Ok(MbFileCrypto::Encrypted {
        class: cls,
        wrapped_key: key_bytes[4..].to_vec(),
        size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::iphone::crypto::sha1_bytes;

    fn write_status_plist(backup_dir: &Path, state: &str) {
        let mut status = plist::Dictionary::new();
        status.insert("SnapshotState".into(), plist::Value::String(state.into()));
        status.insert("IsFullBackup".into(), plist::Value::Boolean(true));
        plist::to_file_xml(
            backup_dir.join("Status.plist"),
            &plist::Value::Dictionary(status),
        )
        .unwrap();
    }

    #[test]
    fn safe_join_blocks_traversal_and_extracts_unencrypted_backup() {
        let tmp = tempfile::tempdir().unwrap();
        assert!(safe_join(tmp.path(), "../escape.txt").is_err());
        assert!(safe_join(tmp.path(), "/etc/passwd").is_err());
        assert!(safe_join(tmp.path(), "Library/SMS/sms.db").is_ok());

        let backup_dir = tmp.path().join("00008140-TEST");
        fs::create_dir_all(backup_dir.join("ab")).unwrap();

        let mut manifest = plist::Dictionary::new();
        manifest.insert("IsEncrypted".into(), plist::Value::Boolean(false));
        let mut lockdown = plist::Dictionary::new();
        lockdown.insert(
            "DeviceName".into(),
            plist::Value::String("Test iPhone".into()),
        );
        lockdown.insert("ProductVersion".into(), plist::Value::String("18.4".into()));
        lockdown.insert(
            "UniqueDeviceID".into(),
            plist::Value::String("00008140-TEST".into()),
        );
        manifest.insert("Lockdown".into(), plist::Value::Dictionary(lockdown));
        plist::to_file_xml(
            backup_dir.join("Manifest.plist"),
            &plist::Value::Dictionary(manifest),
        )
        .unwrap();
        write_status_plist(&backup_dir, "finished");

        let file_id = "abcdef0123456789abcdef0123456789abcdef01";
        fs::write(backup_dir.join("ab").join(file_id), b"hello-iphone-backup").unwrap();

        let conn = Connection::open(backup_dir.join("Manifest.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE Files (fileID TEXT PRIMARY KEY, domain TEXT, relativePath TEXT, flags INTEGER, file BLOB);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO Files(fileID, domain, relativePath, flags, file) VALUES(?1, 'HomeDomain', 'Library/Notes/demo.txt', 1, NULL)",
            [file_id],
        )
        .unwrap();
        drop(conn);

        let snaps = discover_snapshots_in_repo(tmp.path(), IphoneBackupSource::Opennavo).unwrap();
        assert_eq!(snaps.len(), 1);
        assert_eq!(snaps[0].device_name, "Test iPhone");
        assert!(snaps[0].size_bytes > 0);
        assert_eq!(snaps[0].file_count, 1);

        let opened = OpenedBackup::open(&backup_dir, None).unwrap();
        let domains = opened.list_domains(None).unwrap();
        assert_eq!(domains.len(), 1);
        assert_eq!(domains[0].domain, "HomeDomain");
        assert_eq!(opened.list_domains(Some("notes")).unwrap().len(), 1);
        assert!(
            opened
                .list_domains(Some("no_such_domain"))
                .unwrap()
                .is_empty()
        );

        let verify = opened.verify(&snaps[0].id).unwrap();
        // A manifest row with `file BLOB = NULL` (no Digest or Size) MUST NEVER report `ok = true`!
        assert!(!verify.ok);
        assert_eq!(verify.level, IphoneBackupVerifyLevel::PartialUnverifiable);
        assert_eq!(verify.checked_files, 1);
        assert_eq!(verify.digest_verified_files, 0);
        assert_eq!(verify.unverifiable_files, 1);
        assert_eq!(verify.missing_files, 0);
        assert_eq!(verify.corrupted_files, 0);

        // Prefix matching must respect path boundaries (`Library/Note` must NOT match `Library/Notes/demo.txt`).
        let no_match_dir = tmp.path().join("extracted-nomatch");
        let (no_count, _) = opened
            .extract_domain("HomeDomain", Some("Library/Note"), &no_match_dir)
            .unwrap();
        assert_eq!(no_count, 0);

        let out_dir = tmp.path().join("nested/level/extracted");
        let (count, bytes) = opened
            .extract_domain("HomeDomain", Some("Library/Notes"), &out_dir)
            .unwrap();
        assert_eq!(count, 1);
        assert_eq!(bytes, 19);
        assert_eq!(
            fs::read(out_dir.join("Library/Notes/demo.txt")).unwrap(),
            b"hello-iphone-backup"
        );

        // Second extraction to the exact same dir MUST NOT silently overwrite existing files!
        let conflict = opened
            .extract_domain("HomeDomain", Some("Library/Notes"), &out_dir)
            .unwrap_err();
        assert_eq!(conflict.code, "E_CONFLICT");

        // Extracting to an unmounted external volume must fail fast.
        assert!(
            opened
                .extract_domain(
                    "HomeDomain",
                    None,
                    Path::new("/Volumes/OpenNavo_NonExistent_SSD_9999/out")
                )
                .is_err()
        );
    }

    #[cfg(unix)]
    #[test]
    fn symlinks_in_backup_or_extract_target_and_incomplete_or_empty_backups_are_rejected() {
        use std::os::unix::fs::symlink;

        let tmp = tempfile::tempdir().unwrap();
        // Multi-level local path must be online; same-dev fake mount dir must be offline!
        assert!(is_volume_online(&tmp.path().join("a/b/c/backups")));
        let fake_volumes = tmp.path().join("FakeVolumes");
        let fake_mount = fake_volumes.join("StaleSSD");
        fs::create_dir_all(&fake_mount).unwrap();
        assert!(!is_mounted_volume_root(&fake_mount, &fake_volumes));

        // 0) Backup with `Manifest.plist` + finished `Status.plist` but MISSING `Manifest.db`
        //    must be excluded by `discover_snapshots_in_repo`!
        let no_db_dir = tmp.path().join("00008140-NO-DB");
        fs::create_dir_all(&no_db_dir).unwrap();
        let mut manifest = plist::Dictionary::new();
        manifest.insert("IsEncrypted".into(), plist::Value::Boolean(false));
        plist::to_file_xml(
            no_db_dir.join("Manifest.plist"),
            &plist::Value::Dictionary(manifest.clone()),
        )
        .unwrap();
        write_status_plist(&no_db_dir, "finished");
        assert!(
            discover_snapshots_in_repo(tmp.path(), IphoneBackupSource::Opennavo)
                .unwrap()
                .is_empty()
        );

        // 1) Incomplete backup (`Status.plist` = uploading) must NOT be discovered & must fail verify.
        let incomplete_dir = tmp.path().join("00008140-INCOMPLETE");
        fs::create_dir_all(&incomplete_dir).unwrap();
        plist::to_file_xml(
            incomplete_dir.join("Manifest.plist"),
            &plist::Value::Dictionary(manifest.clone()),
        )
        .unwrap();
        write_status_plist(&incomplete_dir, "uploading");
        let conn = Connection::open(incomplete_dir.join("Manifest.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE Files (fileID TEXT PRIMARY KEY, domain TEXT, relativePath TEXT, flags INTEGER, file BLOB);",
        )
        .unwrap();
        drop(conn);
        assert!(
            discover_snapshots_in_repo(tmp.path(), IphoneBackupSource::Opennavo)
                .unwrap()
                .is_empty()
        );
        let empty_opened = OpenedBackup::open(&incomplete_dir, None).unwrap();
        // Zero-row manifest & unfinished status must NEVER report ok=true.
        assert!(!empty_opened.verify("snap-empty").unwrap().ok);

        // 2) Finished backup with a symlinked hashed file pointing outside backup root must be blocked.
        let outside_secret = tmp.path().join("outside-secret.txt");
        fs::write(&outside_secret, b"top-secret").unwrap();
        let sym_backup = tmp.path().join("00008140-SYM");
        fs::create_dir_all(sym_backup.join("aa")).unwrap();
        plist::to_file_xml(
            sym_backup.join("Manifest.plist"),
            &plist::Value::Dictionary(manifest),
        )
        .unwrap();
        write_status_plist(&sym_backup, "finished");
        let fid = "aa00112233445566778899aabbccddeeff001122";
        symlink(&outside_secret, sym_backup.join("aa").join(fid)).unwrap();
        let conn2 = Connection::open(sym_backup.join("Manifest.db")).unwrap();
        conn2
            .execute_batch(
                "CREATE TABLE Files (fileID TEXT PRIMARY KEY, domain TEXT, relativePath TEXT, flags INTEGER, file BLOB);",
            )
            .unwrap();
        conn2
            .execute(
                "INSERT INTO Files(fileID, domain, relativePath, flags, file) VALUES(?1, 'HomeDomain', 'Library/secret.txt', 1, NULL)",
                [fid],
            )
            .unwrap();
        drop(conn2);

        let opened_sym = OpenedBackup::open(&sym_backup, None).unwrap();
        assert!(opened_sym.read_by_file_id(fid, None).is_err());
        let ver = opened_sym.verify("snap-sym").unwrap();
        assert!(!ver.ok);
        assert_eq!(ver.corrupted_files, 1);

        // 3) Replace backup file with a regular file, then plant a symlink subdir in `dest_dir`: must fail!
        fs::remove_file(sym_backup.join("aa").join(fid)).unwrap();
        fs::write(sym_backup.join("aa").join(fid), b"legit").unwrap();
        let extract_dest = tmp.path().join("extract-dest");
        let escape_target = tmp.path().join("escaped");
        fs::create_dir_all(&extract_dest).unwrap();
        fs::create_dir_all(&escape_target).unwrap();
        symlink(&escape_target, extract_dest.join("Library")).unwrap();
        let err = opened_sym
            .extract_domain("HomeDomain", None, &extract_dest)
            .unwrap_err();
        assert_eq!(err.message, "extract_symlink_blocked");
        assert!(!escape_target.join("secret.txt").exists());

        // 4) Partial extraction failure (file #2 missing on disk) must roll back file #1 so
        //    retrying the exact same `dest_dir` never hits E_CONFLICT from half-extracted debris!
        let missing_fid = "bb00112233445566778899aabbccddeeff001122";
        let conn3 = Connection::open(sym_backup.join("Manifest.db")).unwrap();
        conn3
            .execute(
                "INSERT INTO Files(fileID, domain, relativePath, flags, file) VALUES(?1, 'HomeDomain', 'Library/second.txt', 1, NULL)",
                [missing_fid],
            )
            .unwrap();
        drop(conn3);
        let retry_dest = tmp.path().join("extract-retry");
        fs::create_dir_all(&retry_dest).unwrap();
        let partial_err = opened_sym
            .extract_domain("HomeDomain", None, &retry_dest)
            .unwrap_err();
        assert_eq!(partial_err.code, "E_NOT_FOUND");
        // File #1 (`Library/secret.txt`) must have been rolled back!
        assert!(!retry_dest.join("Library/secret.txt").exists());
        // Once file #2 is present, retrying the EXACT SAME `retry_dest` succeeds cleanly!
        fs::create_dir_all(sym_backup.join("bb")).unwrap();
        fs::write(sym_backup.join("bb").join(missing_fid), b"second-ok").unwrap();
        let (cnt, _) = opened_sym
            .extract_domain("HomeDomain", None, &retry_dest)
            .unwrap();
        assert_eq!(cnt, 2);
        assert_eq!(
            fs::read(retry_dest.join("Library/secret.txt")).unwrap(),
            b"legit"
        );
        assert_eq!(
            fs::read(retry_dest.join("Library/second.txt")).unwrap(),
            b"second-ok"
        );
    }

    #[test]
    fn verify_detects_tampered_digest_and_size_mismatch() {
        let tmp = tempfile::tempdir().unwrap();
        let backup_dir = tmp.path().join("00008140-TAMPER");
        fs::create_dir_all(backup_dir.join("cd")).unwrap();

        let mut manifest = plist::Dictionary::new();
        manifest.insert("IsEncrypted".into(), plist::Value::Boolean(false));
        plist::to_file_xml(
            backup_dir.join("Manifest.plist"),
            &plist::Value::Dictionary(manifest),
        )
        .unwrap();
        write_status_plist(&backup_dir, "finished");

        let original = b"authentic-backup-bytes";
        let expected_sha1 = sha1_bytes(original);
        let file_id = "cd0123456789abcdef0123456789abcdef012345";
        fs::write(
            backup_dir.join("cd").join(file_id),
            b"TAMPERED-backup-bytes!",
        )
        .unwrap();

        let mut mbfile_dict = plist::Dictionary::new();
        mbfile_dict.insert(
            "Size".into(),
            plist::Value::Integer((original.len() as u64).into()),
        );
        mbfile_dict.insert("Digest".into(), plist::Value::Data(expected_sha1));
        let mut archive = plist::Dictionary::new();
        archive.insert(
            "$objects".into(),
            plist::Value::Array(vec![plist::Value::Dictionary(mbfile_dict)]),
        );
        let mut blob = Vec::new();
        plist::to_writer_binary(&mut blob, &plist::Value::Dictionary(archive)).unwrap();

        let conn = Connection::open(backup_dir.join("Manifest.db")).unwrap();
        conn.execute_batch(
            "CREATE TABLE Files (fileID TEXT PRIMARY KEY, domain TEXT, relativePath TEXT, flags INTEGER, file BLOB);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO Files(fileID, domain, relativePath, flags, file) VALUES(?1, 'HomeDomain', 'Library/SMS/sms.db', 1, ?2)",
            rusqlite::params![file_id, blob],
        )
        .unwrap();
        drop(conn);

        let opened = OpenedBackup::open(&backup_dir, None).unwrap();
        let verify = opened.verify("snap-tamper").unwrap();
        assert!(!verify.ok);
        assert_eq!(verify.corrupted_files, 1);
        assert_eq!(verify.missing_files, 0);
    }

    #[test]
    fn unmounted_external_volume_is_rejected() {
        let bogus = Path::new("/Volumes/OpenNavo_NonExistent_SSD_9999/Backups");
        assert!(!is_volume_online(bogus));
        assert!(ensure_backup_target_mounted(bogus).is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn encrypted_backup_verify_checks_ciphertext_sha1_size_and_key_unwrap() {
        use crate::iphone::crypto::{aes256_cbc_crypt, aes256_key_wrap};
        use ring::pbkdf2;
        use std::num::NonZeroU32;

        let tmp = tempfile::tempdir().unwrap();
        let backup_dir = tmp.path().join("00008140-ENC");
        fs::create_dir_all(backup_dir.join("ef")).unwrap();

        let passcode = "enc-verify-pass";
        let salt = b"0123456789abcdef0123";
        let iter = 1000u32;
        let mut kek = [0u8; 32];
        pbkdf2::derive(
            pbkdf2::PBKDF2_HMAC_SHA1,
            NonZeroU32::new(iter).unwrap(),
            salt,
            passcode.as_bytes(),
            &mut kek,
        );
        let class3_key = [0x33u8; 32];
        let wrapped_class3 = aes256_key_wrap(&kek, &class3_key).unwrap();
        let mut keybag_tlv = Vec::new();
        let push_tlv = |buf: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]| {
            buf.extend_from_slice(tag);
            buf.extend_from_slice(&(data.len() as u32).to_be_bytes());
            buf.extend_from_slice(data);
        };
        push_tlv(&mut keybag_tlv, b"VERS", &3u32.to_be_bytes());
        push_tlv(&mut keybag_tlv, b"SALT", salt);
        push_tlv(&mut keybag_tlv, b"ITER", &iter.to_be_bytes());
        push_tlv(&mut keybag_tlv, b"UUID", &[2u8; 16]);
        push_tlv(&mut keybag_tlv, b"CLAS", &3u32.to_be_bytes());
        push_tlv(&mut keybag_tlv, b"WPKY", &wrapped_class3);

        let file_key = [0x55u8; 32];
        let wrapped_file_key = aes256_key_wrap(&class3_key, &file_key).unwrap();
        let mut enc_key_blob = Vec::with_capacity(44);
        enc_key_blob.extend_from_slice(&3u32.to_le_bytes());
        enc_key_blob.extend_from_slice(&wrapped_file_key);

        // Multi-chunk (>150 KiB) encrypted payload to verify bounded streaming extraction too!
        let plain_payload: Vec<u8> = (0..150_007usize).map(|i| (i % 251) as u8).collect();
        let cipher_payload =
            aes256_cbc_crypt(true, &file_key, &[0u8; 16], &plain_payload, true).unwrap();
        assert_eq!(cipher_payload.len(), ((plain_payload.len() / 16) + 1) * 16);
        let cipher_sha1 = sha1_bytes(&cipher_payload);

        let file_id = "ef0123456789abcdef0123456789abcdef012345";
        let disk_file = backup_dir.join("ef").join(file_id);
        fs::write(&disk_file, &cipher_payload).unwrap();

        let make_mbfile_blob = |key_bytes: &[u8]| {
            let mut key_dict = plist::Dictionary::new();
            key_dict.insert("NS.data".into(), plist::Value::Data(key_bytes.to_vec()));
            let mut mb = plist::Dictionary::new();
            mb.insert("ProtectionClass".into(), plist::Value::Integer(3u64.into()));
            mb.insert(
                "Size".into(),
                plist::Value::Integer((plain_payload.len() as u64).into()),
            );
            mb.insert("Digest".into(), plist::Value::Data(cipher_sha1.clone()));
            mb.insert(
                "EncryptionKey".into(),
                plist::Value::Uid(plist::Uid::new(1)),
            );
            let mut root = plist::Dictionary::new();
            root.insert(
                "$objects".into(),
                plist::Value::Array(vec![
                    plist::Value::Dictionary(mb),
                    plist::Value::Dictionary(key_dict),
                ]),
            );
            let mut out = Vec::new();
            plist::to_writer_binary(&mut out, &plist::Value::Dictionary(root)).unwrap();
            out
        };

        let plain_manifest_db = tmp.path().join("plain-manifest.db");
        let conn = Connection::open(&plain_manifest_db).unwrap();
        conn.execute_batch(
            "CREATE TABLE Files (fileID TEXT PRIMARY KEY, domain TEXT, relativePath TEXT, flags INTEGER, file BLOB);",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO Files(fileID, domain, relativePath, flags, file) VALUES(?1, 'HomeDomain', 'Library/SMS/sms.db', 1, ?2)",
            rusqlite::params![file_id, make_mbfile_blob(&enc_key_blob)],
        )
        .unwrap();
        drop(conn);

        let manifest_file_key = [0x88u8; 32];
        let wrapped_manifest_key = aes256_key_wrap(&class3_key, &manifest_file_key).unwrap();
        let mut manifest_key_blob = Vec::with_capacity(44);
        manifest_key_blob.extend_from_slice(&3u32.to_le_bytes());
        manifest_key_blob.extend_from_slice(&wrapped_manifest_key);
        let enc_manifest = aes256_cbc_crypt(
            true,
            &manifest_file_key,
            &[0u8; 16],
            &fs::read(&plain_manifest_db).unwrap(),
            true,
        )
        .unwrap();
        fs::write(backup_dir.join("Manifest.db"), enc_manifest).unwrap();

        let mut manifest_plist = plist::Dictionary::new();
        manifest_plist.insert("IsEncrypted".into(), plist::Value::Boolean(true));
        manifest_plist.insert("BackupKeyBag".into(), plist::Value::Data(keybag_tlv));
        manifest_plist.insert("ManifestKey".into(), plist::Value::Data(manifest_key_blob));
        plist::to_file_xml(
            backup_dir.join("Manifest.plist"),
            &plist::Value::Dictionary(manifest_plist),
        )
        .unwrap();
        write_status_plist(&backup_dir, "finished");

        let snaps = discover_snapshots_in_repo(tmp.path(), IphoneBackupSource::Opennavo).unwrap();
        assert_eq!(snaps.len(), 1);
        assert!(snaps[0].encrypted);
        assert!(snaps[0].locked);

        let opened = OpenedBackup::open(&backup_dir, Some(passcode)).unwrap();
        let missing_meta = opened.read_by_file_id(file_id, None).unwrap_err();
        assert_eq!(missing_meta.message, "backup_file_metadata_missing");

        let res = opened.verify("snap-enc").unwrap();
        assert!(res.ok);
        assert_eq!(res.level, IphoneBackupVerifyLevel::DigestVerified);
        assert_eq!(res.checked_files, 1);
        assert_eq!(res.digest_verified_files, 1);
        assert_eq!(res.corrupted_files, 0);

        // Streaming encrypted domain extraction must decrypt the multi-chunk payload identically.
        let enc_out = tmp.path().join("enc-extracted");
        let (ext_count, ext_bytes) = opened.extract_domain("HomeDomain", None, &enc_out).unwrap();
        assert_eq!(ext_count, 1);
        assert_eq!(ext_bytes, plain_payload.len() as u64);
        assert_eq!(
            fs::read(enc_out.join("Library/SMS/sms.db")).unwrap(),
            plain_payload
        );

        // Also test: (a) MBFile.Size storing ciphertext length (16-byte multiple) instead of
        // plaintext length must still verify AND decrypt cleanly with PKCS#7 padding stripped;
        // (b) 0-byte keyless entry (`EncryptionKey` -> `$null`, `Size = 0`) in encrypted backup
        // must NOT be falsely counted as corrupted and must read back as empty bytes.
        let cipher_len_fid = "ef77777777777777777777777777777777777777";
        fs::write(backup_dir.join("ef").join(cipher_len_fid), &cipher_payload).unwrap();
        let mut cipher_sz_key_dict = plist::Dictionary::new();
        cipher_sz_key_dict.insert("NS.data".into(), plist::Value::Data(enc_key_blob.clone()));
        let mut cipher_sz_mb = plist::Dictionary::new();
        cipher_sz_mb.insert("ProtectionClass".into(), plist::Value::Integer(3u64.into()));
        cipher_sz_mb.insert(
            "Size".into(),
            plist::Value::Integer((cipher_payload.len() as u64).into()),
        );
        cipher_sz_mb.insert("Digest".into(), plist::Value::Data(cipher_sha1.clone()));
        cipher_sz_mb.insert(
            "EncryptionKey".into(),
            plist::Value::Uid(plist::Uid::new(1)),
        );
        let mut cipher_sz_root = plist::Dictionary::new();
        cipher_sz_root.insert(
            "$objects".into(),
            plist::Value::Array(vec![
                plist::Value::Dictionary(cipher_sz_mb),
                plist::Value::Dictionary(cipher_sz_key_dict),
            ]),
        );
        let mut cipher_sz_blob = Vec::new();
        plist::to_writer_binary(
            &mut cipher_sz_blob,
            &plist::Value::Dictionary(cipher_sz_root),
        )
        .unwrap();

        let empty_fid = "ef88888888888888888888888888888888888888";
        fs::write(backup_dir.join("ef").join(empty_fid), b"").unwrap();
        let mut empty_mb = plist::Dictionary::new();
        empty_mb.insert("ProtectionClass".into(), plist::Value::Integer(3u64.into()));
        empty_mb.insert("Size".into(), plist::Value::Integer(0u64.into()));
        empty_mb.insert("Digest".into(), plist::Value::Data(sha1_bytes(b"")));
        empty_mb.insert(
            "EncryptionKey".into(),
            plist::Value::Uid(plist::Uid::new(0)),
        );
        let mut empty_root = plist::Dictionary::new();
        empty_root.insert(
            "$objects".into(),
            plist::Value::Array(vec![
                plist::Value::String("$null".into()),
                plist::Value::Dictionary(empty_mb),
            ]),
        );
        let mut empty_blob = Vec::new();
        plist::to_writer_binary(&mut empty_blob, &plist::Value::Dictionary(empty_root)).unwrap();

        assert_eq!(
            opened
                .read_by_file_id(cipher_len_fid, Some(&cipher_sz_blob))
                .unwrap(),
            plain_payload
        );
        assert!(
            opened
                .read_by_file_id(empty_fid, Some(&empty_blob))
                .unwrap()
                .is_empty()
        );
        let conn_extra = Connection::open(&opened.manifest_path).unwrap();
        conn_extra
            .execute(
                "INSERT INTO Files(fileID, domain, relativePath, flags, file) VALUES(?1, 'HomeDomain', 'Library/SMS/cipher-len.db', 1, ?2)",
                rusqlite::params![cipher_len_fid, &cipher_sz_blob],
            )
            .unwrap();
        conn_extra
            .execute(
                "INSERT INTO Files(fileID, domain, relativePath, flags, file) VALUES(?1, 'HomeDomain', 'Library/SMS/empty.flag', 1, ?2)",
                rusqlite::params![empty_fid, &empty_blob],
            )
            .unwrap();
        drop(conn_extra);
        let extra_res = opened.verify("snap-enc").unwrap();
        assert!(extra_res.ok);
        assert_eq!(extra_res.checked_files, 3);
        assert_eq!(extra_res.digest_verified_files, 3);
        assert_eq!(extra_res.corrupted_files, 0);
        // Clean up extra rows so subsequent assertions on single-file verify remain exact.
        let conn_clean = Connection::open(&opened.manifest_path).unwrap();
        conn_clean
            .execute(
                "DELETE FROM Files WHERE fileID IN (?1, ?2)",
                rusqlite::params![cipher_len_fid, empty_fid],
            )
            .unwrap();
        drop(conn_clean);

        let mut tampered = cipher_payload.clone();
        tampered[0] ^= 0xFF;
        fs::write(&disk_file, &tampered).unwrap();
        let bad_res = opened.verify("snap-enc").unwrap();
        assert!(!bad_res.ok);
        assert_eq!(bad_res.corrupted_files, 1);

        fs::write(&disk_file, &cipher_payload).unwrap();
        let mut bad_key_blob = enc_key_blob.clone();
        bad_key_blob[10] ^= 0xFF;
        let conn2 = Connection::open(&opened.manifest_path).unwrap();
        conn2
            .execute(
                "UPDATE Files SET file = ?1 WHERE fileID = ?2",
                rusqlite::params![make_mbfile_blob(&bad_key_blob), file_id],
            )
            .unwrap();
        drop(conn2);
        let bad_key_res = opened.verify("snap-enc").unwrap();
        assert!(!bad_key_res.ok);
        assert_eq!(bad_key_res.corrupted_files, 1);

        // Corrupted manifest entry with overflowing `Size` (e.g. `u64::MAX`) MUST NOT panic or
        // wrap around: it must be counted as corrupted while verifying remaining files normally!
        assert_eq!(expected_encrypted_disk_size(u64::MAX), None);
        assert_eq!(expected_encrypted_disk_size(u64::MAX - 15), None);
        assert_eq!(expected_encrypted_disk_size(16), Some(32));
        let mut overflow_key_dict = plist::Dictionary::new();
        overflow_key_dict.insert("NS.data".into(), plist::Value::Data(enc_key_blob.clone()));
        let mut overflow_mb = plist::Dictionary::new();
        overflow_mb.insert("ProtectionClass".into(), plist::Value::Integer(3u64.into()));
        overflow_mb.insert("Size".into(), plist::Value::Integer(u64::MAX.into()));
        overflow_mb.insert("Digest".into(), plist::Value::Data(cipher_sha1.clone()));
        overflow_mb.insert(
            "EncryptionKey".into(),
            plist::Value::Uid(plist::Uid::new(1)),
        );
        let mut overflow_root = plist::Dictionary::new();
        overflow_root.insert(
            "$objects".into(),
            plist::Value::Array(vec![
                plist::Value::Dictionary(overflow_mb),
                plist::Value::Dictionary(overflow_key_dict),
            ]),
        );
        let mut overflow_blob = Vec::new();
        plist::to_writer_binary(&mut overflow_blob, &plist::Value::Dictionary(overflow_root))
            .unwrap();
        let valid_fid = "ef99999999999999999999999999999999999999";
        fs::write(backup_dir.join("ef").join(valid_fid), &cipher_payload).unwrap();
        let conn3 = Connection::open(&opened.manifest_path).unwrap();
        conn3
            .execute(
                "UPDATE Files SET file = ?1 WHERE fileID = ?2",
                rusqlite::params![overflow_blob, file_id],
            )
            .unwrap();
        conn3
            .execute(
                "INSERT INTO Files(fileID, domain, relativePath, flags, file) VALUES(?1, 'HomeDomain', 'Library/SMS/ok.db', 1, ?2)",
                rusqlite::params![valid_fid, make_mbfile_blob(&enc_key_blob)],
            )
            .unwrap();
        drop(conn3);
        let overflow_res = opened.verify("snap-enc").unwrap();
        assert!(!overflow_res.ok);
        assert_eq!(overflow_res.level, IphoneBackupVerifyLevel::Failed);
        assert_eq!(overflow_res.checked_files, 2);
        assert_eq!(overflow_res.corrupted_files, 1);
        assert_eq!(overflow_res.digest_verified_files, 1);
    }
}
