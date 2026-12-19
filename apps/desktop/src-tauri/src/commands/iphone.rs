// SPDX-License-Identifier: GPL-3.0-only
//! Async Tauri IPC commands for OpenNavo iPhone Manager.

use crate::{AppError, iphone::*};
use std::sync::Arc;
use tauri::State;

#[tauri::command]
#[specta::specta]
pub async fn iphone_devices(
    state: State<'_, Arc<Service>>,
) -> Result<Vec<IphoneDeviceSummary>, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.list_devices()).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_overview(
    state: State<'_, Arc<Service>>,
    udid: String,
) -> Result<IphoneOverview, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.overview(&udid)).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_battery_record(
    state: State<'_, Arc<Service>>,
    udid: String,
    reading: IphoneBatteryHealth,
) -> Result<IphoneBatteryPoint, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.record_battery_reading(&udid, &reading)).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_wifi_sync_set(
    state: State<'_, Arc<Service>>,
    udid: String,
    enabled: bool,
) -> Result<bool, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.set_wifi_sync(&udid, enabled)).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_cleanup_scan(
    state: State<'_, Arc<Service>>,
    udid: String,
    deep: bool,
) -> Result<IphoneCleanupPlan, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.cleanup_scan(&udid, deep)).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_cleanup_execute(
    state: State<'_, Arc<Service>>,
    udid: String,
    category_ids: Vec<String>,
) -> Result<IphoneCleanupResult, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.execute_cleanup(&udid, &category_ids)).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_backup_repos(
    state: State<'_, Arc<Service>>,
) -> Result<Vec<IphoneBackupRepo>, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.list_backup_repos()).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_backup_snapshots(
    state: State<'_, Arc<Service>>,
) -> Result<Vec<IphoneBackupSnapshot>, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.list_backup_snapshots()).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_backup_start(
    state: State<'_, Arc<Service>>,
    udid: String,
    full: bool,
    encrypted: bool,
) -> Result<String, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.start_backup(&udid, full, encrypted)).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_backup_verify(
    state: State<'_, Arc<Service>>,
    snapshot_id: String,
    backup_path: String,
    passcode: Option<String>,
) -> Result<IphoneBackupVerifyResult, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.backup_verify(&snapshot_id, &backup_path, passcode.as_deref()))
        .await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_backup_domains(
    state: State<'_, Arc<Service>>,
    backup_path: String,
    passcode: Option<String>,
    query: Option<String>,
) -> Result<Vec<IphoneBackupDomainEntry>, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || {
        service.backup_explore_domains(&backup_path, passcode.as_deref(), query.as_deref())
    })
    .await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_backup_files(
    state: State<'_, Arc<Service>>,
    backup_path: String,
    passcode: Option<String>,
    domain: String,
    query: Option<String>,
    limit: u32,
) -> Result<Vec<IphoneBackupFileEntry>, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || {
        service.backup_explore_files(
            &backup_path,
            passcode.as_deref(),
            &domain,
            query.as_deref(),
            limit,
        )
    })
    .await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_backup_extract(
    state: State<'_, Arc<Service>>,
    backup_path: String,
    passcode: Option<String>,
    domain: String,
    relative_prefix: Option<String>,
    dest_dir: String,
) -> Result<u64, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || {
        let (count, _) = service.backup_extract_domain(
            &backup_path,
            passcode.as_deref(),
            &domain,
            relative_prefix.as_deref(),
            &dest_dir,
        )?;
        Ok(count)
    })
    .await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_photos_list(
    state: State<'_, Arc<Service>>,
    udid: String,
) -> Result<IphonePhotoArchiveSummary, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.list_photos(&udid)).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_photos_export(
    state: State<'_, Arc<Service>>,
    udid: String,
    photo_ids: Vec<String>,
    mode: IphonePhotoExportMode,
    dest_dir: Option<String>,
) -> Result<IphonePhotoExportResult, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.export_photos(&udid, &photo_ids, mode, dest_dir.as_deref()))
        .await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_photo_thumbnails(
    state: State<'_, Arc<Service>>,
    udid: String,
    items: Vec<IphonePhotoThumbRequest>,
) -> Result<std::collections::BTreeMap<String, String>, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.photo_thumbnails(&udid, &items)).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_photo_preview(
    state: State<'_, Arc<Service>>,
    udid: String,
    item: IphonePhotoThumbRequest,
) -> Result<IphonePhotoPreviewResult, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.photo_preview(&udid, &item)).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_messages_overview(
    state: State<'_, Arc<Service>>,
    snapshot_id: String,
    backup_path: String,
    snapshot_at: i64,
    passcode: Option<String>,
) -> Result<IphoneMessagesOverview, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || {
        service.messages_overview(&snapshot_id, &backup_path, snapshot_at, passcode.as_deref())
    })
    .await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_messages_thread(
    state: State<'_, Arc<Service>>,
    backup_path: String,
    passcode: Option<String>,
    source: IphoneMessageSource,
    thread_id: String,
) -> Result<Vec<IphoneMessageItem>, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || {
        service.messages_thread(&backup_path, passcode.as_deref(), source, &thread_id)
    })
    .await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_messages_export(
    state: State<'_, Arc<Service>>,
    request: IphoneMessageExportRequest,
) -> Result<IphoneMessageExportResult, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || {
        service.messages_export(
            &request.backup_path,
            request.passcode.as_deref(),
            request.source,
            &request.thread_id,
            &request.title,
            &request.device_name,
            request.backup_at,
            request.format,
            &request.output_path,
            request.include_source_header,
        )
    })
    .await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_apps_list(
    state: State<'_, Arc<Service>>,
    udid: String,
) -> Result<Vec<IphoneAppItem>, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.list_apps(&udid)).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_app_uninstall(
    state: State<'_, Arc<Service>>,
    udid: String,
    bundle_id: String,
) -> Result<(), AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.uninstall_app(&udid, &bundle_id)).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_sandbox_list(
    state: State<'_, Arc<Service>>,
    udid: String,
    bundle_id: String,
    relative_dir: String,
) -> Result<Vec<IphoneSandboxFile>, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.list_sandbox_files(&udid, &bundle_id, &relative_dir)).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_ipa_preflight(
    state: State<'_, Arc<Service>>,
    ipa_path: String,
    udid: Option<String>,
) -> Result<IphoneIpaPreflight, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.preflight_ipa(&ipa_path, udid.as_deref())).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_ringtone_build(
    state: State<'_, Arc<Service>>,
    source_path: String,
    name: String,
    duration_secs: Option<f64>,
) -> Result<IphoneRingtoneBuildResult, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.build_ringtone(&source_path, &name, duration_secs)).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_port_forwards(
    state: State<'_, Arc<Service>>,
    udid: String,
) -> Result<Vec<IphonePortForward>, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.list_port_forwards(&udid)).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_port_forward_add(
    state: State<'_, Arc<Service>>,
    udid: String,
    label: String,
    local_port: u16,
    device_port: u16,
) -> Result<IphonePortForward, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.add_port_forward(&udid, &label, local_port, device_port)).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_port_forward_remove(
    state: State<'_, Arc<Service>>,
    id: String,
) -> Result<(), AppError> {
    let service = state.inner().clone();
    crate::blocking(move || service.remove_port_forward(&id)).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_syslog_list(
    state: State<'_, Arc<Service>>,
) -> Result<Vec<IphoneSyslogEntry>, AppError> {
    let service = state.inner().clone();
    crate::blocking(move || Ok(service.syslog_entries())).await
}

#[tauri::command]
#[specta::specta]
pub async fn iphone_syslog_clear(state: State<'_, Arc<Service>>) -> Result<(), AppError> {
    let service = state.inner().clone();
    crate::blocking(move || {
        service.syslog_clear();
        Ok(())
    })
    .await
}
