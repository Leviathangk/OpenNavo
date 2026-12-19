// SPDX-License-Identifier: GPL-3.0-only
//! Shared IPC models for the iPhone Manager module.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// Error codes emitted by the iPhone Manager module, aligned with `AppError.code`.
#[derive(Debug, Clone, Copy, Serialize, Deserialize, specta::Type, PartialEq, Eq)]
pub enum IphoneErrorCode {
    #[serde(rename = "E_IPHONE_VOLUME_UNMOUNTED")]
    ExternalVolumeUnmounted,
    #[serde(rename = "E_IPHONE_BACKUP_PASSWORD")]
    BackupPassword,
    #[serde(rename = "E_IPHONE_PROTOCOL")]
    ProtocolError,
    #[serde(rename = "E_FULL_DISK_ACCESS")]
    FullDiskAccessRequired,
    #[serde(rename = "E_UNSUPPORTED")]
    Unsupported,
    #[serde(rename = "E_TIMEOUT")]
    Timeout,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, specta::Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IphoneConnectionKind {
    Usb,
    Wifi,
    OfflineBackup,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, specta::Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IphoneDeviceState {
    Connected,
    NeedsTrust,
    PasscodeLocked,
    Disconnected,
    OfflineBackup,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, specta::Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IphoneUsbSpeed {
    Usb2,
    Usb2Slow,
    Usb3Fast,
    Wifi,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneDeviceSummary {
    pub udid: String,
    pub name: String,
    pub product_type: String,
    pub model_name: String,
    pub chip: String,
    pub ios_version: String,
    pub build_version: String,
    pub capacity_bytes: Option<u64>,
    pub available_bytes: Option<u64>,
    pub system_data_bytes: Option<u64>,
    pub connection: IphoneConnectionKind,
    pub usb_speed: IphoneUsbSpeed,
    pub usb_speed_mbps: Option<u32>,
    pub supports_usb3: bool,
    pub state: IphoneDeviceState,
    pub battery_percent: Option<u8>,
    pub is_charging: Option<bool>,
    pub wifi_sync_enabled: Option<bool>,
    pub icloud_photos_enabled: Option<bool>,
    pub last_backup_at: Option<i64>,
    pub direct_reclaimable_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneBatteryHealth {
    pub cycle_count: u32,
    pub nominal_mah: u32,
    pub design_mah: u32,
    pub health_percent: f64,
    pub current_percent: u8,
    pub is_charging: bool,
    pub temperature_c: Option<f64>,
    pub power_watts: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneBatteryPoint {
    pub recorded_at: i64,
    pub cycle_count: u32,
    pub nominal_mah: u32,
    pub design_mah: u32,
    pub health_percent: f64,
    pub current_percent: u8,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneStorageSegment {
    pub key: String,
    pub bytes: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, specta::Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IphonePostureState {
    Ok,
    Warn,
    Info,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphonePostureItem {
    pub id: String,
    pub state: IphonePostureState,
    pub count: u32,
    pub backup_at: Option<i64>,
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneOverview {
    pub device: IphoneDeviceSummary,
    pub battery: Option<IphoneBatteryHealth>,
    pub battery_history: Vec<IphoneBatteryPoint>,
    pub storage: Vec<IphoneStorageSegment>,
    pub posture: Vec<IphonePostureItem>,
    pub backup_repo_path: String,
    pub backup_repo_online: bool,
    pub backup_repo_free_bytes: u64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, specta::Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IphoneCleanupKind {
    Release,
    Archive,
    Guide,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, specta::Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IphoneCleanupRisk {
    SafeDirect,
    Undoable,
    ArchiveOnly,
    InAppGuide,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneCleanupItem {
    pub id: String,
    pub name: String,
    pub path: String,
    pub size_bytes: u64,
    pub hint: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneCleanupCategory {
    pub id: String,
    pub risk: IphoneCleanupRisk,
    pub kind: IphoneCleanupKind,
    pub mechanism: String,
    pub size_bytes: u64,
    pub default_checked: bool,
    pub unavailable_reason: Option<String>,
    pub items: Vec<IphoneCleanupItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneCleanupPlan {
    pub scanned_at: i64,
    pub udid: String,
    pub icloud_photos_enabled: Option<bool>,
    pub total_space_bytes: u64,
    pub direct_reclaimable_bytes: u64,
    pub phone_delete_bytes: u64,
    pub in_app_bytes: u64,
    pub system_data_bytes: Option<u64>,
    pub recovery_dir: String,
    pub categories: Vec<IphoneCleanupCategory>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneCleanupResult {
    pub released_bytes: u64,
    pub archived_bytes: u64,
    pub recovery_path: Option<String>,
    pub archive_path: Option<String>,
    pub delete_checklist_path: Option<String>,
    pub cleared_ids: Vec<String>,
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneBackupRepo {
    pub id: String,
    pub label: String,
    pub path: String,
    pub is_default: bool,
    pub online: bool,
    pub free_bytes: u64,
    pub total_bytes: u64,
    pub is_finder_default: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, specta::Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IphoneBackupSource {
    Opennavo,
    Finder,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneBackupSnapshot {
    pub id: String,
    pub udid: String,
    pub device_name: String,
    pub ios_version: String,
    pub created_at: i64,
    pub size_bytes: u64,
    pub encrypted: bool,
    pub locked: bool,
    pub source: IphoneBackupSource,
    pub repo_path: String,
    pub backup_path: String,
    pub file_count: u64,
    pub verified_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneBackupDomainEntry {
    pub domain: String,
    pub kind: String,
    pub item_count: u64,
    pub size_bytes: u64,
    pub sample_paths: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneBackupFileEntry {
    pub file_id: String,
    pub domain: String,
    pub relative_path: String,
    pub size_bytes: u64,
    pub modified_at: Option<i64>,
    pub is_dir: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, specta::Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IphoneBackupVerifyLevel {
    /// Every file in Manifest.db matched its recorded SHA-1 digest on disk (and file key unwrapped if encrypted).
    DigestVerified,
    /// No corruption/missing files detected, but one or more files lacked a manifest digest (size/readability only).
    PartialUnverifiable,
    /// Missing files, digest/size/key mismatch, unfinished Status.plist, or empty manifest.
    Failed,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneBackupVerifyResult {
    pub snapshot_id: String,
    pub checked_files: u64,
    pub digest_verified_files: u64,
    pub size_only_files: u64,
    pub unverifiable_files: u64,
    pub missing_files: u64,
    pub corrupted_files: u64,
    pub level: IphoneBackupVerifyLevel,
    pub ok: bool,
    pub verified_at: i64,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, specta::Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IphonePhotoKind {
    Photo,
    LivePhoto,
    Video,
    ProRaw,
    Screenshot,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphonePhotoItem {
    pub id: String,
    pub remote_path: String,
    pub filename: String,
    pub kind: IphonePhotoKind,
    pub size_bytes: u64,
    pub captured_at: i64,
    pub archived: bool,
    pub icloud_only: bool,
    pub has_edit_pair: bool,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphonePhotoThumbRequest {
    pub remote_path: String,
    pub filename: String,
    pub kind: IphonePhotoKind,
    pub size_bytes: u64,
    pub captured_at: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphonePhotoPreviewResult {
    /// `"image"` or `"video"`
    pub media_kind: String,
    pub local_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphonePhotoArchiveSummary {
    pub dest_dir: String,
    pub total_count: u64,
    pub unarchived_count: u64,
    pub unarchived_bytes: u64,
    pub icloud_only_count: u64,
    pub video_count: u64,
    pub live_count: u64,
    pub icloud_photos_enabled: Option<bool>,
    pub items: Vec<IphonePhotoItem>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, specta::Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IphonePhotoExportMode {
    KeepOriginals,
    ConvertJpg,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphonePhotoExportResult {
    pub exported_count: u64,
    pub skipped_existing: u64,
    pub skipped_icloud_only: u64,
    pub failed_count: u64,
    pub exported_bytes: u64,
    pub dest_dir: String,
    pub checklist_path: Option<String>,
    pub failed_files: Vec<String>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, specta::Type, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum IphoneMessageSource {
    Imessage,
    Whatsapp,
    Calls,
    Voicemail,
    Notes,
    Contacts,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneMessageThread {
    pub id: String,
    pub source: IphoneMessageSource,
    pub title: String,
    pub handle: String,
    pub snippet: String,
    pub last_at: i64,
    pub message_count: u64,
    pub attachment_count: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneMessageItem {
    pub id: String,
    pub from_me: bool,
    pub sender: String,
    pub text: String,
    pub sent_at: i64,
    pub is_read: bool,
    pub attachment_name: Option<String>,
    pub attachment_size: Option<u64>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, specta::Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IphoneCallDirection {
    Incoming,
    Outgoing,
    Missed,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneCallRecord {
    pub id: String,
    pub contact: String,
    pub address: String,
    pub direction: IphoneCallDirection,
    pub started_at: i64,
    pub duration_secs: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneVoicemailItem {
    pub id: String,
    pub sender: String,
    pub recorded_at: i64,
    pub duration_secs: u64,
    pub filename: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneNoteItem {
    pub id: String,
    pub title: String,
    pub snippet: String,
    pub updated_at: i64,
    pub folder: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneMessagesOverview {
    pub snapshot_id: String,
    pub snapshot_at: i64,
    pub encrypted: bool,
    pub counts: BTreeMap<String, u64>,
    /// Per-source read/decrypt/parse errors (`imessage`, `whatsapp`, `calls`, `voicemail`, `notes`)
    /// so unreadable or missing-WAL sources are clearly distinguished from empty sources.
    pub source_errors: BTreeMap<String, String>,
    pub threads: Vec<IphoneMessageThread>,
    pub calls: Vec<IphoneCallRecord>,
    pub voicemails: Vec<IphoneVoicemailItem>,
    pub notes: Vec<IphoneNoteItem>,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, specta::Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IphoneMessageExportFormat {
    Csv,
    Html,
    Pdf,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneMessageExportRequest {
    pub backup_path: String,
    pub passcode: Option<String>,
    pub source: IphoneMessageSource,
    pub thread_id: String,
    pub title: String,
    pub device_name: String,
    pub backup_at: i64,
    pub format: IphoneMessageExportFormat,
    pub output_path: String,
    pub include_source_header: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneMessageExportResult {
    pub output_path: String,
    pub format: IphoneMessageExportFormat,
    pub record_count: u64,
    pub source_sha256: String,
    pub page_count: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneAppItem {
    pub bundle_id: String,
    pub name: String,
    pub version: String,
    pub binary_bytes: u64,
    pub data_bytes: u64,
    pub file_sharing: bool,
    pub in_app_cache_hint: Option<String>,
    #[serde(default)]
    pub icon_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneSandboxFile {
    pub name: String,
    pub relative_path: String,
    pub is_dir: bool,
    pub size_bytes: u64,
    pub modified_at: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneIpaPreflight {
    pub path: String,
    pub bundle_id: String,
    pub app_name: String,
    pub version: String,
    pub size_bytes: u64,
    pub min_ios: Option<String>,
    pub signer_name: Option<String>,
    pub udid_included: bool,
    pub expires_at: Option<i64>,
    pub valid: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneRingtoneItem {
    pub id: String,
    pub name: String,
    pub duration_secs: f64,
    pub filename: String,
    pub size_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneRingtoneBuildResult {
    pub m4r_path: String,
    pub name: String,
    pub duration_secs: f64,
    pub written_to_device: bool,
    pub fallback_reason: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphonePortForward {
    pub id: String,
    pub udid: String,
    pub label: String,
    pub local_port: u16,
    pub device_port: u16,
    pub enabled: bool,
    pub active: bool,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, specta::Type, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum IphoneLogLevel {
    Info,
    Warn,
    Error,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneSyslogEntry {
    pub timestamp: i64,
    pub process: String,
    pub level: IphoneLogLevel,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, specta::Type, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IphoneProgress {
    pub op: String,
    pub phase: String,
    pub percent: Option<u8>,
    pub detail: String,
    pub protocol_cmd: String,
    pub done: bool,
}
