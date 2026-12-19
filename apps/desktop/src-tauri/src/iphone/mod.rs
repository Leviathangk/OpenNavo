// SPDX-License-Identifier: GPL-3.0-only
//! OpenNavo iPhone Manager service: coordinates live `usbmuxd` device detection, local SQLite
//! battery history / photo archive / port forwards, encrypted backup exploration, honest non-jailbreak
//! cleanup, `.ipa` signature preflight, and an in-memory local helper/protocol diagnostics buffer.

pub mod backup;
pub mod cleanup;
pub mod crypto;
pub mod indicators;
pub mod messages;
pub mod photos;
pub mod ringtone;
pub mod types;
pub mod usbmux;

pub use types::*;

use crate::{
    AppError,
    db::Database,
    events::{CoreEvent, EventSink},
    model::Settings,
};
use rusqlite::params;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs,
    io::Read,
    net::TcpListener as StdTcpListener,
    path::{Component, Path, PathBuf},
    sync::{Arc, Mutex, RwLock},
    time::{Duration, Instant},
};

const MAX_SYSLOG_ENTRIES: usize = 500;
const MAX_BATTERY_HISTORY_PER_DEVICE: i64 = 500;
const MAX_IPA_META_BYTES: u64 = 8 * 1024 * 1024;
const MAX_FORWARD_CONCURRENT_CONNS: usize = 64;
const DEVICE_FACTS_CACHE_TTL: Duration = Duration::from_secs(10);
const MAX_PHOTO_THUMB_BATCH: usize = 24;
const MAX_USB_IMAGE_THUMB_SOURCE_BYTES: u64 = 25 * 1024 * 1024;
const MAX_USB_VIDEO_THUMB_SOURCE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_IOS_THUMB_BYTES: usize = 512 * 1024;
const PHOTO_THUMB_BATCH_BUDGET: Duration = Duration::from_secs(8);
const MAX_IMAGE_PREVIEW_BYTES: u64 = 80 * 1024 * 1024;
const MAX_VIDEO_PREVIEW_BYTES: u64 = 500 * 1024 * 1024;
const MAX_PREVIEW_CACHE_FILES: usize = 32;
const MAX_PREVIEW_CACHE_BYTES: u64 = 1024 * 1024 * 1024;
const MAX_THUMB_CACHE_FILES: usize = 2000;
const MAX_THUMB_CACHE_BYTES: u64 = 128 * 1024 * 1024;
const ORPHAN_TEMP_MAX_AGE: Duration = Duration::from_secs(15 * 60);

struct ActiveForward {
    listener: tokio::task::JoinHandle<()>,
    shutdown: tokio::sync::watch::Sender<bool>,
}

impl ActiveForward {
    fn is_running(&self) -> bool {
        !self.listener.is_finished()
    }

    fn stop(self) {
        drop(self);
    }
}

impl Drop for ActiveForward {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        self.listener.abort();
    }
}

struct BackupInFlightGuard<'a> {
    set: &'a Mutex<HashSet<String>>,
    keys: Vec<String>,
}

impl<'a> BackupInFlightGuard<'a> {
    fn acquire(set: &'a Mutex<HashSet<String>>, keys: Vec<String>) -> Result<Self, AppError> {
        let mut guard = set
            .lock()
            .map_err(|_| AppError::new("E_UNKNOWN", "backup_lock_poisoned"))?;
        if keys.iter().any(|k| guard.contains(k)) {
            return Err(AppError::new("E_CONFLICT", "backup_already_in_progress"));
        }
        for k in &keys {
            guard.insert(k.clone());
        }
        Ok(Self { set, keys })
    }
}

impl Drop for BackupInFlightGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut guard) = self.set.lock() {
            for k in &self.keys {
                guard.remove(k);
            }
        }
    }
}

pub struct Service {
    db: Database,
    settings: Arc<RwLock<Settings>>,
    data_dir: PathBuf,
    sink: EventSink,
    /// In-memory only local helper & protocol diagnostics buffer (not live iOS `syslog_relay`);
    /// cleared on request or exit, never persisted to disk.
    syslog: Mutex<VecDeque<IphoneSyslogEntry>>,
    /// Active `iproxy` TCP listeners + shutdown channels bound strictly to `127.0.0.1`.
    active_forwards: Mutex<HashMap<String, ActiveForward>>,
    /// Serializes port-forward DB mutations with listener spawn/restore/remove.
    forwards_op_lock: Mutex<()>,
    /// Tracks active backup operations per UDID & target directory to prevent concurrent clobbering.
    active_backups: Mutex<HashSet<String>>,
    /// Short-TTL per-(UDID, via_usb) cache for device probes so `list_devices` + `overview` +
    /// `cleanup_scan` reuse facts without spawning duplicate subprocess bursts, while never letting
    /// a Wi-Fi probe shadow USB-only Lockdown TLS / MCInstall probes.
    facts_cache: Mutex<HashMap<(String, bool), (Instant, ProbedDeviceFacts)>>,
}

impl Service {
    pub fn new(
        db: Database,
        settings: Arc<RwLock<Settings>>,
        data_dir: PathBuf,
        sink: EventSink,
    ) -> Arc<Self> {
        Arc::new(Self {
            db,
            settings,
            data_dir,
            sink,
            syslog: Mutex::new(VecDeque::with_capacity(MAX_SYSLOG_ENTRIES)),
            active_forwards: Mutex::new(HashMap::new()),
            forwards_op_lock: Mutex::new(()),
            active_backups: Mutex::new(HashSet::new()),
            facts_cache: Mutex::new(HashMap::new()),
        })
    }

    fn emit_progress(
        &self,
        op: &str,
        phase: &str,
        percent: Option<u8>,
        detail: impl Into<String>,
        protocol_cmd: impl Into<String>,
        done: bool,
    ) {
        (self.sink)(CoreEvent::IphoneProgress(IphoneProgress {
            op: op.to_owned(),
            phase: phase.to_owned(),
            percent,
            detail: detail.into(),
            protocol_cmd: protocol_cmd.into(),
            done,
        }));
    }

    fn push_syslog(&self, process: &str, level: IphoneLogLevel, message: impl Into<String>) {
        if let Ok(mut buf) = self.syslog.lock() {
            if buf.len() >= MAX_SYSLOG_ENTRIES {
                buf.pop_front();
            }
            buf.push_back(IphoneSyslogEntry {
                timestamp: chrono::Utc::now().timestamp(),
                process: process.to_owned(),
                level,
                message: message.into(),
            });
        }
    }

    fn home_dir() -> PathBuf {
        std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"))
    }

    fn expand_tilde(path: &str) -> PathBuf {
        if let Some(rest) = path.strip_prefix("~/") {
            Self::home_dir().join(rest)
        } else {
            PathBuf::from(path)
        }
    }

    /// Strict local-path safety validation matching `settings.rs` for all IPC path arguments:
    /// non-empty, <= 4096 chars, no control chars, absolute or `~/`, and no `..` / `.` components.
    pub fn validate_local_path(field: &str, raw: &str) -> Result<PathBuf, AppError> {
        if raw.is_empty()
            || raw.len() > 4096
            || raw.chars().any(char::is_control)
            || (!raw.starts_with("~/") && !Path::new(raw).is_absolute())
            || Path::new(raw)
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        {
            return Err(AppError::new("E_INVALID_ARG", field));
        }
        Ok(Self::expand_tilde(raw))
    }

    pub fn validate_bundle_id(bundle_id: &str) -> Result<(), AppError> {
        if bundle_id.is_empty()
            || bundle_id.len() > 256
            || !bundle_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        {
            return Err(AppError::new("E_INVALID_ARG", "invalid_bundle_id"));
        }
        Ok(())
    }

    pub fn resolved_backup_root(&self) -> PathBuf {
        self.settings
            .read()
            .ok()
            .and_then(|s| s.iphone_backup_root.clone())
            .map(|p| Self::expand_tilde(&p))
            .unwrap_or_else(|| self.data_dir.join("iphone/backups"))
    }

    pub fn resolved_photo_dir(&self) -> PathBuf {
        self.settings
            .read()
            .ok()
            .and_then(|s| s.iphone_photo_export_dir.clone())
            .map(|p| Self::expand_tilde(&p))
            .unwrap_or_else(|| Self::home_dir().join("Pictures/OpenNavo-iPhone"))
    }

    pub fn resolved_recovery_dir(&self) -> PathBuf {
        self.settings
            .read()
            .ok()
            .and_then(|s| s.iphone_recovery_dir.clone())
            .map(|p| Self::expand_tilde(&p))
            .unwrap_or_else(|| self.data_dir.join("iphone/recovery"))
    }

    /// Determine whether `udid` is currently reachable ONLY over Wi-Fi (`ConnectionType == Network`).
    /// When both USB and Wi-Fi exist for the same UDID, prefer USB (`false`).
    fn device_uses_network(&self, udid: &str) -> bool {
        let Ok(devs) = usbmux::list_usbmux_devices() else {
            return false;
        };
        let mut saw_network = false;
        for d in devs {
            if d.serial_number != udid {
                continue;
            }
            if !d.connection_type.eq_ignore_ascii_case("Network") {
                return false;
            }
            saw_network = true;
        }
        saw_network
    }

    fn usb_device_id(&self, udid: &str) -> Option<u32> {
        usbmux::list_usbmux_devices()
            .ok()?
            .into_iter()
            .find_map(|d| {
                (d.serial_number == udid && !d.connection_type.eq_ignore_ascii_case("Network"))
                    .then_some(d.device_id)
            })
    }

    fn any_device_id(&self, udid: &str) -> Option<u32> {
        let devs = usbmux::list_usbmux_devices().ok()?;
        let mut fallback = None;
        for d in devs {
            if d.serial_number != udid {
                continue;
            }
            if !d.connection_type.eq_ignore_ascii_case("Network") {
                return Some(d.device_id);
            }
            fallback = Some(d.device_id);
        }
        fallback
    }

    fn populate_app_icons(&self, udid: &str, apps: &mut [IphoneAppItem]) {
        if apps.is_empty() {
            return;
        }
        let icon_dir = self.data_dir.join("logs/local-app-icons/iphone");
        let Ok(canon_dir) = backup::ensure_dir_chain_no_symlink(
            &icon_dir,
            "icon_cache_symlink_blocked",
            "icon_cache_not_dir",
        ) else {
            return;
        };
        let mut missing = Vec::new();
        for (idx, app) in apps.iter_mut().enumerate() {
            let path = iphone_icon_cache_path(&canon_dir, &app.bundle_id, &app.version);
            if path.is_file() {
                app.icon_path = Some(path.display().to_string());
            } else {
                missing.push(idx);
            }
        }
        if missing.is_empty() {
            return;
        }
        let Some(device_id) = self.any_device_id(udid) else {
            return;
        };
        let Some(mut session) = usbmux::LockdownTlsSession::connect(device_id, udid) else {
            return;
        };
        let Some(mut stream) =
            session.connect_service("com.apple.springboardservices", Duration::from_secs(3))
        else {
            return;
        };
        fetch_missing_app_icons(
            &canon_dir,
            apps,
            &missing,
            &mut stream,
            Duration::from_secs(4),
        );
    }

    fn probed_device_facts(
        &self,
        udid: &str,
        device_id: Option<u32>,
        network: bool,
    ) -> ProbedDeviceFacts {
        let via_usb = !network && device_id.is_some();
        let key = (udid.to_owned(), via_usb);
        if let Ok(cache) = self.facts_cache.lock() {
            if let Some((ts, cached)) = cache.get(&key)
                && ts.elapsed() < DEVICE_FACTS_CACHE_TTL
            {
                return cached.clone();
            }
            // A fresh USB probe is a strict superset of Wi-Fi; a Wi-Fi lookup may reuse USB,
            // while a USB lookup must never reuse a Wi-Fi-only cached result.
            if !via_usb
                && let Some((ts, cached)) = cache.get(&(udid.to_owned(), true))
                && ts.elapsed() < DEVICE_FACTS_CACHE_TTL
            {
                return cached.clone();
            }
        }
        let fresh = probe_device_facts(udid, device_id, network);
        if let Ok(mut cache) = self.facts_cache.lock() {
            cache.insert(key, (Instant::now(), fresh.clone()));
        }
        fresh
    }

    #[allow(dead_code)]
    fn invalidate_device_facts(&self, udid: &str) {
        if let Ok(mut cache) = self.facts_cache.lock() {
            cache.remove(&(udid.to_owned(), false));
            cache.remove(&(udid.to_owned(), true));
        }
    }

    /// List attached USB / Wi-Fi devices along with their probed facts in a single pass.
    fn list_devices_with_facts(
        &self,
    ) -> Result<Vec<(IphoneDeviceSummary, ProbedDeviceFacts)>, AppError> {
        let mut raw = usbmux::list_usbmux_devices()?;
        // Probe USB entries before Wi-Fi entries when the same device is present on both
        // transports so USB-only probes are never skipped or shadowed by Wi-Fi results.
        raw.sort_by_key(|d| d.connection_type.eq_ignore_ascii_case("Network"));
        let snapshots = self.list_backup_snapshots().unwrap_or_default();
        let mut out = Vec::new();
        for dev in raw {
            let is_network = dev.connection_type.eq_ignore_ascii_case("Network");
            let conn = if is_network {
                IphoneConnectionKind::Wifi
            } else {
                IphoneConnectionKind::Usb
            };
            let paired = usbmux::has_pair_record(&dev.serial_number);
            let props = usbmux::query_basic_lockdown(dev.device_id);
            let product_type = props
                .get("ProductType")
                .cloned()
                .unwrap_or_else(|| "iPhone".into());
            let (model_name, chip, supports_usb3) = usbmux::model_specs(&product_type);
            let name = props
                .get("DeviceName")
                .cloned()
                .unwrap_or_else(|| model_name.to_owned());
            let ios_version = props
                .get("ProductVersion")
                .cloned()
                .unwrap_or_else(|| "iOS".into());
            let build_version = props.get("BuildVersion").cloned().unwrap_or_default();
            let usb_speed = usbmux::classify_usb_speed(conn, dev.connection_speed, supports_usb3);
            let state = if paired {
                IphoneDeviceState::Connected
            } else {
                IphoneDeviceState::NeedsTrust
            };
            let last_backup_at = snapshots
                .iter()
                .filter(|s| s.udid == dev.serial_number)
                .map(|s| s.created_at)
                .max();
            // Probe real device facts when paired (pure-Rust lockdown TLS over USB, with CLI fallback);
            // leave unprobed values `None` (never fabricate `0`, never assume Wi-Fi sync or iCloud Photos).
            let probed = if paired {
                self.probed_device_facts(
                    &dev.serial_number,
                    (!is_network).then_some(dev.device_id),
                    is_network,
                )
            } else {
                ProbedDeviceFacts::default()
            };
            let summary = IphoneDeviceSummary {
                udid: dev.serial_number,
                name,
                product_type,
                model_name: model_name.to_owned(),
                chip: chip.to_owned(),
                ios_version,
                build_version,
                capacity_bytes: probed.capacity_bytes,
                available_bytes: probed.available_bytes,
                system_data_bytes: probed.system_data_bytes,
                connection: conn,
                usb_speed,
                usb_speed_mbps: dev.connection_speed,
                supports_usb3,
                state,
                battery_percent: probed.battery_percent,
                is_charging: probed.is_charging,
                wifi_sync_enabled: probed.wifi_sync_enabled,
                icloud_photos_enabled: None,
                last_backup_at,
                direct_reclaimable_bytes: 0,
            };
            out.push((summary, probed));
        }
        Ok(out)
    }

    /// List currently attached USB / Wi-Fi devices from `/var/run/usbmuxd`.
    pub fn list_devices(&self) -> Result<Vec<IphoneDeviceSummary>, AppError> {
        Ok(self
            .list_devices_with_facts()?
            .into_iter()
            .map(|(summary, _)| summary)
            .collect())
    }

    /// Build the Overview & Health payload for a connected device, reusing the facts probed during discovery.
    pub fn overview(&self, udid: &str) -> Result<IphoneOverview, AppError> {
        usbmux::validate_udid(udid)?;
        let all = self.list_devices_with_facts()?;
        let idx = all
            .iter()
            .position(|(d, _)| d.udid == udid && d.connection == IphoneConnectionKind::Usb)
            .or_else(|| all.iter().position(|(d, _)| d.udid == udid))
            .ok_or_else(|| AppError::new("E_NOT_FOUND", "iphone_device_not_found"))?;
        let (mut device, probed) = all.into_iter().nth(idx).unwrap();

        let battery_history = self.battery_history(udid)?;
        let backup_root = self.resolved_backup_root();
        let online = backup::is_volume_online(&backup_root);
        let (free_bytes, _) = backup::volume_space(&backup_root);
        let snapshots = self.list_backup_snapshots().unwrap_or_default();
        if device.last_backup_at.is_none() {
            device.last_backup_at = snapshots
                .iter()
                .filter(|s| s.udid == udid)
                .map(|s| s.created_at)
                .max();
        }
        let latest_encrypted_at = snapshots
            .iter()
            .find(|s| s.udid == udid && s.encrypted)
            .map(|s| s.created_at);

        let storage = probed.storage_segments;

        // Honest posture: only mark items Ok/Warn/Info when genuinely probed; otherwise report Unknown.
        let indicator_item =
            indicators::match_indicators(&[], &Default::default(), latest_encrypted_at);
        let posture = indicators::build_posture_with_details(
            probed.profile_count,
            probed.profile_detail,
            probed.custom_cert_count,
            probed.cert_detail,
            probed.developer_mode,
            indicator_item,
        );
        if let Some(ref b) = probed.battery {
            device.battery_percent = Some(b.current_percent);
            device.is_charging = Some(b.is_charging);
        }

        Ok(IphoneOverview {
            device,
            battery: probed.battery,
            battery_history,
            storage,
            posture,
            backup_repo_path: backup_root.display().to_string(),
            backup_repo_online: online,
            backup_repo_free_bytes: free_bytes,
        })
    }

    /// Return the 120 most recent battery readings for `udid`, ordered chronologically oldest -> newest.
    pub fn battery_history(&self, udid: &str) -> Result<Vec<IphoneBatteryPoint>, AppError> {
        usbmux::validate_udid(udid)?;
        self.db.with(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT recorded_at, cycle_count, nominal_mah, design_mah, health_percent, current_percent
                 FROM iphone_battery_history
                 WHERE udid = ?1
                 ORDER BY recorded_at DESC, id DESC
                 LIMIT 120",
            )?;
            let rows = stmt.query_map([udid], |r| {
                Ok(IphoneBatteryPoint {
                    recorded_at: r.get(0)?,
                    cycle_count: r.get::<_, i64>(1)?.max(0) as u32,
                    nominal_mah: r.get::<_, i64>(2)?.max(0) as u32,
                    design_mah: r.get::<_, i64>(3)?.max(0) as u32,
                    health_percent: r.get(4)?,
                    current_percent: r.get::<_, i64>(5)?.clamp(0, 100) as u8,
                })
            })?;
            let mut points: Vec<IphoneBatteryPoint> = rows.collect::<Result<Vec<_>, _>>()?;
            points.reverse();
            Ok(points)
        })
    }

    pub fn record_battery_reading(
        &self,
        udid: &str,
        reading: &IphoneBatteryHealth,
    ) -> Result<IphoneBatteryPoint, AppError> {
        usbmux::validate_udid(udid)?;
        if !reading.health_percent.is_finite()
            || !(0.0..=150.0).contains(&reading.health_percent)
            || reading.current_percent > 100
        {
            return Err(AppError::new("E_INVALID_ARG", "invalid_battery_reading"));
        }
        if let Some(t) = reading.temperature_c
            && !t.is_finite()
        {
            return Err(AppError::new(
                "E_INVALID_ARG",
                "invalid_battery_temperature",
            ));
        }
        if let Some(w) = reading.power_watts
            && !w.is_finite()
        {
            return Err(AppError::new("E_INVALID_ARG", "invalid_battery_power"));
        }
        let now = chrono::Utc::now().timestamp();
        self.db.with(|conn| {
            conn.execute(
                "INSERT INTO iphone_battery_history
                 (udid, recorded_at, cycle_count, nominal_mah, design_mah, health_percent, current_percent, temperature_c, power_watts)
                 VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
                params![
                    udid,
                    now,
                    i64::from(reading.cycle_count),
                    i64::from(reading.nominal_mah),
                    i64::from(reading.design_mah),
                    reading.health_percent,
                    i64::from(reading.current_percent),
                    reading.temperature_c,
                    reading.power_watts
                ],
            )?;
            // Enforce per-device retention cap so battery history never grows unboundedly.
            conn.execute(
                "DELETE FROM iphone_battery_history
                 WHERE udid = ?1
                   AND id NOT IN (
                       SELECT id FROM iphone_battery_history
                       WHERE udid = ?1
                       ORDER BY recorded_at DESC, id DESC
                       LIMIT ?2
                   )",
                params![udid, MAX_BATTERY_HISTORY_PER_DEVICE],
            )?;
            Ok(())
        })?;
        Ok(IphoneBatteryPoint {
            recorded_at: now,
            cycle_count: reading.cycle_count,
            nominal_mah: reading.nominal_mah,
            design_mah: reading.design_mah,
            health_percent: reading.health_percent,
            current_percent: reading.current_percent,
        })
    }

    /// `idevicepair` has no `wifi` subcommand in upstream libimobiledevice; Wi-Fi sync must be
    /// toggled in macOS Finder rather than pretending a broken CLI call succeeded.
    pub fn set_wifi_sync(&self, udid: &str, _enabled: bool) -> Result<bool, AppError> {
        usbmux::validate_udid(udid)?;
        Err(
            AppError::new("E_UNSUPPORTED", "wifi_sync_configure_in_finder").with_detail(
                "Configure Wi-Fi sync in macOS Finder -> iPhone -> General -> Show this iPhone when on Wi-Fi.",
            ),
        )
    }

    /// List configured backup repositories (OpenNavo primary + Finder default).
    pub fn list_backup_repos(&self) -> Result<Vec<IphoneBackupRepo>, AppError> {
        let primary = self.resolved_backup_root();
        let (p_free, p_total) = backup::volume_space(&primary);
        let finder = backup::finder_backup_dir(&Self::home_dir());
        let (f_free, f_total) = backup::volume_space(&finder);

        let mut repos = vec![IphoneBackupRepo {
            id: "primary".into(),
            label: primary
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("OpenNavo Backups")
                .to_owned(),
            path: primary.display().to_string(),
            is_default: true,
            online: backup::is_volume_online(&primary),
            free_bytes: p_free,
            total_bytes: p_total,
            is_finder_default: false,
        }];
        if finder != primary {
            repos.push(IphoneBackupRepo {
                id: "finder".into(),
                label: "Finder MobileSync".into(),
                path: finder.display().to_string(),
                is_default: false,
                online: finder.exists(),
                free_bytes: f_free,
                total_bytes: f_total,
                is_finder_default: true,
            });
        }
        Ok(repos)
    }

    /// Discover all OpenNavo and Finder backups on disk (works even when no iPhone is connected!).
    pub fn list_backup_snapshots(&self) -> Result<Vec<IphoneBackupSnapshot>, AppError> {
        let mut all = Vec::new();
        let primary = self.resolved_backup_root();
        if backup::is_volume_online(&primary)
            && let Ok(mut snaps) =
                backup::discover_snapshots_in_repo(&primary, IphoneBackupSource::Opennavo)
        {
            all.append(&mut snaps);
        }
        let finder = backup::finder_backup_dir(&Self::home_dir());
        if finder != primary
            && let Ok(mut snaps) =
                backup::discover_snapshots_in_repo(&finder, IphoneBackupSource::Finder)
        {
            all.append(&mut snaps);
        }
        all.sort_by_key(|b| std::cmp::Reverse(b.created_at));
        Ok(all)
    }

    pub fn backup_explore_domains(
        &self,
        backup_path: &str,
        passcode: Option<&str>,
        query: Option<&str>,
    ) -> Result<Vec<IphoneBackupDomainEntry>, AppError> {
        let dir = Self::validate_local_path("backup_path", backup_path)?;
        let opened = backup::OpenedBackup::open(&dir, passcode)?;
        opened.list_domains(query)
    }

    pub fn backup_explore_files(
        &self,
        backup_path: &str,
        passcode: Option<&str>,
        domain: &str,
        query: Option<&str>,
        limit: u32,
    ) -> Result<Vec<IphoneBackupFileEntry>, AppError> {
        let dir = Self::validate_local_path("backup_path", backup_path)?;
        let opened = backup::OpenedBackup::open(&dir, passcode)?;
        opened.list_files(domain, query, limit)
    }

    pub fn backup_extract_domain(
        &self,
        backup_path: &str,
        passcode: Option<&str>,
        domain: &str,
        relative_prefix: Option<&str>,
        dest_dir: &str,
    ) -> Result<(u64, u64), AppError> {
        let dir = Self::validate_local_path("backup_path", backup_path)?;
        let dest = Self::validate_local_path("dest_dir", dest_dir)?;
        self.emit_progress(
            "backup_extract",
            "extracting",
            Some(45),
            domain,
            format!("manifest.db extract domain={domain}"),
            false,
        );
        let outcome = backup::OpenedBackup::open(&dir, passcode)
            .and_then(|opened| opened.extract_domain(domain, relative_prefix, &dest));
        match &outcome {
            Ok((count, _)) => self.emit_progress(
                "backup_extract",
                "done",
                Some(100),
                domain,
                format!("manifest.db extracted {count} files"),
                true,
            ),
            Err(err) => self.emit_progress(
                "backup_extract",
                "failed",
                None,
                &err.message,
                format!("manifest.db extract failed ({})", err.code),
                true,
            ),
        }
        outcome
    }

    pub fn backup_verify(
        &self,
        snapshot_id: &str,
        backup_path: &str,
        passcode: Option<&str>,
    ) -> Result<IphoneBackupVerifyResult, AppError> {
        let dir = Self::validate_local_path("backup_path", backup_path)?;
        self.emit_progress(
            "backup_verify",
            "verifying",
            Some(30),
            snapshot_id,
            "manifest.db verify",
            false,
        );
        let outcome = backup::OpenedBackup::open(&dir, passcode)
            .and_then(|opened| opened.verify(snapshot_id));
        match &outcome {
            Ok(res) => self.emit_progress(
                "backup_verify",
                "done",
                Some(100),
                snapshot_id,
                format!(
                    "verified {} files (missing={}, corrupted={})",
                    res.checked_files, res.missing_files, res.corrupted_files
                ),
                true,
            ),
            Err(err) => self.emit_progress(
                "backup_verify",
                "failed",
                None,
                &err.message,
                format!("manifest.db verify failed ({})", err.code),
                true,
            ),
        }
        outcome
    }

    /// Run an incremental or full backup into the configured backup repository:
    /// - guards against concurrent backups to the same device or target directory,
    /// - refuses unmounted external volumes,
    /// - verifies `WillEncrypt` matches the requested encryption flag,
    /// - checks `Status.plist` (`SnapshotState == "finished"`) + `Manifest.plist`/`Manifest.db`
    ///   after `idevicebackup2` exits instead of trusting exit code alone.
    pub fn start_backup(
        &self,
        udid: &str,
        full: bool,
        encrypted: bool,
    ) -> Result<String, AppError> {
        usbmux::validate_udid(udid)?;
        let target = self.resolved_backup_root();
        backup::ensure_backup_target_mounted(&target)?;
        let target_str = target.display().to_string();
        let _inflight = BackupInFlightGuard::acquire(
            &self.active_backups,
            vec![format!("udid:{udid}"), format!("target:{target_str}")],
        )?;
        let network = self.device_uses_network(udid);

        self.emit_progress(
            "backup",
            "running",
            Some(15),
            &target_str,
            format!(
                "mobilebackup2 --udid {udid}{} {} {}",
                if network { " --network" } else { "" },
                if full { "--full" } else { "--incremental" },
                if encrypted {
                    "--encrypted"
                } else {
                    "--unencrypted"
                }
            ),
            false,
        );

        let result: Result<String, AppError> = (|| {
            let info_args = usbmux::device_helper_args(
                udid,
                network,
                &["-q", "com.apple.mobile.backup", "-k", "WillEncrypt"],
            );
            let will_encrypt = usbmux::run_helper_arg_array("ideviceinfo", &info_args)?;
            let device_encrypts = will_encrypt.trim().eq_ignore_ascii_case("true");
            if encrypted && !device_encrypts {
                return Err(AppError::new(
                    "E_IPHONE_BACKUP_PASSWORD",
                    "backup_encryption_not_enabled",
                )
                .with_detail(
                    "Device backup encryption (WillEncrypt) is disabled; enable an encrypted backup password first.",
                ));
            }
            if !encrypted && device_encrypts {
                return Err(AppError::new(
                    "E_IPHONE_BACKUP_PASSWORD",
                    "device_backup_encryption_active",
                )
                .with_detail(
                    "Device backup encryption (WillEncrypt) is enabled on this device; disable it or run an encrypted backup.",
                ));
            }
            let mut tail = vec!["backup"];
            if full {
                tail.push("--full");
            }
            tail.push(&target_str);
            let backup_args = usbmux::device_helper_args(udid, network, &tail);
            let _ = usbmux::run_helper_arg_array_with_timeout(
                "idevicebackup2",
                &backup_args,
                usbmux::HELPER_TIMEOUT_BACKUP,
            )?;

            // Upstream `idevicebackup2` completion verification: `Status.plist` must report
            // `SnapshotState == "finished"` and `Manifest.plist` / `Manifest.db` must be present.
            let snapshot_dir = target.join(udid);
            if !snapshot_dir.join("Manifest.plist").is_file()
                || !snapshot_dir.join("Manifest.db").is_file()
                || !backup::is_backup_status_finished(&snapshot_dir)
            {
                return Err(
                    AppError::new("E_IPHONE_PROTOCOL", "backup_incomplete").with_detail(
                        "Backup process exited without a finished Status.plist and Manifest.db.",
                    ),
                );
            }
            Ok(snapshot_dir.display().to_string())
        })();

        self.push_syslog(
            "mobilebackup2",
            if result.is_ok() {
                IphoneLogLevel::Info
            } else {
                IphoneLogLevel::Warn
            },
            format!("backup target={target_str} full={full} encrypted={encrypted}"),
        );
        match &result {
            Ok(_) => self.emit_progress(
                "backup",
                "done",
                Some(100),
                &target_str,
                "mobilebackup2 done",
                true,
            ),
            Err(err) => self.emit_progress(
                "backup",
                "failed",
                None,
                &err.message,
                format!("mobilebackup2 failed ({})", err.code),
                true,
            ),
        }
        result
    }

    pub fn cleanup_scan(&self, udid: &str, deep: bool) -> Result<IphoneCleanupPlan, AppError> {
        usbmux::validate_udid(udid)?;
        let network = self.device_uses_network(udid);
        let recovery_dir = self.resolved_recovery_dir().display().to_string();
        let apps = self.list_apps(udid).unwrap_or_default();
        let probed = self.probed_device_facts(udid, self.usb_device_id(udid), network);
        // Only copy/probe crash logs & enumerate DCIM media when `deep == true` (entering Cleanup tab
        // or explicit rescan); background startup/device-load shallow scans NEVER copy over USB.
        let (crash_items, logs_unavailable_reason) = if deep {
            probe_crash_log_items(udid, network)
        } else {
            (Vec::new(), Some("crash_logs_not_scanned".into()))
        };
        let (media_items, media_unavailable_reason) = if deep {
            self.probe_cleanup_media_items(udid, network)
        } else {
            (Vec::new(), Some("media_not_scanned".into()))
        };
        // Sandbox copy+verify+delete is not yet backed by a destructive file-sharing transfer helper,
        // so report it honestly as unavailable and exclude it from `direct_reclaimable_bytes`.
        let sandbox_unavailable_reason =
            Some("sandbox_cleanup_requires_file_sharing_helper".into());
        Ok(cleanup::build_cleanup_plan(
            udid,
            None,
            probed.system_data_bytes,
            &recovery_dir,
            crash_items,
            logs_unavailable_reason,
            Vec::new(),
            sandbox_unavailable_reason,
            media_items,
            media_unavailable_reason,
            &apps,
        ))
    }

    fn probe_cleanup_media_items(
        &self,
        udid: &str,
        network: bool,
    ) -> (Vec<IphoneCleanupItem>, Option<String>) {
        let photo_root = self.resolved_photo_dir();
        let archived_records = photos::load_archived_records(&self.db, udid).unwrap_or_default();
        let canon_root = photos::canonical_archive_root(&photo_root);
        let sources_res = if !network && usbmux::find_safe_tool("ifuse").is_some() {
            match MountedAfcDir::mount_media(udid) {
                Ok(mounted) => scan_dcim_dir(
                    &mounted.path().join("DCIM"),
                    &archived_records,
                    canon_root.as_deref(),
                ),
                Err(err) => {
                    if usbmux::find_safe_tool("afcclient").is_some() {
                        list_dcim_via_afcclient(
                            udid,
                            network,
                            &archived_records,
                            canon_root.as_deref(),
                        )
                    } else {
                        Err(err)
                    }
                }
            }
        } else if usbmux::find_safe_tool("afcclient").is_some() {
            list_dcim_via_afcclient(udid, network, &archived_records, canon_root.as_deref())
        } else {
            return (Vec::new(), Some("tool_missing:afcclient_or_ifuse".into()));
        };

        match sources_res {
            Ok(sources) => {
                let mut items: Vec<IphoneCleanupItem> = sources
                    .into_iter()
                    .filter(|s| {
                        !s.item.archived
                            && !s.item.icloud_only
                            && s.item.size_bytes > 0
                            && s.info_error.is_none()
                    })
                    .map(|s| {
                        let comp_bytes: u64 =
                            s.companions.iter().filter_map(|c| c.expected_size).sum();
                        let total_sz = s.item.size_bytes.saturating_add(comp_bytes);
                        IphoneCleanupItem {
                            id: format!("media:{}", s.item.remote_path),
                            name: s.item.filename,
                            path: s.item.remote_path,
                            size_bytes: total_sz,
                            hint: None,
                        }
                    })
                    .collect();
                items.sort_by_key(|i| std::cmp::Reverse(i.size_bytes));
                (items, None)
            }
            Err(err) => (Vec::new(), Some(err.message)),
        }
    }

    pub fn execute_cleanup(
        &self,
        udid: &str,
        category_ids: &[String],
    ) -> Result<IphoneCleanupResult, AppError> {
        usbmux::validate_udid(udid)?;
        let recovery_dir = self.resolved_recovery_dir();
        let photo_dir = self.resolved_photo_dir();
        backup::ensure_backup_target_mounted(&recovery_dir)?;

        let released_bytes = 0u64;
        let mut archived_bytes = 0u64;
        let mut delete_checklist_path = None;
        let mut cleared_ids = Vec::new();
        let mut errors = Vec::new();

        for id in category_ids {
            match id.as_str() {
                "logs" => {
                    let logs_dir = recovery_dir.join("crash-logs");
                    fs::create_dir_all(&logs_dir)?;
                    let before = dir_files_bytes(&logs_dir);
                    let logs_str = logs_dir.display().to_string();
                    // Copy crash logs to Mac (`-k` keeps device unmodified) and count copied bytes
                    // strictly under `archived_bytes` rather than claiming device space freed.
                    let network = self.device_uses_network(udid);
                    let crash_args = usbmux::device_helper_args(udid, network, &["-k", &logs_str]);
                    match usbmux::run_helper_arg_array_with_timeout(
                        "idevicecrashreport",
                        &crash_args,
                        usbmux::HELPER_TIMEOUT_TRANSFER,
                    ) {
                        Ok(_) => {
                            let after = dir_files_bytes(&logs_dir);
                            archived_bytes =
                                archived_bytes.saturating_add(after.saturating_sub(before));
                            cleared_ids.push(id.clone());
                        }
                        Err(err) => errors.push(err.message),
                    }
                }
                "sandbox" => {
                    // Never fake success when no file-sharing transfer helper has backed up & verified
                    // user-selected sandbox items into `recovery_dir`.
                    errors.push("sandbox_cleanup_requires_file_sharing_helper".into());
                }
                "media" => {
                    let dest_str = photo_dir.display().to_string();
                    match self.export_photos(
                        udid,
                        &[],
                        IphonePhotoExportMode::KeepOriginals,
                        Some(&dest_str),
                    ) {
                        Ok(res) => {
                            archived_bytes = archived_bytes.saturating_add(res.exported_bytes);
                            if res.checklist_path.is_some() {
                                delete_checklist_path = res.checklist_path;
                            }
                            if res.failed_count > 0 {
                                // Never mark `media` completed when any group failed to archive/verify!
                                if res.failed_files.is_empty() {
                                    errors.push(format!(
                                        "media_archive_partial_failures:{}",
                                        res.failed_count
                                    ));
                                } else {
                                    for f in &res.failed_files {
                                        errors.push(format!("media_archive_failed:{f}"));
                                    }
                                }
                            } else if res.exported_count > 0 {
                                cleared_ids.push(id.clone());
                            } else {
                                errors.push("media_archive_no_local_originals".into());
                            }
                        }
                        Err(err) => errors.push(err.message),
                    }
                }
                // `bloated` is strictly read-only guidance — never execute uninstall here.
                _ => {}
            }
        }

        Ok(IphoneCleanupResult {
            released_bytes,
            archived_bytes,
            recovery_path: Some(recovery_dir.display().to_string()),
            archive_path: Some(photo_dir.display().to_string()),
            delete_checklist_path,
            cleared_ids,
            errors,
        })
    }

    pub fn list_photos(&self, udid: &str) -> Result<IphonePhotoArchiveSummary, AppError> {
        usbmux::validate_udid(udid)?;
        let network = self.device_uses_network(udid);
        let photo_root = self.resolved_photo_dir();
        let archived_records = photos::load_archived_records(&self.db, udid)?;
        let canon_root = photos::canonical_archive_root(&photo_root);
        let dest_dir = photo_root.display().to_string();

        let mut ifuse_err: Option<AppError> = None;
        if !network && usbmux::find_safe_tool("ifuse").is_some() {
            match MountedAfcDir::mount_media(udid).and_then(|mounted| {
                scan_dcim_dir(
                    &mounted.path().join("DCIM"),
                    &archived_records,
                    canon_root.as_deref(),
                )
            }) {
                Ok(scanned) => {
                    let items: Vec<IphonePhotoItem> = scanned.into_iter().map(|s| s.item).collect();
                    return Ok(summarize_photo_items(dest_dir, items));
                }
                Err(err) => {
                    self.push_syslog(
                        "ifuse",
                        IphoneLogLevel::Warn,
                        format!(
                            "list_photos via ifuse failed ({}), falling back to afcclient if available",
                            err.message
                        ),
                    );
                    ifuse_err = Some(err);
                }
            }
        }
        if usbmux::find_safe_tool("afcclient").is_some() {
            let scanned =
                list_dcim_via_afcclient(udid, network, &archived_records, canon_root.as_deref())?;
            let items: Vec<IphonePhotoItem> = scanned.into_iter().map(|s| s.item).collect();
            return Ok(summarize_photo_items(dest_dir, items));
        }

        // Never masquerade missing helpers or AFC errors as an empty 0-photo library!
        Err(ifuse_err
            .unwrap_or_else(|| AppError::new("E_NOT_FOUND", "tool_missing:afcclient_or_ifuse")))
    }

    pub fn export_photos(
        &self,
        udid: &str,
        photo_ids: &[String],
        mode: IphonePhotoExportMode,
        dest_dir: Option<&str>,
    ) -> Result<IphonePhotoExportResult, AppError> {
        usbmux::validate_udid(udid)?;
        let network = self.device_uses_network(udid);
        let target = match dest_dir {
            Some(raw) => Self::validate_local_path("dest_dir", raw)?,
            None => self.resolved_photo_dir(),
        };
        backup::ensure_backup_target_mounted(&target)?;
        let archived_records = photos::load_archived_records(&self.db, udid)?;
        let wanted: HashSet<&str> = photo_ids.iter().map(String::as_str).collect();

        let mut ifuse_err: Option<AppError> = None;
        if !network && usbmux::find_safe_tool("ifuse").is_some() {
            match MountedAfcDir::mount_media(udid) {
                Ok(mounted) => {
                    let mut session =
                        photos::PhotoArchiveSession::new(&self.db, udid, &target, mode, None)?;
                    let scanned = scan_dcim_dir(
                        &mounted.path().join("DCIM"),
                        &archived_records,
                        Some(session.canon_root()),
                    )?;
                    for src in scanned {
                        if !wanted.is_empty()
                            && !wanted.contains(src.item.id.as_str())
                            && !wanted.contains(src.item.remote_path.as_str())
                        {
                            continue;
                        }
                        // For automatic incremental batch (`wanted.is_empty()`), verify local
                        // destination SHA-256 + source metadata (`DestHash`) WITHOUT reading
                        // already-archived originals back over USB (`ifuse`). Explicit user
                        // selections proceed to `archive_group` for full source-vs-dest hashing.
                        if wanted.is_empty() && session.is_group_already_archived(&src) {
                            session.record_skipped_existing();
                            continue;
                        }
                        session.archive_group(&src);
                    }
                    return Ok(session.finish());
                }
                Err(err) => {
                    // Fall back cleanly to `afcclient` if available instead of failing immediately.
                    self.push_syslog(
                        "ifuse",
                        IphoneLogLevel::Warn,
                        format!(
                            "mount_media failed ({}), falling back to afcclient if available",
                            err.message
                        ),
                    );
                    ifuse_err = Some(err);
                }
            }
        }

        if usbmux::find_safe_tool("afcclient").is_some() {
            let mut session =
                photos::PhotoArchiveSession::new(&self.db, udid, &target, mode, None)?;
            let scanned = list_dcim_via_afcclient(
                udid,
                network,
                &archived_records,
                Some(session.canon_root()),
            )?;
            // Stage on the DESTINATION volume (never Mac internal `/tmp`), ONE asset group at a time,
            // deleting each group's temporary files immediately after verify + publish + atomic index.
            let batch_stage =
                PrivateTempDir::create_in(session.canon_root(), ".opennavo-afc-stage-")?;
            for mut src in scanned {
                if !wanted.is_empty()
                    && !wanted.contains(src.item.id.as_str())
                    && !wanted.contains(src.item.remote_path.as_str())
                {
                    continue;
                }
                if src.info_error.is_some() {
                    session.archive_group(&src);
                    continue;
                }
                if src.item.icloud_only || src.item.size_bytes == 0 {
                    session.archive_group(&src);
                    continue;
                }
                if mode == IphonePhotoExportMode::KeepOriginals
                    && src.companions.iter().any(|c| c.info_error.is_some())
                {
                    session.archive_group(&src);
                    continue;
                }
                // For automatic batch ("archive all new items"), skip only if destination SHA-256
                // AND source metadata (size + captured_at) for primary + every companion match.
                // Explicit user selections always pull so source-vs-index SHA-256 detects same-size
                // reused DCIM paths too.
                if wanted.is_empty() && session.is_group_already_archived(&src) {
                    session.record_skipped_existing();
                    continue;
                }

                let group_stage = match PrivateTempDir::create_in(batch_stage.path(), "grp-") {
                    Ok(g) => g,
                    Err(err) => {
                        session.record_group_failure(&src.item.remote_path, &err.message);
                        continue;
                    }
                };
                match pull_afc_file_verified(
                    udid,
                    network,
                    &src.item.remote_path,
                    &src.item.filename,
                    Some(src.item.size_bytes),
                    group_stage.path(),
                ) {
                    Ok(p) => src.local_path = Some(p),
                    Err(err) => {
                        session.record_group_failure(&src.item.remote_path, &err.message);
                        continue;
                    }
                }
                if mode == IphonePhotoExportMode::KeepOriginals {
                    let mut comp_failed = false;
                    for comp in &mut src.companions {
                        match pull_afc_file_verified(
                            udid,
                            network,
                            &comp.remote_path,
                            &comp.filename,
                            comp.expected_size,
                            group_stage.path(),
                        ) {
                            Ok(p) => comp.local_path = Some(p),
                            Err(err) => {
                                session.record_group_failure(&comp.remote_path, &err.message);
                                comp_failed = true;
                                break;
                            }
                        }
                    }
                    if comp_failed {
                        continue;
                    }
                }
                session.archive_group(&src);
                // `group_stage` drops HERE at the end of the loop iteration, immediately freeing space.
            }
            return Ok(session.finish());
        }

        Err(ifuse_err
            .unwrap_or_else(|| AppError::new("E_NOT_FOUND", "tool_missing:afcclient_or_ifuse")))
    }

    /// Generate and cache local JPEG thumbnails (up to 480px) for a small batch of visible DCIM
    /// items. Resolves in three fast tiers: (1) existing disk cache, (2) locally archived copies on
    /// Mac (zero USB traffic), (3) a single persistent `com.apple.afc` session (checking iOS's
    /// pre-generated `/PhotoData/Thumbnails` first, then streaming reasonably sized originals),
    /// with `afcclient` CLI fallback when `LockdownTlsSession` is unavailable.
    pub fn photo_thumbnails(
        &self,
        udid: &str,
        items: &[IphonePhotoThumbRequest],
    ) -> Result<BTreeMap<String, String>, AppError> {
        usbmux::validate_udid(udid)?;
        let mut out = BTreeMap::new();
        if items.is_empty() {
            return Ok(out);
        }

        let thumb_dir = self.data_dir.join("logs/local-app-icons/iphone-thumbs");
        let canon_dir = backup::ensure_dir_chain_no_symlink(
            &thumb_dir,
            "thumb_cache_symlink_blocked",
            "thumb_cache_not_dir",
        )?;

        let mut misses: Vec<(&IphonePhotoThumbRequest, PathBuf)> = Vec::new();
        for item in items.iter().take(MAX_PHOTO_THUMB_BATCH) {
            if !is_valid_dcim_remote_path(&item.remote_path) {
                continue;
            }
            let dest = iphone_photo_thumb_cache_path(&canon_dir, udid, item);
            if let Ok(meta) = fs::symlink_metadata(&dest)
                && meta.file_type().is_file()
                && meta.len() >= 16
            {
                out.insert(item.remote_path.clone(), dest.display().to_string());
            } else {
                misses.push((item, dest));
            }
        }
        if misses.is_empty() {
            return Ok(out);
        }

        let mut wrote_any = false;

        // Tier 2: render from already-archived files on Mac (zero USB round-trips).
        let archived_records = photos::load_archived_records(&self.db, udid).unwrap_or_default();
        let photo_root = self.resolved_photo_dir();
        let canon_archive = photos::canonical_archive_root(&photo_root);
        let mut usb_misses: Vec<(&IphonePhotoThumbRequest, PathBuf)> = Vec::new();
        for (item, dest) in misses {
            let is_video = item.kind == IphonePhotoKind::Video;
            let local_src = canon_archive.as_deref().and_then(|root| {
                let jpg_key = format!("{}#jpg", item.remote_path);
                archived_records
                    .get(&item.remote_path)
                    .or_else(|| archived_records.get(&jpg_key))
                    .and_then(|rec| {
                        let meta = fs::symlink_metadata(&rec.dest_path).ok()?;
                        if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                            return None;
                        }
                        let canon = fs::canonicalize(&rec.dest_path).ok()?;
                        canon.starts_with(root).then_some(canon)
                    })
            });
            if let Some(src) = local_src
                && render_thumbnail_to_jpeg(&src, is_video, &dest)
            {
                out.insert(item.remote_path.clone(), dest.display().to_string());
                wrote_any = true;
                continue;
            }
            if item.size_bytes > 0 {
                usb_misses.push((item, dest));
            }
        }
        if usb_misses.is_empty() {
            if wrote_any {
                prune_cache_dir(
                    &canon_dir,
                    MAX_THUMB_CACHE_FILES,
                    MAX_THUMB_CACHE_BYTES,
                    None,
                );
            }
            return Ok(out);
        }

        // Tier 3: fetch missing thumbnails over a single persistent native AFC connection.
        let deadline = Instant::now() + PHOTO_THUMB_BATCH_BUDGET;
        let mut afc_client = self.any_device_id(udid).and_then(|device_id| {
            let mut session = usbmux::LockdownTlsSession::connect(device_id, udid)?;
            let stream = session.connect_service("com.apple.afc", Duration::from_secs(4))?;
            Some(usbmux::AfcClient::new(stream))
        });

        if let Some(ref mut afc) = afc_client {
            let ios_thumbs_available = afc
                .read_dir("/PhotoData/Thumbnails/V2/DCIM")
                .ok()
                .flatten()
                .is_some();
            if let Ok(stage) = PrivateTempDir::create("opennavo-thumb-") {
                for (item, dest) in &usb_misses {
                    if Instant::now() >= deadline || !afc.is_alive() {
                        break;
                    }
                    if ios_thumbs_available
                        && try_fetch_ios_cached_thumb(afc, &item.remote_path, stage.path(), dest)
                    {
                        out.insert(item.remote_path.clone(), dest.display().to_string());
                        wrote_any = true;
                        continue;
                    }
                    let is_video = item.kind == IphonePhotoKind::Video;
                    let max_bytes = if is_video {
                        MAX_USB_VIDEO_THUMB_SOURCE_BYTES
                    } else {
                        MAX_USB_IMAGE_THUMB_SOURCE_BYTES
                    };
                    if item.size_bytes > max_bytes {
                        continue;
                    }
                    let safe_name = Path::new(&item.filename)
                        .file_name()
                        .and_then(|n| n.to_str())
                        .filter(|n| !n.is_empty() && *n != "." && *n != "..")
                        .unwrap_or("photo.bin");
                    let tmp_src = stage
                        .path()
                        .join(format!("{}-{safe_name}", uuid::Uuid::new_v4()));
                    let pulled = fs::File::create(&tmp_src).ok().and_then(|mut file| {
                        afc.read_file_to_writer(&item.remote_path, max_bytes, &mut file)
                            .ok()
                            .flatten()
                    });
                    if pulled.is_some_and(|n| n > 0)
                        && render_thumbnail_to_jpeg(&tmp_src, is_video, dest)
                    {
                        out.insert(item.remote_path.clone(), dest.display().to_string());
                        wrote_any = true;
                    }
                    let _ = fs::remove_file(&tmp_src);
                }
            }
            if wrote_any {
                prune_cache_dir(
                    &canon_dir,
                    MAX_THUMB_CACHE_FILES,
                    MAX_THUMB_CACHE_BYTES,
                    None,
                );
            }
            return Ok(out);
        }

        // Fallback when direct lockdown/AFC pairing isn't available but `afcclient` CLI is installed.
        if usbmux::find_safe_tool("afcclient").is_some()
            && let Ok(stage) = PrivateTempDir::create("opennavo-thumb-cli-")
        {
            let network = self.device_uses_network(udid);
            for (item, dest) in &usb_misses {
                if Instant::now() >= deadline {
                    break;
                }
                if item.kind == IphonePhotoKind::Video || item.size_bytes > 15 * 1024 * 1024 {
                    continue;
                }
                if let Ok(tmp_src) = pull_afc_file_verified(
                    udid,
                    network,
                    &item.remote_path,
                    &item.filename,
                    Some(item.size_bytes),
                    stage.path(),
                ) {
                    if render_thumbnail_to_jpeg(&tmp_src, false, dest) {
                        out.insert(item.remote_path.clone(), dest.display().to_string());
                        wrote_any = true;
                    }
                    let _ = fs::remove_file(&tmp_src);
                }
            }
        }

        if wrote_any {
            prune_cache_dir(
                &canon_dir,
                MAX_THUMB_CACHE_FILES,
                MAX_THUMB_CACHE_BYTES,
                None,
            );
        }
        Ok(out)
    }

    /// Fetch or render a full-resolution photo preview (up to 1600px JPEG) or playable video file
    /// (`.mov` / `.mp4`, up to 500 MiB) into `$APPDATA/logs/local-app-icons/iphone-previews/` so
    /// the lightbox can display crisp photos and play videos natively via `<video>`.
    pub fn photo_preview(
        &self,
        udid: &str,
        item: &IphonePhotoThumbRequest,
    ) -> Result<IphonePhotoPreviewResult, AppError> {
        usbmux::validate_udid(udid)?;
        if !is_valid_dcim_remote_path(&item.remote_path) {
            return Err(AppError::new("E_INVALID_ARG", "invalid_photo_path"));
        }
        if item.size_bytes == 0 {
            return Err(AppError::new("E_NOT_FOUND", "photo_icloud_only"));
        }
        let is_video = item.kind == IphonePhotoKind::Video;
        let max_bytes = if is_video {
            MAX_VIDEO_PREVIEW_BYTES
        } else {
            MAX_IMAGE_PREVIEW_BYTES
        };
        if item.size_bytes > max_bytes {
            return Err(AppError::new(
                "E_INVALID_ARG",
                if is_video {
                    "preview_video_too_large"
                } else {
                    "preview_image_too_large"
                },
            ));
        }

        let preview_dir = self.data_dir.join("logs/local-app-icons/iphone-previews");
        let canon_dir = backup::ensure_dir_chain_no_symlink(
            &preview_dir,
            "preview_cache_symlink_blocked",
            "preview_cache_not_dir",
        )?;

        let ext = if is_video {
            match Path::new(&item.filename)
                .extension()
                .and_then(|e| e.to_str())
                .map(str::to_ascii_lowercase)
                .as_deref()
            {
                Some("mp4") => "mp4",
                Some("m4v") => "m4v",
                _ => "mov",
            }
        } else {
            "jpg"
        };
        let key = format!(
            "{udid}\0{}\0{}\0{}\0preview",
            item.remote_path, item.size_bytes, item.captured_at
        );
        let dest = canon_dir.join(format!(
            "{}.{ext}",
            &crypto::sha256_bytes(key.as_bytes())[..24]
        ));
        let media_kind = if is_video { "video" } else { "image" }.to_owned();

        if let Ok(meta) = fs::symlink_metadata(&dest)
            && meta.file_type().is_file()
            && if is_video {
                meta.len() == item.size_bytes
            } else {
                meta.len() >= 16
            }
        {
            return Ok(IphonePhotoPreviewResult {
                media_kind,
                local_path: dest.display().to_string(),
            });
        }

        // Tier 1: reuse already-archived local copy on Mac (zero USB traffic).
        let archived_records = photos::load_archived_records(&self.db, udid).unwrap_or_default();
        let photo_root = self.resolved_photo_dir();
        let canon_archive = photos::canonical_archive_root(&photo_root);
        let local_src = canon_archive.as_deref().and_then(|root| {
            let jpg_key = format!("{}#jpg", item.remote_path);
            archived_records
                .get(&item.remote_path)
                .or_else(|| archived_records.get(&jpg_key))
                .and_then(|rec| {
                    let meta = fs::symlink_metadata(&rec.dest_path).ok()?;
                    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                        return None;
                    }
                    let canon = fs::canonicalize(&rec.dest_path).ok()?;
                    canon.starts_with(root).then_some(canon)
                })
        });

        let finish_cached_preview = || {
            prune_cache_dir(
                &canon_dir,
                MAX_PREVIEW_CACHE_FILES,
                MAX_PREVIEW_CACHE_BYTES,
                Some(&dest),
            );
            IphonePhotoPreviewResult {
                media_kind: media_kind.clone(),
                local_path: dest.display().to_string(),
            }
        };

        let publish_from_source = |src: &Path| -> Result<IphonePhotoPreviewResult, AppError> {
            if is_video {
                let src_meta = fs::symlink_metadata(src)?;
                if !src_meta.file_type().is_file() || src_meta.len() != item.size_bytes {
                    return Err(AppError::new("E_CHECKSUM", "preview_video_size_mismatch"));
                }
                let tmp = canon_dir.join(format!(".preview-{}.{ext}", uuid::Uuid::new_v4()));
                if let Err(err) = fs::copy(src, &tmp) {
                    let _ = fs::remove_file(&tmp);
                    return Err(err.into());
                }
                if let Err(err) = fs::rename(&tmp, &dest) {
                    let _ = fs::remove_file(&tmp);
                    return Err(err.into());
                }
            } else if !run_sips_jpeg_sized(src, &dest, 1600, 88, Duration::from_secs(12)) {
                return Err(AppError::new("E_UNKNOWN", "photo_preview_render_failed"));
            }
            Ok(finish_cached_preview())
        };

        // Fall through to Tier 2 (device AFC) if the local archived copy is unreadable or corrupt.
        if let Some(src) = local_src
            && let Ok(res) = publish_from_source(&src)
        {
            return Ok(res);
        }

        // Tier 2: stream from connected iPhone over persistent native AFC (or afcclient fallback).
        // For videos, stream directly into a hidden temp file in `canon_dir` and rename atomically
        // so large videos never require a second 500 MiB copy across volumes.
        let stage = PrivateTempDir::create("opennavo-preview-")?;
        let safe_name = Path::new(&item.filename)
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.is_empty() && *n != "." && *n != "..")
            .unwrap_or("media.bin");
        let tmp_src = if is_video {
            canon_dir.join(format!(".preview-{}.{ext}", uuid::Uuid::new_v4()))
        } else {
            stage
                .path()
                .join(format!("{}-{safe_name}", uuid::Uuid::new_v4()))
        };

        let mut pulled_ok = false;
        if let Some(device_id) = self.any_device_id(udid)
            && let Some(mut session) = usbmux::LockdownTlsSession::connect(device_id, udid)
            && let Some(stream) = session.connect_service("com.apple.afc", Duration::from_secs(30))
        {
            let mut afc = usbmux::AfcClient::new(stream);
            if let Ok(mut file) = fs::File::create(&tmp_src)
                && afc
                    .read_file_to_writer(&item.remote_path, max_bytes, &mut file)
                    .ok()
                    .flatten()
                    .is_some_and(|n| n == item.size_bytes)
            {
                pulled_ok = true;
            }
        }
        if !pulled_ok {
            let _ = fs::remove_file(&tmp_src);
        }

        if pulled_ok {
            if is_video {
                if let Err(err) = fs::rename(&tmp_src, &dest) {
                    let _ = fs::remove_file(&tmp_src);
                    return Err(err.into());
                }
                return Ok(finish_cached_preview());
            }
            return publish_from_source(&tmp_src);
        }

        if usbmux::find_safe_tool("afcclient").is_some() {
            let network = self.device_uses_network(udid);
            if let Ok(cli_path) = pull_afc_file_verified(
                udid,
                network,
                &item.remote_path,
                &item.filename,
                Some(item.size_bytes),
                stage.path(),
            ) {
                return publish_from_source(&cli_path);
            }
        }

        Err(AppError::new(
            "E_IPHONE_PROTOCOL",
            "photo_preview_fetch_failed",
        ))
    }

    pub fn list_apps(&self, udid: &str) -> Result<Vec<IphoneAppItem>, AppError> {
        usbmux::validate_udid(udid)?;
        let network = self.device_uses_network(udid);
        let xml = run_ideviceinstaller_list(udid, network)?;
        let val = plist::from_bytes::<plist::Value>(xml.as_bytes()).map_err(|e| {
            AppError::new("E_IPHONE_PROTOCOL", "ideviceinstaller_invalid_xml")
                .with_detail(e.to_string())
        })?;
        let entries = val.as_array().ok_or_else(|| {
            AppError::new("E_IPHONE_PROTOCOL", "ideviceinstaller_unexpected_plist")
        })?;
        let mut apps = Vec::new();
        for entry in entries {
            let Some(dict) = entry.as_dictionary() else {
                continue;
            };
            let Some(bundle_id) = dict.get("CFBundleIdentifier").and_then(|v| v.as_string()) else {
                continue;
            };
            let name = dict
                .get("CFBundleDisplayName")
                .or_else(|| dict.get("CFBundleName"))
                .and_then(|v| v.as_string())
                .unwrap_or(bundle_id)
                .to_owned();
            let version = dict
                .get("CFBundleShortVersionString")
                .and_then(|v| v.as_string())
                .unwrap_or("0.0")
                .to_owned();
            let binary_bytes = dict
                .get("StaticDiskUsage")
                .and_then(|v| v.as_unsigned_integer())
                .unwrap_or(0);
            let data_bytes = dict
                .get("DynamicDiskUsage")
                .and_then(|v| v.as_unsigned_integer())
                .unwrap_or(0);
            let file_sharing = dict
                .get("UIFileSharingEnabled")
                .and_then(|v| v.as_boolean())
                .unwrap_or(false);
            apps.push(IphoneAppItem {
                bundle_id: bundle_id.to_owned(),
                name,
                version,
                binary_bytes,
                data_bytes,
                file_sharing,
                in_app_cache_hint: cleanup::in_app_cache_hint(bundle_id).map(str::to_owned),
                icon_path: None,
            });
        }
        apps.sort_by_key(|a| std::cmp::Reverse(a.data_bytes));
        self.populate_app_icons(udid, &mut apps);
        Ok(apps)
    }

    pub fn uninstall_app(&self, udid: &str, bundle_id: &str) -> Result<(), AppError> {
        usbmux::validate_udid(udid)?;
        Self::validate_bundle_id(bundle_id)?;
        let network = self.device_uses_network(udid);
        run_ideviceinstaller_uninstall(udid, bundle_id, network)
    }

    pub fn list_sandbox_files(
        &self,
        udid: &str,
        bundle_id: &str,
        relative_dir: &str,
    ) -> Result<Vec<IphoneSandboxFile>, AppError> {
        usbmux::validate_udid(udid)?;
        Self::validate_bundle_id(bundle_id)?;
        let network = self.device_uses_network(udid);
        if relative_dir.chars().any(char::is_control)
            || Path::new(relative_dir)
                .components()
                .any(|c| matches!(c, Component::ParentDir | Component::RootDir))
        {
            return Err(AppError::new("E_INVALID_ARG", "invalid_relative_dir"));
        }
        let clean_rel = relative_dir.trim().trim_matches('/');
        let mut ifuse_err: Option<AppError> = None;
        if !network && usbmux::find_safe_tool("ifuse").is_some() {
            match MountedAfcDir::mount_documents(udid, bundle_id) {
                Ok(mounted) => {
                    // `ifuse --documents <bundle>` mounts the app's `Documents` root directly.
                    let sub = clean_rel
                        .strip_prefix("Documents")
                        .map(|s| s.trim_start_matches('/'))
                        .unwrap_or(clean_rel);
                    let dir = if sub.is_empty() {
                        mounted.path().to_path_buf()
                    } else {
                        backup::safe_join(mounted.path(), sub)?
                    };
                    return Ok(read_local_sandbox_dir(&dir, clean_rel));
                }
                Err(err) => {
                    self.push_syslog(
                        "ifuse",
                        IphoneLogLevel::Warn,
                        format!(
                            "list_sandbox_files via ifuse failed ({}), falling back to afcclient if available",
                            err.message
                        ),
                    );
                    ifuse_err = Some(err);
                }
            }
        }
        if usbmux::find_safe_tool("afcclient").is_some() {
            let remote = if clean_rel.is_empty() {
                "/Documents".to_owned()
            } else if clean_rel.starts_with("Documents") {
                format!("/{clean_rel}")
            } else {
                format!("/Documents/{clean_rel}")
            };
            let ls_args = usbmux::device_helper_args(
                udid,
                network,
                &["--documents", bundle_id, "ls", &remote],
            );
            let listing = run_afcclient(&ls_args)?;
            let names = parse_afc_ls(&listing)?;
            let mut out = Vec::new();
            for name in names {
                let rel = if clean_rel.is_empty() {
                    format!("Documents/{name}")
                } else {
                    format!("{clean_rel}/{name}")
                };
                let remote_entry = format!("{}/{}", remote.trim_end_matches('/'), name);
                let info_args = usbmux::device_helper_args(
                    udid,
                    network,
                    &["--documents", bundle_id, "info", &remote_entry],
                );
                let meta = run_afcclient(&info_args)
                    .and_then(|raw| parse_afc_info(&raw))
                    .ok();
                out.push(IphoneSandboxFile {
                    name,
                    relative_path: rel,
                    is_dir: meta.as_ref().is_some_and(|m| m.is_dir),
                    size_bytes: meta.as_ref().map(|m| m.size_bytes).unwrap_or(0),
                    modified_at: meta.and_then(|m| (m.modified_at > 0).then_some(m.modified_at)),
                });
            }
            out.sort_by_key(|f| std::cmp::Reverse(f.size_bytes));
            return Ok(out);
        }
        Err(ifuse_err
            .unwrap_or_else(|| AppError::new("E_NOT_FOUND", "tool_missing:afcclient_or_ifuse")))
    }

    pub fn messages_overview(
        &self,
        snapshot_id: &str,
        backup_path: &str,
        snapshot_at: i64,
        passcode: Option<&str>,
    ) -> Result<IphoneMessagesOverview, AppError> {
        let dir = Self::validate_local_path("backup_path", backup_path)?;
        let opened = backup::OpenedBackup::open(&dir, passcode)?;
        messages::load_messages_overview(&opened, snapshot_id, snapshot_at)
    }

    pub fn messages_thread(
        &self,
        backup_path: &str,
        passcode: Option<&str>,
        source: IphoneMessageSource,
        thread_id: &str,
    ) -> Result<Vec<IphoneMessageItem>, AppError> {
        let dir = Self::validate_local_path("backup_path", backup_path)?;
        let opened = backup::OpenedBackup::open(&dir, passcode)?;
        let (items, _) = messages::load_thread_messages(&opened, source, thread_id)?;
        Ok(items)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn messages_export(
        &self,
        backup_path: &str,
        passcode: Option<&str>,
        source: IphoneMessageSource,
        thread_id: &str,
        title: &str,
        device_name: &str,
        backup_at: i64,
        format: IphoneMessageExportFormat,
        output_path: &str,
        include_source_header: bool,
    ) -> Result<IphoneMessageExportResult, AppError> {
        let dir = Self::validate_local_path("backup_path", backup_path)?;
        let out = Self::validate_local_path("output_path", output_path)?;
        let opened = backup::OpenedBackup::open(&dir, passcode)?;
        let (items, digest) = messages::load_thread_messages(&opened, source, thread_id)?;
        messages::export_messages(
            title,
            device_name,
            backup_at,
            &digest,
            &items,
            format,
            &out,
            include_source_header,
        )
    }

    /// Inspect a local `.ipa` archive's `Info.plist` and `embedded.mobileprovision` before installation.
    /// Caps decompressed metadata reads to `MAX_IPA_META_BYTES` (8 MiB) to defend against Zip Bombs.
    pub fn preflight_ipa(
        &self,
        ipa_path: &str,
        target_udid: Option<&str>,
    ) -> Result<IphoneIpaPreflight, AppError> {
        let path = Self::validate_local_path("ipa_path", ipa_path)?;
        if let Some(udid) = target_udid {
            usbmux::validate_udid(udid)?;
        }
        let meta = fs::metadata(&path)?;
        let file = fs::File::open(&path)?;
        let mut archive = zip::ZipArchive::new(file).map_err(|e| {
            AppError::new("E_INVALID_ARG", "invalid_ipa_zip").with_detail(e.to_string())
        })?;

        let mut info_bytes = None;
        let mut provision_bytes = None;
        for i in 0..archive.len() {
            let entry = archive.by_index(i).map_err(|e| {
                AppError::new("E_INVALID_ARG", "ipa_entry").with_detail(e.to_string())
            })?;
            let name = entry.name().to_owned();
            let is_info = name.starts_with("Payload/")
                && name.ends_with(".app/Info.plist")
                && name.matches('/').count() == 2;
            let is_prov = name.starts_with("Payload/")
                && name.ends_with(".app/embedded.mobileprovision")
                && name.matches('/').count() == 2;
            if is_info || is_prov {
                if entry.size() > MAX_IPA_META_BYTES {
                    return Err(AppError::new("E_INVALID_ARG", "ipa_entry_too_large"));
                }
                let mut buf = Vec::new();
                entry.take(MAX_IPA_META_BYTES + 1).read_to_end(&mut buf)?;
                if buf.len() as u64 > MAX_IPA_META_BYTES {
                    return Err(AppError::new("E_INVALID_ARG", "ipa_entry_too_large"));
                }
                if is_info {
                    info_bytes = Some(buf);
                } else {
                    provision_bytes = Some(buf);
                }
            }
        }

        let raw_info =
            info_bytes.ok_or_else(|| AppError::new("E_INVALID_ARG", "ipa_missing_info_plist"))?;
        let info: plist::Value = plist::from_bytes(&raw_info).map_err(|e| {
            AppError::new("E_INVALID_ARG", "ipa_info_plist_parse").with_detail(e.to_string())
        })?;
        let dict = info
            .as_dictionary()
            .ok_or_else(|| AppError::new("E_INVALID_ARG", "ipa_info_plist_dict"))?;

        let bundle_id = dict
            .get("CFBundleIdentifier")
            .and_then(|v| v.as_string())
            .unwrap_or("unknown")
            .to_owned();
        let app_name = dict
            .get("CFBundleDisplayName")
            .or_else(|| dict.get("CFBundleName"))
            .and_then(|v| v.as_string())
            .unwrap_or(&bundle_id)
            .to_owned();
        let version = dict
            .get("CFBundleShortVersionString")
            .and_then(|v| v.as_string())
            .unwrap_or("0.0")
            .to_owned();
        let min_ios = dict
            .get("MinimumOSVersion")
            .and_then(|v| v.as_string())
            .map(str::to_owned);

        let mut warnings = Vec::new();
        let mut signer_name = None;
        let mut udid_included = false;
        let mut expires_at = None;

        if let Some(prov) = provision_bytes {
            let text = String::from_utf8_lossy(&prov);
            // Safe bounded XML extraction: `</plist>` must appear AFTER `<?xml` (never slice-panics).
            let xml_opt = text.find("<?xml").and_then(|start| {
                text[start..]
                    .find("</plist>")
                    .map(|rel_end| &text[start..start + rel_end + "</plist>".len()])
            });
            if let Some(xml) = xml_opt
                && let Ok(pval) = plist::from_bytes::<plist::Value>(xml.as_bytes())
                && let Some(pdict) = pval.as_dictionary()
            {
                signer_name = pdict
                    .get("TeamName")
                    .and_then(|v| v.as_string())
                    .map(str::to_owned);
                if let Some(udid) = target_udid
                    && let Some(devs) = pdict.get("ProvisionedDevices").and_then(|v| v.as_array())
                {
                    udid_included = devs.iter().any(|v| v.as_string() == Some(udid));
                }
                if pdict
                    .get("ProvisionsAllDevices")
                    .and_then(|v| v.as_boolean())
                    .unwrap_or(false)
                {
                    udid_included = true;
                }
                if let Some(exp) = pdict.get("ExpirationDate").and_then(|v| v.as_date()) {
                    let st: std::time::SystemTime = exp.into();
                    if let Ok(dur) = st.duration_since(std::time::UNIX_EPOCH) {
                        expires_at = Some(dur.as_secs() as i64);
                    }
                }
            } else {
                warnings.push("invalid_provisioning_profile".into());
            }
        } else {
            warnings.push("missing_provisioning_profile".into());
        }

        if let Some(exp) = expires_at
            && exp <= chrono::Utc::now().timestamp()
        {
            warnings.push("provisioning_profile_expired".into());
        }

        if target_udid.is_some() && !udid_included {
            warnings.push("udid_not_provisioned".into());
        }

        Ok(IphoneIpaPreflight {
            path: path.display().to_string(),
            bundle_id,
            app_name,
            version,
            size_bytes: meta.len(),
            min_ios,
            signer_name,
            udid_included,
            expires_at,
            valid: warnings.is_empty(),
            warnings,
        })
    }

    pub fn build_ringtone(
        &self,
        source_path: &str,
        name: &str,
        duration_secs: Option<f64>,
    ) -> Result<IphoneRingtoneBuildResult, AppError> {
        let src = Self::validate_local_path("source_path", source_path)?;
        let out_dir = self.data_dir.join("iphone/ringtones");
        ringtone::build_m4r_file(&src, &out_dir, name, duration_secs.unwrap_or(30.0))
    }

    fn is_forward_running(&self, id: &str) -> bool {
        self.active_forwards
            .lock()
            .ok()
            .is_some_and(|map| map.get(id).is_some_and(ActiveForward::is_running))
    }

    /// Bind strictly to `127.0.0.1:<local_port>` and spawn a cancellable Tokio `usbmuxd` relay.
    /// Every accepted connection listens on the shared `shutdown` watch channel so removing the
    /// forward immediately closes active relays as well as the listener.
    fn spawn_port_forward_listener(
        &self,
        id: &str,
        udid: &str,
        local_port: u16,
        device_port: u16,
    ) -> Result<bool, AppError> {
        if self.is_forward_running(id) {
            return Ok(true);
        }
        let std_listener = StdTcpListener::bind(("127.0.0.1", local_port)).map_err(|e| {
            AppError::new("E_INVALID_ARG", "local_port_in_use").with_detail(e.to_string())
        })?;
        std_listener.set_nonblocking(true)?;

        if let Ok(rt) = tokio::runtime::Handle::try_current() {
            let _enter = rt.enter();
            if let Ok(listener) = tokio::net::TcpListener::from_std(std_listener) {
                let target_udid = udid.to_owned();
                let (shutdown_tx, mut shutdown_rx) = tokio::sync::watch::channel(false);
                let conn_sem = Arc::new(tokio::sync::Semaphore::new(MAX_FORWARD_CONCURRENT_CONNS));
                let listener_handle = rt.spawn(async move {
                    loop {
                        let accepted = tokio::select! {
                            _ = shutdown_rx.changed() => break,
                            res = listener.accept() => res,
                        };
                        let (mut tcp, _) = match accepted {
                            Ok(pair) => pair,
                            Err(_) => {
                                // Back off briefly on transient accept errors (e.g. EMFILE / ECONNABORTED)
                                // instead of permanently killing the forwarding listener.
                                tokio::select! {
                                    _ = shutdown_rx.changed() => break,
                                    _ = tokio::time::sleep(Duration::from_millis(50)) => continue,
                                }
                            }
                        };
                        let Ok(permit) = (tokio::select! {
                            _ = shutdown_rx.changed() => break,
                            res = conn_sem.clone().acquire_owned() => res,
                        }) else {
                            break;
                        };
                        let u = target_udid.clone();
                        let mut conn_shutdown = shutdown_rx.clone();
                        tokio::spawn(async move {
                            let _permit = permit;
                            if *conn_shutdown.borrow() {
                                return;
                            }
                            let mux_fut = tokio::task::spawn_blocking(move || {
                                let devs = usbmux::list_usbmux_devices().ok()?;
                                let dev = devs.into_iter().find(|d| d.serial_number == u)?;
                                let stream =
                                    usbmux::connect_usbmux_port(dev.device_id, device_port).ok()?;
                                stream.set_nonblocking(true).ok()?;
                                Some(stream)
                            });
                            let mux_std = tokio::select! {
                                _ = conn_shutdown.changed() => return,
                                res = mux_fut => res.ok().flatten(),
                            };
                            if let Some(std_unix) = mux_std
                                && let Ok(mut mux) = tokio::net::UnixStream::from_std(std_unix)
                            {
                                tokio::select! {
                                    _ = conn_shutdown.changed() => {}
                                    _ = tokio::io::copy_bidirectional(&mut tcp, &mut mux) => {}
                                }
                            }
                        });
                    }
                });
                if let Ok(mut map) = self.active_forwards.lock() {
                    if let Some(prev) = map.insert(
                        id.to_owned(),
                        ActiveForward {
                            listener: listener_handle,
                            shutdown: shutdown_tx,
                        },
                    ) {
                        prev.stop();
                    }
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    pub fn list_port_forwards(&self, udid: &str) -> Result<Vec<IphonePortForward>, AppError> {
        usbmux::validate_udid(udid)?;
        let _op_guard = self
            .forwards_op_lock
            .lock()
            .map_err(|_| AppError::new("E_UNKNOWN", "forwards_lock_poisoned"))?;
        let mut items = self.db.with(|conn| {
            let mut stmt = conn.prepare_cached(
                "SELECT id, udid, label, local_port, device_port, enabled
                 FROM iphone_port_forwards WHERE udid = ?1 ORDER BY created_at DESC",
            )?;
            let rows = stmt.query_map([udid], |r| {
                Ok(IphonePortForward {
                    active: false,
                    id: r.get(0)?,
                    udid: r.get(1)?,
                    label: r.get(2)?,
                    local_port: r.get::<_, i64>(3)?.clamp(1, 65535) as u16,
                    device_port: r.get::<_, i64>(4)?.clamp(1, 65535) as u16,
                    enabled: r.get::<_, i64>(5)? != 0,
                })
            })?;
            Ok(rows.collect::<Result<Vec<_>, _>>()?)
        })?;

        for item in &mut items {
            if item.enabled && !self.is_forward_running(&item.id) {
                let _ = self.spawn_port_forward_listener(
                    &item.id,
                    &item.udid,
                    item.local_port,
                    item.device_port,
                );
            }
            item.active = self.is_forward_running(&item.id);
        }
        Ok(items)
    }

    /// Persist and start a real `127.0.0.1:<local_port>` -> `usbmuxd:<device_port>` TCP relay task.
    pub fn add_port_forward(
        &self,
        udid: &str,
        label: &str,
        local_port: u16,
        device_port: u16,
    ) -> Result<IphonePortForward, AppError> {
        usbmux::validate_udid(udid)?;
        if label.trim().is_empty() || label.len() > 128 {
            return Err(AppError::new("E_INVALID_ARG", "invalid_forward_label"));
        }
        if local_port < 1024 || device_port == 0 {
            return Err(AppError::new("E_INVALID_ARG", "invalid_port_range"));
        }

        let _op_guard = self
            .forwards_op_lock
            .lock()
            .map_err(|_| AppError::new("E_UNKNOWN", "forwards_lock_poisoned"))?;
        let id = uuid::Uuid::new_v4().to_string();
        let active = self.spawn_port_forward_listener(&id, udid, local_port, device_port)?;

        let now = chrono::Utc::now().timestamp();
        let insert_res = self.db.with(|conn| {
            conn.execute(
                "INSERT INTO iphone_port_forwards(id, udid, label, local_port, device_port, enabled, created_at)
                 VALUES(?1, ?2, ?3, ?4, ?5, 1, ?6)",
                params![
                    id,
                    udid,
                    label.trim(),
                    i64::from(local_port),
                    i64::from(device_port),
                    now
                ],
            )?;
            Ok(())
        });
        if let Err(err) = insert_res {
            if let Ok(mut map) = self.active_forwards.lock()
                && let Some(fwd) = map.remove(&id)
            {
                fwd.stop();
            }
            return Err(err);
        }

        Ok(IphonePortForward {
            id,
            udid: udid.to_owned(),
            label: label.trim().to_owned(),
            local_port,
            device_port,
            enabled: true,
            active,
        })
    }

    pub fn remove_port_forward(&self, id: &str) -> Result<(), AppError> {
        let _op_guard = self
            .forwards_op_lock
            .lock()
            .map_err(|_| AppError::new("E_UNKNOWN", "forwards_lock_poisoned"))?;
        self.db.with(|conn| {
            conn.execute("DELETE FROM iphone_port_forwards WHERE id = ?1", [id])?;
            Ok(())
        })?;
        if let Ok(mut map) = self.active_forwards.lock()
            && let Some(fwd) = map.remove(id)
        {
            fwd.stop();
        }
        Ok(())
    }

    pub fn syslog_entries(&self) -> Vec<IphoneSyslogEntry> {
        self.syslog
            .lock()
            .map(|b| b.iter().cloned().collect())
            .unwrap_or_default()
    }

    pub fn syslog_clear(&self) {
        if let Ok(mut b) = self.syslog.lock() {
            b.clear();
        }
    }
}

fn dir_files_bytes(dir: &Path) -> u64 {
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(dir) {
        for entry in entries.flatten() {
            if let Ok(meta) = entry.metadata() {
                if meta.is_file() {
                    total = total.saturating_add(meta.len());
                } else if meta.is_dir() {
                    total = total.saturating_add(dir_files_bytes(&entry.path()));
                }
            }
        }
    }
    total
}

/// Private `0o700` temporary directory removed automatically on drop.
struct PrivateTempDir(PathBuf);

impl PrivateTempDir {
    fn create(prefix: &str) -> Result<Self, AppError> {
        Self::create_in(&std::env::temp_dir(), prefix)
    }

    fn create_in(parent: &Path, prefix: &str) -> Result<Self, AppError> {
        let dir = parent.join(format!("{prefix}{}", uuid::Uuid::new_v4()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir)?;
        Ok(Self(dir))
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for PrivateTempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// RAII `ifuse` mount backed by a private `0o700` temporary directory; always unmounts on drop.
struct MountedAfcDir {
    mount_point: PathBuf,
}

impl MountedAfcDir {
    fn mount_media(udid: &str) -> Result<Self, AppError> {
        Self::mount_with_args(&["-u", udid])
    }

    fn mount_documents(udid: &str, bundle_id: &str) -> Result<Self, AppError> {
        Self::mount_with_args(&["-u", udid, "--documents", bundle_id])
    }

    fn mount_with_args(prefix_args: &[&str]) -> Result<Self, AppError> {
        let dir = std::env::temp_dir().join(format!("opennavo-afc-{}", uuid::Uuid::new_v4()));
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&dir)?;
        let dir_str = dir.display().to_string();
        let mut args: Vec<&str> = prefix_args.to_vec();
        args.push(&dir_str);
        if let Err(err) = usbmux::run_helper_arg_array("ifuse", &args) {
            let _ = fs::remove_dir(&dir);
            return Err(err);
        }
        Ok(Self { mount_point: dir })
    }

    fn path(&self) -> &Path {
        &self.mount_point
    }
}

impl Drop for MountedAfcDir {
    fn drop(&mut self) {
        let target = self.mount_point.display().to_string();
        let unmounted = std::process::Command::new("/sbin/umount")
            .arg(&target)
            .status()
            .is_ok_and(|s| s.success());
        if !unmounted {
            let diskutil_ok = std::process::Command::new("/usr/sbin/diskutil")
                .args(["unmount", &target])
                .status()
                .is_ok_and(|s| s.success());
            if !diskutil_ok {
                let _ = std::process::Command::new("/usr/sbin/diskutil")
                    .args(["unmount", "force", &target])
                    .status();
            }
        }
        let _ = fs::remove_dir(&self.mount_point);
    }
}

fn is_valid_dcim_remote_path(path: &str) -> bool {
    if !path.starts_with("/DCIM/")
        || path.len() > 512
        || path.contains('\0')
        || path.contains('\\')
        || path.chars().any(char::is_control)
    {
        return false;
    }
    let rel = &path["/DCIM/".len()..];
    !rel.is_empty()
        && rel
            .split('/')
            .all(|seg| !seg.is_empty() && seg != "." && seg != "..")
}

fn iphone_photo_thumb_cache_path(
    cache_dir: &Path,
    udid: &str,
    item: &IphonePhotoThumbRequest,
) -> PathBuf {
    let key = format!(
        "{udid}\0{}\0{}\0{}",
        item.remote_path, item.size_bytes, item.captured_at
    );
    let digest = crypto::sha256_bytes(key.as_bytes());
    cache_dir.join(format!("{}.jpg", &digest[..24]))
}

fn is_valid_jpeg_bytes(bytes: &[u8]) -> bool {
    bytes.len() >= 16 && bytes.starts_with(b"\xFF\xD8\xFF")
}

fn write_bytes_atomically(dest: &Path, bytes: &[u8]) -> bool {
    let Some(parent) = dest.parent() else {
        return false;
    };
    let tmp = parent.join(format!(".thumb-{}.tmp", uuid::Uuid::new_v4()));
    if fs::write(&tmp, bytes).is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    if fs::rename(&tmp, dest).is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    true
}

/// Query an image's longest edge in pixels via macOS `/usr/bin/sips -g pixelWidth -g pixelHeight`
/// so small images are never upscaled when generating thumbnails or previews.
fn probe_image_max_dimension(src: &Path) -> Option<u32> {
    let sips = Path::new("/usr/bin/sips");
    if !sips.is_file() {
        return None;
    }
    let mut cmd = std::process::Command::new(sips);
    cmd.args(["-g", "pixelWidth", "-g", "pixelHeight"]).arg(src);
    let out = usbmux::run_command_with_timeout(cmd, "sips", Duration::from_secs(2)).ok()?;
    if !out.success {
        return None;
    }
    let mut max_dim: Option<u32> = None;
    for line in out.stdout.lines() {
        let trimmed = line.trim();
        for prefix in ["pixelWidth:", "pixelHeight:"] {
            if let Some(rest) = trimmed.strip_prefix(prefix)
                && let Ok(val) = rest.trim().parse::<u32>()
                && val > 0
            {
                max_dim = Some(max_dim.map_or(val, |m| m.max(val)));
            }
        }
    }
    max_dim
}

fn run_sips_jpeg_sized(
    src: &Path,
    dest: &Path,
    max_px: u32,
    quality: u8,
    timeout: Duration,
) -> bool {
    let sips = Path::new("/usr/bin/sips");
    if !sips.is_file() {
        return false;
    }
    let Some(parent) = dest.parent() else {
        return false;
    };
    let tmp = parent.join(format!(".thumb-{}.jpg", uuid::Uuid::new_v4()));
    let max_str = max_px.to_string();
    let qual_str = quality.to_string();
    let should_downscale = probe_image_max_dimension(src).is_none_or(|dim| dim > max_px);
    let mut cmd = std::process::Command::new(sips);
    if should_downscale {
        cmd.args(["-Z", &max_str]);
    }
    cmd.args(["-s", "format", "jpeg", "-s", "formatOptions", &qual_str])
        .arg(src)
        .arg("--out")
        .arg(&tmp);
    let ok = usbmux::run_command_with_timeout(cmd, "sips", timeout).is_ok_and(|out| out.success);
    if !ok {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    let valid = fs::read(&tmp).ok().is_some_and(|b| is_valid_jpeg_bytes(&b));
    if !valid {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    if fs::rename(&tmp, dest).is_err() {
        let _ = fs::remove_file(&tmp);
        return false;
    }
    true
}

fn run_sips_jpeg_thumb(src: &Path, dest: &Path) -> bool {
    run_sips_jpeg_sized(src, dest, 480, 78, Duration::from_secs(4))
}

/// Evict oldest regular cache files until both file count and total bytes stay within bounds,
/// never deleting `protect` (e.g. the newly written preview file). Also reaps orphaned hidden
/// `.preview-*` / `.thumb-*` temp files whose `mtime` is older than `orphan_max_age`.
fn prune_cache_dir_with_orphan_age(
    dir: &Path,
    max_files: usize,
    max_bytes: u64,
    protect: Option<&Path>,
    orphan_max_age: Duration,
) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        let path = entry.path();
        let name = entry.file_name();
        let name_str = name.to_string_lossy();
        let mtime = meta.modified().unwrap_or(std::time::UNIX_EPOCH);
        if name_str.starts_with('.') {
            if (name_str.starts_with(".preview-") || name_str.starts_with(".thumb-"))
                && mtime.elapsed().unwrap_or(Duration::ZERO) >= orphan_max_age
            {
                let _ = fs::remove_file(&path);
            }
            continue;
        }
        files.push((mtime, meta.len(), path));
    }
    let mut total_files = files.len();
    let mut total_bytes: u64 = files.iter().map(|(_, len, _)| *len).sum();
    if total_files <= max_files && total_bytes <= max_bytes {
        return;
    }
    files.sort_by_key(|(mtime, _, _)| *mtime);
    for (_, len, old_path) in files {
        if total_files <= max_files && total_bytes <= max_bytes {
            break;
        }
        if protect.is_some_and(|p| p == old_path.as_path()) {
            continue;
        }
        if fs::remove_file(&old_path).is_ok() {
            total_files = total_files.saturating_sub(1);
            total_bytes = total_bytes.saturating_sub(len);
        }
    }
}

fn prune_cache_dir(dir: &Path, max_files: usize, max_bytes: u64, protect: Option<&Path>) {
    prune_cache_dir_with_orphan_age(dir, max_files, max_bytes, protect, ORPHAN_TEMP_MAX_AGE);
}

fn render_thumbnail_to_jpeg(src: &Path, is_video: bool, dest: &Path) -> bool {
    if !is_video {
        return run_sips_jpeg_thumb(src, dest);
    }
    let qlmanage = Path::new("/usr/bin/qlmanage");
    if !qlmanage.is_file() {
        return false;
    }
    let Ok(ql_dir) = PrivateTempDir::create("opennavo-ql-") else {
        return false;
    };
    let mut cmd = std::process::Command::new(qlmanage);
    cmd.args(["-t", "-s", "480", "-o"])
        .arg(ql_dir.path())
        .arg(src);
    let ok = usbmux::run_command_with_timeout(cmd, "qlmanage", Duration::from_secs(4))
        .is_ok_and(|out| out.success);
    if !ok {
        return false;
    }
    let Some(file_name) = src.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    let generated = ql_dir.path().join(format!("{file_name}.png"));
    if generated.is_file() {
        return run_sips_jpeg_thumb(&generated, dest);
    }
    false
}

fn try_fetch_ios_cached_thumb(
    afc: &mut usbmux::AfcClient,
    remote_path: &str,
    stage_dir: &Path,
    dest: &Path,
) -> bool {
    let Some(rel) = remote_path.strip_prefix("/DCIM/") else {
        return false;
    };
    let thumb_dir = format!("/PhotoData/Thumbnails/V2/DCIM/{rel}");
    let Ok(Some(entries)) = afc.read_dir(&thumb_dir) else {
        return false;
    };
    let preferred = ["5005.JPG", "5003.JPG", "5001.JPG"];
    let chosen = preferred
        .iter()
        .find_map(|p| entries.iter().find(|e| e.eq_ignore_ascii_case(p)))
        .or_else(|| {
            entries.iter().find(|e| {
                let lower = e.to_ascii_lowercase();
                lower.ends_with(".jpg") || lower.ends_with(".jpeg") || lower.ends_with(".png")
            })
        });
    let Some(entry_name) = chosen else {
        return false;
    };
    let thumb_remote = format!("{thumb_dir}/{entry_name}");
    let Ok(Some(bytes)) = afc.read_file_bytes(&thumb_remote, MAX_IOS_THUMB_BYTES) else {
        return false;
    };
    if is_valid_jpeg_bytes(&bytes) {
        return write_bytes_atomically(dest, &bytes);
    }
    if usbmux::is_valid_png_icon(&bytes) {
        let tmp_png = stage_dir.join(format!("{}.png", uuid::Uuid::new_v4()));
        if fs::write(&tmp_png, &bytes).is_ok() {
            let ok = run_sips_jpeg_thumb(&tmp_png, dest);
            let _ = fs::remove_file(&tmp_png);
            return ok;
        }
    }
    false
}

fn classify_photo_kind(ext: &str, has_live_companion: bool) -> Option<IphonePhotoKind> {
    match ext {
        "mov" | "mp4" | "m4v" => Some(IphonePhotoKind::Video),
        "dng" => Some(IphonePhotoKind::ProRaw),
        "png" => Some(IphonePhotoKind::Screenshot),
        "heic" | "heif" | "jpg" | "jpeg" => Some(if has_live_companion {
            IphonePhotoKind::LivePhoto
        } else {
            IphonePhotoKind::Photo
        }),
        _ => None,
    }
}

fn should_fallback_legacy_cli(out: &usbmux::HelperOutput) -> bool {
    let combined = format!("{} {}", out.stderr, out.stdout).to_ascii_lowercase();
    combined.contains("unknown option")
        || combined.contains("invalid option")
        || combined.contains("unrecognized option")
        || combined.contains("usage:")
}

fn ideviceinstaller_list_args(udid: &str, network: bool, legacy: bool) -> Vec<&str> {
    if legacy {
        usbmux::device_helper_args(udid, network, &["-l", "-o", "xml"])
    } else {
        usbmux::device_helper_args(udid, network, &["list", "--xml"])
    }
}

fn ideviceinstaller_uninstall_args<'a>(
    udid: &'a str,
    bundle_id: &'a str,
    network: bool,
    legacy: bool,
) -> Vec<&'a str> {
    if legacy {
        usbmux::device_helper_args(udid, network, &["-U", bundle_id])
    } else {
        usbmux::device_helper_args(udid, network, &["uninstall", bundle_id])
    }
}

fn run_ideviceinstaller_list(udid: &str, network: bool) -> Result<String, AppError> {
    let modern = ideviceinstaller_list_args(udid, network, false);
    let out = usbmux::run_helper_output("ideviceinstaller", &modern)?;
    if out.success {
        return Ok(out.stdout);
    }
    if should_fallback_legacy_cli(&out) {
        let legacy = ideviceinstaller_list_args(udid, network, true);
        return usbmux::run_helper_arg_array("ideviceinstaller", &legacy);
    }
    let detail = if out.stderr.trim().is_empty() {
        out.stdout.trim().to_owned()
    } else {
        out.stderr.trim().to_owned()
    };
    Err(AppError::new("E_IPHONE_PROTOCOL", "ideviceinstaller").with_detail(detail))
}

fn run_ideviceinstaller_uninstall(
    udid: &str,
    bundle_id: &str,
    network: bool,
) -> Result<(), AppError> {
    let modern = ideviceinstaller_uninstall_args(udid, bundle_id, network, false);
    let out = usbmux::run_helper_output_with_timeout(
        "ideviceinstaller",
        &modern,
        usbmux::HELPER_TIMEOUT_TRANSFER,
    )?;
    if out.success {
        return Ok(());
    }
    if should_fallback_legacy_cli(&out) {
        let legacy = ideviceinstaller_uninstall_args(udid, bundle_id, network, true);
        let _ = usbmux::run_helper_arg_array_with_timeout(
            "ideviceinstaller",
            &legacy,
            usbmux::HELPER_TIMEOUT_TRANSFER,
        )?;
        return Ok(());
    }
    let detail = if out.stderr.trim().is_empty() {
        out.stdout.trim().to_owned()
    } else {
        out.stderr.trim().to_owned()
    };
    Err(AppError::new("E_IPHONE_PROTOCOL", "ideviceinstaller").with_detail(detail))
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AfcFileInfo {
    size_bytes: u64,
    modified_at: i64,
    is_dir: bool,
    is_reg: bool,
}

/// Detect upstream `afcclient` (including libimobiledevice 1.4.0 mixed-case `Error:`) failure lines
/// even when command-mode returns exit code 0.
fn is_afc_error_text(text: &str) -> bool {
    text.lines().any(|line| {
        let lower = line.trim().to_ascii_lowercase();
        lower.starts_with("error:")
            || lower.starts_with("error ")
            || lower.starts_with("could not ")
            || lower.starts_with("unable to ")
            || lower.starts_with("failed to ")
            || lower.starts_with("afc error")
            || lower.starts_with("no device found")
            || lower.starts_with("usage:")
            || lower.contains("afc_e_")
    })
}

/// Execute `afcclient` while catching upstream command-mode errors that still exit with status 0.
fn run_afcclient_with_timeout(args: &[&str], timeout: Duration) -> Result<String, AppError> {
    let out = usbmux::run_helper_output_with_timeout("afcclient", args, timeout)?;
    if !out.success || is_afc_error_text(&out.stderr) || is_afc_error_text(&out.stdout) {
        let detail = if !out.stderr.trim().is_empty() {
            out.stderr.trim().to_owned()
        } else {
            out.stdout.trim().to_owned()
        };
        return Err(AppError::new("E_IPHONE_PROTOCOL", "afcclient").with_detail(detail));
    }
    Ok(out.stdout)
}

fn run_afcclient(args: &[&str]) -> Result<String, AppError> {
    run_afcclient_with_timeout(args, usbmux::HELPER_TIMEOUT_DEFAULT)
}

fn parse_afc_ls(raw: &str) -> Result<Vec<String>, AppError> {
    if is_afc_error_text(raw) {
        return Err(AppError::new("E_IPHONE_PROTOCOL", "afcclient_ls_error")
            .with_detail(raw.trim().to_owned()));
    }
    let mut names = Vec::new();
    for line in raw.lines() {
        let name = line.trim();
        if name.is_empty() || name == "." || name == ".." {
            continue;
        }
        names.push(name.to_owned());
    }
    Ok(names)
}

fn normalize_afc_mtime(raw: i64) -> i64 {
    if raw > 1_000_000_000_000 {
        raw / 1_000_000_000
    } else {
        raw
    }
}

fn json_u64(val: &serde_json::Value) -> Option<u64> {
    val.as_u64()
        .or_else(|| val.as_i64().and_then(|n| u64::try_from(n).ok()))
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
}

fn json_i64(val: &serde_json::Value) -> Option<i64> {
    val.as_i64()
        .or_else(|| val.as_u64().and_then(|n| i64::try_from(n).ok()))
        .or_else(|| val.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
}

/// Parse `afcclient info` output: upstream outputs JSON by default (`{"st_size": ..., "st_ifmt": ...}`),
/// with a strict key-value fallback. Fails instead of fabricating `0` bytes on unparseable/error output.
fn parse_afc_info(raw: &str) -> Result<AfcFileInfo, AppError> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || is_afc_error_text(trimmed) {
        return Err(AppError::new("E_IPHONE_PROTOCOL", "afcclient_info_error")
            .with_detail(trimmed.to_owned()));
    }
    if trimmed.starts_with('{') {
        let val: serde_json::Value = serde_json::from_str(trimmed).map_err(|e| {
            AppError::new("E_IPHONE_PROTOCOL", "afcclient_info_json").with_detail(e.to_string())
        })?;
        let obj = val
            .as_object()
            .ok_or_else(|| AppError::new("E_IPHONE_PROTOCOL", "afcclient_info_object"))?;
        let ifmt = obj.get("st_ifmt").and_then(|v| v.as_str()).unwrap_or("");
        let size_bytes = obj.get("st_size").and_then(json_u64);
        let modified_at = obj
            .get("st_mtime")
            .and_then(json_i64)
            .map(normalize_afc_mtime)
            .unwrap_or(0);
        if size_bytes.is_none() && ifmt.is_empty() {
            return Err(AppError::new(
                "E_IPHONE_PROTOCOL",
                "afcclient_info_incomplete",
            ));
        }
        return Ok(AfcFileInfo {
            size_bytes: size_bytes.unwrap_or(0),
            modified_at,
            is_dir: ifmt == "S_IFDIR",
            is_reg: ifmt.is_empty() || ifmt == "S_IFREG",
        });
    }

    let mut size_bytes: Option<u64> = None;
    let mut modified_at: i64 = 0;
    let mut ifmt = String::new();
    for line in trimmed.lines() {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim();
            let val = v.trim();
            match key {
                "st_size" => size_bytes = val.parse().ok(),
                "st_mtime" => {
                    if let Ok(n) = val.parse::<i64>() {
                        modified_at = normalize_afc_mtime(n);
                    }
                }
                "st_ifmt" => ifmt = val.to_owned(),
                _ => {}
            }
        }
    }
    if size_bytes.is_none() && ifmt.is_empty() {
        return Err(AppError::new(
            "E_IPHONE_PROTOCOL",
            "afcclient_info_unparsed",
        ));
    }
    Ok(AfcFileInfo {
        size_bytes: size_bytes.unwrap_or(0),
        modified_at,
        is_dir: ifmt == "S_IFDIR",
        is_reg: ifmt.is_empty() || ifmt == "S_IFREG",
    })
}

fn pull_afc_file_verified(
    udid: &str,
    network: bool,
    remote_path: &str,
    filename: &str,
    expected_size: Option<u64>,
    staging_dir: &Path,
) -> Result<PathBuf, AppError> {
    let safe_name = Path::new(filename)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("media.bin");
    let local_tmp = staging_dir.join(format!("{}-{}", uuid::Uuid::new_v4(), safe_name));
    let local_str = local_tmp.display().to_string();
    let get_args = usbmux::device_helper_args(udid, network, &["get", remote_path, &local_str]);
    let res = run_afcclient_with_timeout(&get_args, usbmux::HELPER_TIMEOUT_TRANSFER);
    if let Err(err) = res {
        let _ = fs::remove_file(&local_tmp);
        return Err(err);
    }
    let meta = fs::symlink_metadata(&local_tmp)?;
    if !meta.file_type().is_file() || meta.len() == 0 {
        let _ = fs::remove_file(&local_tmp);
        return Err(AppError::new("E_CHECKSUM", "afcclient_get_empty"));
    }
    if let Some(exp) = expected_size
        && exp > 0
        && meta.len() != exp
    {
        let _ = fs::remove_file(&local_tmp);
        return Err(AppError::new("E_CHECKSUM", "afcclient_get_truncated"));
    }
    Ok(local_tmp)
}

/// Enumerate media asset groups inside a mounted `/DCIM` directory tree, keeping Live Photo `.MOV`
/// and `.AAE` edit sidecars paired inside `PhotoExportSource::companions` instead of dropping them.
/// Propagates directory read errors and attaches `info_error` for unreadable companions so no
/// incomplete Live Photo or edit group can ever enter a deletion checklist.
fn scan_dcim_dir(
    dcim_root: &Path,
    archived_records: &HashMap<String, photos::ArchivedPhotoRecord>,
    canon_root: Option<&Path>,
) -> Result<Vec<photos::PhotoExportSource>, AppError> {
    let mut results = Vec::new();
    let buckets = fs::read_dir(dcim_root)?;
    for bucket in buckets {
        let bucket = bucket?;
        let bucket_path = bucket.path();
        if !bucket_path.is_dir() {
            continue;
        }
        let bucket_name = bucket.file_name().to_string_lossy().into_owned();
        if bucket_name.starts_with('.') {
            continue;
        }
        let children = fs::read_dir(&bucket_path)?;

        struct LocalEntry {
            name: String,
            path: PathBuf,
            size_bytes: u64,
            captured_at: i64,
            info_error: Option<String>,
        }

        let mut files: Vec<LocalEntry> = Vec::new();
        let mut mov_companions: HashMap<String, Vec<LocalEntry>> = HashMap::new();
        let mut aae_companions: HashMap<String, Vec<LocalEntry>> = HashMap::new();
        let mut still_stems: HashSet<String> = HashSet::new();

        for child in children {
            let child = child?;
            let p = child.path();
            let name = child.file_name().to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let stem = p
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_uppercase();
            let ext = p
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();

            let entry = match fs::symlink_metadata(&p) {
                Ok(meta) => {
                    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                        continue;
                    }
                    let captured_at = meta
                        .modified()
                        .ok()
                        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0);
                    LocalEntry {
                        name,
                        path: p,
                        size_bytes: meta.len(),
                        captured_at,
                        info_error: None,
                    }
                }
                Err(err) => LocalEntry {
                    name,
                    path: p,
                    size_bytes: 0,
                    captured_at: 0,
                    info_error: Some(format!("stat_failed:{err}")),
                },
            };

            match ext.as_str() {
                "aae" => {
                    aae_companions.entry(stem).or_default().push(entry);
                    continue;
                }
                "mov" => {
                    if entry.info_error.is_some() || entry.size_bytes < 15 * 1024 * 1024 {
                        mov_companions
                            .entry(stem.clone())
                            .or_default()
                            .push(LocalEntry {
                                name: entry.name.clone(),
                                path: entry.path.clone(),
                                size_bytes: entry.size_bytes,
                                captured_at: entry.captured_at,
                                info_error: entry.info_error.clone(),
                            });
                    }
                }
                "heic" | "heif" | "jpg" | "jpeg" => {
                    still_stems.insert(stem.clone());
                }
                _ => {}
            }
            files.push(entry);
        }

        for entry in files {
            let stem = entry
                .path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_uppercase();
            let ext = entry
                .path
                .extension()
                .and_then(|s| s.to_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let is_still = matches!(ext.as_str(), "heic" | "heif" | "jpg" | "jpeg");
            // Live Photo MOV companion is attached to its still image asset group (not standalone).
            if ext == "mov"
                && still_stems.contains(&stem)
                && (entry.info_error.is_some() || entry.size_bytes < 15 * 1024 * 1024)
            {
                continue;
            }
            let has_live_mov = is_still && mov_companions.contains_key(&stem);
            let Some(kind) = classify_photo_kind(&ext, has_live_mov) else {
                continue;
            };
            let remote_path = format!("/DCIM/{bucket_name}/{}", entry.name);

            let mut companions = Vec::new();
            if has_live_mov && let Some(movs) = mov_companions.get(&stem) {
                for c in movs {
                    companions.push(photos::PhotoCompanionSource {
                        remote_path: format!("/DCIM/{bucket_name}/{}", c.name),
                        filename: c.name.clone(),
                        local_path: c.info_error.is_none().then(|| c.path.clone()),
                        expected_size: c.info_error.is_none().then_some(c.size_bytes),
                        captured_at: c.info_error.is_none().then_some(c.captured_at),
                        info_error: c.info_error.clone(),
                    });
                }
            }
            if let Some(aaes) = aae_companions.get(&stem) {
                for c in aaes {
                    companions.push(photos::PhotoCompanionSource {
                        remote_path: format!("/DCIM/{bucket_name}/{}", c.name),
                        filename: c.name.clone(),
                        local_path: c.info_error.is_none().then(|| c.path.clone()),
                        expected_size: c.info_error.is_none().then_some(c.size_bytes),
                        captured_at: c.info_error.is_none().then_some(c.captured_at),
                        info_error: c.info_error.clone(),
                    });
                }
            }

            let mut src = photos::PhotoExportSource {
                item: IphonePhotoItem {
                    id: remote_path.clone(),
                    archived: false,
                    remote_path,
                    filename: entry.name,
                    kind,
                    size_bytes: entry.size_bytes,
                    captured_at: entry.captured_at,
                    icloud_only: entry.info_error.is_none() && entry.size_bytes == 0,
                    has_edit_pair: aae_companions.contains_key(&stem),
                    width: 0,
                    height: 0,
                },
                local_path: entry.info_error.is_none().then_some(entry.path),
                companions,
                info_error: entry.info_error,
            };
            src.item.archived = photos::is_group_archived(
                archived_records,
                canon_root,
                &src,
                IphonePhotoExportMode::KeepOriginals,
                photos::ArchiveCheckMode::MetadataFast,
            );
            results.push(src);
        }
    }
    results.sort_by_key(|src| std::cmp::Reverse(src.item.captured_at));
    Ok(results)
}

/// Assemble `PhotoExportSource` groups for a single AFC `/DCIM/<bucket>` listing using an
/// injectable `info_lookup` closure (shared by real `afcclient` and unit tests).
/// Crucial invariant: if a visible `.MOV` or `.AAE` (or primary media file) fails `info`, NEVER
/// drop it silently — preserve an `info_error` on the companion/item so export reports a retryable
/// error and refuses to emit an incomplete deletion checklist!
fn build_afc_bucket_sources(
    bucket: &str,
    file_names: Vec<String>,
    mut info_lookup: impl FnMut(&str) -> Result<AfcFileInfo, AppError>,
    archived_records: &HashMap<String, photos::ArchivedPhotoRecord>,
    canon_root: Option<&Path>,
) -> Vec<photos::PhotoExportSource> {
    struct AfcScannedEntry {
        name: String,
        remote_path: String,
        info: Option<AfcFileInfo>,
        info_error: Option<String>,
    }

    let dir_path = format!("/DCIM/{bucket}");
    let mut entries: Vec<AfcScannedEntry> = Vec::new();
    let mut mov_companions: HashMap<String, Vec<AfcScannedEntry>> = HashMap::new();
    let mut aae_companions: HashMap<String, Vec<AfcScannedEntry>> = HashMap::new();
    let mut still_stems: HashSet<String> = HashSet::new();

    for name in file_names {
        if name.starts_with('.') {
            continue;
        }
        let stem = Path::new(&name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_uppercase();
        let ext = Path::new(&name)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_media_or_sidecar = ext == "aae" || classify_photo_kind(&ext, false).is_some();
        if !is_media_or_sidecar {
            continue;
        }
        let remote_path = format!("{dir_path}/{name}");
        let scanned = match info_lookup(&remote_path) {
            Ok(info) => {
                if info.is_dir || !info.is_reg {
                    continue;
                }
                AfcScannedEntry {
                    name,
                    remote_path,
                    info: Some(info),
                    info_error: None,
                }
            }
            Err(err) => {
                let detail = err
                    .detail
                    .as_deref()
                    .filter(|d| !d.is_empty())
                    .map(|d| format!("{}: {d}", err.message))
                    .unwrap_or(err.message);
                AfcScannedEntry {
                    name,
                    remote_path,
                    info: None,
                    info_error: Some(detail),
                }
            }
        };

        match ext.as_str() {
            "aae" => {
                aae_companions.entry(stem).or_default().push(scanned);
                continue;
            }
            "mov" => {
                // Attach both known short Live Photo MOVs AND unverified MOVs (info failed)
                // so a Live Photo companion whose `info` failed can NEVER be silently dropped!
                let eligible_companion = scanned
                    .info
                    .as_ref()
                    .is_none_or(|i| i.size_bytes < 15 * 1024 * 1024);
                if eligible_companion {
                    mov_companions
                        .entry(stem.clone())
                        .or_default()
                        .push(AfcScannedEntry {
                            name: scanned.name.clone(),
                            remote_path: scanned.remote_path.clone(),
                            info: scanned.info.clone(),
                            info_error: scanned.info_error.clone(),
                        });
                }
            }
            "heic" | "heif" | "jpg" | "jpeg" => {
                still_stems.insert(stem.clone());
            }
            _ => {}
        }
        entries.push(scanned);
    }

    let mut sources = Vec::new();
    for entry in entries {
        let stem = Path::new(&entry.name)
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_uppercase();
        let ext = Path::new(&entry.name)
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let is_still = matches!(ext.as_str(), "heic" | "heif" | "jpg" | "jpeg");
        let is_attached_live_mov = ext == "mov"
            && still_stems.contains(&stem)
            && entry
                .info
                .as_ref()
                .is_none_or(|i| i.size_bytes < 15 * 1024 * 1024);
        if is_attached_live_mov {
            continue;
        }
        let has_live_mov = is_still && mov_companions.contains_key(&stem);
        let Some(kind) = classify_photo_kind(&ext, has_live_mov) else {
            continue;
        };
        let mut companions = Vec::new();
        if has_live_mov && let Some(movs) = mov_companions.get(&stem) {
            for c in movs {
                companions.push(photos::PhotoCompanionSource {
                    remote_path: c.remote_path.clone(),
                    filename: c.name.clone(),
                    local_path: None,
                    expected_size: c.info.as_ref().map(|i| i.size_bytes),
                    captured_at: c.info.as_ref().map(|i| i.modified_at),
                    info_error: c.info_error.clone(),
                });
            }
        }
        if let Some(aaes) = aae_companions.get(&stem) {
            for c in aaes {
                companions.push(photos::PhotoCompanionSource {
                    remote_path: c.remote_path.clone(),
                    filename: c.name.clone(),
                    local_path: None,
                    expected_size: c.info.as_ref().map(|i| i.size_bytes),
                    captured_at: c.info.as_ref().map(|i| i.modified_at),
                    info_error: c.info_error.clone(),
                });
            }
        }
        let size_bytes = entry.info.as_ref().map_or(0, |i| i.size_bytes);
        let captured_at = entry.info.as_ref().map_or(0, |i| i.modified_at);
        let icloud_only = entry.info_error.is_none() && size_bytes == 0;
        let mut src = photos::PhotoExportSource {
            item: IphonePhotoItem {
                id: entry.remote_path.clone(),
                archived: false,
                remote_path: entry.remote_path,
                filename: entry.name,
                kind,
                size_bytes,
                captured_at,
                icloud_only,
                has_edit_pair: aae_companions.contains_key(&stem),
                width: 0,
                height: 0,
            },
            local_path: None,
            companions,
            info_error: entry.info_error,
        };
        src.item.archived = photos::is_group_archived(
            archived_records,
            canon_root,
            &src,
            IphonePhotoExportMode::KeepOriginals,
            photos::ArchiveCheckMode::MetadataFast,
        );
        sources.push(src);
    }
    sources
}

fn list_dcim_via_afcclient(
    udid: &str,
    network: bool,
    archived_records: &HashMap<String, photos::ArchivedPhotoRecord>,
    canon_root: Option<&Path>,
) -> Result<Vec<photos::PhotoExportSource>, AppError> {
    let dcim_ls_args = usbmux::device_helper_args(udid, network, &["ls", "/DCIM"]);
    let buckets_raw = run_afcclient(&dcim_ls_args)?;
    let buckets = parse_afc_ls(&buckets_raw)?;
    let mut sources = Vec::new();
    for bucket in buckets {
        if bucket.starts_with('.') {
            continue;
        }
        let dir_path = format!("/DCIM/{bucket}");
        // Verify whether the entry is a directory; propagate AFC errors instead of skipping silently!
        let bucket_info_args = usbmux::device_helper_args(udid, network, &["info", &dir_path]);
        let bucket_info_raw = run_afcclient(&bucket_info_args)?;
        let bucket_info = parse_afc_info(&bucket_info_raw)?;
        if !bucket_info.is_dir {
            continue;
        }
        let ls_args = usbmux::device_helper_args(udid, network, &["ls", &dir_path]);
        let files_raw = run_afcclient(&ls_args)?;
        let file_names = parse_afc_ls(&files_raw)?;
        let bucket_sources = build_afc_bucket_sources(
            &bucket,
            file_names,
            |remote_path| {
                let info_args = usbmux::device_helper_args(udid, network, &["info", remote_path]);
                let raw = run_afcclient(&info_args)?;
                parse_afc_info(&raw)
            },
            archived_records,
            canon_root,
        );
        sources.extend(bucket_sources);
    }
    sources.sort_by_key(|src| std::cmp::Reverse(src.item.captured_at));
    Ok(sources)
}

fn summarize_photo_items(
    dest_dir: String,
    items: Vec<IphonePhotoItem>,
) -> IphonePhotoArchiveSummary {
    let total_count = items.len() as u64;
    let unarchived_count = items
        .iter()
        .filter(|i| !i.archived && !i.icloud_only)
        .count() as u64;
    let unarchived_bytes = items
        .iter()
        .filter(|i| !i.archived && !i.icloud_only)
        .fold(0u64, |acc, i| acc.saturating_add(i.size_bytes));
    let icloud_only_count = items.iter().filter(|i| i.icloud_only).count() as u64;
    let video_count = items
        .iter()
        .filter(|i| i.kind == IphonePhotoKind::Video)
        .count() as u64;
    let live_count = items
        .iter()
        .filter(|i| i.kind == IphonePhotoKind::LivePhoto)
        .count() as u64;
    IphonePhotoArchiveSummary {
        dest_dir,
        total_count,
        unarchived_count,
        unarchived_bytes,
        icloud_only_count,
        video_count,
        live_count,
        icloud_photos_enabled: None,
        items,
    }
}

#[derive(Default, Clone)]
struct ProbedDeviceFacts {
    capacity_bytes: Option<u64>,
    available_bytes: Option<u64>,
    system_data_bytes: Option<u64>,
    battery_percent: Option<u8>,
    is_charging: Option<bool>,
    battery: Option<IphoneBatteryHealth>,
    wifi_sync_enabled: Option<bool>,
    developer_mode: Option<bool>,
    profile_count: Option<u32>,
    profile_detail: Option<String>,
    custom_cert_count: Option<u32>,
    cert_detail: Option<String>,
    storage_segments: Vec<IphoneStorageSegment>,
}

fn plist_u64(val: &plist::Value) -> Option<u64> {
    val.as_unsigned_integer()
        .or_else(|| val.as_signed_integer().and_then(|v| u64::try_from(v).ok()))
}

fn plist_i64(val: &plist::Value) -> Option<i64> {
    val.as_signed_integer().or_else(|| {
        val.as_unsigned_integer()
            .and_then(|v| i64::try_from(v).ok())
    })
}

fn dict_u64(dict: &plist::Dictionary, key: &str) -> Option<u64> {
    dict.get(key).and_then(plist_u64)
}

fn dict_i64(dict: &plist::Dictionary, key: &str) -> Option<i64> {
    dict.get(key).and_then(plist_i64)
}

fn query_ideviceinfo_plist(udid: &str, network: bool, domain: &str) -> Option<plist::Dictionary> {
    let args = usbmux::device_helper_args(udid, network, &["-q", domain, "-x"]);
    let xml = usbmux::run_helper_arg_array("ideviceinfo", &args).ok()?;
    plist::from_bytes::<plist::Value>(xml.as_bytes())
        .ok()?
        .into_dictionary()
}

fn query_ideviceinfo_key_u64(
    udid: &str,
    network: bool,
    domain: &str,
    key: &str,
    timeout: Duration,
) -> Option<u64> {
    let args = usbmux::device_helper_args(udid, network, &["-q", domain, "-k", key]);
    let out = usbmux::run_helper_arg_array_with_timeout("ideviceinfo", &args, timeout).ok()?;
    out.trim().parse::<u64>().ok()
}

fn query_ideviceinfo_key_bool(udid: &str, network: bool, domain: &str, key: &str) -> Option<bool> {
    let args = usbmux::device_helper_args(udid, network, &["-q", domain, "-k", key]);
    let out =
        usbmux::run_helper_arg_array_with_timeout("ideviceinfo", &args, Duration::from_secs(5))
            .ok()?;
    match out.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Some(true),
        "false" | "0" | "no" => Some(false),
        _ => None,
    }
}

#[derive(Default)]
struct StorageProbeValues {
    total_disk: Option<u64>,
    total_data: Option<u64>,
    amount_data_avail: Option<u64>,
    total_data_avail: Option<u64>,
    photos_u: Option<u64>,
    apps_u: Option<u64>,
    media_u: Option<u64>,
}

fn populate_storage_facts(facts: &mut ProbedDeviceFacts, v: StorageProbeValues) {
    let capacity = v.total_disk.or(v.total_data).or(facts.capacity_bytes);
    // On modern iOS APFS volumes, `AmountDataAvailable` reflects real free space while
    // `TotalDataAvailable` can over-report by hundreds of GB (purgeable/unallocated space).
    let available = v
        .amount_data_avail
        .or(v.total_data_avail)
        .or(facts.available_bytes);
    facts.capacity_bytes = capacity;
    facts.available_bytes = available;
    let has_any_breakdown = v.photos_u.is_some() || v.apps_u.is_some() || v.media_u.is_some();
    if let (Some(cap), Some(avail)) = (capacity, available)
        && has_any_breakdown
    {
        let used = cap.saturating_sub(avail);
        let mut segs = Vec::new();
        if let Some(photos_u) = v.photos_u
            && photos_u > 0
        {
            segs.push(IphoneStorageSegment {
                key: "photos".into(),
                bytes: photos_u,
            });
        }
        if let Some(apps_u) = v.apps_u
            && apps_u > 0
        {
            segs.push(IphoneStorageSegment {
                key: "apps".into(),
                bytes: apps_u,
            });
        }
        if let Some(media_u) = v.media_u
            && media_u > 0
        {
            segs.push(IphoneStorageSegment {
                key: "media".into(),
                bytes: media_u,
            });
        }
        // Only derive residual "system data" when all three breakdown queries actually succeeded;
        // otherwise unprobed photos/apps/media would be falsely attributed to system data.
        if let (Some(photos_u), Some(apps_u), Some(media_u)) = (v.photos_u, v.apps_u, v.media_u) {
            let known = photos_u.saturating_add(apps_u).saturating_add(media_u);
            let sys = used.saturating_sub(known);
            facts.system_data_bytes = Some(sys);
            if sys > 0 {
                segs.push(IphoneStorageSegment {
                    key: "system_data".into(),
                    bytes: sys,
                });
            }
        } else {
            facts.system_data_bytes = None;
        }
        facts.storage_segments = segs;
    }
}

/// Parse an `AppleSmartBattery` IORegistry dictionary (from `diagnostics_relay` or `idevicediagnostics`)
/// into real battery health readings. Never fabricates cycle counts, capacities, battery percent, or temperature.
fn parse_smart_battery_health(
    ioreg: &plist::Dictionary,
    fallback_percent: Option<u8>,
    fallback_charging: Option<bool>,
) -> Option<IphoneBatteryHealth> {
    let batt_data = ioreg.get("BatteryData").and_then(|v| v.as_dictionary());
    let cycle_count = dict_u64(ioreg, "CycleCount")
        .or_else(|| batt_data.and_then(|d| dict_u64(d, "CycleCount")))?
        as u32;
    let design_mah = dict_u64(ioreg, "DesignCapacity")
        .or_else(|| batt_data.and_then(|d| dict_u64(d, "DesignCapacity")))?
        as u32;
    let nominal_mah = dict_u64(ioreg, "NominalChargeCapacity")
        .or_else(|| batt_data.and_then(|d| dict_u64(d, "NominalChargeCapacity")))
        .or_else(|| dict_u64(ioreg, "AppleRawMaxCapacity"))
        .or_else(|| batt_data.and_then(|d| dict_u64(d, "AppleRawMaxCapacity")))
        .or_else(|| batt_data.and_then(|d| dict_u64(d, "FullChargeCapacity")))?
        as u32;
    if design_mah == 0 || nominal_mah == 0 {
        return None;
    }
    let health_percent = ((nominal_mah as f64 / design_mah as f64) * 100.0).clamp(0.0, 150.0);
    // Require a real observed charge percentage instead of fabricating 0% (which would also be
    // persisted to battery history when the user clicks "Record today").
    let current_percent = dict_u64(ioreg, "CurrentCapacity")
        .or_else(|| batt_data.and_then(|d| dict_u64(d, "CurrentCapacity")))
        .map(|n| n.min(100) as u8)
        .or(fallback_percent)?;
    let is_charging = ioreg
        .get("IsCharging")
        .and_then(|v| v.as_boolean())
        .or(fallback_charging)
        .unwrap_or(false);
    // Apple reports battery temperature in centi-degrees Celsius (e.g., 2950 -> 29.5 °C).
    let temperature_c = dict_u64(ioreg, "Temperature")
        .or_else(|| batt_data.and_then(|d| dict_u64(d, "Temperature")))
        .filter(|&raw| (100..=10_000).contains(&raw))
        .map(|raw| raw as f64 / 100.0);
    let power_watts = batt_data
        .and_then(|d| dict_i64(d, "BatteryPower"))
        .or_else(|| {
            ioreg
                .get("PowerTelemetryData")
                .and_then(|v| v.as_dictionary())
                .and_then(|d| dict_i64(d, "BatteryPower"))
        })
        .filter(|&mw| mw != 0)
        .map(|mw| mw.unsigned_abs() as f64 / 1000.0)
        .or_else(|| {
            let mv = dict_u64(ioreg, "Voltage")?;
            let ma = dict_i64(ioreg, "InstantAmperage")
                .or_else(|| dict_i64(ioreg, "Amperage"))?
                .unsigned_abs();
            (mv > 0 && ma > 0).then(|| (mv as f64 * ma as f64) / 1_000_000.0)
        });

    Some(IphoneBatteryHealth {
        cycle_count,
        nominal_mah,
        design_mah,
        health_percent,
        current_percent,
        is_charging,
        temperature_c,
        power_watts,
    })
}

struct ProbedProfiles {
    profile_count: u32,
    profile_detail: Option<String>,
    custom_cert_count: Option<u32>,
    cert_detail: Option<String>,
}

fn format_name_preview(names: &[String]) -> Option<String> {
    if names.is_empty() {
        return None;
    }
    const MAX_SHOWN: usize = 4;
    if names.len() <= MAX_SHOWN {
        Some(names.join(" · "))
    } else {
        Some(format!(
            "{} +{}",
            names[..MAX_SHOWN].join(" · "),
            names.len() - MAX_SHOWN
        ))
    }
}

/// Parse `com.apple.mobile.MCInstall` `GetProfileList` response into honest profile counts.
/// Note: iOS requires manually enabling full trust in Settings -> About -> Certificate Trust
/// Settings for installed root certificate profiles (Apple HT204477 / 102390). Because
/// `GetProfileList` only reports installed profile metadata and not actual Trust Store state,
/// `custom_cert_count` stays `None` (`Unknown`) rather than guessing from profile names.
fn parse_mcinstall_profiles(resp: &plist::Dictionary) -> Option<ProbedProfiles> {
    if resp.get("Status").and_then(|v| v.as_string()) != Some("Acknowledged") {
        return None;
    }
    let ordered: Vec<&str> = resp
        .get("OrderedIdentifiers")
        .and_then(|v| v.as_array())
        .map(|arr| arr.iter().filter_map(|v| v.as_string()).collect())
        .unwrap_or_default();
    if ordered.is_empty() {
        return Some(ProbedProfiles {
            profile_count: 0,
            profile_detail: None,
            custom_cert_count: None,
            cert_detail: None,
        });
    }
    let metadata = resp.get("ProfileMetadata").and_then(|v| v.as_dictionary());
    let mut all_names = Vec::with_capacity(ordered.len());
    for id in &ordered {
        let meta = metadata
            .and_then(|m| m.get(id))
            .and_then(|v| v.as_dictionary());
        let display = meta
            .and_then(|m| m.get("PayloadDisplayName"))
            .and_then(|v| v.as_string())
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(id)
            .to_owned();
        all_names.push(display);
    }
    Some(ProbedProfiles {
        profile_count: ordered.len() as u32,
        profile_detail: format_name_preview(&all_names),
        custom_cert_count: None,
        cert_detail: None,
    })
}

struct ProbeSession<'a> {
    device_id: u32,
    udid: &'a str,
    inner: Option<usbmux::LockdownTlsSession>,
    reconnects_left: u8,
}

impl<'a> ProbeSession<'a> {
    fn connect(device_id: u32, udid: &'a str) -> Option<Self> {
        let inner = usbmux::LockdownTlsSession::connect(device_id, udid)?;
        Some(Self {
            device_id,
            udid,
            inner: Some(inner),
            reconnects_left: 2,
        })
    }

    fn ensure(&mut self) -> Option<&mut usbmux::LockdownTlsSession> {
        if self.inner.as_ref().is_some_and(|s| s.is_alive()) {
            return self.inner.as_mut();
        }
        // Previous request timed out or desynced and poisoned its socket; open a fresh session
        // (up to a small cap) rather than ever reading stale replies off the old connection.
        self.inner = None;
        if self.reconnects_left == 0 {
            return None;
        }
        self.reconnects_left -= 1;
        self.inner = usbmux::LockdownTlsSession::connect(self.device_id, self.udid);
        self.inner.as_mut().filter(|s| s.is_alive())
    }

    fn get_value(
        &mut self,
        domain: Option<&str>,
        key: Option<&str>,
        timeout: Duration,
    ) -> Option<plist::Value> {
        self.ensure()?.get_value(domain, key, timeout)
    }

    fn connect_service(
        &mut self,
        service: &str,
        timeout: Duration,
    ) -> Option<usbmux::LockdownServiceStream> {
        self.ensure()?.connect_service(service, timeout)
    }
}

fn probe_via_lockdown_tls(
    device_id: u32,
    udid: &str,
    facts: &mut ProbedDeviceFacts,
) -> StorageProbeValues {
    let Some(mut session) = ProbeSession::connect(device_id, udid) else {
        return StorageProbeValues::default();
    };

    let fast = Duration::from_secs(4);
    // Query individual disk_usage keys: querying the whole `com.apple.disk_usage` domain triggers
    // `CalculateDiskUsage` + 50KB `NANDInfo` and stalls iOS lockdownd for 30-60+ seconds.
    let total_disk = session
        .get_value(
            Some("com.apple.disk_usage"),
            Some("TotalDiskCapacity"),
            fast,
        )
        .and_then(|v| plist_u64(&v));
    let total_data = session
        .get_value(
            Some("com.apple.disk_usage"),
            Some("TotalDataCapacity"),
            fast,
        )
        .and_then(|v| plist_u64(&v));
    let amount_avail = session
        .get_value(
            Some("com.apple.disk_usage"),
            Some("AmountDataAvailable"),
            fast,
        )
        .and_then(|v| plist_u64(&v));
    let total_avail = if amount_avail.is_none() {
        session
            .get_value(
                Some("com.apple.disk_usage"),
                Some("TotalDataAvailable"),
                fast,
            )
            .and_then(|v| plist_u64(&v))
    } else {
        None
    };
    let apps_u = session
        .get_value(
            Some("com.apple.disk_usage"),
            Some("MobileApplicationUsage"),
            fast,
        )
        .and_then(|v| plist_u64(&v));
    let photos_u = session
        .get_value(
            Some("com.apple.disk_usage.factory"),
            Some("PhotoUsage"),
            Duration::from_secs(8),
        )
        .and_then(|v| plist_u64(&v));
    let media_u = session
        .get_value(
            Some("com.apple.disk_usage.factory"),
            Some("MediaUsage"),
            fast,
        )
        .and_then(|v| plist_u64(&v));
    let storage = StorageProbeValues {
        total_disk,
        total_data,
        amount_data_avail: amount_avail,
        total_data_avail: total_avail,
        photos_u,
        apps_u,
        media_u,
    };
    populate_storage_facts(
        facts,
        StorageProbeValues {
            total_disk: storage.total_disk,
            total_data: storage.total_data,
            amount_data_avail: storage.amount_data_avail,
            total_data_avail: storage.total_data_avail,
            photos_u: storage.photos_u,
            apps_u: storage.apps_u,
            media_u: storage.media_u,
        },
    );

    if let Some(batt) = session
        .get_value(Some("com.apple.mobile.battery"), None, fast)
        .and_then(|v| v.into_dictionary())
    {
        facts.battery_percent = dict_u64(&batt, "BatteryCurrentCapacity").map(|n| n.min(100) as u8);
        facts.is_charging = batt.get("BatteryIsCharging").and_then(|v| v.as_boolean());
    }

    if let Some(wifi) = session
        .get_value(Some("com.apple.mobile.wireless_lockdown"), None, fast)
        .and_then(|v| v.into_dictionary())
    {
        facts.wifi_sync_enabled = wifi
            .get("EnableWifiConnections")
            .and_then(|v| v.as_boolean());
    }

    facts.developer_mode = session
        .get_value(
            Some("com.apple.security.mac.amfi"),
            Some("DeveloperModeStatus"),
            fast,
        )
        .and_then(|v| v.as_boolean());

    if let Some(mut diag) =
        session.connect_service("com.apple.mobile.diagnostics_relay", Duration::from_secs(6))
    {
        let mut req = plist::Dictionary::new();
        req.insert("Request".into(), plist::Value::String("IORegistry".into()));
        req.insert(
            "EntryName".into(),
            plist::Value::String("AppleSmartBattery".into()),
        );
        if let Ok(resp) = diag.rpc(&plist::Value::Dictionary(req))
            && let Some(ioreg) = resp
                .as_dictionary()
                .and_then(|d| d.get("Diagnostics"))
                .and_then(|v| v.as_dictionary())
                .and_then(|d| d.get("IORegistry"))
                .and_then(|v| v.as_dictionary())
        {
            apply_smart_battery_health(facts, ioreg);
        }
    }

    if let Some(mut mc) =
        session.connect_service("com.apple.mobile.MCInstall", Duration::from_secs(6))
    {
        let mut req = plist::Dictionary::new();
        req.insert(
            "RequestType".into(),
            plist::Value::String("GetProfileList".into()),
        );
        if let Ok(resp) = mc.rpc(&plist::Value::Dictionary(req))
            && let Some(dict) = resp.as_dictionary()
            && let Some(profs) = parse_mcinstall_profiles(dict)
        {
            facts.profile_count = Some(profs.profile_count);
            facts.profile_detail = profs.profile_detail;
            facts.custom_cert_count = profs.custom_cert_count;
            facts.cert_detail = profs.cert_detail;
        }
    }

    storage
}

/// Apply parsed `AppleSmartBattery` readings and keep summary `battery_percent` / `is_charging`
/// synchronized with `facts.battery` so summary cards and Overview always agree.
fn apply_smart_battery_health(facts: &mut ProbedDeviceFacts, ioreg: &plist::Dictionary) {
    facts.battery = parse_smart_battery_health(ioreg, facts.battery_percent, facts.is_charging);
    if let Some(ref b) = facts.battery {
        facts.battery_percent = Some(b.current_percent);
        facts.is_charging = Some(b.is_charging);
    }
}

/// Probe real device properties via direct `usbmuxd` lockdown TLS (USB) with `ideviceinfo` /
/// `idevicediagnostics` CLI fallbacks (Wi-Fi or fallback). Every missing/inaccessible field stays
/// `None` so callers never fabricate constants.
fn probe_device_facts(udid: &str, device_id: Option<u32>, network: bool) -> ProbedDeviceFacts {
    let mut facts = ProbedDeviceFacts::default();
    let mut storage = if let Some(id) = device_id
        && !network
    {
        probe_via_lockdown_tls(id, udid, &mut facts)
    } else {
        StorageProbeValues::default()
    };

    if usbmux::find_safe_tool("ideviceinfo").is_some() {
        let fast = Duration::from_secs(5);
        let need_cap = storage.total_disk.is_none() && storage.total_data.is_none();
        let need_avail = storage.amount_data_avail.is_none() && storage.total_data_avail.is_none();
        let need_breakdown =
            storage.apps_u.is_none() || storage.photos_u.is_none() || storage.media_u.is_none();
        if need_cap || need_avail || need_breakdown {
            if need_cap {
                storage.total_disk = query_ideviceinfo_key_u64(
                    udid,
                    network,
                    "com.apple.disk_usage",
                    "TotalDiskCapacity",
                    fast,
                );
                if storage.total_disk.is_none() {
                    storage.total_data = query_ideviceinfo_key_u64(
                        udid,
                        network,
                        "com.apple.disk_usage",
                        "TotalDataCapacity",
                        fast,
                    );
                }
            }
            if need_avail {
                storage.amount_data_avail = query_ideviceinfo_key_u64(
                    udid,
                    network,
                    "com.apple.disk_usage",
                    "AmountDataAvailable",
                    fast,
                );
                if storage.amount_data_avail.is_none() {
                    storage.total_data_avail = query_ideviceinfo_key_u64(
                        udid,
                        network,
                        "com.apple.disk_usage",
                        "TotalDataAvailable",
                        fast,
                    );
                }
            }
            if storage.apps_u.is_none() {
                storage.apps_u = query_ideviceinfo_key_u64(
                    udid,
                    network,
                    "com.apple.disk_usage",
                    "MobileApplicationUsage",
                    fast,
                );
            }
            if storage.photos_u.is_none() {
                storage.photos_u = query_ideviceinfo_key_u64(
                    udid,
                    network,
                    "com.apple.disk_usage.factory",
                    "PhotoUsage",
                    Duration::from_secs(8),
                );
            }
            if storage.media_u.is_none() {
                storage.media_u = query_ideviceinfo_key_u64(
                    udid,
                    network,
                    "com.apple.disk_usage.factory",
                    "MediaUsage",
                    fast,
                );
            }
            populate_storage_facts(&mut facts, storage);
        }

        if facts.battery_percent.is_none()
            && let Some(batt) = query_ideviceinfo_plist(udid, network, "com.apple.mobile.battery")
        {
            facts.battery_percent =
                dict_u64(&batt, "BatteryCurrentCapacity").map(|n| n.min(100) as u8);
            facts.is_charging = batt.get("BatteryIsCharging").and_then(|v| v.as_boolean());
        }

        if facts.wifi_sync_enabled.is_none()
            && let Some(wifi) =
                query_ideviceinfo_plist(udid, network, "com.apple.mobile.wireless_lockdown")
        {
            facts.wifi_sync_enabled = wifi
                .get("EnableWifiConnections")
                .and_then(|v| v.as_boolean());
        }

        if facts.developer_mode.is_none() {
            facts.developer_mode = query_ideviceinfo_key_bool(
                udid,
                network,
                "com.apple.security.mac.amfi",
                "DeveloperModeStatus",
            );
        }
    }

    if facts.battery.is_none() && usbmux::find_safe_tool("idevicediagnostics").is_some() {
        let args = usbmux::device_helper_args(udid, network, &["ioregentry", "AppleSmartBattery"]);
        if let Ok(xml) = usbmux::run_helper_arg_array_with_timeout(
            "idevicediagnostics",
            &args,
            Duration::from_secs(8),
        ) && let Ok(val) = plist::from_bytes::<plist::Value>(xml.as_bytes())
            && let Some(ioreg) = val
                .as_dictionary()
                .and_then(|d| d.get("IORegistry"))
                .and_then(|v| v.as_dictionary())
        {
            apply_smart_battery_health(&mut facts, ioreg);
        }
    }

    facts
}

/// Probe diagnostic crash logs without modifying the device (`idevicecrashreport -k` into a private temp dir).
/// When `idevicecrashreport` is missing or fails, returns an explicit `unavailable_reason` instead of 0 B.
fn probe_crash_log_items(udid: &str, network: bool) -> (Vec<IphoneCleanupItem>, Option<String>) {
    if usbmux::find_safe_tool("idevicecrashreport").is_none() {
        return (Vec::new(), Some("tool_missing:idevicecrashreport".into()));
    }
    let Ok(tmp) = PrivateTempDir::create("opennavo-crash-scan-") else {
        return (Vec::new(), Some("crash_logs_temp_dir_failed".into()));
    };
    let tmp_str = tmp.path().display().to_string();
    let args = usbmux::device_helper_args(udid, network, &["-k", &tmp_str]);
    if let Err(err) = usbmux::run_helper_arg_array_with_timeout(
        "idevicecrashreport",
        &args,
        usbmux::HELPER_TIMEOUT_TRANSFER,
    ) {
        return (Vec::new(), Some(err.message));
    }
    let mut items = Vec::new();
    let mut stack = vec![tmp.path().to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(meta) = entry.metadata() else {
                continue;
            };
            if meta.is_dir() {
                stack.push(path);
            } else if meta.is_file() {
                let rel = path
                    .strip_prefix(tmp.path())
                    .unwrap_or(&path)
                    .display()
                    .to_string();
                items.push(IphoneCleanupItem {
                    id: format!("log:{rel}"),
                    name: entry.file_name().to_string_lossy().into_owned(),
                    path: format!("/DiagnosticReports/{rel}"),
                    size_bytes: meta.len(),
                    hint: None,
                });
            }
        }
    }
    items.sort_by_key(|i| std::cmp::Reverse(i.size_bytes));
    (items, None)
}

fn read_local_sandbox_dir(dir: &Path, clean_rel: &str) -> Vec<IphoneSandboxFile> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let rel = if clean_rel.is_empty() {
            format!("Documents/{name}")
        } else {
            format!("{clean_rel}/{name}")
        };
        let modified_at = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64);
        out.push(IphoneSandboxFile {
            name,
            relative_path: rel,
            is_dir: meta.is_dir(),
            size_bytes: if meta.is_file() { meta.len() } else { 0 },
            modified_at,
        });
    }
    out.sort_by_key(|f| std::cmp::Reverse(f.size_bytes));
    out
}

fn iphone_icon_cache_path(cache_dir: &Path, bundle_id: &str, version: &str) -> PathBuf {
    use sha2::{Digest, Sha256};
    let digest = format!("{:x}", Sha256::digest(format!("{bundle_id}\0{version}")));
    cache_dir.join(format!("{}.png", &digest[..24]))
}

fn fetch_missing_app_icons(
    cache_dir: &Path,
    apps: &mut [IphoneAppItem],
    missing: &[usize],
    stream: &mut usbmux::LockdownServiceStream,
    budget: Duration,
) {
    let deadline = Instant::now() + budget;
    stream.set_timeouts(Duration::from_millis(1500), Duration::from_millis(1500));
    for &idx in missing {
        if Instant::now() >= deadline {
            break;
        }
        let Some(app) = apps.get_mut(idx) else {
            continue;
        };
        let bytes = match usbmux::fetch_springboard_icon_png(stream, &app.bundle_id) {
            Ok(Some(png)) => png,
            Ok(None) => continue,
            Err(_) => break,
        };
        let dest = iphone_icon_cache_path(cache_dir, &app.bundle_id, &app.version);
        let tmp = cache_dir.join(format!(
            ".tmp-{}-{}.png",
            std::process::id(),
            uuid::Uuid::new_v4().simple()
        ));
        if fs::write(&tmp, &bytes).is_ok() {
            if fs::rename(&tmp, &dest).is_ok() {
                app.icon_path = Some(dest.display().to_string());
            } else {
                let _ = fs::remove_file(&tmp);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn service_persists_battery_history_and_port_forwards_and_preflights_ipa() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("opennavo.db")).unwrap();
        let settings = Arc::new(RwLock::new(Settings::default()));
        let svc = Service::new(db, settings, tmp.path().to_path_buf(), Arc::new(|_| {}));

        let udid = "00008140-001A2B3C4D5E6F00";
        let pt = svc
            .record_battery_reading(
                udid,
                &IphoneBatteryHealth {
                    cycle_count: 148,
                    nominal_mah: 3432,
                    design_mah: 3582,
                    health_percent: 95.8,
                    current_percent: 84,
                    is_charging: true,
                    temperature_c: Some(29.4),
                    power_watts: Some(27.2),
                },
            )
            .unwrap();
        assert_eq!(pt.cycle_count, 148);
        assert_eq!(svc.battery_history(udid).unwrap().len(), 1);

        // Non-finite or out-of-range battery readings must be rejected cleanly before SQLite insert.
        let nan_err = svc
            .record_battery_reading(
                udid,
                &IphoneBatteryHealth {
                    cycle_count: 149,
                    nominal_mah: 3432,
                    design_mah: 3582,
                    health_percent: f64::NAN,
                    current_percent: 84,
                    is_charging: false,
                    temperature_c: None,
                    power_watts: None,
                },
            )
            .unwrap_err();
        assert_eq!(nan_err.code, "E_INVALID_ARG");
        let inf_temp_err = svc
            .record_battery_reading(
                udid,
                &IphoneBatteryHealth {
                    cycle_count: 149,
                    nominal_mah: 3432,
                    design_mah: 3582,
                    health_percent: 95.0,
                    current_percent: 84,
                    is_charging: false,
                    temperature_c: Some(f64::INFINITY),
                    power_watts: None,
                },
            )
            .unwrap_err();
        assert_eq!(inf_temp_err.code, "E_INVALID_ARG");
        let over_pct_err = svc
            .record_battery_reading(
                udid,
                &IphoneBatteryHealth {
                    cycle_count: 149,
                    nominal_mah: 3432,
                    design_mah: 3582,
                    health_percent: 95.0,
                    current_percent: 101,
                    is_charging: false,
                    temperature_c: None,
                    power_watts: None,
                },
            )
            .unwrap_err();
        assert_eq!(over_pct_err.code, "E_INVALID_ARG");

        // Path validation rejects traversal & relative paths.
        assert!(Service::validate_local_path("ipa_path", "../evil.ipa").is_err());
        assert!(Service::validate_local_path("dest_dir", "/tmp/../etc").is_err());
        assert!(Service::validate_local_path("dest_dir", "relative/dir").is_err());
        assert!(Service::validate_local_path("dest_dir", "/tmp/safe").is_ok());
        assert!(Service::validate_local_path("dest_dir", "~/Desktop/out.pdf").is_ok());

        // Build a synthetic `.ipa` zip to test signature preflight.
        let ipa_path = tmp.path().join("demo.ipa");
        let f = fs::File::create(&ipa_path).unwrap();
        let mut z = zip::ZipWriter::new(f);
        let opts = zip::write::SimpleFileOptions::default();
        z.start_file("Payload/Demo.app/Info.plist", opts).unwrap();
        let mut info = plist::Dictionary::new();
        info.insert(
            "CFBundleIdentifier".into(),
            plist::Value::String("com.opennavo.demo".into()),
        );
        info.insert(
            "CFBundleDisplayName".into(),
            plist::Value::String("OpenNavo Demo".into()),
        );
        info.insert(
            "CFBundleShortVersionString".into(),
            plist::Value::String("1.2.3".into()),
        );
        info.insert(
            "MinimumOSVersion".into(),
            plist::Value::String("17.0".into()),
        );
        let mut info_xml = Vec::new();
        plist::to_writer_xml(&mut info_xml, &plist::Value::Dictionary(info)).unwrap();
        z.write_all(&info_xml).unwrap();

        z.start_file("Payload/Demo.app/embedded.mobileprovision", opts)
            .unwrap();
        let mut prov = plist::Dictionary::new();
        prov.insert(
            "TeamName".into(),
            plist::Value::String("OpenNavo Dev".into()),
        );
        prov.insert(
            "ProvisionedDevices".into(),
            plist::Value::Array(vec![plist::Value::String(udid.into())]),
        );
        let mut prov_xml = Vec::new();
        plist::to_writer_xml(&mut prov_xml, &plist::Value::Dictionary(prov)).unwrap();
        z.write_all(&prov_xml).unwrap();
        z.finish().unwrap();

        let pre = svc
            .preflight_ipa(&ipa_path.display().to_string(), Some(udid))
            .unwrap();
        assert!(pre.valid);
        assert!(pre.udid_included);
        assert_eq!(pre.signer_name.as_deref(), Some("OpenNavo Dev"));
    }

    #[test]
    fn battery_history_returns_latest_120_in_chronological_order() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("opennavo.db")).unwrap();
        let udid = "00008140-001A2B3C4D5E6F00";
        db.with(|conn| {
            for i in 1..=130i64 {
                conn.execute(
                    "INSERT INTO iphone_battery_history
                     (udid, recorded_at, cycle_count, nominal_mah, design_mah, health_percent, current_percent)
                     VALUES(?1, ?2, ?3, 3500, 3582, 95.0, 80)",
                    params![udid, 1_700_000_000 + i * 60, i],
                )?;
            }
            Ok(())
        })
        .unwrap();
        let settings = Arc::new(RwLock::new(Settings::default()));
        let svc = Service::new(db, settings, tmp.path().to_path_buf(), Arc::new(|_| {}));
        let hist = svc.battery_history(udid).unwrap();
        assert_eq!(hist.len(), 120);
        assert_eq!(hist.first().unwrap().cycle_count, 11);
        assert_eq!(hist.last().unwrap().cycle_count, 130);
    }

    #[test]
    fn record_battery_reading_enforces_per_device_retention_cap() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("opennavo.db")).unwrap();
        let udid = "00008140-001A2B3C4D5E6F00";
        db.with(|conn| {
            for i in 1..=510i64 {
                conn.execute(
                    "INSERT INTO iphone_battery_history
                     (udid, recorded_at, cycle_count, nominal_mah, design_mah, health_percent, current_percent)
                     VALUES(?1, ?2, ?3, 3500, 3582, 95.0, 80)",
                    params![udid, 1_700_000_000 + i, i],
                )?;
            }
            Ok(())
        })
        .unwrap();
        let settings = Arc::new(RwLock::new(Settings::default()));
        let svc = Service::new(
            db.clone(),
            settings,
            tmp.path().to_path_buf(),
            Arc::new(|_| {}),
        );
        svc.record_battery_reading(
            udid,
            &IphoneBatteryHealth {
                cycle_count: 511,
                nominal_mah: 3450,
                design_mah: 3582,
                health_percent: 94.0,
                current_percent: 82,
                is_charging: false,
                temperature_c: None,
                power_watts: None,
            },
        )
        .unwrap();
        let total_rows: i64 = db
            .with(|conn| {
                Ok(conn.query_row(
                    "SELECT COUNT(*) FROM iphone_battery_history WHERE udid = ?1",
                    [udid],
                    |r| r.get(0),
                )?)
            })
            .unwrap();
        assert_eq!(total_rows, MAX_BATTERY_HISTORY_PER_DEVICE);
    }

    #[tokio::test]
    async fn port_forward_binds_real_loopback_listener_and_cleans_up_on_remove() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("opennavo.db")).unwrap();
        let settings = Arc::new(RwLock::new(Settings::default()));
        let svc = Service::new(db, settings, tmp.path().to_path_buf(), Arc::new(|_| {}));
        let udid = "00008140-001A2B3C4D5E6F00";

        // Pick an ephemeral free port >= 1024.
        let probe = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let free_port = probe.local_addr().unwrap().port();
        drop(probe);

        let pf = svc
            .add_port_forward(udid, "WebKit", free_port, 62078)
            .unwrap();
        assert!(pf.active);
        // Second bind on the same port must fail because the listener is genuinely active.
        assert!(svc.add_port_forward(udid, "Dup", free_port, 62078).is_err());

        let listed = svc.list_port_forwards(udid).unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].active);

        let shutdown_rx = svc
            .active_forwards
            .lock()
            .unwrap()
            .get(&pf.id)
            .unwrap()
            .shutdown
            .subscribe();
        assert!(!*shutdown_rx.borrow());

        svc.remove_port_forward(&pf.id).unwrap();
        assert!(*shutdown_rx.borrow());
        assert!(svc.list_port_forwards(udid).unwrap().is_empty());

        // Concurrent backup guard must reject overlapping runs for the same UDID or target.
        let _g1 = BackupInFlightGuard::acquire(
            &svc.active_backups,
            vec![format!("udid:{udid}"), "target:/tmp/repo".into()],
        )
        .unwrap();
        assert!(
            BackupInFlightGuard::acquire(&svc.active_backups, vec![format!("udid:{udid}")])
                .is_err()
        );
    }

    #[tokio::test]
    async fn persisted_port_forwards_auto_restore_after_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let db_path = tmp.path().join("opennavo.db");
        let udid = "00008140-001A2B3C4D5E6F00";

        let probe = StdTcpListener::bind("127.0.0.1:0").unwrap();
        let free_port = probe.local_addr().unwrap().port();
        drop(probe);

        // Insert a persisted enabled rule directly into SQLite (simulating state before app restart).
        let db1 = Database::open(&db_path).unwrap();
        db1.with(|conn| {
            conn.execute(
                "INSERT INTO iphone_port_forwards(id, udid, label, local_port, device_port, enabled, created_at)
                 VALUES('pf-persisted', ?1, 'Restarted Proxy', ?2, 62078, 1, 1700000000)",
                params![udid, i64::from(free_port)],
            )?;
            Ok(())
        })
        .unwrap();
        drop(db1);

        // Fresh Service instance opens DB after restart -> list_port_forwards auto-binds and marks active!
        let db2 = Database::open(&db_path).unwrap();
        let settings = Arc::new(RwLock::new(Settings::default()));
        let svc = Service::new(db2, settings, tmp.path().to_path_buf(), Arc::new(|_| {}));
        let forwards = svc.list_port_forwards(udid).unwrap();
        assert_eq!(forwards.len(), 1);
        assert!(forwards[0].active);
        svc.remove_port_forward("pf-persisted").unwrap();
    }

    #[test]
    fn scan_dcim_classifies_media_types_and_export_refuses_missing_tool_even_with_empty_ids() {
        let tmp = tempfile::tempdir().unwrap();
        let dcim = tmp.path().join("DCIM/104APPLE");
        fs::create_dir_all(&dcim).unwrap();
        fs::write(dcim.join("IMG_0001.HEIC"), b"live-still-bytes").unwrap();
        fs::write(dcim.join("IMG_0001.MOV"), b"live-mov").unwrap();
        fs::write(dcim.join("IMG_0001.AAE"), b"<plist/>").unwrap();
        fs::write(dcim.join("IMG_0002.DNG"), b"raw-data").unwrap();
        fs::write(dcim.join("IMG_0003.PNG"), b"screenshot-data").unwrap();
        fs::write(dcim.join("IMG_0004.MOV"), b"standalone-4k-video").unwrap();
        fs::write(dcim.join("IMG_0005.HEIC"), b"").unwrap(); // 0KB iCloud placeholder

        let scanned = scan_dcim_dir(&tmp.path().join("DCIM"), &HashMap::new(), None).unwrap();
        assert_eq!(scanned.len(), 5); // AAE and Live Photo MOV companion are paired onto IMG_0001.HEIC
        let by_name: HashMap<String, photos::PhotoExportSource> = scanned
            .into_iter()
            .map(|src| (src.item.filename.clone(), src))
            .collect();
        assert_eq!(
            by_name["IMG_0001.HEIC"].item.kind,
            IphonePhotoKind::LivePhoto
        );
        assert!(by_name["IMG_0001.HEIC"].item.has_edit_pair);
        // Live Photo MOV AND AAE edit sidecar MUST be preserved as companions, never dropped!
        let comp_names: HashSet<&str> = by_name["IMG_0001.HEIC"]
            .companions
            .iter()
            .map(|c| c.filename.as_str())
            .collect();
        assert!(comp_names.contains("IMG_0001.MOV"));
        assert!(comp_names.contains("IMG_0001.AAE"));
        assert_eq!(by_name["IMG_0002.DNG"].item.kind, IphonePhotoKind::ProRaw);
        assert_eq!(
            by_name["IMG_0003.PNG"].item.kind,
            IphonePhotoKind::Screenshot
        );
        assert_eq!(by_name["IMG_0004.MOV"].item.kind, IphonePhotoKind::Video);
        assert!(by_name["IMG_0005.HEIC"].item.icloud_only);

        // When neither `ifuse` nor `afcclient` is installed, export_photos with empty photo_ids must error.
        if usbmux::find_safe_tool("ifuse").is_none()
            && usbmux::find_safe_tool("afcclient").is_none()
        {
            let db = Database::open(&tmp.path().join("opennavo.db")).unwrap();
            let settings = Arc::new(RwLock::new(Settings::default()));
            let svc = Service::new(db, settings, tmp.path().to_path_buf(), Arc::new(|_| {}));
            let out_dir = tmp.path().join("out").display().to_string();
            let err = svc
                .export_photos(
                    "00008140-001A2B3C4D5E6F00",
                    &[],
                    IphonePhotoExportMode::KeepOriginals,
                    Some(&out_dir),
                )
                .unwrap_err();
            assert_eq!(err.message, "tool_missing:afcclient_or_ifuse");
        }
    }

    #[test]
    fn progress_emits_failed_done_when_backup_extract_or_verify_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("opennavo.db")).unwrap();
        let settings = Arc::new(RwLock::new(Settings::default()));
        let events = Arc::new(Mutex::new(Vec::<IphoneProgress>::new()));
        let sink_events = events.clone();
        let svc = Service::new(
            db,
            settings,
            tmp.path().to_path_buf(),
            Arc::new(move |ev| {
                if let CoreEvent::IphoneProgress(p) = ev {
                    sink_events.lock().unwrap().push(p);
                }
            }),
        );

        let missing = tmp.path().join("nonexistent-backup").display().to_string();
        assert!(svc.backup_verify("snap-1", &missing, None).is_err());
        let recorded = events.lock().unwrap();
        let last = recorded.last().unwrap();
        assert_eq!(last.phase, "failed");
        assert!(last.done);
    }

    #[test]
    fn cleanup_scan_shallow_skips_crash_log_probe_and_marks_sandbox_unavailable() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("opennavo.db")).unwrap();
        let settings = Arc::new(RwLock::new(Settings::default()));
        let svc = Service::new(db, settings, tmp.path().to_path_buf(), Arc::new(|_| {}));
        let udid = "00008140-001A2B3C4D5E6F00";

        let plan = svc.cleanup_scan(udid, false).unwrap();
        let logs = plan.categories.iter().find(|c| c.id == "logs").unwrap();
        let sandbox = plan.categories.iter().find(|c| c.id == "sandbox").unwrap();
        let media = plan.categories.iter().find(|c| c.id == "media").unwrap();

        assert_eq!(
            logs.unavailable_reason.as_deref(),
            Some("crash_logs_not_scanned")
        );
        assert!(!logs.default_checked);
        assert_eq!(logs.size_bytes, 0);
        assert_eq!(
            sandbox.unavailable_reason.as_deref(),
            Some("sandbox_cleanup_requires_file_sharing_helper")
        );
        assert!(!sandbox.default_checked);
        assert_eq!(
            media.unavailable_reason.as_deref(),
            Some("media_not_scanned")
        );
        assert_eq!(plan.direct_reclaimable_bytes, 0);
    }

    #[test]
    fn device_facts_cache_reuses_within_ttl_and_separates_wifi_from_usb() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("opennavo.db")).unwrap();
        let settings = Arc::new(RwLock::new(Settings::default()));
        let svc = Service::new(db, settings, tmp.path().to_path_buf(), Arc::new(|_| {}));
        let udid = "00008140-001A2B3C4D5E6F00";

        // Seed a Wi-Fi cache entry (via_usb = false, profile_count = None).
        svc.facts_cache.lock().unwrap().insert(
            (udid.to_owned(), false),
            (
                Instant::now(),
                ProbedDeviceFacts {
                    capacity_bytes: Some(256_000_000_000),
                    available_bytes: Some(42_000_000_000),
                    system_data_bytes: Some(12_000_000_000),
                    battery_percent: Some(88),
                    is_charging: Some(true),
                    battery: None,
                    wifi_sync_enabled: Some(true),
                    developer_mode: Some(false),
                    profile_count: None,
                    profile_detail: None,
                    custom_cert_count: None,
                    cert_detail: None,
                    storage_segments: vec![],
                },
            ),
        );

        // Wi-Fi lookup hits the Wi-Fi entry without invoking `ideviceinfo`.
        let cached_wifi = svc.probed_device_facts(udid, None, true);
        assert_eq!(cached_wifi.capacity_bytes, Some(256_000_000_000));
        assert_eq!(cached_wifi.profile_count, None);

        // Seed a USB cache entry (via_usb = true, with USB-only profile_count).
        svc.facts_cache.lock().unwrap().insert(
            (udid.to_owned(), true),
            (
                Instant::now(),
                ProbedDeviceFacts {
                    capacity_bytes: Some(256_000_000_000),
                    available_bytes: Some(42_000_000_000),
                    system_data_bytes: Some(12_000_000_000),
                    battery_percent: Some(88),
                    is_charging: Some(true),
                    battery: None,
                    wifi_sync_enabled: Some(true),
                    developer_mode: Some(false),
                    profile_count: Some(2),
                    profile_detail: Some("Corp Wi-Fi".into()),
                    custom_cert_count: None,
                    cert_detail: None,
                    storage_segments: vec![],
                },
            ),
        );

        // USB lookup must hit the USB entry (not the Wi-Fi entry).
        let cached_usb = svc.probed_device_facts(udid, Some(42), false);
        assert_eq!(cached_usb.profile_count, Some(2));
        assert_eq!(cached_usb.profile_detail.as_deref(), Some("Corp Wi-Fi"));

        // Invalidating removes both USB and Wi-Fi cache entries for this UDID.
        svc.invalidate_device_facts(udid);
        let map = svc.facts_cache.lock().unwrap();
        assert!(!map.contains_key(&(udid.to_owned(), false)));
        assert!(!map.contains_key(&(udid.to_owned(), true)));
    }

    #[test]
    fn afc_json_info_and_error_detection_and_ideviceinstaller_args() {
        let json_reg =
            r#"{"st_size": 4194304, "st_mtime": 1734000000000000000, "st_ifmt": "S_IFREG"}"#;
        let parsed = parse_afc_info(json_reg).unwrap();
        assert_eq!(parsed.size_bytes, 4_194_304);
        assert_eq!(parsed.modified_at, 1_734_000_000);
        assert!(parsed.is_reg);
        assert!(!parsed.is_dir);

        let json_dir = r#"{"st_size": "68", "st_ifmt": "S_IFDIR"}"#;
        let parsed_dir = parse_afc_info(json_dir).unwrap();
        assert!(parsed_dir.is_dir);
        assert!(!parsed_dir.is_reg);

        // Error output (including libimobiledevice 1.4.0 mixed-case `Error:`) MUST fail rather than returning 0 bytes!
        assert!(parse_afc_info("ERROR: Could not stat /DCIM/missing").is_err());
        assert!(
            parse_afc_info(
                "Error: Failed to get file info for /DCIM/100APPLE/IMG_0001.MOV: No such file"
            )
            .is_err()
        );
        assert!(parse_afc_ls("ERROR: Could not list directory").is_err());
        assert!(parse_afc_ls("Error: Failed to list '/DCIM/100APPLE': Permission denied").is_err());
        assert!(is_afc_error_text("Failed to open device"));

        // If a visible Live Photo `.MOV` or `.AAE` fails `info`, it MUST remain attached with `info_error`
        // so export fails retryably instead of issuing a deletion checklist for the still image!
        let bucket_sources = build_afc_bucket_sources(
            "100APPLE",
            vec![
                "IMG_0001.HEIC".into(),
                "IMG_0001.MOV".into(),
                "IMG_0001.AAE".into(),
            ],
            |path| {
                if path.ends_with(".MOV") {
                    parse_afc_info("Error: Failed to stat IMG_0001.MOV")
                } else {
                    parse_afc_info(
                        r#"{"st_size": 1024, "st_mtime": 1734000000000000000, "st_ifmt": "S_IFREG"}"#,
                    )
                }
            },
            &HashMap::new(),
            None,
        );
        assert_eq!(bucket_sources.len(), 1);
        let live = &bucket_sources[0];
        assert_eq!(live.item.filename, "IMG_0001.HEIC");
        assert_eq!(live.item.kind, IphonePhotoKind::LivePhoto);
        let mov_comp = live
            .companions
            .iter()
            .find(|c| c.filename == "IMG_0001.MOV")
            .expect("unverified MOV companion must not be silently dropped");
        assert!(mov_comp.info_error.is_some());
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("opennavo.db")).unwrap();
        let mut live_with_local = live.clone();
        let heic_local = tmp.path().join("IMG_0001.HEIC");
        fs::write(&heic_local, vec![1u8; 1024]).unwrap();
        live_with_local.local_path = Some(heic_local);
        let export_res = photos::archive_local_sources(
            &db,
            "UDID-1",
            &tmp.path().join("Photos"),
            IphonePhotoExportMode::KeepOriginals,
            &[live_with_local],
            None,
        )
        .unwrap();
        assert_eq!(export_res.exported_count, 0);
        assert_eq!(export_res.failed_count, 1);
        assert!(export_res.checklist_path.is_none());

        // Modern Homebrew ideviceinstaller + Wi-Fi `--network` args
        assert_eq!(
            ideviceinstaller_list_args("UDID", true, false),
            vec!["-u", "UDID", "-n", "list", "--xml"]
        );
        assert_eq!(
            ideviceinstaller_uninstall_args("UDID", "com.example.app", false, false),
            vec!["-u", "UDID", "uninstall", "com.example.app"]
        );
        assert_eq!(
            ideviceinstaller_uninstall_args("UDID", "com.example.app", true, true),
            vec!["-u", "UDID", "-n", "-U", "com.example.app"]
        );
    }

    #[test]
    fn preflight_ipa_handles_unpaired_xml_tags_without_panic_and_flags_expired_profiles() {
        let tmp = tempfile::tempdir().unwrap();
        let db = Database::open(&tmp.path().join("opennavo.db")).unwrap();
        let settings = Arc::new(RwLock::new(Settings::default()));
        let svc = Service::new(db, settings, tmp.path().to_path_buf(), Arc::new(|_| {}));
        let udid = "00008140-001A2B3C4D5E6F00";

        let write_ipa = |name: &str, prov_bytes: &[u8]| {
            let ipa_path = tmp.path().join(name);
            let f = fs::File::create(&ipa_path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let opts = zip::write::SimpleFileOptions::default();
            z.start_file("Payload/Demo.app/Info.plist", opts).unwrap();
            let mut info = plist::Dictionary::new();
            info.insert(
                "CFBundleIdentifier".into(),
                plist::Value::String("com.demo".into()),
            );
            let mut info_xml = Vec::new();
            plist::to_writer_xml(&mut info_xml, &plist::Value::Dictionary(info)).unwrap();
            z.write_all(&info_xml).unwrap();

            z.start_file("Payload/Demo.app/embedded.mobileprovision", opts)
                .unwrap();
            z.write_all(prov_bytes).unwrap();
            z.finish().unwrap();
            ipa_path.display().to_string()
        };

        // 1) Reversed `</plist>` before `<?xml` must NOT panic and must set valid=false!
        let bad_ipa = write_ipa("reversed.ipa", b"</plist>garbage<?xml version=\"1.0\"?>");
        let bad_pre = svc.preflight_ipa(&bad_ipa, Some(udid)).unwrap();
        assert!(!bad_pre.valid);
        assert!(
            bad_pre
                .warnings
                .contains(&"invalid_provisioning_profile".to_owned())
        );

        // 2) Expired profile that includes UDID must STILL be valid=false!
        let mut prov = plist::Dictionary::new();
        prov.insert(
            "TeamName".into(),
            plist::Value::String("Expired Team".into()),
        );
        prov.insert(
            "ProvisionedDevices".into(),
            plist::Value::Array(vec![plist::Value::String(udid.into())]),
        );
        prov.insert(
            "ExpirationDate".into(),
            plist::Value::Date(plist::Date::from(
                std::time::UNIX_EPOCH + Duration::from_secs(1_500_000_000),
            )),
        );
        let mut prov_xml = Vec::new();
        plist::to_writer_xml(&mut prov_xml, &plist::Value::Dictionary(prov)).unwrap();
        let exp_ipa = write_ipa("expired.ipa", &prov_xml);
        let exp_pre = svc.preflight_ipa(&exp_ipa, Some(udid)).unwrap();
        assert!(exp_pre.udid_included);
        assert!(!exp_pre.valid);
        assert!(
            exp_pre
                .warnings
                .contains(&"provisioning_profile_expired".to_owned())
        );
    }

    #[test]
    fn storage_battery_and_mcinstall_parsers_handle_real_ios_payloads() {
        // 1) Storage prefers AmountDataAvailable over inflated TotalDataAvailable and derives real system_data.
        let mut facts = ProbedDeviceFacts::default();
        populate_storage_facts(
            &mut facts,
            StorageProbeValues {
                total_disk: Some(512_000_000_000),
                total_data: Some(502_136_856_576),
                amount_data_avail: Some(57_541_496_832),
                total_data_avail: Some(385_936_523_264),
                photos_u: Some(22_052_791_110),
                apps_u: Some(236_169_822_208),
                media_u: Some(0),
            },
        );
        assert_eq!(facts.capacity_bytes, Some(512_000_000_000));
        assert_eq!(facts.available_bytes, Some(57_541_496_832));
        let expected_sys = 512_000_000_000 - 57_541_496_832 - 22_052_791_110 - 236_169_822_208;
        assert_eq!(facts.system_data_bytes, Some(expected_sys));
        assert_eq!(facts.storage_segments.len(), 3);

        // 1b) If any category breakdown probe fails (None), do NOT fold unprobed used space into system_data.
        let mut partial = ProbedDeviceFacts::default();
        populate_storage_facts(
            &mut partial,
            StorageProbeValues {
                total_disk: Some(512_000_000_000),
                total_data: None,
                amount_data_avail: Some(57_541_496_832),
                total_data_avail: None,
                photos_u: None,
                apps_u: Some(236_169_822_208),
                media_u: None,
            },
        );
        assert_eq!(partial.capacity_bytes, Some(512_000_000_000));
        assert_eq!(partial.available_bytes, Some(57_541_496_832));
        assert_eq!(partial.system_data_bytes, None);
        assert_eq!(partial.storage_segments.len(), 1);
        assert_eq!(partial.storage_segments[0].key, "apps");

        // 1c) A failed fallback (all None) must NOT overwrite previously probed storage values.
        let mut cap_only = ProbedDeviceFacts::default();
        populate_storage_facts(
            &mut cap_only,
            StorageProbeValues {
                total_disk: Some(512_000_000_000),
                ..Default::default()
            },
        );
        populate_storage_facts(&mut cap_only, StorageProbeValues::default());
        assert_eq!(cap_only.capacity_bytes, Some(512_000_000_000));
        assert_eq!(cap_only.available_bytes, None);

        // 2) AppleSmartBattery IORegistry parser reads nested BatteryData without fabricating temperature or 0% charge.
        let mut bd = plist::Dictionary::new();
        bd.insert("DesignCapacity".into(), plist::Value::Integer(4395.into()));
        bd.insert(
            "NominalChargeCapacity".into(),
            plist::Value::Integer(3567.into()),
        );
        bd.insert("BatteryPower".into(), plist::Value::Integer(4158.into()));
        let mut ioreg = plist::Dictionary::new();
        ioreg.insert("CycleCount".into(), plist::Value::Integer(1344.into()));
        ioreg.insert("CurrentCapacity".into(), plist::Value::Integer(90.into()));
        ioreg.insert("IsCharging".into(), plist::Value::Boolean(true));
        ioreg.insert("BatteryData".into(), plist::Value::Dictionary(bd));
        let health = parse_smart_battery_health(&ioreg, Some(84), Some(false)).unwrap();
        assert_eq!(health.cycle_count, 1344);
        assert_eq!(health.design_mah, 4395);
        assert_eq!(health.nominal_mah, 3567);
        assert!((health.health_percent - 81.1604).abs() < 0.01);
        assert_eq!(health.current_percent, 90);
        assert!(health.is_charging);
        assert_eq!(health.temperature_c, None);
        assert!((health.power_watts.unwrap() - 4.158).abs() < 0.001);

        // apply_smart_battery_health must synchronize summary fields with facts.battery even when
        // an earlier lockdownd battery probe reported slightly different values.
        let mut synced = ProbedDeviceFacts {
            battery_percent: Some(84),
            is_charging: Some(false),
            ..Default::default()
        };
        apply_smart_battery_health(&mut synced, &ioreg);
        assert_eq!(synced.battery_percent, Some(90));
        assert_eq!(synced.is_charging, Some(true));
        assert_eq!(synced.battery.as_ref().unwrap().current_percent, 90);
        assert!(synced.battery.as_ref().unwrap().is_charging);

        // Missing CurrentCapacity and missing fallback_percent must NOT fabricate 0%.
        let mut ioreg_no_pct = ioreg.clone();
        ioreg_no_pct.remove("CurrentCapacity");
        assert!(parse_smart_battery_health(&ioreg_no_pct, None, None).is_none());
        let with_fallback = parse_smart_battery_health(&ioreg_no_pct, Some(84), None).unwrap();
        assert_eq!(with_fallback.current_percent, 84);

        // 3) MCInstall GetProfileList reports profile counts honestly, and leaves root_certs Unknown
        // (None) because installing a certificate profile does not imply full SSL/TLS trust is enabled.
        let mut empty = plist::Dictionary::new();
        empty.insert("Status".into(), plist::Value::String("Acknowledged".into()));
        empty.insert("OrderedIdentifiers".into(), plist::Value::Array(vec![]));
        let parsed_empty = parse_mcinstall_profiles(&empty).unwrap();
        assert_eq!(parsed_empty.profile_count, 0);
        assert_eq!(parsed_empty.custom_cert_count, None);

        let mut meta_map = plist::Dictionary::new();
        let mut ca_meta = plist::Dictionary::new();
        ca_meta.insert(
            "PayloadDisplayName".into(),
            plist::Value::String("OarChat Dev CA".into()),
        );
        ca_meta.insert(
            "PayloadDescription".into(),
            plist::Value::String("安装后需在“证书信任设置”中开启完全信任".into()),
        );
        meta_map.insert(
            "com.example.dev.ca".into(),
            plist::Value::Dictionary(ca_meta),
        );
        let mut opaque_meta = plist::Dictionary::new();
        opaque_meta.insert(
            "PayloadDisplayName".into(),
            plist::Value::String("Corp Wi-Fi".into()),
        );
        meta_map.insert(
            "com.example.wifi".into(),
            plist::Value::Dictionary(opaque_meta),
        );
        let mut populated = plist::Dictionary::new();
        populated.insert("Status".into(), plist::Value::String("Acknowledged".into()));
        populated.insert(
            "OrderedIdentifiers".into(),
            plist::Value::Array(vec![
                plist::Value::String("com.example.dev.ca".into()),
                plist::Value::String("com.example.wifi".into()),
            ]),
        );
        populated.insert("ProfileMetadata".into(), plist::Value::Dictionary(meta_map));
        let parsed = parse_mcinstall_profiles(&populated).unwrap();
        assert_eq!(parsed.profile_count, 2);
        assert_eq!(parsed.custom_cert_count, None);
        assert_eq!(
            parsed.profile_detail.as_deref(),
            Some("OarChat Dev CA · Corp Wi-Fi")
        );
        assert_eq!(parsed.cert_detail, None);
    }

    #[cfg(unix)]
    #[test]
    fn fetch_missing_app_icons_caches_valid_pngs_and_skips_invalid_ones() {
        use std::os::unix::net::UnixStream;
        let tmp = tempfile::tempdir().unwrap();
        let cache_dir = tmp.path().join("iphone-icons");
        fs::create_dir_all(&cache_dir).unwrap();

        let (client, mut server) = UnixStream::pair().unwrap();
        let handle = std::thread::spawn(move || {
            let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
            png.extend_from_slice(&[1u8; 32]);
            let req1 = usbmux::decode_lockdown_packet(&mut server).unwrap();
            assert_eq!(
                req1.as_dictionary()
                    .and_then(|d| d.get("bundleId"))
                    .and_then(|v| v.as_string()),
                Some("com.tencent.xin")
            );
            let mut resp1 = plist::Dictionary::new();
            resp1.insert("pngData".into(), plist::Value::Data(png));
            server
                .write_all(
                    &usbmux::encode_lockdown_packet(&plist::Value::Dictionary(resp1)).unwrap(),
                )
                .unwrap();

            let _ = usbmux::decode_lockdown_packet(&mut server).unwrap();
            let resp2 = plist::Dictionary::new();
            server
                .write_all(
                    &usbmux::encode_lockdown_packet(&plist::Value::Dictionary(resp2)).unwrap(),
                )
                .unwrap();
        });

        let mut apps = vec![
            IphoneAppItem {
                bundle_id: "com.tencent.xin".into(),
                name: "WeChat".into(),
                version: "8.0.56".into(),
                binary_bytes: 100,
                data_bytes: 200,
                file_sharing: false,
                in_app_cache_hint: None,
                icon_path: None,
            },
            IphoneAppItem {
                bundle_id: "com.missing.icon".into(),
                name: "NoIcon".into(),
                version: "1.0".into(),
                binary_bytes: 10,
                data_bytes: 20,
                file_sharing: false,
                in_app_cache_hint: None,
                icon_path: None,
            },
        ];
        let mut stream = usbmux::LockdownServiceStream::Plain(client);
        fetch_missing_app_icons(
            &cache_dir,
            &mut apps,
            &[0, 1],
            &mut stream,
            Duration::from_secs(5),
        );
        handle.join().unwrap();

        let cached = apps[0].icon_path.as_deref().unwrap();
        assert!(Path::new(cached).is_file());
        assert!(usbmux::is_valid_png_icon(&fs::read(cached).unwrap()));
        assert!(apps[1].icon_path.is_none());
    }

    #[test]
    fn photo_thumb_path_validation_rejects_traversal_and_non_dcim() {
        assert!(is_valid_dcim_remote_path("/DCIM/100APPLE/IMG_1076.PNG"));
        assert!(!is_valid_dcim_remote_path("/etc/passwd"));
        assert!(!is_valid_dcim_remote_path("/DCIM/../Private/secret.jpg"));
        assert!(!is_valid_dcim_remote_path("/DCIM/100APPLE/\0IMG.PNG"));
        assert!(!is_valid_dcim_remote_path("/DCIM/"));
    }

    #[test]
    fn photo_thumbnails_serves_archived_and_cached_images_without_usb() {
        let tmp = tempfile::tempdir().unwrap();
        let data_dir = tmp.path().join("data");
        let photo_dir = tmp.path().join("photos");
        fs::create_dir_all(&data_dir).unwrap();
        fs::create_dir_all(&photo_dir).unwrap();

        // Build a minimal valid 1x1 red PNG image inside the archive directory.
        let sample_png_bytes: &[u8] = &[
            0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, 0x49, 0x48,
            0x44, 0x52, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x02, 0x00, 0x00,
            0x00, 0x90, 0x77, 0x53, 0xDE, 0x00, 0x00, 0x00, 0x0C, 0x49, 0x44, 0x41, 0x54, 0x08,
            0xD7, 0x63, 0xF8, 0xCF, 0xC0, 0x00, 0x00, 0x03, 0x01, 0x01, 0x00, 0x18, 0xDD, 0x8D,
            0xB0, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4E, 0x44, 0xAE, 0x42, 0x60, 0x82,
        ];
        let archived_png = photo_dir.join("IMG_1076.PNG");
        fs::write(&archived_png, sample_png_bytes).unwrap();

        let db = Database::open(&data_dir.join("test.db")).unwrap();
        let udid = "00008140-001A2B3C4D5E6F00";
        let remote = "/DCIM/100APPLE/IMG_1076.PNG";
        photos::record_archived_photos_atomic(
            &db,
            udid,
            &[(
                remote.to_owned(),
                archived_png.clone(),
                sample_png_bytes.len() as u64,
                crypto::sha256_bytes(sample_png_bytes),
                Some(1_734_500_000),
            )],
        )
        .unwrap();

        let settings = Settings {
            iphone_photo_export_dir: Some(photo_dir.display().to_string()),
            ..Default::default()
        };
        let service = Service::new(
            db,
            Arc::new(RwLock::new(settings)),
            data_dir,
            Arc::new(|_| {}),
        );

        let req = vec![
            IphonePhotoThumbRequest {
                remote_path: remote.into(),
                filename: "IMG_1076.PNG".into(),
                kind: IphonePhotoKind::Screenshot,
                size_bytes: sample_png_bytes.len() as u64,
                captured_at: 1_734_500_000,
            },
            IphonePhotoThumbRequest {
                remote_path: "/etc/passwd".into(),
                filename: "passwd".into(),
                kind: IphonePhotoKind::Photo,
                size_bytes: 128,
                captured_at: 1,
            },
        ];

        let map = service.photo_thumbnails(udid, &req).unwrap();
        assert!(!map.contains_key("/etc/passwd"));
        let thumb_path = map
            .get(remote)
            .expect("archived PNG should yield a cached JPEG thumbnail");
        assert!(Path::new(thumb_path).is_file());
        assert!(is_valid_jpeg_bytes(&fs::read(thumb_path).unwrap()));
        // 1x1 source PNG must NOT be upscaled to 480px by sips -Z.
        assert_eq!(probe_image_max_dimension(Path::new(thumb_path)), Some(1));

        // Second call must hit disk cache immediately even after removing the archived source.
        fs::remove_file(&archived_png).unwrap();
        let map2 = service.photo_thumbnails(udid, &req).unwrap();
        assert_eq!(
            map2.get(remote).map(String::as_str),
            Some(thumb_path.as_str())
        );

        // High-res image preview and oversized video cap checks.
        let archived_vid = photo_dir.join("IMG_2001.MOV");
        fs::write(&archived_vid, b"00000000ftypqt  preview-video-bytes").unwrap();
        let vid_remote = "/DCIM/100APPLE/IMG_2001.MOV";
        photos::record_archived_photos_atomic(
            &service.db,
            udid,
            &[(
                vid_remote.to_owned(),
                archived_vid.clone(),
                35,
                crypto::sha256_bytes(b"00000000ftypqt  preview-video-bytes"),
                Some(1_734_500_100),
            )],
        )
        .unwrap();
        let vid_preview = service
            .photo_preview(
                udid,
                &IphonePhotoThumbRequest {
                    remote_path: vid_remote.into(),
                    filename: "IMG_2001.MOV".into(),
                    kind: IphonePhotoKind::Video,
                    size_bytes: 35,
                    captured_at: 1_734_500_100,
                },
            )
            .unwrap();
        assert_eq!(vid_preview.media_kind, "video");
        assert!(vid_preview.local_path.ends_with(".mov"));
        assert!(Path::new(&vid_preview.local_path).is_file());

        // Truncated cached video (size != item.size_bytes) must NOT be returned as a cache hit;
        // removing archived copy forces Tier 2 fallback error instead of serving truncated bytes.
        fs::write(&vid_preview.local_path, b"truncated-18-bytes").unwrap();
        fs::remove_file(&archived_vid).unwrap();
        let trunc_err = service
            .photo_preview(
                udid,
                &IphonePhotoThumbRequest {
                    remote_path: vid_remote.into(),
                    filename: "IMG_2001.MOV".into(),
                    kind: IphonePhotoKind::Video,
                    size_bytes: 35,
                    captured_at: 1_734_500_100,
                },
            )
            .unwrap_err();
        assert_eq!(trunc_err.message, "photo_preview_fetch_failed");

        let too_big = service.photo_preview(
            udid,
            &IphonePhotoThumbRequest {
                remote_path: "/DCIM/100APPLE/HUGE.MOV".into(),
                filename: "HUGE.MOV".into(),
                kind: IphonePhotoKind::Video,
                size_bytes: MAX_VIDEO_PREVIEW_BYTES + 1,
                captured_at: 1_734_500_200,
            },
        );
        assert_eq!(too_big.unwrap_err().message, "preview_video_too_large");

        // Corrupt archived image must fall through to Tier 2 (device fetch error) rather than
        // returning local `photo_preview_render_failed` immediately.
        let corrupt_png = photo_dir.join("IMG_CORRUPT.PNG");
        fs::write(&corrupt_png, b"not-a-valid-image").unwrap();
        let corrupt_remote = "/DCIM/100APPLE/IMG_CORRUPT.PNG";
        photos::record_archived_photos_atomic(
            &service.db,
            udid,
            &[(
                corrupt_remote.to_owned(),
                corrupt_png.clone(),
                17,
                crypto::sha256_bytes(b"not-a-valid-image"),
                Some(1_734_500_300),
            )],
        )
        .unwrap();
        let corrupt_res = service.photo_preview(
            udid,
            &IphonePhotoThumbRequest {
                remote_path: corrupt_remote.into(),
                filename: "IMG_CORRUPT.PNG".into(),
                kind: IphonePhotoKind::Screenshot,
                size_bytes: 17,
                captured_at: 1_734_500_300,
            },
        );
        assert_eq!(
            corrupt_res.unwrap_err().message,
            "photo_preview_fetch_failed"
        );
    }

    #[test]
    fn prune_cache_dir_enforces_file_count_and_total_bytes_while_protecting_newest() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let f1 = dir.join("a.bin");
        let f2 = dir.join("b.bin");
        let f3 = dir.join("c.bin");
        let fresh_tmp = dir.join(".preview-active.mov");
        let stale_tmp = dir.join(".preview-orphan.mov");

        fs::write(&stale_tmp, vec![8u8; 900]).unwrap();
        std::thread::sleep(Duration::from_millis(30));
        fs::write(&f1, vec![1u8; 400]).unwrap();
        std::thread::sleep(Duration::from_millis(15));
        fs::write(&f2, vec![2u8; 400]).unwrap();
        std::thread::sleep(Duration::from_millis(15));
        fs::write(&f3, vec![3u8; 600]).unwrap();
        fs::write(&fresh_tmp, vec![9u8; 900]).unwrap();

        // Total non-hidden bytes = 1400 > 700 limit; must evict f1 and f2, keep protected f3 and fresh tmp.
        prune_cache_dir(dir, 10, 700, Some(&f3));
        assert!(!f1.exists());
        assert!(!f2.exists());
        assert!(f3.exists());
        assert!(fresh_tmp.exists());
        assert!(stale_tmp.exists());

        // Orphan temp files older than orphan_max_age are reaped while fresh ones remain.
        prune_cache_dir_with_orphan_age(dir, 10, 700, Some(&f3), Duration::from_millis(25));
        assert!(!stale_tmp.exists());
        assert!(fresh_tmp.exists());

        // Even if protected file alone exceeds max_bytes, it must not be deleted.
        prune_cache_dir(dir, 1, 100, Some(&f3));
        assert!(f3.exists());
    }

    #[test]
    #[ignore = "requires a live USB-attached paired iOS device"]
    fn live_usb_probe_returns_storage_battery_and_posture() {
        let devs = usbmux::list_usbmux_devices().unwrap();
        let usb = devs
            .into_iter()
            .find(|d| !d.connection_type.eq_ignore_ascii_case("Network"))
            .expect("attach an iPhone over USB");
        let start = Instant::now();
        let mut facts = ProbedDeviceFacts::default();
        probe_via_lockdown_tls(usb.device_id, &usb.serial_number, &mut facts);
        let elapsed = start.elapsed();
        eprintln!(
            "live TLS probe in {:?}: cap={:?} avail={:?} sys={:?} segs={:?} batt={:?} dev_mode={:?} profs={:?} ({:?}) certs={:?} ({:?})",
            elapsed,
            facts.capacity_bytes,
            facts.available_bytes,
            facts.system_data_bytes,
            facts.storage_segments,
            facts.battery,
            facts.developer_mode,
            facts.profile_count,
            facts.profile_detail,
            facts.custom_cert_count,
            facts.cert_detail,
        );
        assert!(facts.capacity_bytes.is_some());
        assert!(facts.available_bytes.is_some());
        assert!(facts.battery.is_some());
        assert!(facts.profile_count.is_some());
        assert!(facts.developer_mode.is_some());
    }

    #[test]
    #[ignore = "requires a live USB-attached paired iOS device"]
    fn live_usb_springboard_icon_and_afc_smoke() {
        let devs = usbmux::list_usbmux_devices().unwrap();
        let usb = devs
            .into_iter()
            .find(|d| !d.connection_type.eq_ignore_ascii_case("Network"))
            .expect("attach an iPhone over USB");
        let mut session =
            usbmux::LockdownTlsSession::connect(usb.device_id, &usb.serial_number).unwrap();
        let sb_stream =
            session.connect_service("com.apple.springboardservices", Duration::from_secs(4));
        let safari_png_len = sb_stream.and_then(|mut s| {
            usbmux::fetch_springboard_icon_png(&mut s, "com.apple.mobilesafari")
                .ok()
                .flatten()
                .map(|b| b.len())
        });
        let afc_stream = session.connect_service("com.apple.afc", Duration::from_secs(4));
        let (dcim_buckets, ios_thumbs_dir, sample_thumb_ok) = match afc_stream {
            Some(s) => {
                let mut afc = usbmux::AfcClient::new(s);
                let dcim = afc.read_dir("/DCIM").ok().flatten();
                let thumbs_v2 = afc.read_dir("/PhotoData/Thumbnails/V2/DCIM").ok().flatten();
                let mut sample_ok = false;
                if let Some(buckets) = dcim.as_ref()
                    && let Some(first_bucket) = buckets.iter().find(|b| !b.starts_with('.'))
                    && let Ok(Some(files)) = afc.read_dir(&format!("/DCIM/{first_bucket}"))
                    && let Some(first_img) = files.iter().find(|f| {
                        let l = f.to_ascii_lowercase();
                        l.ends_with(".png") || l.ends_with(".jpg") || l.ends_with(".heic")
                    })
                {
                    let remote = format!("/DCIM/{first_bucket}/{first_img}");
                    let stage = PrivateTempDir::create("opennavo-live-smoke-").unwrap();
                    let tmp_src = stage.path().join(first_img);
                    let dst_jpg = stage.path().join("thumb.jpg");
                    let pulled = fs::File::create(&tmp_src).ok().and_then(|mut f| {
                        afc.read_file_to_writer(&remote, MAX_USB_IMAGE_THUMB_SOURCE_BYTES, &mut f)
                            .ok()
                            .flatten()
                    });
                    if pulled.is_some_and(|n| n > 0) {
                        sample_ok = render_thumbnail_to_jpeg(&tmp_src, false, &dst_jpg);
                    }
                }
                (dcim.map(|v| v.len()), thumbs_v2.map(|v| v.len()), sample_ok)
            }
            None => (None, None, false),
        };
        eprintln!(
            "live smoke: safari_icon_png_bytes={safari_png_len:?} dcim_buckets={dcim_buckets:?} ios_thumbs_v2_buckets={ios_thumbs_dir:?} sample_thumb_ok={sample_thumb_ok}"
        );
        assert!(safari_png_len.is_some_and(|n| n > 100));
        assert!(dcim_buckets.is_some_and(|n| n > 0));
        assert!(sample_thumb_ok);
    }
}
