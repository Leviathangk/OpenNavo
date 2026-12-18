// SPDX-License-Identifier: GPL-3.0-only
use super::{
    bridge::{self, Bridge},
    *,
};
use crate::{AppError, db::Database};
use opennavo_firewall_core::{
    engine::Snapshot,
    matching::{MAX_LIST_BYTES, parse_blocklist},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::Read,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[derive(Debug, Clone)]
pub enum Update {
    Status(FirewallStatus),
    Alerts(Vec<FirewallAlert>),
    Changed(FirewallChangeKind),
    Activity(Vec<FirewallEvent>),
}
pub type Sink = Arc<dyn Fn(Update) + Send + Sync>;

// Snapshots keep up to 1,000 events. Index the previous snapshot once instead of
// searching it again for every event on each resident refresh. Compare the full
// event so changes to counts, verdicts, or app information still reach the UI.
fn changed_events<'a>(
    previous: Option<&'a Snapshot>,
    current: &'a Snapshot,
) -> impl Iterator<Item = &'a FirewallEvent> {
    let previous: HashMap<_, _> = previous
        .into_iter()
        .flat_map(|snapshot| &snapshot.events)
        .map(|event| (event.id.as_str(), event))
        .collect();
    current
        .events
        .iter()
        .filter(move |event| previous.get(event.id.as_str()).copied() != Some(*event))
}

/// An https URL (any letter case; the extension downloads it) or a file on this Mac, `~/` included.
fn list_source(raw: &str) -> Result<String, AppError> {
    let raw = raw.trim();
    if raw
        .get(..8)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("https://"))
    {
        let url = reqwest::Url::parse(raw).map_err(|_| failure(FirewallErrorCode::BlocklistUrl))?;
        if url.host_str().is_none() || !url.username().is_empty() || url.password().is_some() {
            return Err(failure(FirewallErrorCode::BlocklistUrl));
        }
        return Ok(url.to_string());
    }
    let path = match raw.strip_prefix("~/") {
        Some(rest) => std::env::var_os("HOME")
            .map(PathBuf::from)
            .ok_or_else(|| failure(FirewallErrorCode::BlocklistUrl))?
            .join(rest),
        None => PathBuf::from(raw),
    };
    if !path.is_absolute() {
        return Err(failure(FirewallErrorCode::BlocklistUrl));
    }
    Ok(path.to_string_lossy().into_owned())
}

/// Never installed, or removed and waiting for macOS to delete it at restart: no extension answers.
fn absent(extension: FirewallExtensionState) -> bool {
    matches!(
        extension,
        FirewallExtensionState::NotInstalled | FirewallExtensionState::RemovalPending
    )
}

/// Setup choices waiting for the extension to acknowledge them. Kept in the database, so they survive OpenNavo
/// restarting before the extension is approved or a restart finishes installing it.
#[derive(Clone, Serialize, Deserialize)]
struct Configuration {
    id: String,
    options: FirewallEnableOptions,
    /// Set up again after a removal: the extension first deletes the rules, lists and activity it kept.
    #[serde(default)]
    fresh: bool,
}
const PENDING_KEY: &str = "firewall_pending_configuration";
/// A removal was requested; once macOS confirms it, the next setup starts from a clean state (WIPE_KEY).
const REMOVAL_KEY: &str = "firewall_removal_requested";
const WIPE_KEY: &str = "firewall_wipe_on_setup";
const STATS_INTERVAL: Duration = Duration::from_secs(30);

/// Matches `ANSWER_DELAY_MS` in `apps/desktop/src/components/firewall/meta.ts`. The frontend waits this
/// long before enabling its answer buttons; Rust checks the same delay so a reply that bypasses the
/// page is refused instead of becoming a rule before the user could have seen the question.
pub const ALERT_ANSWER_DELAY: Duration = Duration::from_millis(1000);

/// The question the window is showing (the queue head) and when Rust first saw it there.
#[derive(Debug)]
struct ArmedAlert {
    id: String,
    at: Instant,
}

/// A reply is accepted only for the alert at the queue head, and only after Rust has observed that
/// alert at the head for [`ALERT_ANSWER_DELAY`]. `now` is a parameter so tests need not sleep.
fn reply_allowed(
    armed: Option<&ArmedAlert>,
    head: Option<&str>,
    alert_id: &str,
    now: Instant,
) -> bool {
    let Some(head) = head else {
        return false;
    };
    if head != alert_id {
        return false;
    }
    armed.is_some_and(|armed| {
        armed.id == head && now.saturating_duration_since(armed.at) >= ALERT_ANSWER_DELAY
    })
}
struct Cache {
    status: FirewallStatus,
    /// The last snapshot that loaded; revisions and activity are compared against it across disconnects.
    snapshot: Option<Snapshot>,
    alerts: Vec<FirewallAlert>,
    /// The queue head (the alert the window shows) and when Rust first saw it there.
    armed: Option<ArmedAlert>,
    pending_options: Option<Configuration>,
    removal_requested: bool,
    cleanup_error: Option<FirewallFailure>,
    wipe: bool,
    /// Rule match statistics last announced as a rules change, and when.
    stats_announced: Option<u64>,
    stats_sent: Instant,
    activity: HashMap<String, FirewallEvent>,
    last_activity: Instant,
}
impl Default for Cache {
    fn default() -> Self {
        Self {
            status: FirewallStatus::not_bundled(),
            snapshot: None,
            alerts: Vec::new(),
            armed: None,
            pending_options: None,
            removal_requested: false,
            cleanup_error: None,
            wipe: false,
            stats_announced: None,
            stats_sent: Instant::now(),
            activity: HashMap::new(),
            last_activity: Instant::now(),
        }
    }
}
impl Cache {
    /// Start the answer delay when the queue head changes; the same head keeps its original arm time.
    fn arm(&mut self, head: Option<&str>, now: Instant) {
        if self.armed.as_ref().map(|armed| armed.id.as_str()) != head {
            self.armed = head.map(|id| ArmedAlert {
                id: id.to_owned(),
                at: now,
            });
        }
    }
}
pub struct Service {
    stopped: AtomicBool,
    bridge: Arc<dyn Bridge>,
    cache: Mutex<Cache>,
    refresh_gate: Mutex<()>,
    sink: Sink,
    icons: Option<(Database, PathBuf)>,
    icon_cache: Mutex<HashMap<String, Option<String>>>,
}
impl Service {
    pub fn new(bridge: Arc<dyn Bridge>, sink: Sink, icons: Option<(Database, PathBuf)>) -> Self {
        let mut cache = Cache::default();
        if let Some((database, _)) = &icons {
            let meta = |key| database.meta(key).ok().flatten().unwrap_or_default();
            cache.pending_options = serde_json::from_str(&meta(PENDING_KEY)).ok();
            cache.removal_requested = meta(REMOVAL_KEY) == "1";
            cache.wipe = meta(WIPE_KEY) == "1";
        }
        Self {
            stopped: AtomicBool::new(false),
            bridge,
            cache: Mutex::new(cache),
            refresh_gate: Mutex::new(()),
            sink,
            icons,
            icon_cache: Mutex::new(HashMap::new()),
        }
    }
    /// The app database (shared with the icon cache); tests run without one.
    fn database(&self) -> Option<&Database> {
        self.icons.as_ref().map(|(database, _)| database)
    }
    fn remember(&self, key: &str, value: &str) {
        if let Some(database) = self.database()
            && database.set_meta(key, value).is_err()
        {
            log::warn!("Firewall setup state not saved: {key}");
        }
    }
    fn remember_pending(&self, pending: Option<&Configuration>) {
        let value = pending
            .and_then(|pending| serde_json::to_string(pending).ok())
            .unwrap_or_default();
        self.remember(PENDING_KEY, &value);
    }
    pub fn shutdown(&self) {
        self.stopped.store(true, Ordering::Release);
        self.bridge.disconnect();
    }
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }
    fn call<T: DeserializeOwned>(&self, request: Value) -> Result<T, AppError> {
        if self.is_stopped() {
            return Err(failure(FirewallErrorCode::Disconnected));
        }
        let value = bridge::call_typed(self.bridge.as_ref(), request)?;
        if self.is_stopped() {
            self.bridge.disconnect();
            return Err(failure(FirewallErrorCode::Disconnected));
        }
        Ok(value)
    }
    fn available(&self) -> Result<FirewallStatus, AppError> {
        let status = bridge::status(self.bridge.as_ref())?;
        match status.availability {
            FirewallAvailability::Available => Ok(status),
            FirewallAvailability::NotInApplications => {
                Err(failure(FirewallErrorCode::NotInApplications))
            }
            _ => Err(failure(FirewallErrorCode::NotBundled)),
        }
    }
    pub fn refresh(&self, force_alerts: bool) -> Result<FirewallStatus, AppError> {
        let _gate = self
            .refresh_gate
            .lock()
            .map_err(|_| failure(FirewallErrorCode::Disconnected))?;
        if self.is_stopped() {
            return Err(failure(FirewallErrorCode::Disconnected));
        }
        let mut status = bridge::status(self.bridge.as_ref()).unwrap_or_else(|error| {
            let mut status = self
                .cache
                .lock()
                .map(|c| c.status.clone())
                .unwrap_or_else(|_| FirewallStatus::not_bundled());
            status.connected = false;
            status.pending_alerts = 0;
            status.error = Some(FirewallFailure {
                code: FirewallErrorCode::Disconnected,
                detail: error.detail,
            });
            status
        });
        let mut snapshot = None;
        if status.availability == FirewallAvailability::Available
            && status.extension == FirewallExtensionState::Installed
            && status.filter != FirewallFilterState::NeedsConsent
        {
            match self.call::<Snapshot>(json!({"op":"snapshot"})) {
                Ok(mut data) => {
                    // A successful authenticated snapshot is proof of recovery,
                    // including after a stale native status/operation timeout.
                    if status
                        .error
                        .as_ref()
                        .is_some_and(|e| e.code == FirewallErrorCode::Disconnected)
                    {
                        status.error = None;
                    }
                    let options = self
                        .cache
                        .lock()
                        .map_err(|_| failure(FirewallErrorCode::Disconnected))?
                        .pending_options
                        .clone();
                    if let Some(configuration) = options {
                        let acknowledged = data.configuration.as_deref() == Some(&configuration.id);
                        let settings = FirewallSettings {
                            mode: data.settings.mode,
                            allow_apple: configuration.options.allow_apple,
                            allow_installed: configuration.options.allow_installed,
                        };
                        // Do not resend while baseline preparation is in flight.
                        // Lost acknowledgements are reconciled via the stable ID.
                        let accepted = if acknowledged {
                            true
                        } else if data.preparing {
                            false
                        } else {
                            match self.call::<Value>(json!({
                                "op":"configure",
                                "id":configuration.id,
                                "settings":settings,
                                "fresh":configuration.fresh,
                            })) {
                                Ok(value) => value["accepted"] == true,
                                Err(error) => {
                                    status.error = Some(FirewallFailure {
                                        code: if error.code == "E_FW_DISCONNECTED" {
                                            FirewallErrorCode::Disconnected
                                        } else {
                                            FirewallErrorCode::Activation
                                        },
                                        detail: error.detail,
                                    });
                                    false
                                }
                            }
                        };
                        if accepted {
                            let mut cache = self
                                .cache
                                .lock()
                                .map_err(|_| failure(FirewallErrorCode::Disconnected))?;
                            if cache
                                .pending_options
                                .as_ref()
                                .is_some_and(|pending| pending.id == configuration.id)
                            {
                                cache.pending_options = None;
                                self.remember_pending(None);
                                if configuration.fresh && cache.wipe {
                                    cache.wipe = false;
                                    self.remember(WIPE_KEY, "");
                                }
                            }
                        }
                        // No scanning occurs in configure, so this stays a short RPC.
                        if accepted
                            && !acknowledged
                            && let Ok(current) = self.call(json!({"op":"snapshot"}))
                        {
                            data = current;
                        }
                    }
                    for alert in &mut data.alerts {
                        self.icon(&mut alert.app);
                    }
                    for event in &mut data.events {
                        self.icon(&mut event.app);
                    }
                    status.connected = true;
                    status.preparing = data.preparing;
                    status.mode = data.settings.mode;
                    status.rule_count = data.rule_count;
                    status.pending_alerts = data.alerts.len() as u64;
                    status.blocked_today = data.blocked_today;
                    snapshot = Some(data);
                }
                Err(error) => {
                    if status.filter == FirewallFilterState::On && status.error.is_none() {
                        status.error = Some(FirewallFailure {
                            code: FirewallErrorCode::Disconnected,
                            detail: error.detail,
                        });
                    }
                }
            }
        }
        // The extension's state directory is root-owned and its process may already be gone.
        // Delete through the native authorized cleanup only after macOS confirms deactivation.
        let removed = matches!(
            status.extension,
            FirewallExtensionState::RemovalPending | FirewallExtensionState::NotInstalled
        );
        let cleanup = {
            let cache = self
                .cache
                .lock()
                .map_err(|_| failure(FirewallErrorCode::Disconnected))?;
            cache.removal_requested && removed && cache.cleanup_error.is_none()
        };
        let mut cleaned = false;
        if cleanup {
            match self.call::<bool>(json!({"op":"cleanup"})) {
                Ok(true) => cleaned = true,
                Ok(false) => status.extension = FirewallExtensionState::Uninstalling,
                Err(error) => {
                    let problem = FirewallFailure {
                        code: FirewallErrorCode::Removal,
                        detail: error.detail,
                    };
                    self.cache
                        .lock()
                        .map_err(|_| failure(FirewallErrorCode::Disconnected))?
                        .cleanup_error = Some(problem);
                }
            }
        }
        let mut updates = Vec::new();
        {
            let mut cache = self
                .cache
                .lock()
                .map_err(|_| failure(FirewallErrorCode::Disconnected))?;
            if removed
                && cache.removal_requested
                && let Some(error) = &cache.cleanup_error
            {
                status.error = Some(error.clone());
            }
            if status != cache.status {
                updates.push(Update::Status(status.clone()));
            }
            // Only this app removes its extension, so a removal waiting for a restart means the next setup wipes.
            let removed = matches!(
                status.extension,
                FirewallExtensionState::RemovalPending | FirewallExtensionState::NotInstalled
            );
            if (cache.removal_requested && removed)
                || (status.extension == FirewallExtensionState::RemovalPending && !cache.wipe)
            {
                cache.wipe = true;
                self.remember(WIPE_KEY, "1");
            }
            if cache.removal_requested
                && (cleaned || status.extension == FirewallExtensionState::Installed)
            {
                // Cancellation leaves the existing policy intact; no reconfiguration is needed.
                cache.removal_requested = false;
                cache.cleanup_error = None;
                self.remember(REMOVAL_KEY, "");
                if cleaned {
                    cache.snapshot = None;
                    cache.activity.clear();
                }
            }
            let alerts = snapshot
                .as_ref()
                .map(|s| s.alerts.clone())
                .unwrap_or_default();
            let head = alerts.first().map(|alert| alert.id.clone());
            if force_alerts || cache.alerts != alerts {
                cache.alerts = alerts.clone();
                updates.push(Update::Alerts(alerts));
            }
            cache.arm(head.as_deref(), Instant::now());
            if let Some(current) = &snapshot {
                for (changed, revision, previous) in [
                    (
                        FirewallChangeKind::Rules,
                        current.rules_revision,
                        cache.snapshot.as_ref().map(|s| s.rules_revision),
                    ),
                    (
                        FirewallChangeKind::Settings,
                        current.settings_revision,
                        cache.snapshot.as_ref().map(|s| s.settings_revision),
                    ),
                    (
                        FirewallChangeKind::Blocklists,
                        current.blocklists_revision,
                        cache.snapshot.as_ref().map(|s| s.blocklists_revision),
                    ),
                ] {
                    if previous != Some(revision) {
                        updates.push(Update::Changed(changed));
                        if changed == FirewallChangeKind::Rules {
                            cache.stats_announced = Some(current.rules_stats_revision);
                            cache.stats_sent = Instant::now();
                        }
                    }
                }
                // Match statistics move with nearly every connection. Reloading the whole rule list for them every
                // second wastes work, so they ride along at most every 30 seconds.
                if cache.stats_announced != Some(current.rules_stats_revision)
                    && cache.stats_sent.elapsed() >= STATS_INTERVAL
                {
                    if cache.stats_announced.is_some() {
                        updates.push(Update::Changed(FirewallChangeKind::Rules));
                    }
                    cache.stats_announced = Some(current.rules_stats_revision);
                    cache.stats_sent = Instant::now();
                }
                let changed: Vec<_> = changed_events(cache.snapshot.as_ref(), current)
                    .cloned()
                    .collect();
                for event in changed {
                    cache.activity.insert(event.id.clone(), event);
                }
            }
            if cache.last_activity.elapsed() >= Duration::from_secs(1) && !cache.activity.is_empty()
            {
                let mut activity: Vec<_> = cache.activity.drain().map(|(_, event)| event).collect();
                activity.sort_by_key(|e| std::cmp::Reverse(e.at));
                updates.push(Update::Activity(activity));
                cache.last_activity = Instant::now();
            }
            cache.status = status.clone();
            if snapshot.is_some() {
                cache.snapshot = snapshot;
            }
        }
        super::set_protection(&status);
        for update in updates {
            (self.sink)(update);
        }
        Ok(status)
    }
    pub fn status(&self) -> Result<FirewallStatus, AppError> {
        self.refresh(false)
    }
    // None activates the bundled extension without replacing its persisted configuration.
    pub fn enable(
        &self,
        options: impl Into<Option<FirewallEnableOptions>>,
    ) -> Result<FirewallStatus, AppError> {
        let gate = self
            .refresh_gate
            .lock()
            .map_err(|_| failure(FirewallErrorCode::Disconnected))?;
        let status = self.available()?;
        let options = options.into();
        // Setting up (nothing installed) takes the choices just made. Turning on an installed extension keeps setup
        // choices it hasn't acknowledged yet: the switch passes the extension's own, never-configured defaults.
        let setup = matches!(
            status.extension,
            FirewallExtensionState::NotInstalled
                | FirewallExtensionState::RemovalPending
                | FirewallExtensionState::Failed
        );
        {
            let mut cache = self
                .cache
                .lock()
                .map_err(|_| failure(FirewallErrorCode::Disconnected))?;
            if setup || (cache.pending_options.is_none() && options.is_some()) {
                cache.pending_options = options.map(|options| Configuration {
                    id: uuid::Uuid::now_v7().to_string(),
                    options,
                    fresh: setup && cache.wipe,
                });
                self.remember_pending(cache.pending_options.as_ref());
            }
        }
        let _: FirewallStatus = self.call(json!({"op":"enable"}))?;
        drop(gate);
        self.refresh(false)
    }
    pub fn disable(&self, uninstall: bool) -> Result<FirewallStatus, AppError> {
        let gate = self
            .refresh_gate
            .lock()
            .map_err(|_| failure(FirewallErrorCode::Disconnected))?;
        let initial = self.available()?;
        {
            let mut cache = self
                .cache
                .lock()
                .map_err(|_| failure(FirewallErrorCode::Disconnected))?;
            cache.pending_options = None;
            self.remember_pending(None);
            if uninstall {
                cache.removal_requested = true;
                cache.cleanup_error = None;
                self.remember(REMOVAL_KEY, "1");
            }
        }
        // Never reset before macOS confirms removal: cancellation must preserve all policy data.
        // refresh deletes persisted data after confirmed removal; WIPE_KEY is a reinstall fallback.
        // Disabling must remain possible when the extension or its XPC endpoint has failed, so nothing here waits for
        // it. No policy suspend up front either: if macOS then refuses to stop the filter, a suspended engine would
        // let everything through unlogged. Stopping the filter suspends it; dropping the client releases questions.
        self.bridge.disconnect();
        if !(uninstall && absent(initial.extension)) {
            let _: FirewallStatus =
                self.call(json!({"op":if uninstall {"uninstall"}else{"disable"}}))?;
        }
        // No refresh can observe Installed between setting the intent and submitting it.
        drop(gate);
        self.refresh(true)
    }
    pub fn open_approval(&self) -> Result<(), AppError> {
        self.available()?;
        self.call(json!({"op":"open_approval"}))
    }
    pub fn identify(&self, path: String) -> Result<FirewallApp, AppError> {
        self.available()?;
        let mut app: FirewallApp = self.call(json!({"op":"identify","path":path}))?;
        self.icon(&mut app);
        Ok(app)
    }
    pub fn settings(&self) -> Result<FirewallSettings, AppError> {
        let status = self.available()?;
        if absent(status.extension) {
            return Ok(FirewallSettings::default());
        }
        self.call(json!({"op":"settings"}))
    }
    pub fn list<T: DeserializeOwned>(&self, request: Value) -> Result<Vec<T>, AppError> {
        let status = bridge::status(self.bridge.as_ref())?;
        if status.availability != FirewallAvailability::Available || absent(status.extension) {
            return Ok(vec![]);
        }
        self.call(request)
    }
    pub fn rules(&self) -> Result<Vec<FirewallRule>, AppError> {
        let mut rules: Vec<FirewallRule> = self.list(json!({"op":"rules"}))?;
        for rule in &mut rules {
            if let Some(app) = &mut rule.app {
                self.icon(app);
            }
        }
        Ok(rules)
    }
    pub fn alerts(&self) -> Result<Vec<FirewallAlert>, AppError> {
        let mut alerts: Vec<FirewallAlert> = self.list(json!({"op":"alerts"}))?;
        for alert in &mut alerts {
            self.icon(&mut alert.app);
        }
        Ok(alerts)
    }
    pub fn events(&self, query: FirewallEventsQuery) -> Result<Vec<FirewallEvent>, AppError> {
        let mut events: Vec<FirewallEvent> = self.list(json!({"op":"events","query":query}))?;
        for event in &mut events {
            self.icon(&mut event.app);
        }
        Ok(events)
    }
    /// Reject a reply unless it names the alert currently at the queue head and that alert has been
    /// armed for at least [`ALERT_ANSWER_DELAY`]. The native engine answers any question it still has,
    /// so this check is what keeps a scripted or click-through reply from answering the wrong card.
    fn check_alert_reply(&self, reply: &FirewallReply) -> Result<(), AppError> {
        let cache = self
            .cache
            .lock()
            .map_err(|_| failure(FirewallErrorCode::Disconnected))?;
        if reply_allowed(
            cache.armed.as_ref(),
            cache.alerts.first().map(|alert| alert.id.as_str()),
            &reply.alert_id,
            Instant::now(),
        ) {
            Ok(())
        } else {
            Err(failure(FirewallErrorCode::UnknownAlert))
        }
    }
    /// Answer the question shown in the alert window. The Rust side enforces the arm delay and the
    /// queue-head check even if the window's frontend is bypassed.
    pub fn reply(&self, reply: FirewallReply) -> Result<(), AppError> {
        self.available()?;
        self.check_alert_reply(&reply)?;
        let result = self.call::<Value>(json!({"op":"alert_reply","reply":reply}));
        // Replay the queue even after an expired/stale alert, so the window cannot keep a dead card.
        let refreshed = self.refresh(true);
        match result {
            Ok(_) => {
                refreshed?;
                Ok(())
            }
            Err(error) => Err(error),
        }
    }
    pub fn mutate<T: DeserializeOwned>(&self, request: Value) -> Result<T, AppError> {
        self.available()?;
        // The IPC command uses `reply`, which also enforces the arm delay and queue head. Direct
        // mutate callers keep the replay-after-a-stale-reply behavior.
        let reply = request["op"] == "alert_reply";
        let result = self.call(request);
        let refreshed = self.refresh(reply);
        match result {
            Ok(value) => {
                refreshed?;
                Ok(value)
            }
            Err(error) => Err(error),
        }
    }
    pub fn blocklist_load(
        &self,
        source: Option<String>,
        id: Option<String>,
    ) -> Result<FirewallBlocklist, AppError> {
        self.available()?;
        let source = list_source(&match source {
            Some(source) => source,
            None => self
                .list::<FirewallBlocklist>(json!({"op":"blocklists"}))?
                .into_iter()
                .find(|list| Some(&list.id) == id.as_ref())
                .map(|list| list.source)
                .ok_or_else(|| failure(FirewallErrorCode::BlocklistFormat))?,
        })?;
        let text = if source.starts_with("https://") {
            None
        } else {
            // A list file that moved or became unreadable is a file problem, not an unsupported address.
            let path = std::path::Path::new(&source);
            if !path.is_file() {
                return Err(failure(FirewallErrorCode::BlocklistFile));
            }
            let file =
                std::fs::File::open(path).map_err(|_| failure(FirewallErrorCode::BlocklistFile))?;
            let mut bytes = Vec::new();
            file.take(MAX_LIST_BYTES as u64 + 1)
                .read_to_end(&mut bytes)
                .map_err(|_| failure(FirewallErrorCode::BlocklistFile))?;
            parse_blocklist(&bytes).map_err(failure)?;
            Some(
                String::from_utf8(bytes)
                    .map_err(|_| failure(FirewallErrorCode::BlocklistFormat))?,
            )
        };
        self.mutate(json!({"op":if id.is_some(){"blocklist_refresh"}else{"blocklist_add"},"source":source,"id":id,"text":text}))
    }
    pub fn show(&self) -> Result<(), AppError> {
        self.available()?;
        (self.sink)(Update::Alerts(self.alerts()?));
        Ok(())
    }
    fn icon(&self, app: &mut FirewallApp) {
        let Some((database, cache)) = &self.icons else {
            return;
        };
        let raw_path = app.bundle_path.as_deref().unwrap_or(&app.path);
        let path = crate::monitor::icons::outermost_app_bundle_str(raw_path).unwrap_or(raw_path);
        let Ok(mut icons) = self.icon_cache.lock() else {
            return;
        };
        if icons.len() > 4096 {
            icons.clear();
        }
        app.icon_path = icons
            .entry(path.into())
            .or_insert_with(|| {
                crate::library::files::icon(database, std::path::Path::new(path), cache).ok()
            })
            .clone();
    }
}

#[cfg(test)]
mod activity_tests {
    use super::*;

    fn snapshot(count: usize) -> Snapshot {
        let event: FirewallEvent = serde_json::from_value(json!({
            "id":"fixture", "at":1000,
            "app":{"key":"path:/fixture/tool", "name":"tool", "path":"/fixture/tool",
                "bundlePath":null, "bundleId":null, "signingId":null, "teamId":null,
                "teamName":null, "signer":"unsigned", "iconPath":null},
            "remoteAddress":"192.0.2.1", "remoteHost":null, "port":443, "protocol":"tcp",
            "action":"block", "reason":"rule", "ruleId":"rule", "blocklistId":null, "count":1
        }))
        .unwrap();
        let mut snapshot = opennavo_firewall_core::engine::Engine::default().snapshot();
        snapshot.events = (0..count)
            .map(|index| FirewallEvent {
                id: uuid::Uuid::from_u128(index as u128).to_string(),
                ..event.clone()
            })
            .collect();
        snapshot
    }

    #[test]
    fn activity_preserves_full_updates_without_reemitting_unchanged_or_reordered_events() {
        let previous = snapshot(5);
        let mut current = previous.clone();
        current.events.reverse();
        assert_eq!(changed_events(Some(&previous), &current).count(), 0);
        current.events[0].count += 1;
        current.events[1].app.icon_path = Some("/fixture/icon.png".into());
        current.events[2].reason = FirewallVerdictReason::Timeout;
        current.events[3].id = "new-event".into();
        assert_eq!(
            changed_events(Some(&previous), &current).collect::<Vec<_>>(),
            current.events[..4].iter().collect::<Vec<_>>()
        );
        assert_eq!(changed_events(None, &current).count(), 5);
        // Evicted records are absent from a snapshot; they are not new activity.
        current.events.drain(..4);
        assert_eq!(changed_events(Some(&previous), &current).count(), 0);
    }

    #[test]
    #[ignore = "manual resident activity comparison benchmark"]
    fn activity_diff_perf() {
        use std::{hint::black_box, time::Instant};
        let previous = snapshot(1000);
        let current = previous.clone();
        for round in 0..3 {
            let started = Instant::now();
            for _ in 0..200 {
                let changed = black_box(&current)
                    .events
                    .iter()
                    .filter(|event| !black_box(&previous).events.contains(event))
                    .count();
                assert_eq!(black_box(changed), 0);
            }
            let before = started.elapsed().as_secs_f64() * 1000.0 / 200.0;
            let started = Instant::now();
            for _ in 0..200 {
                assert_eq!(
                    black_box(
                        changed_events(Some(black_box(&previous)), black_box(&current)).count()
                    ),
                    0
                );
            }
            let after = started.elapsed().as_secs_f64() * 1000.0 / 200.0;
            eprintln!(
                "activity-diff round={round} events=1000 before_ms={before:.6} after_ms={after:.6}"
            );
        }
    }
}

#[cfg(test)]
mod reply_tests {
    use super::*;

    fn alert(id: &str) -> FirewallAlert {
        serde_json::from_value(json!({
            "id": id,
            "app": {
                "key": "path:/fixture/tool", "name": "tool", "path": "/fixture/tool",
                "bundlePath": null, "bundleId": null, "signingId": null, "teamId": null,
                "teamName": null, "signer": "unsigned", "iconPath": null
            },
            "pid": 42, "args": [], "ancestors": [],
            "remoteAddress": "192.0.2.1", "remoteHost": null, "port": 443,
            "protocol": "tcp", "at": 1000, "waiting": 1, "released": false, "deadline": null
        }))
        .expect("fixture alert")
    }

    fn reply(alert_id: &str) -> FirewallReply {
        FirewallReply {
            alert_id: alert_id.into(),
            action: FirewallAction::Block,
            scope: FirewallReplyScope::App,
            until: FirewallRuleUntil::Always,
        }
    }

    /// A bridge that records every request and answers only status and alert_reply.
    struct TestBridge {
        requests: Mutex<Vec<Value>>,
    }

    impl Bridge for TestBridge {
        fn request(&self, request: Value) -> Result<Value, AppError> {
            self.requests.lock().unwrap().push(request.clone());
            match request["op"].as_str() {
                Some("status") => {
                    let mut status = FirewallStatus::not_bundled();
                    status.availability = FirewallAvailability::Available;
                    Ok(serde_json::to_value(status).unwrap())
                }
                Some("alert_reply") => Ok(Value::Null),
                _ => Err(failure(FirewallErrorCode::Disconnected)),
            }
        }
    }

    fn requested(bridge: &TestBridge, op: &str) -> bool {
        bridge
            .requests
            .lock()
            .unwrap()
            .iter()
            .any(|request| request["op"].as_str() == Some(op))
    }

    fn service() -> (Arc<TestBridge>, Arc<Service>) {
        let bridge = Arc::new(TestBridge {
            requests: Mutex::new(Vec::new()),
        });
        let service = Arc::new(Service::new(bridge.clone(), Arc::new(|_| {}), None));
        (bridge, service)
    }

    #[test]
    fn reply_must_name_the_alert_at_the_queue_head() {
        let (bridge, service) = service();
        {
            let mut cache = service.cache.lock().unwrap();
            cache.alerts = vec![alert("head"), alert("next")];
            cache.armed = Some(ArmedAlert {
                id: "head".into(),
                at: Instant::now() - ALERT_ANSWER_DELAY,
            });
        }
        assert_eq!(
            service.reply(reply("next")).unwrap_err().code,
            "E_FW_UNKNOWN_ALERT"
        );
        assert!(
            !requested(&bridge, "alert_reply"),
            "a non-head alert never reaches the engine"
        );
        service.reply(reply("head")).expect("head alert accepted");
        assert!(requested(&bridge, "alert_reply"));
    }

    #[test]
    fn reply_is_refused_before_the_head_alert_has_been_armed() {
        let (bridge, service) = service();
        {
            let mut cache = service.cache.lock().unwrap();
            cache.alerts = vec![alert("head")];
            cache.armed = Some(ArmedAlert {
                id: "head".into(),
                at: Instant::now(),
            });
        }
        assert_eq!(
            service.reply(reply("head")).unwrap_err().code,
            "E_FW_UNKNOWN_ALERT"
        );
        assert!(
            !requested(&bridge, "alert_reply"),
            "an early reply never reaches the engine"
        );
    }

    #[test]
    fn a_new_queue_head_restarts_the_answer_delay() {
        let start = Instant::now();
        let later = start + Duration::from_secs(5);
        let mut cache = Cache::default();
        cache.arm(Some("one"), start);
        let armed = cache.armed.as_ref().expect("armed");
        assert_eq!((armed.id.as_str(), armed.at), ("one", start));

        // The same head keeps its original arm time, so a refresh cannot keep pushing the answer out.
        cache.arm(Some("one"), later);
        assert_eq!(cache.armed.as_ref().unwrap().at, start);

        cache.arm(Some("two"), later);
        let armed = cache.armed.as_ref().expect("re-armed");
        assert_eq!((armed.id.as_str(), armed.at), ("two", later));

        cache.arm(None, later);
        assert!(cache.armed.is_none());
    }

    #[test]
    fn answer_delay_matches_the_frontend_constant() {
        assert_eq!(ALERT_ANSWER_DELAY, Duration::from_millis(1000));
        let meta = include_str!("../../../src/components/firewall/meta.ts");
        assert!(
            meta.contains("export const ANSWER_DELAY_MS = 1000;"),
            "Rust and the firewall window must use the same delay"
        );
    }

    #[test]
    fn reply_allowed_names_the_head_and_enforces_the_delay() {
        let start = Instant::now();
        let armed = ArmedAlert {
            id: "one".into(),
            at: start,
        };
        assert!(!reply_allowed(Some(&armed), Some("one"), "one", start));
        assert!(!reply_allowed(
            Some(&armed),
            Some("one"),
            "one",
            start + Duration::from_millis(999)
        ));
        assert!(reply_allowed(
            Some(&armed),
            Some("one"),
            "one",
            start + ALERT_ANSWER_DELAY
        ));
        // A different head is refused even when its own id is old enough.
        assert!(!reply_allowed(
            Some(&armed),
            Some("two"),
            "one",
            start + ALERT_ANSWER_DELAY
        ));
        assert!(!reply_allowed(
            Some(&armed),
            Some("two"),
            "two",
            start + ALERT_ANSWER_DELAY
        ));
        assert!(!reply_allowed(
            Some(&armed),
            None,
            "one",
            start + ALERT_ANSWER_DELAY
        ));
        assert!(!reply_allowed(
            None,
            Some("one"),
            "one",
            start + ALERT_ANSWER_DELAY
        ));
    }
}

#[cfg(test)]
mod source_tests {
    use super::*;

    #[test]
    fn list_sources_accept_any_https_case_and_home_paths_only() {
        assert_eq!(
            list_source(" HTTPS://Example.com/hosts.txt ").unwrap(),
            "https://example.com/hosts.txt"
        );
        assert_eq!(
            list_source("/tmp/lists/ads.txt").unwrap(),
            "/tmp/lists/ads.txt"
        );
        if let Some(home) = std::env::var_os("HOME") {
            let expected = PathBuf::from(home).join("Downloads/hosts");
            assert_eq!(
                list_source("~/Downloads/hosts").unwrap(),
                expected.to_string_lossy()
            );
        }
        for invalid in [
            "http://example.com/hosts",
            "https://user:secret@example.com/hosts",
            "lists/ads.txt",
            "~other/hosts",
        ] {
            assert_eq!(list_source(invalid).unwrap_err().code, "E_FW_BLOCKLIST_URL");
        }
    }
}
