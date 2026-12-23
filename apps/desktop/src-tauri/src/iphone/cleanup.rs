// SPDX-License-Identifier: GPL-3.0-only
//! Honest non-jailbreak iPhone cleanup planner and executor.
//! Enforces OpenNavo's audited safety invariants:
//! 1. Personal files (sandbox documents, photos) are NEVER checked by default.
//! 2. Photos are archive-only (never deleted from Mac USB); original delete checklists are written
//!    only after full asset-group verification in KeepOriginals mode.
//! 3. Bloated App Store apps are read-only guidance (never uninstalled behind the user's back).
//! 4. Sandbox deletions stay unavailable until a verified copy+verify+delete transfer helper exists.

use crate::{AppError, iphone::types::*};
use std::{fs, path::Path};

/// Curated in-app cache clear hints for popular apps whose private `Library/Caches` cannot be
/// accessed on non-jailbroken iOS (`get-task-allow = false`).
pub fn in_app_cache_hint(bundle_id: &str) -> Option<&'static str> {
    match bundle_id {
        "com.tencent.xin" => Some("WeChat > Me > Settings > General > Storage > Cache"),
        "com.xingin.discover" => Some("Xiaohongshu > Me > Settings > General > Clear Cache"),
        "tv.danmaku.bilianime" => Some("Bilibili > Mine > Offline Cache / Settings > Clear Cache"),
        "com.ss.iphone.ugc.Aweme" => Some("Douyin > Me > Menu > Settings > Clear Cache"),
        "ph.telegra.Telegraph" => Some("Telegram > Settings > Data and Storage > Storage Usage"),
        "com.spotify.client" => Some("Spotify > Settings > Storage > Clear Cache"),
        "com.burbn.instagram" => Some("Instagram > Profile > Settings > Storage / Offload"),
        _ => None,
    }
}

/// Assemble a strictly categorized, read-only cleanup plan respecting every safety boundary.
#[allow(clippy::too_many_arguments)]
pub fn build_cleanup_plan(
    udid: &str,
    icloud_photos_enabled: Option<bool>,
    system_data_bytes: Option<u64>,
    recovery_dir: &str,
    crash_items: Vec<IphoneCleanupItem>,
    logs_unavailable_reason: Option<String>,
    sandbox_items: Vec<IphoneCleanupItem>,
    sandbox_unavailable_reason: Option<String>,
    media_items: Vec<IphoneCleanupItem>,
    media_unavailable_reason: Option<String>,
    apps: &[IphoneAppItem],
) -> IphoneCleanupPlan {
    let logs_bytes: u64 = crash_items.iter().map(|i| i.size_bytes).sum();
    let sandbox_bytes: u64 = sandbox_items.iter().map(|i| i.size_bytes).sum();
    let media_bytes: u64 = if media_unavailable_reason.is_none() {
        media_items.iter().map(|i| i.size_bytes).sum()
    } else {
        0
    };

    let bloated_items: Vec<IphoneCleanupItem> = apps
        .iter()
        .filter(|app| {
            !app.file_sharing
                && app.data_bytes >= 1_000_000_000
                && app.data_bytes > app.binary_bytes.saturating_mul(4)
        })
        .map(|app| IphoneCleanupItem {
            id: format!("guide:{}", app.bundle_id),
            name: app.name.clone(),
            path: app.bundle_id.clone(),
            size_bytes: app.data_bytes,
            hint: app
                .in_app_cache_hint
                .clone()
                .or_else(|| in_app_cache_hint(&app.bundle_id).map(str::to_owned)),
        })
        .collect();
    let in_app_bytes: u64 = bloated_items.iter().map(|i| i.size_bytes).sum();

    // Only categories that can actually release bytes on device count toward direct_reclaimable_bytes.
    let direct_reclaimable_bytes = if sandbox_unavailable_reason.is_none() {
        sandbox_bytes
    } else {
        0
    };

    let categories = vec![
        IphoneCleanupCategory {
            id: "logs".into(),
            risk: IphoneCleanupRisk::SafeDirect,
            // Copies/archives diagnostic logs to Mac over native `crashreportcopymobile` AFC (or
            // `idevicecrashreport -k` fallback) without claiming device space freed.
            kind: IphoneCleanupKind::Archive,
            mechanism:
                "crashreportcopymobile AFC -> copy & archive .ips logs to Mac recovery folder"
                    .into(),
            size_bytes: logs_bytes,
            // ONLY diagnostic logs are checked by default, and only when available & non-empty!
            default_checked: logs_unavailable_reason.is_none() && logs_bytes > 0,
            unavailable_reason: logs_unavailable_reason,
            items: crash_items,
        },
        IphoneCleanupCategory {
            id: "sandbox".into(),
            risk: IphoneCleanupRisk::Undoable,
            kind: IphoneCleanupKind::Release,
            mechanism: format!("house_arrest VendDocuments -> copy to {recovery_dir} first"),
            size_bytes: if sandbox_unavailable_reason.is_none() {
                sandbox_bytes
            } else {
                0
            },
            // Personal files are NEVER checked by default.
            default_checked: false,
            unavailable_reason: sandbox_unavailable_reason,
            items: sandbox_items,
        },
        IphoneCleanupCategory {
            id: "media".into(),
            risk: IphoneCleanupRisk::ArchiveOnly,
            kind: IphoneCleanupKind::Archive,
            mechanism: if icloud_photos_enabled != Some(false) {
                "afc pull -> SHA-256 verify -> phone delete checklist (archive-only)".into()
            } else {
                "afc pull -> SHA-256 verify -> archive checklist".into()
            },
            size_bytes: media_bytes,
            // Personal photos/videos are NEVER checked by default.
            default_checked: false,
            unavailable_reason: media_unavailable_reason,
            items: media_items,
        },
        IphoneCleanupCategory {
            id: "bloated".into(),
            risk: IphoneCleanupRisk::InAppGuide,
            kind: IphoneCleanupKind::Guide,
            mechanism: "installation_proxy StaticDiskUsage / DynamicDiskUsage (read-only)".into(),
            size_bytes: in_app_bytes,
            default_checked: false,
            unavailable_reason: None,
            items: bloated_items,
        },
    ];

    let total_space_bytes = direct_reclaimable_bytes
        .saturating_add(logs_bytes)
        .saturating_add(media_bytes)
        .saturating_add(in_app_bytes);

    IphoneCleanupPlan {
        scanned_at: chrono::Utc::now().timestamp(),
        udid: udid.to_owned(),
        icloud_photos_enabled,
        total_space_bytes,
        direct_reclaimable_bytes,
        phone_delete_bytes: media_bytes,
        in_app_bytes,
        system_data_bytes,
        recovery_dir: recovery_dir.to_owned(),
        categories,
    }
}

/// Individual verified media file recorded in a phone-side deletion checklist (each primary image
/// and every Live Photo `.MOV` / `.AAE` companion carries its own device path, archived path, size,
/// and SHA-256 so duplicate filenames across DCIM buckets remain unambiguous and no primary hash is
/// ever misrepresented as a whole-group hash).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedChecklistMember {
    pub remote_path: String,
    pub dest_path: String,
    pub size_bytes: u64,
    pub sha256: String,
}

/// Write a clear phone-side deletion checklist after archiving & verifying full original asset groups
/// (including any Live Photo `.MOV` / `.AAE` companions). Never asserts unprobed iCloud status.
pub fn write_delete_checklist(
    dest_dir: &Path,
    members: &[VerifiedChecklistMember],
    icloud_photos_enabled: Option<bool>,
) -> Result<String, AppError> {
    let canon_dir = crate::iphone::backup::ensure_dir_chain_no_symlink(
        dest_dir,
        "checklist_symlink_blocked",
        "checklist_dest_not_dir",
    )?;
    let icloud_note = match icloud_photos_enabled {
        Some(true) => {
            "iCloud Photos was detected as enabled on this iPhone: delete items inside the Photos app on your iPhone if you want to free space (note: this also removes them from iCloud)."
        }
        Some(false) => {
            "Review the verified files below and delete them inside the Photos app on your iPhone when you are ready to free space."
        }
        None => {
            "iCloud Photos status was not probed for this session. Review the verified files below before deleting them inside the Photos app on your iPhone (if iCloud Photos is enabled, deleting them also removes them from iCloud)."
        }
    };
    let mut md = format!(
        "# OpenNavo Verified Photo/Video Archive Checklist\n\n\
         All original files listed below (including paired Live Photo MOV and AAE sidecars where present) were copied to this Mac/external volume, verified individually against their source SHA-256 digests, and atomically indexed.\n\
         {icloud_note}\n\n\
         | Device Path | Archived Path | Size (bytes) | SHA-256 |\n\
         | --- | --- | ---: | --- |\n",
    );
    for m in members {
        let remote = m.remote_path.replace('|', "\\|");
        let dest = m.dest_path.replace('|', "\\|");
        md.push_str(&format!(
            "| `{remote}` | `{dest}` | {} | `{}` |\n",
            m.size_bytes, m.sha256
        ));
    }
    let stamp = chrono::Utc::now().format("%Y%m%d-%H%M%S");
    let suffix = &uuid::Uuid::new_v4().simple().to_string()[..8];
    let checklist_path = canon_dir.join(format!(
        "opennavo-archived-delete-checklist-{stamp}-{suffix}.md"
    ));
    let mut opts = fs::OpenOptions::new();
    opts.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    use std::io::Write;
    let mut file = opts.open(&checklist_path)?;
    file.write_all(md.as_bytes())?;
    file.sync_all()?;
    Ok(checklist_path.display().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn personal_files_and_guides_are_never_checked_by_default() {
        let plan = build_cleanup_plan(
            "00008140-TEST",
            Some(true),
            Some(38_400_000_000),
            "/Volumes/Samsung_T7/OpenNavo-Recovery",
            vec![IphoneCleanupItem {
                id: "log1".into(),
                name: "DiagnosticReports".into(),
                path: "/DiagnosticReports".into(),
                size_bytes: 210_000_000,
                hint: None,
            }],
            None,
            vec![IphoneCleanupItem {
                id: "sb1".into(),
                name: "Severance.mkv".into(),
                path: "com.firecore.infuse/Documents/Severance.mkv".into(),
                size_bytes: 7_800_000_000,
                hint: None,
            }],
            None,
            vec![IphoneCleanupItem {
                id: "vid1".into(),
                name: "4K_Video.MOV".into(),
                path: "/DCIM/104APPLE/IMG_4910.MOV".into(),
                size_bytes: 12_600_000_000,
                hint: None,
            }],
            None,
            &[IphoneAppItem {
                bundle_id: "com.xingin.discover".into(),
                name: "Xiaohongshu".into(),
                version: "8.50".into(),
                binary_bytes: 340_000_000,
                data_bytes: 11_400_000_000,
                file_sharing: false,
                in_app_cache_hint: None,
                icon_path: None,
            }],
        );

        let logs = plan.categories.iter().find(|c| c.id == "logs").unwrap();
        let sandbox = plan.categories.iter().find(|c| c.id == "sandbox").unwrap();
        let media = plan.categories.iter().find(|c| c.id == "media").unwrap();
        let bloated = plan.categories.iter().find(|c| c.id == "bloated").unwrap();

        assert!(logs.default_checked);
        assert_eq!(logs.kind, IphoneCleanupKind::Archive);
        assert!(!sandbox.default_checked);
        assert!(!media.default_checked);
        assert!(!bloated.default_checked);
        assert_eq!(bloated.kind, IphoneCleanupKind::Guide);
        assert_eq!(media.kind, IphoneCleanupKind::Archive);
        // Direct reclaimable MUST exclude copy-only logs, phone-delete media, and in-app guide bytes!
        assert_eq!(plan.direct_reclaimable_bytes, 7_800_000_000);
        assert_eq!(plan.phone_delete_bytes, 12_600_000_000);
        assert_eq!(plan.in_app_bytes, 11_400_000_000);

        // When sandbox execution is unavailable, it MUST NOT claim reclaimable bytes!
        let unavailable_plan = build_cleanup_plan(
            "00008140-TEST",
            None,
            None,
            "/tmp/recovery",
            Vec::new(),
            Some("crash_logs_not_scanned".into()),
            vec![IphoneCleanupItem {
                id: "sb1".into(),
                name: "Movie.mkv".into(),
                path: "com.firecore.infuse/Documents/Movie.mkv".into(),
                size_bytes: 5_000_000_000,
                hint: None,
            }],
            Some("sandbox_cleanup_requires_file_sharing_helper".into()),
            Vec::new(),
            Some("media_not_scanned".into()),
            &[],
        );
        let unavail_sandbox = unavailable_plan
            .categories
            .iter()
            .find(|c| c.id == "sandbox")
            .unwrap();
        let unavail_media = unavailable_plan
            .categories
            .iter()
            .find(|c| c.id == "media")
            .unwrap();
        assert_eq!(unavailable_plan.direct_reclaimable_bytes, 0);
        assert!(!unavail_sandbox.default_checked);
        assert_eq!(
            unavail_sandbox.unavailable_reason.as_deref(),
            Some("sandbox_cleanup_requires_file_sharing_helper")
        );
        assert_eq!(
            unavail_media.unavailable_reason.as_deref(),
            Some("media_not_scanned")
        );
    }

    #[test]
    fn checklist_avoids_claiming_unprobed_icloud_status() {
        let tmp = tempfile::tempdir().unwrap();
        let path = write_delete_checklist(
            tmp.path(),
            &[VerifiedChecklistMember {
                remote_path: "/DCIM/100APPLE/IMG_0001.HEIC".into(),
                dest_path: "2025/2025-12/IMG_0001.HEIC".into(),
                size_bytes: 1024,
                sha256: "abcd".into(),
            }],
            None,
        )
        .unwrap();
        let body = fs::read_to_string(&path).unwrap();
        assert!(body.contains("iCloud Photos status was not probed"));
        assert!(body.contains("/DCIM/100APPLE/IMG_0001.HEIC"));
        assert!(body.contains("2025/2025-12/IMG_0001.HEIC"));
        assert!(!body.contains("Because iCloud Photos is enabled"));

        // Unmounted external volume must be rejected cleanly.
        let unmounted_err = write_delete_checklist(
            Path::new("/Volumes/OpenNavo_NonExistent_SSD_9999/Photos"),
            &[],
            None,
        )
        .unwrap_err();
        assert_eq!(unmounted_err.code, "E_IPHONE_VOLUME_UNMOUNTED");

        // Symlink destination directory must be blocked without following or creating subdirs inside it.
        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            let escape = tmp.path().join("escape-dir");
            fs::create_dir_all(&escape).unwrap();
            let sym_dest = tmp.path().join("sym-dest");
            symlink(&escape, &sym_dest).unwrap();
            let sym_err = write_delete_checklist(&sym_dest.join("nested"), &[], None).unwrap_err();
            assert_eq!(sym_err.code, "E_INVALID_ARG");
            assert_eq!(sym_err.message, "checklist_symlink_blocked");
            assert!(!escape.join("nested").exists());
        }
    }
}
