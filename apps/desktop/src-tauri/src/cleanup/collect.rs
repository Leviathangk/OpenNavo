use super::{Engine, Entry, EntryItem, owner::Owner, poison, protect, reconcile, rules, tree};
use crate::{
    AppError,
    core::DesktopCore,
    model::*,
    uninstall::{self, CachedApp, ItemAction},
};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

#[path = "checkouts.rs"]
pub(crate) mod checkouts;

struct RequestGuard {
    engine: Arc<Engine>,
    id: String,
    flag: Arc<AtomicBool>,
}
impl Drop for RequestGuard {
    fn drop(&mut self) {
        self.flag.store(true, Ordering::Release);
        let _ = self.engine.cancel(&self.id);
        if let Ok(mut requests) = self.engine.requests.lock() {
            requests.remove(&self.id);
        }
    }
}
fn local_model_owner(rule: &rules::LocalModelRule) -> Owner {
    let mut owner = Owner::tool(rule.processes);
    owner.tool_key = Some(rule.title.into());
    owner.group_key = Some(format!("local-models:{}", rule.path));
    owner.group_subtitle = Some(format!("~/{}", rule.path));
    owner.evidence = Some(rule.evidence.into());
    owner
}
type HistoryEntry = (PathBuf, i64, u64, &'static rules::HistoryRule);
type HistoryGroups = BTreeMap<(String, String), Vec<HistoryEntry>>;
struct Collected {
    category: CategoryReport,
    incomplete: Vec<SkippedLocation>,
    items: BTreeMap<String, EntryItem>,
    skipped_keys: Vec<(String, SkippedGroupReason)>,
    /// Whole artifacts skipped as in use; their held bytes are already counted by the skipped group, so a leaf
    /// listed below one must not count them again.
    skipped_roots: BTreeSet<PathBuf>,
}
impl Collected {
    fn new(key: CleanupCategory) -> Self {
        Self {
            category: CategoryReport {
                key,
                risk: match key {
                    CleanupCategory::Leftovers
                    | CleanupCategory::Installers
                    | CleanupCategory::ProjectArtifacts
                    | CleanupCategory::ProjectCheckouts
                    | CleanupCategory::Docker
                    | CleanupCategory::AiHistory
                    | CleanupCategory::LocalModels
                    | CleanupCategory::Trash => CleanupRisk::Review,
                    CleanupCategory::DeviceBackups => CleanupRisk::Personal,
                    _ => CleanupRisk::Rebuildable,
                },
                bytes: 0,
                complete: true,
                groups: vec![],
                skipped: vec![],
                history: None,
            },
            incomplete: vec![],
            items: BTreeMap::new(),
            skipped_keys: vec![],
            skipped_roots: BTreeSet::new(),
        }
    }
    fn skip(
        &mut self,
        owner: &Owner,
        title: String,
        bytes: Option<u64>,
        reason: SkippedGroupReason,
        processes: Vec<String>,
    ) {
        let key = owner
            .app_id
            .as_ref()
            .or(owner.bundle.as_ref())
            .or(owner.tool_key.as_ref())
            .unwrap_or(&title)
            .clone();
        if let Some(index) = self
            .skipped_keys
            .iter()
            .position(|(id, why)| *id == key && *why == reason)
        {
            let previous = &mut self.category.skipped[index];
            previous.bytes = match (previous.bytes, bytes) {
                (Some(a), Some(b)) => Some(a.saturating_add(b)),
                _ => None,
            };
            previous.processes.extend(processes);
            previous.processes.sort();
            previous.processes.dedup();
        } else {
            self.skipped_keys.push((key, reason));
            self.category.skipped.push(SkippedGroup {
                title,
                app_id: owner.app_id.clone(),
                bytes,
                reason,
                processes,
                count: 0,
            });
        }
    }
    fn incomplete(&mut self, path: &Path, reason: SkippedLocationReason) {
        self.category.complete = false;
        let location = SkippedLocation {
            path: path.to_string_lossy().into_owned(),
            reason,
        };
        if !self.incomplete.contains(&location) {
            self.incomplete.push(location);
        }
    }
}
#[derive(Clone)]
struct Candidate {
    path: PathBuf,
    owner: Owner,
    title: String,
    reason: CleanupReason,
    age_days: Option<i64>,
    /// Listed with its measured size but never offered (a project touched recently).
    skip: Option<SkippedGroupReason>,
    /// Overrides `rules::default_selected` for this candidate (a stale project's whole `target` starts checked).
    preselect: Option<bool>,
}
struct Collector<'a> {
    engine: &'a Engine,
    apps: &'a [CachedApp],
    rules: Vec<ProtectRule>,
    permissions: Permissions,
    progress: Arc<super::progress::Progress>,
    flag: &'a AtomicBool,
    deadline: Instant,
    result: Collected,
    activity: &'a Result<super::owner::Activity, AppError>,
    pending: Vec<Candidate>,
    /// Folders searched for project build output: the configured roots plus the usual places that exist.
    project_roots: Vec<PathBuf>,
}
impl Collector<'_> {
    fn progress(&self, path: Option<&Path>) {
        let _ = self
            .progress
            .update(self.result.category.key, path, self.result.category.bytes);
    }
    fn check(&self) -> Result<(), AppError> {
        // Candidate discovery is cancellation-bound, never measurement-deadline-bound.
        if self.flag.load(Ordering::Acquire) {
            return Err(AppError::new("E_CANCELED", "cleanup_canceled"));
        }
        Ok(())
    }
    fn children(&mut self, path: &Path) -> Result<Vec<PathBuf>, AppError> {
        self.check()?;
        if !uninstall::rules::parents_safe(path) {
            return Ok(vec![]);
        }
        match fs::symlink_metadata(path) {
            Ok(m) if m.is_symlink() || !m.is_dir() => return Ok(vec![]),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
            Err(_) => {
                self.result
                    .incomplete(path, SkippedLocationReason::Permission);
                return Ok(vec![]);
            }
            _ => {}
        }
        match fs::read_dir(path) {
            Ok(entries) => {
                let mut paths = vec![];
                for entry in entries {
                    self.check()?;
                    match entry {
                        Ok(entry) => paths.push(entry.path()),
                        Err(_) => self
                            .result
                            .incomplete(path, SkippedLocationReason::Permission),
                    }
                }
                paths.sort();
                Ok(paths)
            }
            Err(_) => {
                self.result
                    .incomplete(path, SkippedLocationReason::Permission);
                Ok(vec![])
            }
        }
    }
    fn fda(&mut self, path: &Path) -> bool {
        if self.permissions.full_disk_access != PermissionState::Granted {
            self.result
                .incomplete(path, SkippedLocationReason::FullDiskAccess);
            true
        } else {
            false
        }
    }
    fn add(
        &mut self,
        path: PathBuf,
        owner: Owner,
        title: String,
        reason: CleanupReason,
        age_days: Option<i64>,
    ) -> Result<(), AppError> {
        self.check()?;
        self.pending.push(Candidate {
            path,
            owner,
            title,
            reason,
            age_days,
            skip: None,
            preselect: None,
        });
        Ok(())
    }
    /// A candidate whose default selection differs from its reason's rule (a stale project's whole `target`).
    fn add_preselected(
        &mut self,
        path: PathBuf,
        owner: Owner,
        title: String,
        reason: CleanupReason,
        age_days: Option<i64>,
        selected: bool,
    ) -> Result<(), AppError> {
        self.add(path, owner, title, reason, age_days)?;
        if let Some(last) = self.pending.last_mut() {
            last.preselect = Some(selected);
        }
        Ok(())
    }
    /// A candidate that is measured and shown as skipped, never offered.
    fn add_skipped(
        &mut self,
        path: PathBuf,
        owner: Owner,
        title: String,
        reason: CleanupReason,
        skip: SkippedGroupReason,
    ) -> Result<(), AppError> {
        self.check()?;
        self.pending.push(Candidate {
            path,
            owner,
            title,
            reason,
            age_days: None,
            skip: Some(skip),
            preselect: None,
        });
        Ok(())
    }
    fn measure_candidates(&mut self) -> Result<(), AppError> {
        let pending =
            std::sync::Mutex::new(std::mem::take(&mut self.pending).into_iter().enumerate());
        let results = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..4 {
                let pending = &pending;
                let results = &results;
                let collector = &*self;
                scope.spawn(move || {
                    loop {
                        let candidate = pending.lock().unwrap().next();
                        let Some((index, candidate)) = candidate else {
                            break;
                        };
                        // Only folder walks share the slots. A missing path or a single file is answered at once
                        // instead of queueing behind other categories' large trees.
                        let walk = fs::symlink_metadata(&candidate.path).is_ok_and(|m| m.is_dir());
                        let mut acquired = false;
                        if walk {
                            let mut slots = collector.engine.scan_slots.lock().unwrap();
                            while *slots == 0
                                && Instant::now() < collector.deadline
                                && !collector.flag.load(Ordering::Acquire)
                            {
                                slots = collector
                                    .engine
                                    .scan_ready
                                    .wait_timeout(slots, Duration::from_millis(25))
                                    .unwrap()
                                    .0;
                            }
                            acquired = *slots > 0;
                            if acquired {
                                *slots -= 1;
                            }
                        }
                        let mut worker = Collector {
                            engine: collector.engine,
                            apps: collector.apps,
                            rules: collector.rules.clone(),
                            permissions: collector.permissions,
                            progress: collector.progress.clone(),
                            flag: collector.flag,
                            deadline: collector.deadline,
                            result: Collected::new(collector.result.category.key),
                            activity: collector.activity,
                            pending: vec![],
                            project_roots: vec![],
                        };
                        let result = worker.add_measured(candidate);
                        if acquired {
                            *collector.engine.scan_slots.lock().unwrap() += 1;
                            collector.engine.scan_ready.notify_one();
                        }
                        results.lock().unwrap().push((index, result, worker.result));
                    }
                });
            }
        });
        let mut results = results.into_inner().map_err(poison)?;
        // Apply in the collector's order, whichever worker finished first: merged skipped rows keep the title of the
        // first location and groups keep their order from scan to scan.
        results.sort_by_key(|(index, ..)| *index);
        // A worker may have skipped a whole artifact while another listed a leaf below it; the skipped artifact
        // already counts the leaf's held bytes.
        let skipped_roots: BTreeSet<PathBuf> = results
            .iter()
            .flat_map(|(_, _, collected)| collected.skipped_roots.iter().cloned())
            .collect();
        for (_, result, mut collected) in results {
            result?;
            if !skipped_roots.is_empty() {
                for item in collected.items.values_mut() {
                    if skipped_roots
                        .iter()
                        .any(|root| Path::new(&item.item.path).starts_with(root))
                    {
                        item.item.kept_open_bytes = 0;
                    }
                }
            }
            for location in collected.incomplete {
                self.result
                    .incomplete(Path::new(&location.path), location.reason);
            }
            for (key, skip) in collected
                .skipped_keys
                .into_iter()
                .zip(collected.category.skipped)
            {
                let owner = Owner {
                    tool_key: Some(key.0),
                    app_id: skip.app_id.clone(),
                    ..Default::default()
                };
                self.result
                    .skip(&owner, skip.title, skip.bytes, skip.reason, skip.processes);
            }
            for item in collected.items.into_values() {
                self.insert(item.item, item.owner, item.title, item.tree, item.action);
            }
            self.progress(None);
        }
        for group in &mut self.result.category.groups {
            group.items.sort_by(|a, b| a.path.cmp(&b.path));
        }
        Ok(())
    }
    fn add_measured(&mut self, candidate: Candidate) -> Result<(), AppError> {
        let Candidate {
            path,
            owner,
            title,
            reason,
            age_days,
            skip,
            preselect,
        } = candidate;
        self.check()?;
        if let Err(error) = fs::symlink_metadata(&path) {
            // Most rules do not apply on every machine, so a missing candidate is the normal case. A path below a
            // regular file (`~/.cache` is a file, the Yarn rule asks for `~/.cache/yarn`) does not exist either.
            // Anything else means the path may exist but could not be read: report the scan as incomplete instead
            // of dropping the candidate without a word.
            if !matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) {
                self.result
                    .incomplete(&path, SkippedLocationReason::Permission);
            }
            return Ok(());
        }
        // Once the category's time is up nothing new is listed: the location is reported as not scanned (#116).
        if Instant::now() >= self.deadline {
            self.result
                .incomplete(&path, SkippedLocationReason::Timeout);
            return Ok(());
        }
        self.progress(Some(&path));
        let home = &self.engine.uninstall.roots.home;
        if owner.protected
            || rules::root_blocked(home, &path, owner.external_cache.as_deref(), reason)
            || protect::is_protected(&self.rules, &path, owner.bundle.as_deref())
        {
            // Visible as protected instead of vanishing from the report without a word.
            self.result
                .skip(&owner, title, None, SkippedGroupReason::Protected, vec![]);
            return Ok(());
        }
        let names_apply = rules::names_apply(reason);
        let blocked = |p: &Path| {
            (names_apply && rules::never_touch_scoped(home, p, owner.external_cache.as_deref()))
                || protect::is_protected(&self.rules, p, owner.bundle.as_deref())
        };
        let rule = rules::in_use_rule(home, &path, reason, owner.tool_key.as_deref());
        let partial = rule.policy == rules::InUsePolicy::KeepOpen;
        let open: Vec<_> = if partial {
            let mut open: Vec<PathBuf> = self
                .activity
                .as_ref()
                .map(|a| a.open_under(&path).map(|(p, _)| p.clone()).collect())
                .unwrap_or_default();
            // A single file item can be the other half of a SQLite family whose companion is the open one.
            if let Ok(activity) = self.activity.as_ref() {
                open.extend(activity.open_sqlite_family_paths(&path));
            }
            open.sort();
            open.dedup();
            open
        } else {
            vec![]
        };
        let open_complete = self
            .activity
            .as_ref()
            .is_ok_and(|activity| activity.open_complete);
        // Only `Refuse` reasons consult what is running. Everything else deletes what it can: an open handle is
        // not a reason to leave a rebuildable tree alone (macOS keeps the holder's copy until it closes the file).
        let activity_reason = if rule.policy == rules::InUsePolicy::Ignore {
            None
        } else if !open_complete
            && (rule.probe_required || rule.policy == rules::InUsePolicy::Refuse)
        {
            // A failed probe leaves the open list empty; an in-use tree would look free. The removal refuses a
            // `Refuse` item in this state too, so the scan must not recommend it.
            Some(SkippedGroupReason::InUse)
        } else if rule.owner_holds {
            owner.status_in(self.activity).or_else(|| {
                (rule.policy == rules::InUsePolicy::Refuse
                    && self.activity.as_ref().is_ok_and(|a| a.in_use(&path)))
                .then_some(SkippedGroupReason::InUse)
            })
        } else if !open_complete {
            // Which files are held is unknown. An unknown owner fails closed; a known app keeps the old
            // fallback and can still be cleaned.
            owner.status_in(self.activity)
        } else {
            None
        };
        if let Some(skip_reason) = skip.or(activity_reason.filter(|_| age_days.is_none())) {
            // A live cache may change while it is measured. It needs a read-only estimate,
            // not the stable snapshot required for entries that can actually be executed.
            let (bytes, incomplete) =
                tree::measure_filtered(&path, self.flag, self.deadline, blocked)?;
            if let Some(reason) = incomplete {
                self.result.incomplete(&path, reason);
            }
            // A recent project with nothing generated yet is not worth a line.
            if skip.is_some() && bytes == 0 && incomplete.is_none() {
                return Ok(());
            }
            let processes = if skip.is_some() {
                vec![]
            } else {
                owner.blocking_processes(self.activity, &path, skip_reason)
            };
            // A leaf listed below this artifact would count its held bytes twice; remember the skipped root.
            if reason == CleanupReason::BuildArtifact
                && matches!(
                    skip_reason,
                    SkippedGroupReason::Running
                        | SkippedGroupReason::InUse
                        | SkippedGroupReason::Busy
                )
            {
                self.result.skipped_roots.insert(path.clone());
            }
            self.result
                .skip(&owner, title, Some(bytes), skip_reason, processes);
            return Ok(());
        }
        // Each item gets its own measuring budget: a shared category deadline left later items with a near-zero
        // lower bound that still deleted the whole tree (#116).
        let captured = match tree::estimate(
            &path,
            self.flag,
            Instant::now() + self.engine.category_timeout,
            self.engine.max_tree_nodes,
            blocked,
            &open,
        ) {
            Ok(tree) => tree,
            Err(error) if error.code == "E_CANCELED" || error.code == "E_TIMEOUT" => {
                return Err(error);
            }
            // Refused for safety (protected descendant, symlink, another owner): list it as protected rather than
            // letting tens of gigabytes vanish from the report without a word.
            Err(error) if error.code == "E_PROTECTED" => {
                self.result
                    .skip(&owner, title, None, SkippedGroupReason::Protected, vec![]);
                return Ok(());
            }
            Err(_) => {
                self.result
                    .incomplete(&path, SkippedLocationReason::Permission);
                return Ok(());
            }
        };
        if let Some(reason) = captured.incomplete {
            self.result.incomplete(&path, reason);
            // Nothing measured and not finished: a row of "0 bytes" would say nothing true.
            if captured.bytes == 0 {
                return Ok(());
            }
        }
        if captured.snapshots.keys().any(|p| blocked(p)) {
            self.result.skip(
                &owner,
                title,
                Some(captured.bytes),
                SkippedGroupReason::Protected,
                vec![],
            );
            return Ok(());
        }
        if age_days.is_some_and(|days| captured.modified_at > uninstall::now() - days * 86_400_000)
        {
            return Ok(());
        }
        // The temp folder and the Trash hold hundreds of empty leftovers; they free nothing and only add rows.
        if captured.bytes == 0
            && captured.incomplete.is_none()
            && matches!(reason, CleanupReason::TempFile | CleanupReason::Trash)
        {
            return Ok(());
        }
        if let Some(reason) = activity_reason {
            let processes = owner.blocking_processes(self.activity, &path, reason);
            self.result
                .skip(&owner, title, Some(captured.bytes), reason, processes);
            return Ok(());
        }
        let root = captured
            .snapshots
            .get(&path)
            .ok_or_else(super::cached_error)?;
        let item = CleanupItem {
            id: uuid::Uuid::now_v7().to_string(),
            path: path.to_string_lossy().into_owned(),
            kind: if root.kind == 1 {
                CleanupItemKind::Dir
            } else {
                CleanupItemKind::File
            },
            command: None,
            size_bytes: Some(captured.bytes),
            size_complete: captured.incomplete.is_none(),
            kept_open_files: captured.kept_open_files,
            kept_open_bytes: captured.kept_open_bytes,
            modified_at: Some(
                if matches!(
                    reason,
                    CleanupReason::DeviceSupport | CleanupReason::DeviceSupportLatest
                ) {
                    (root.modified / 1_000_000).min(i64::MAX as u128) as i64
                } else {
                    captured.modified_at
                },
            ),
            reason,
            restore: CleanupRestore::for_reason(reason),
            // Unchecked by default: the newest device support version, anything downloaded again, installers whose
            // app is not installed, the Trash (emptying it cannot be undone), personal backups and archives, and
            // whole project artifacts (the collector preselects only a confidently stale `target`).
            // A lower-bound size is never offered: the whole tree would be removed while far less was shown.
            selected: captured.incomplete.is_none()
                && preselect.unwrap_or_else(|| rules::default_selected(reason)),
            // Installers, backups and archives go to the Trash so a wrong pick can be put back.
            delete_mode: if matches!(
                reason,
                CleanupReason::Installer
                    | CleanupReason::InstallerInstalled
                    | CleanupReason::DeviceBackup
                    | CleanupReason::XcodeArchive
                    | CleanupReason::LocalModel
            ) {
                DeleteMode::Trash
            } else {
                DeleteMode::Delete
            },
            needs_admin: false,
            note: None,
        };
        self.insert(
            item,
            owner,
            title,
            Some(captured),
            ItemAction::Path {
                empty_only: false,
                bootout: None,
            },
        );
        Ok(())
    }
    fn insert(
        &mut self,
        item: CleanupItem,
        owner: Owner,
        title: String,
        tree: Option<tree::Tree>,
        action: ItemAction,
    ) {
        let mut item = item;
        if item.note.is_none() {
            item.note = owner.evidence.clone();
        }
        let key = owner
            .group_key
            .clone()
            .or(owner.bundle.clone())
            .unwrap_or_else(|| title.clone());
        let position = self.result.category.groups.iter().position(|g| g.id == key);
        let position = position.unwrap_or_else(|| {
            self.result.category.groups.push(CleanupGroup {
                id: key,
                title: title.clone(),
                subtitle: owner.group_subtitle.clone(),
                app_id: owner.app_id.clone(),
                bundle_id: owner.bundle.clone(),
                items: vec![],
            });
            self.result.category.groups.len() - 1
        });
        self.result.category.bytes = self
            .result
            .category
            .bytes
            .saturating_add(item.size_bytes.unwrap_or(0));
        self.result.category.groups[position]
            .items
            .push(item.clone());
        self.result.items.insert(
            item.id.clone(),
            EntryItem {
                docker_endpoint: None,
                item,
                owner,
                title,
                tree,
                action,
            },
        );
    }
    fn app_caches(&mut self) -> Result<(), AppError> {
        let home = self.engine.uninstall.roots.home.clone();
        for path in self.children(&home.join("Library/Caches"))? {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            if name == "Homebrew"
                || rules::browser_bundle(&name)
                || rules::TOOLS.iter().any(|t| home.join(t.path) == path)
                || rules::DOWNLOAD_TOOLS
                    .iter()
                    .any(|t| home.join(t.path) == path)
                || [
                    "Google",
                    "Microsoft Edge",
                    "Arc",
                    "BraveSoftware",
                    "Firefox",
                ]
                .contains(&name.as_ref())
            {
                continue;
            }
            if name.starts_with("com.apple.")
                && !rules::APPLE_CACHE_ALLOWLIST.contains(&name.as_ref())
            {
                continue;
            }
            let owner = self.app_owner(&name);
            let title = self.title(&owner, &name);
            self.add(path, owner, title, CleanupReason::CacheDir, None)?;
        }
        self.electron_caches()?;
        let containers = home.join("Library/Containers");
        if self.fda(&containers) {
            return Ok(());
        }
        for container in self.children(&containers)? {
            let bundle = container.file_name().unwrap_or_default().to_string_lossy();
            if rules::browser_bundle(&bundle)
                || (bundle.starts_with("com.apple.")
                    && !rules::APPLE_CACHE_ALLOWLIST.contains(&bundle.as_ref()))
            {
                continue;
            }
            let owner = self.app_owner(&bundle);
            self.add(
                container.join("Data/Library/Caches"),
                owner.clone(),
                self.title(&owner, &bundle),
                CleanupReason::CacheDir,
                None,
            )?;
        }
        Ok(())
    }
    fn electron_caches(&mut self) -> Result<(), AppError> {
        let support = self
            .engine
            .uninstall
            .roots
            .home
            .join("Library/Application Support");
        for directory in self.children(&support)? {
            let name = directory.file_name().unwrap_or_default().to_string_lossy();
            let candidates: Vec<_> = self
                .apps
                .iter()
                .filter(|app| {
                    app.app.name.eq_ignore_ascii_case(&name)
                        || app
                            .app
                            .bundle_id
                            .as_deref()
                            .is_some_and(|id| id.eq_ignore_ascii_case(&name))
                        || Path::new(&app.app.path)
                            .file_stem()
                            .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(&name))
                        || (app.app.bundle_id.as_deref() == Some("com.microsoft.VSCode")
                            && name == "Code")
                        || (app.app.bundle_id.as_deref() == Some("com.microsoft.VSCodeInsiders")
                            && name == "Code - Insiders")
                })
                .collect();
            // Ambiguous ownership is not permission to remove application data.
            if candidates.len() != 1 {
                continue;
            }
            let app = candidates[0];
            let Some(bundle) = &app.app.bundle_id else {
                continue;
            };
            let chromium = ["Local Storage", "Preferences"].iter().any(|marker| {
                fs::symlink_metadata(directory.join(marker))
                    .is_ok_and(|m| !m.is_symlink() && (m.is_file() || m.is_dir()))
            });
            if !chromium {
                continue;
            }
            let owner = self.app_owner(bundle);
            let mut leaves = rules::ELECTRON_LEAVES.to_vec();
            if matches!(
                bundle.as_str(),
                "com.microsoft.VSCode" | "com.microsoft.VSCodeInsiders"
            ) {
                leaves.extend(["CachedData", "CachedExtensionVSIXs"]);
            }
            for leaf in leaves {
                let path = directory.join(leaf);
                if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir() && !m.is_symlink()) {
                    continue;
                }
                self.add(
                    path,
                    owner.clone(),
                    app.app.name.clone(),
                    CleanupReason::CacheDir,
                    None,
                )?;
            }
        }
        Ok(())
    }
    fn app_owner(&self, bundle: &str) -> Owner {
        let mut owner = Owner::app(bundle, self.apps);
        owner.known = owner.app_id.is_some() || rules::browser_bundle(bundle);
        if bundle == "com.apple.dt.Xcode" {
            owner.processes = rules::TOOLS[0]
                .processes
                .iter()
                .map(|s| (*s).into())
                .collect();
        }
        owner
    }
    fn title(&self, owner: &Owner, fallback: &str) -> String {
        owner
            .app_id
            .as_ref()
            .and_then(|id| self.apps.iter().find(|a| a.app.id == *id))
            .map(|a| a.app.name.clone())
            .unwrap_or_else(|| owner.display_title(self.activity, fallback))
    }
    fn logs(&mut self) -> Result<(), AppError> {
        let root = self.engine.uninstall.roots.home.join("Library/Logs");
        let mut pending = self.children(&root)?;
        while let Some(path) = pending.pop() {
            self.check()?;
            if rules::never_touch(&self.engine.uninstall.roots.home, &path)
                || protect::is_protected(&self.rules, &path, None)
            {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(&path) else {
                self.result
                    .incomplete(&path, SkippedLocationReason::Permission);
                continue;
            };
            if meta.is_symlink() {
                continue;
            }
            if meta.is_dir() {
                pending.extend(self.children(&path)?);
            } else if meta.is_file() {
                let parent = path
                    .strip_prefix(&root)
                    .ok()
                    .and_then(|r| r.components().next())
                    .map(|s| s.as_os_str().to_string_lossy().into_owned())
                    .unwrap_or_default();
                let owner = if self
                    .apps
                    .iter()
                    .any(|a| a.app.bundle_id.as_deref() == Some(&parent))
                {
                    self.app_owner(&parent)
                } else {
                    Owner {
                        known: true,
                        ..Default::default()
                    }
                };
                // Named by key like temp, trash and installers; the window translates it.
                self.add(path, owner, "logs".into(), CleanupReason::LogFile, Some(7))?;
            }
        }
        let root = self.engine.uninstall.roots.home.join(".npm/_logs");
        let mut owner = Owner::tool(&["npm", "npx"]);
        owner.arguments = Some(rules::ArgumentMatch::Npm);
        owner.tool_key = Some("npm".into());
        for path in self.children(&root)? {
            if fs::symlink_metadata(&path).is_ok_and(|m| m.is_file()) {
                self.add(
                    path,
                    owner.clone(),
                    "npm".into(),
                    CleanupReason::LogFile,
                    Some(7),
                )?;
            }
        }
        Ok(())
    }
    fn browser_caches(&mut self) -> Result<(), AppError> {
        let home = self.engine.uninstall.roots.home.clone();
        let mut updater = Owner::app("com.google.Chrome", self.apps);
        updater.processes.push("GoogleUpdater".into());
        self.add(
            home.join("Library/Application Support/Google/GoogleUpdater/crx_cache"),
            updater,
            "Chrome".into(),
            CleanupReason::BrowserCache,
            None,
        )?;
        for browser in rules::BROWSERS {
            let owner = Owner::app(browser.bundle, self.apps);
            for base in [
                home.join("Library/Application Support")
                    .join(browser.product),
                home.join("Library/Caches").join(browser.product),
            ] {
                let mut profiles = vec![base.clone()];
                profiles.extend(self.children(&base)?.into_iter().filter(|p| {
                    p.file_name().is_some_and(|n| {
                        let n = n.to_string_lossy();
                        n == "Default"
                            || n.starts_with("Profile ")
                            || n == "Guest Profile"
                            || n == "System Profile"
                    })
                }));
                for profile in profiles {
                    for leaf in rules::BROWSER_LEAVES {
                        self.add(
                            profile.join(leaf),
                            owner.clone(),
                            browser.title.into(),
                            CleanupReason::BrowserCache,
                            None,
                        )?;
                    }
                }
            }
        }
        for base in [
            home.join("Library/Caches/Firefox/Profiles"),
            home.join("Library/Application Support/Firefox/Profiles"),
        ] {
            for profile in self.children(&base)? {
                self.add(
                    profile.join("cache2"),
                    Owner::app("org.mozilla.firefox", self.apps),
                    "Firefox".into(),
                    CleanupReason::BrowserCache,
                    None,
                )?;
            }
        }
        let safari = home.join("Library/Caches/com.apple.Safari");
        if !self.fda(&safari) {
            self.add(
                safari,
                Owner::app("com.apple.Safari", self.apps),
                "Safari".into(),
                CleanupReason::BrowserCache,
                None,
            )?;
        }
        let sandbox = home.join("Library/Containers/com.apple.Safari/Data/Library/Caches");
        if !self.fda(&sandbox) {
            for relative in [
                "com.apple.Safari",
                "com.apple.WebKit.Networking",
                "WebKit/NetworkCache",
            ] {
                self.add(
                    sandbox.join(relative),
                    Owner::app("com.apple.Safari", self.apps),
                    "Safari".into(),
                    CleanupReason::BrowserCache,
                    None,
                )?;
            }
        }
        Ok(())
    }
    fn dev_caches(&mut self) -> Result<(), AppError> {
        let home = self.engine.uninstall.roots.home.clone();
        for rule in rules::TOOLS {
            // A rule inside a sandbox container is unreadable without Full Disk Access. Report the missing
            // permission instead of dropping the candidate silently.
            if rule.path.starts_with("Library/Containers/")
                && self.fda(&home.join("Library/Containers"))
            {
                continue;
            }
            let owner = if ["Xcode", "CoreSimulator", "CoreDevice"].contains(&rule.title) {
                let mut owner = Owner::app("com.apple.dt.Xcode", self.apps);
                owner.processes = rule.processes.iter().map(|s| (*s).into()).collect();
                owner.tool_only = true;
                owner.tool_key = Some(rule.title.into());
                if rule.title == "CoreDevice" {
                    owner.evidence = Some(rule.evidence.into());
                }
                owner
            } else {
                let mut owner = Owner::tool(rule.processes);
                owner.tool_key = Some(rule.title.into());
                owner.arguments = rule.arguments;
                owner
            };
            // Every Xcode-family cache shares one group whose title never depends on which item is listed first.
            let title = if ["CoreSimulator", "CoreDevice"].contains(&rule.title) {
                "Xcode"
            } else {
                rule.title
            };
            self.add(
                home.join(rule.path),
                owner,
                title.into(),
                CleanupReason::ToolCache,
                None,
            )?;
        }
        for rule in rules::DOWNLOAD_TOOLS {
            let mut owner = Owner::tool(rule.processes);
            owner.tool_key = Some(rule.title.into());
            owner.arguments = rule.arguments;
            self.add(
                home.join(rule.path),
                owner,
                rule.title.into(),
                CleanupReason::ToolDownloadCache,
                None,
            )?;
        }
        self.device_support()?;
        if let Some(root) = self.engine.processes.user_cache_dir()? {
            let mut owner = Owner::tool(rules::TOOLS[0].processes);
            owner.processes.push("clang".into());
            owner.tool_key = Some("Clang".into());
            for leaf in rules::CLANG_LEAVES {
                let path = root.join(leaf);
                let mut owner = owner.clone();
                // Judged inside clang's own folder: the rest of the OS cache folder stays out of reach.
                owner.external_cache = path.parent().map(Path::to_path_buf);
                self.add(path, owner, "Clang".into(), CleanupReason::ToolCache, None)?;
            }
        }
        Ok(())
    }
    /// Caches, logs and abandoned staging of AI coding tools. Session transcripts, memories and credentials are not
    /// in `rules::AI_CACHES`; the name rules are disabled below these roots (the tool names would block them), so each
    /// rule carries its own protected children instead.
    fn ai_caches(&mut self) -> Result<(), AppError> {
        let home = self.engine.uninstall.roots.home.clone();
        for rule in rules::AI_CACHES {
            let root = home.join(rule.path);
            if rules::ai_path_protected(&home, &root, rule.leaves.is_none()) {
                continue;
            }
            let mut owner = Owner::tool(rule.processes);
            owner.tool_key = Some(rule.title.into());
            owner.evidence = Some(rule.evidence.into());
            match rule.leaves {
                None => self.add(
                    root,
                    owner,
                    rule.title.into(),
                    CleanupReason::AiCache,
                    Some(rule.age_days),
                )?,
                Some(leaves) => {
                    for leaf in leaves {
                        if rule.protected.contains(leaf) {
                            continue;
                        }
                        let leaf = root.join(leaf);
                        if rules::ai_path_protected(&home, &leaf, true) {
                            continue;
                        }
                        let mut owner = owner.clone();
                        owner.group_key = Some(rule.title.into());
                        self.add(
                            leaf,
                            owner,
                            rule.title.into(),
                            CleanupReason::AiCache,
                            Some(rule.age_days),
                        )?;
                    }
                }
            }
        }
        Ok(())
    }
    /// Locally downloaded model weights. Every store is a review item: removing it forces the tool to download the
    /// weights again, so nothing is preselected and every removal still goes through the Trash. Rules that share a
    /// folder with chats, datasets or indexes narrow the candidate to their model entries.
    fn local_models(&mut self) -> Result<(), AppError> {
        let home = self.engine.uninstall.roots.home.clone();
        for rule in rules::LOCAL_MODELS {
            let root = home.join(rule.path);
            if !fs::symlink_metadata(&root).is_ok_and(|m| m.is_dir() && !m.is_symlink()) {
                continue;
            }
            self.progress(Some(&root));
            match rule.scope {
                rules::LocalModelScope::Directory => self.add(
                    root,
                    local_model_owner(rule),
                    rule.title.into(),
                    CleanupReason::LocalModel,
                    None,
                )?,
                rules::LocalModelScope::Children(prefix) => {
                    let entries = match fs::read_dir(&root) {
                        Ok(entries) => entries,
                        Err(_) => {
                            self.result
                                .incomplete(&root, SkippedLocationReason::Permission);
                            continue;
                        }
                    };
                    let mut children: Vec<_> = entries
                        .flatten()
                        .map(|entry| entry.path())
                        .filter(|path| {
                            path.file_name()
                                .and_then(|name| name.to_str())
                                .is_some_and(|name| name.starts_with(prefix))
                        })
                        .collect();
                    children.sort();
                    let owner = local_model_owner(rule);
                    for child in children {
                        if !fs::symlink_metadata(&child)
                            .is_ok_and(|m| m.is_dir() && !m.is_symlink())
                        {
                            continue;
                        }
                        self.add(
                            child,
                            owner.clone(),
                            rule.title.into(),
                            CleanupReason::LocalModel,
                            None,
                        )?;
                    }
                }
                rules::LocalModelScope::Files(extensions) => {
                    self.local_model_files(&root, rule, extensions)?;
                }
            }
        }
        Ok(())
    }
    /// Add only regular model files from a directory that also holds user data. Symlinks are never followed: the
    /// candidate is each file, so a GPT4All chat or LocalDocs database in the same folder is untouched.
    fn local_model_files(
        &mut self,
        root: &Path,
        rule: &rules::LocalModelRule,
        extensions: &[&str],
    ) -> Result<(), AppError> {
        let mut pending = vec![root.to_path_buf()];
        let mut files = vec![];
        while let Some(directory) = pending.pop() {
            let entries = match fs::read_dir(&directory) {
                Ok(entries) => entries,
                Err(_) => {
                    self.result
                        .incomplete(&directory, SkippedLocationReason::Permission);
                    continue;
                }
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let Ok(metadata) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if metadata.file_type().is_symlink() {
                    continue;
                }
                if metadata.is_dir() {
                    pending.push(path);
                } else if metadata.is_file()
                    && path
                        .extension()
                        .and_then(|extension| extension.to_str())
                        .is_some_and(|extension| {
                            extensions
                                .iter()
                                .any(|allowed| extension.eq_ignore_ascii_case(allowed))
                        })
                {
                    files.push(path);
                }
            }
        }
        files.sort();
        let owner = local_model_owner(rule);
        for file in files {
            self.add(
                file,
                owner.clone(),
                rule.title.into(),
                CleanupReason::LocalModel,
                None,
            )?;
        }
        Ok(())
    }
    /// AI session history. The whole stores remain visible as read-only rows; individual old transcript files are
    /// listed separately and can be moved to the Trash one by one. Only regular `.jsonl` transcripts (and ordinary
    /// files in the two snapshot stores) older than `AI_HISTORY_FILE_MIN_AGE_DAYS` are eligible.
    fn ai_history(&mut self) -> Result<(), AppError> {
        let home = self.engine.uninstall.roots.home.clone();
        let now = crate::uninstall::now();
        let cutoff = now - rules::AI_HISTORY_FILE_MIN_AGE_DAYS * 86_400_000;
        let mut ages = HistoryAges::default();
        let mut groups: HistoryGroups = BTreeMap::new();
        for rule in rules::AI_HISTORY {
            let root = home.join(rule.path);
            if fs::symlink_metadata(&root).is_err() {
                continue;
            }
            self.progress(Some(&root));
            let (store_bytes, store_incomplete) =
                tree::measure_filtered(&root, self.flag, self.deadline, |_| false)?;
            if let Some(reason) = store_incomplete {
                self.result.incomplete(&root, reason);
            }

            let mut files = vec![];
            self.history_files(&root, &mut files)?;
            for file in files {
                if !rules::ai_history_file_allowed(&home, &file) {
                    continue;
                }
                let Ok(metadata) = fs::symlink_metadata(&file) else {
                    continue;
                };
                let modified_at = metadata
                    .modified()
                    .ok()
                    .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|time| time.as_millis().min(i64::MAX as u128) as i64);
                let Some(modified_at) = modified_at else {
                    continue;
                };
                ages.record(modified_at, now);
                if modified_at >= cutoff {
                    continue;
                }
                let Some((tool, bucket)) = rules::ai_history_file_group(&home, &file) else {
                    continue;
                };
                groups.entry((tool.into(), bucket)).or_default().push((
                    file,
                    modified_at,
                    metadata.len(),
                    rule,
                ));
            }
            // Keep the full measured store size. `disjoint` keeps this parent row and drops the file children from
            // the category total, so the store and its files are never counted twice.
            if store_bytes > 0 {
                self.history_store(rule, &root, store_bytes, store_incomplete.is_none())?;
            }
        }

        // Cap each project/month bucket first, then take the oldest files across every bucket and tool. Ordering by
        // the declaration of AI_HISTORY would let Codex's months consume the global budget before older Claude files.
        let mut omitted: BTreeMap<String, u32> = BTreeMap::new();
        let mut candidates: Vec<HistoryEntry> = vec![];
        for ((tool, _), mut entries) in groups {
            entries.sort_by_key(|(_, modified_at, _, _)| *modified_at);
            let keep = entries.len().min(rules::AI_HISTORY_FILE_LIMIT_PER_GROUP);
            if entries.len() > keep {
                *omitted.entry(tool).or_default() += (entries.len() - keep) as u32;
            }
            candidates.extend(entries.into_iter().take(keep));
        }
        candidates.sort_by_key(|(_, modified_at, _, _)| *modified_at);
        let take = candidates.len().min(rules::AI_HISTORY_FILE_TOTAL_LIMIT);
        for (_, _, _, rule) in &candidates[take..] {
            *omitted.entry(rule.title.into()).or_default() += 1;
        }
        for (file, modified_at, bytes, rule) in candidates.into_iter().take(take) {
            let Some((tool, bucket)) = rules::ai_history_file_group(&home, &file) else {
                continue;
            };
            let Ok(snapshot) = uninstall::rules::Snapshot::capture(&file) else {
                *omitted.entry(rule.title.into()).or_default() += 1;
                continue;
            };
            let tree = tree::Tree {
                snapshots: BTreeMap::from([(file.clone(), snapshot)]),
                bytes,
                modified_at,
                incomplete: None,
                compact: false,
                kept_open_files: 0,
                kept_open_bytes: 0,
                entries: 1,
            };
            // A running CLI may be reading unrelated sessions; only an open handle on this exact file should stop the
            // move. Leaving `processes` empty makes `status_in` ignore the tool itself while still requiring a complete
            // process/open snapshot; the activity check below still sees an open file.
            let mut owner = Owner::tool(&[]);
            owner.tool_key = Some(tool.to_string());
            owner.group_key = Some(format!("ai-history-files:{}:{bucket}", rule.path));
            owner.group_subtitle = Some(rule.path.into());
            let item = CleanupItem {
                id: uuid::Uuid::now_v7().to_string(),
                path: file.to_string_lossy().into_owned(),
                kind: CleanupItemKind::File,
                command: None,
                size_bytes: Some(bytes),
                size_complete: true,
                kept_open_files: 0,
                kept_open_bytes: 0,
                modified_at: Some(modified_at),
                reason: CleanupReason::AiHistoryFile,
                restore: CleanupRestore::Irreversible,
                selected: false,
                delete_mode: DeleteMode::Trash,
                needs_admin: false,
                note: None,
            };
            self.insert(
                item,
                owner,
                format!("{tool} · {bucket}"),
                Some(tree),
                ItemAction::Path {
                    empty_only: false,
                    bootout: None,
                },
            );
            self.check()?;
        }
        for (title, count) in omitted {
            if count > 0 {
                self.result.category.skipped.push(SkippedGroup {
                    title,
                    app_id: None,
                    bytes: None,
                    reason: SkippedGroupReason::TooMany,
                    processes: vec![],
                    count,
                });
            }
        }
        if ages.count() > 0 {
            self.result.category.history = Some(ages);
        }
        Ok(())
    }

    fn history_store(
        &mut self,
        rule: &rules::HistoryRule,
        root: &Path,
        bytes: u64,
        complete: bool,
    ) -> Result<(), AppError> {
        let modified_at = fs::symlink_metadata(root)
            .and_then(|m| m.modified())
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|d| d.as_millis().min(i64::MAX as u128) as i64);
        let mut owner = Owner::tool(rule.processes);
        owner.tool_key = Some(rule.title.into());
        owner.group_key = Some(format!("ai-history-store:{}", rule.title));
        owner.group_subtitle = Some(rule.path.into());
        let item = CleanupItem {
            id: uuid::Uuid::now_v7().to_string(),
            path: root.to_string_lossy().into_owned(),
            kind: CleanupItemKind::Dir,
            command: None,
            size_bytes: Some(bytes),
            size_complete: complete,
            kept_open_files: 0,
            kept_open_bytes: 0,
            modified_at,
            reason: CleanupReason::AiHistory,
            restore: CleanupRestore::Never,
            selected: false,
            delete_mode: DeleteMode::Trash,
            needs_admin: false,
            note: None,
        };
        self.insert(
            item,
            owner,
            rule.title.into(),
            None,
            ItemAction::Path {
                empty_only: false,
                bootout: None,
            },
        );
        Ok(())
    }

    fn history_files(&mut self, dir: &Path, out: &mut Vec<PathBuf>) -> Result<(), AppError> {
        self.check()?;
        let entries = match fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(_) => {
                self.result
                    .incomplete(dir, crate::model::SkippedLocationReason::Permission);
                return Ok(());
            }
        };
        for entry in entries {
            self.check()?;
            let Ok(entry) = entry else {
                continue;
            };
            let path = entry.path();
            let Ok(metadata) = fs::symlink_metadata(&path) else {
                continue;
            };
            if metadata.file_type().is_symlink() {
                continue;
            }
            if metadata.is_dir() {
                let hidden = path
                    .file_name()
                    .is_some_and(|name| name.to_string_lossy().eq_ignore_ascii_case("memory"));
                if !hidden {
                    self.history_files(&path, out)?;
                }
            } else if metadata.is_file() {
                out.push(path);
            }
        }
        Ok(())
    }
    fn device_support(&mut self) -> Result<(), AppError> {
        for platform in rules::DEVICE_PLATFORMS {
            let root = self
                .engine
                .uninstall
                .roots
                .home
                .join(format!("Library/Developer/Xcode/{platform} DeviceSupport"));
            let mut groups = BTreeMap::<String, Vec<_>>::new();
            for path in self.children(&root)? {
                let Ok(metadata) = fs::symlink_metadata(&path) else {
                    continue;
                };
                if !metadata.is_dir() || metadata.is_symlink() {
                    continue;
                }
                let Some((model, version)) = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .and_then(|n| rules::device_version(n, platform))
                else {
                    continue;
                };
                let modified = metadata
                    .modified()?
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default();
                groups
                    .entry(model)
                    .or_default()
                    .push((modified, version, path));
            }
            for (model, mut versions) in groups {
                versions.sort();
                let latest = versions.last().map(|(_, _, p)| p.clone());
                let mut owner = Owner::app("com.apple.dt.Xcode", self.apps);
                owner.processes = rules::TOOLS[0]
                    .processes
                    .iter()
                    .map(|s| (*s).into())
                    .collect();
                owner.tool_only = true;
                owner.tool_key = Some("Xcode".into());
                owner.group_key = Some(format!("device-support:{platform}:{model}"));
                owner.group_subtitle = Some((*platform).into());
                for (_, _, path) in versions {
                    let reason = if Some(&path) == latest.as_ref() {
                        CleanupReason::DeviceSupportLatest
                    } else {
                        CleanupReason::DeviceSupport
                    };
                    self.add(path, owner.clone(), model.clone(), reason, None)?;
                }
            }
        }
        Ok(())
    }
}
impl Collector<'_> {
    /// Folders inside Documents, Desktop or Downloads are protected by macOS: reading them without Full Disk Access
    /// would prompt the user mid-scan. They are skipped and reported instead.
    fn guarded(&mut self, path: &Path) -> bool {
        let home = self.engine.uninstall.roots.home.clone();
        ["Documents", "Desktop", "Downloads"]
            .iter()
            .any(|folder| path.starts_with(home.join(folder)))
            && self.fda(path)
    }
    /// Plain entries in the per-user temp folder that nobody has touched for three days and nothing holds open.
    fn temp(&mut self) -> Result<(), AppError> {
        let Some(root) = self.engine.processes.user_temp_dir()? else {
            return Ok(());
        };
        for path in self.children(&root)? {
            let name = path.file_name().unwrap_or_default().to_string_lossy();
            // System services keep live state here; only ordinary leftovers are offered.
            if name.starts_with("com.apple.")
                || name.starts_with('.')
                || name == "TemporaryItems"
                || name.starts_with("launchd")
            {
                continue;
            }
            let mut owner = Owner::tool(&[]);
            owner.group_key = Some("temp".into());
            owner.external_cache = Some(root.clone());
            self.add(path, owner, "temp".into(), CleanupReason::TempFile, Some(3))?;
        }
        Ok(())
    }
    /// Disk images and installer packages in Downloads and on the Desktop; those whose app is installed are picked.
    fn installers(&mut self) -> Result<(), AppError> {
        let home = self.engine.uninstall.roots.home.clone();
        let names: Vec<String> = self.apps.iter().map(|a| a.app.name.clone()).collect();
        let names: Vec<&str> = names.iter().map(String::as_str).collect();
        for folder in ["Downloads", "Desktop"] {
            let root = home.join(folder);
            if self.guarded(&root) {
                continue;
            }
            for path in self.children(&root)? {
                let Some(extension) = path
                    .extension()
                    .and_then(|e| e.to_str())
                    .map(str::to_ascii_lowercase)
                else {
                    continue;
                };
                if !rules::INSTALLER_EXTENSIONS.contains(&extension.as_str()) {
                    continue;
                }
                let stem = path.file_stem().unwrap_or_default().to_string_lossy();
                let reason = if rules::installer_matches(&stem, &names) {
                    CleanupReason::InstallerInstalled
                } else {
                    CleanupReason::Installer
                };
                let mut owner = Owner::tool(&[]);
                owner.group_key = Some("installers".into());
                self.add(path, owner, "installers".into(), reason, None)?;
            }
        }
        Ok(())
    }
    /// Generated folders of projects under the project roots. Projects touched within the last month keep theirs:
    /// listed with the size, never offered.
    fn project_artifacts(&mut self) -> Result<(), AppError> {
        for root in self.project_roots.clone() {
            if self.guarded(&root) {
                continue;
            }
            self.walk_projects(&root, 0)?;
        }
        Ok(())
    }
    fn walk_projects(&mut self, dir: &Path, depth: usize) -> Result<(), AppError> {
        if depth > rules::PROJECT_MAX_DEPTH {
            return Ok(());
        }
        let children = self.children(dir)?;
        let names: BTreeSet<String> = children
            .iter()
            .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()))
            .collect();
        let artifacts: BTreeSet<&str> = rules::PROJECT_ARTIFACTS
            .iter()
            .filter(|(marker, _)| names.contains(*marker))
            .flat_map(|(_, dirs)| dirs.iter().copied())
            .collect();
        // Generated leaves; `marker` decides the process guard. A recent project keeps its whole artifact folders
        // but may still drop the leaves that never force a full rebuild (#cleanup-ai-leaves).
        let leaves: Vec<(&str, &str)> = rules::PROJECT_LEAVES
            .iter()
            .filter(|(marker, _)| names.contains(*marker))
            .flat_map(|(marker, paths)| paths.iter().map(move |path| (*marker, *path)))
            .collect();
        if !artifacts.is_empty() || !leaves.is_empty() {
            let home = self.engine.uninstall.roots.home.clone();
            let age_days = project_age_days(dir, &children, &artifacts, self.deadline);
            // < 7 days (or an activity walk that could not finish): the whole artifact stays read-only.
            // 7–30 days: `target` is offered but unchecked. > 30 days: `target` starts checked.
            let middle = age_days.is_some_and(|days| {
                (PROJECT_FRESH_DAYS..=rules::PROJECT_RECENT_DAYS).contains(&days)
            });
            let stale = age_days.is_some_and(|days| days > rules::PROJECT_RECENT_DAYS);
            let title = dir
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            // Artifacts first: a whole folder skipped as in use has to be known before its leaves are listed, so a
            // leaf below it does not count the same held bytes twice.
            for name in &artifacts {
                let path = dir.join(name);
                if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir() && !m.is_symlink()) {
                    continue;
                }
                let mut owner = Owner::tool(&[]);
                owner.group_key = Some(format!("project:{}", dir.display()));
                owner.group_subtitle = Some(match dir.strip_prefix(&home) {
                    Ok(relative) => format!("~/{}", relative.display()),
                    Err(_) => dir.display().to_string(),
                });
                if middle && *name == "target" {
                    // The middle tier: the whole folder is offered, but never checked. Its leaves stay listed, so
                    // the cheap incremental option is not lost; the category total is de-duplicated below.
                    self.add(
                        path,
                        owner,
                        title.clone(),
                        CleanupReason::BuildArtifact,
                        None,
                    )?;
                } else if stale {
                    if *name == "target" {
                        // Only a whole `target` of a project the activity walk was sure is stale starts checked: the
                        // rebuild cost is known and the folder is pure build output.
                        self.add_preselected(
                            path,
                            owner,
                            title.clone(),
                            CleanupReason::BuildArtifact,
                            None,
                            true,
                        )?;
                    } else {
                        // `node_modules`, `Pods`, `.build` and friends stay unchecked; they can hold the only copy
                        // of something.
                        self.add(
                            path,
                            owner,
                            title.clone(),
                            CleanupReason::BuildArtifact,
                            None,
                        )?;
                    }
                } else {
                    self.add_skipped(
                        path,
                        owner,
                        title.clone(),
                        CleanupReason::BuildArtifact,
                        SkippedGroupReason::Recent,
                    )?;
                }
            }
            for (marker, name) in &leaves {
                let covered = rules::leaf_covered(name, &artifacts);
                // Covered by a whole folder that is about to be offered checked: listing both would count the same
                // bytes twice. In the middle tier both are offered, and `collapse_nested` removes the overlap from
                // the category total.
                if covered && stale {
                    continue;
                }
                let path = dir.join(name);
                if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir() && !m.is_symlink()) {
                    continue;
                }
                let mut owner = Owner::tool(leaf_processes(marker));
                owner.group_key = Some(format!("project:{}", dir.display()));
                owner.group_subtitle = Some(match dir.strip_prefix(&home) {
                    Ok(relative) => format!("~/{}", relative.display()),
                    Err(_) => dir.display().to_string(),
                });
                self.add(path, owner, title.clone(), CleanupReason::BuildLeaf, None)?;
            }
        }
        for child in children {
            let name = child
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            // Plain folders only: not hidden ones, not generated output, not app or framework bundles.
            if name.starts_with('.')
                || artifacts.contains(name.as_str())
                || name == "node_modules"
                || name.ends_with(".app")
                || name.ends_with(".framework")
            {
                continue;
            }
            if fs::symlink_metadata(&child).is_ok_and(|m| m.is_dir() && !m.is_symlink()) {
                self.walk_projects(&child, depth + 1)?;
            }
        }
        Ok(())
    }
    /// Each top-level item in the Trash. Unchecked by default: emptying it cannot be undone.
    fn trash(&mut self) -> Result<(), AppError> {
        let root = self.engine.uninstall.roots.home.join(".Trash");
        if self.fda(&root) {
            return Ok(());
        }
        for path in self.children(&root)? {
            // Finder's own .DS_Store keeps the Trash window's layout.
            if path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'))
            {
                continue;
            }
            let mut owner = Owner::tool(&[]);
            owner.group_key = Some("trash".into());
            owner.external_cache = Some(root.clone());
            self.add(path, owner, "trash".into(), CleanupReason::Trash, None)?;
        }
        Ok(())
    }
    /// iPhone and iPad backups (named by device), and Xcode archives (named by app). Personal, never preselected.
    fn device_backups(&mut self) -> Result<(), AppError> {
        let home = self.engine.uninstall.roots.home.clone();
        let backups = home.join("Library/Application Support/MobileSync/Backup");
        if !self.fda(&backups) {
            for path in self.children(&backups)? {
                if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir() && !m.is_symlink()) {
                    continue;
                }
                let info = plist_dictionary(&path.join("Info.plist"));
                let device = plist_text(&info, "Device Name")
                    .or_else(|| plist_text(&info, "Display Name"))
                    .unwrap_or_else(|| {
                        path.file_name()
                            .unwrap_or_default()
                            .to_string_lossy()
                            .into_owned()
                    });
                let mut owner = Owner::tool(&[]);
                owner.group_key = Some(format!("backup:{device}"));
                owner.group_subtitle = plist_text(&info, "Product Type");
                owner.external_cache = Some(backups.clone());
                self.add(path, owner, device, CleanupReason::DeviceBackup, None)?;
            }
        }
        let archives = home.join("Library/Developer/Xcode/Archives");
        for day in self.children(&archives)? {
            for path in self.children(&day)? {
                if path.extension().and_then(|e| e.to_str()) != Some("xcarchive") {
                    continue;
                }
                let info = plist_dictionary(&path.join("Info.plist"));
                let app = plist_text(&info, "Name").unwrap_or_else(|| {
                    path.file_stem()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned()
                });
                let mut owner = Owner::app("com.apple.dt.Xcode", self.apps);
                owner.processes = rules::TOOLS[0]
                    .processes
                    .iter()
                    .map(|s| (*s).into())
                    .collect();
                owner.tool_only = true;
                owner.tool_key = Some("Xcode".into());
                owner.group_key = Some(format!("archive:{app}"));
                owner.group_subtitle = Some("Xcode".into());
                self.add(path, owner, app, CleanupReason::XcodeArchive, None)?;
            }
        }
        Ok(())
    }
}
/// Configured project roots (`~/...` or absolute, inside home) plus the usual places that exist, without duplicates
/// (APFS is case-insensitive, so ~/code and ~/Code can be the same folder) and without roots inside other roots.
fn project_roots(home: &Path, configured: &[String]) -> Vec<PathBuf> {
    let configured = configured.iter().filter_map(|root| {
        let root = root.trim();
        if let Some(rest) = root.strip_prefix("~/") {
            Some(home.join(rest))
        } else if Path::new(root).is_absolute() {
            Some(PathBuf::from(root))
        } else {
            None
        }
    });
    let mut seen = BTreeSet::new();
    let mut roots: Vec<PathBuf> = configured
        .chain(rules::PROJECT_ROOTS.iter().map(|root| home.join(root)))
        .filter(|root| root.starts_with(home) && root != home)
        .filter(|root| {
            use std::os::unix::fs::MetadataExt;
            fs::symlink_metadata(root)
                .ok()
                .filter(|m| m.is_dir() && !m.is_symlink())
                .is_some_and(|m| seen.insert((m.dev(), m.ino())))
        })
        .collect();
    roots.sort();
    let nested: Vec<PathBuf> = roots.clone();
    roots.retain(|root| {
        !nested
            .iter()
            .any(|other| other != root && root.starts_with(other))
    });
    roots
}
/// Process guard for a generated leaf: a build that owns the folder must not see it vanish.
fn leaf_processes(marker: &str) -> &'static [&'static str] {
    match marker {
        "Cargo.toml" => &["cargo", "rustc"],
        "package.json" => &["node", "vite", "next"],
        "pubspec.yaml" => &["flutter", "dart"],
        _ => &[],
    }
}
/// Bounded source walk for project activity. Editing `src/main.rs` does not touch `src/`, so the cheap top-level
/// check alone can call a project abandoned while it is being worked on. Beyond the cap (or on any unreadable entry)
/// the answer is `None` and the project counts as active: a wrong "abandoned" verdict would default-check a full
/// rebuild.
const PROJECT_ACTIVITY_MAX_ENTRIES: usize = 20_000;
/// Below this a project counts as active: its whole `target` stays read-only and only leaves are offered.
const PROJECT_FRESH_DAYS: i64 = 7;

/// Generated folders that never count as source activity. Other hidden folders (`.github`, `.config`, …) are walked:
/// a fresh workflow or config edit is still a person working in the project.
const PROJECT_GENERATED_DIRS: &[&str] = &[
    ".build",
    ".cache",
    ".dart_tool",
    ".git",
    ".gradle",
    ".next",
    ".parcel-cache",
    ".pytest_cache",
    ".turbo",
    ".venv",
    "__pycache__",
];

fn millis_of(path: &Path) -> Option<i64> {
    fs::symlink_metadata(path)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
}
fn metadata_millis(meta: &fs::Metadata) -> Option<i64> {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
}

/// Cheap first pass: top-level entries plus Git's index and reflog. A recent value is enough to call the project
/// active; an old value still has to survive `project_activity`.
fn project_touched(dir: &Path, children: &[PathBuf], artifacts: &BTreeSet<&str>) -> Option<i64> {
    let mut newest = 0;
    for child in children {
        if child
            .file_name()
            .is_some_and(|n| artifacts.contains(n.to_string_lossy().as_ref()))
        {
            continue;
        }
        newest = newest.max(millis_of(child)?);
    }
    for file in [".git/index", ".git/logs/HEAD", ".git/FETCH_HEAD"] {
        newest = newest.max(millis_of(&dir.join(file)).unwrap_or(0));
    }
    Some(newest)
}

/// Newest mtime of a real file under the project, ignoring generated output (whole artifacts, `node_modules`,
/// `.git`, `.next`, `.venv`, …) and symlinks. `None` means "could not finish": treat the project as
/// active rather than guessing it is abandoned.
fn project_activity(dir: &Path, artifacts: &BTreeSet<&str>, deadline: Instant) -> Option<i64> {
    let mut newest = 0;
    let mut pending = vec![dir.to_path_buf()];
    let mut seen = 0usize;
    while let Some(next) = pending.pop() {
        if Instant::now() >= deadline {
            return None;
        }
        let entries = fs::read_dir(&next).ok()?;
        for entry in entries {
            let entry = entry.ok()?;
            if seen >= PROJECT_ACTIVITY_MAX_ENTRIES {
                return None;
            }
            seen += 1;
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if PROJECT_GENERATED_DIRS.contains(&name.as_ref())
                || name == "node_modules"
                || artifacts.contains(name.as_ref())
            {
                continue;
            }
            let path = entry.path();
            let meta = fs::symlink_metadata(&path).ok()?;
            if meta.is_dir() {
                pending.push(path);
            } else if meta.is_file() {
                newest = newest.max(metadata_millis(&meta)?);
            }
        }
    }
    Some(newest)
}

/// Days since the newest real edit, or `None` when the cheap check and the bounded walk cannot agree on a number.
/// Unknown is treated as "fresh": a project is never called stale on incomplete evidence.
fn project_age_days(
    dir: &Path,
    children: &[PathBuf],
    artifacts: &BTreeSet<&str>,
    deadline: Instant,
) -> Option<i64> {
    let now = uninstall::now();
    let newest = match project_touched(dir, children, artifacts) {
        // Younger than the first tier: no need to walk the tree.
        Some(ms) if ms > now - PROJECT_FRESH_DAYS * 86_400_000 => ms,
        Some(_) => project_activity(dir, artifacts, deadline)?,
        None => return None,
    };
    Some((now.saturating_sub(newest)).max(0) / 86_400_000)
}
fn plist_dictionary(path: &Path) -> plist::Dictionary {
    plist::Value::from_file(path)
        .ok()
        .and_then(|v| v.into_dictionary())
        .unwrap_or_default()
}
fn plist_text(info: &plist::Dictionary, key: &str) -> Option<String> {
    info.get(key)
        .and_then(|v| v.as_string())
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.chars().any(char::is_control))
        .map(String::from)
}

impl Engine {
    pub async fn scan(
        self: &Arc<Self>,
        request: String,
        categories: Option<Vec<CleanupCategory>>,
        permissions: Permissions,
        core: Option<Arc<DesktopCore>>,
    ) -> Result<CleanupReport, AppError> {
        if request.is_empty() || request.len() > 128 || request.chars().any(char::is_control) {
            return Err(AppError::new("E_INVALID_ARG", "request_id"));
        }
        let categories = categories.unwrap_or_else(|| rules::AVAILABLE.to_vec());
        if categories.iter().any(|c| !rules::AVAILABLE.contains(c)) {
            return Err(AppError::new(
                "E_INVALID_ARG",
                "cleanup_category_not_available",
            ));
        }
        let mut categories: BTreeSet<_> = categories.into_iter().collect();
        let flag = Arc::new(AtomicBool::new(false));
        {
            let mut requests = self.requests.lock().map_err(poison)?;
            if requests.contains_key(&request) {
                return Err(AppError::new("E_INVALID_ARG", "request_id_busy"));
            }
            if requests.len() >= 4 {
                return Err(AppError::new("E_BUSY", "cleanup_scan_limit"));
            }
            requests.insert(
                request.clone(),
                (
                    flag.clone(),
                    format!("cleanup-leftovers:{}", uuid::Uuid::now_v7()),
                ),
            );
        }
        let _guard = RequestGuard {
            engine: self.clone(),
            id: request.clone(),
            flag: flag.clone(),
        };
        let engine = self.uninstall.clone();
        let apps = crate::blocking(move || {
            engine.list()?;
            Ok(engine
                .apps
                .lock()
                .map_err(poison)?
                .values()
                .cloned()
                .collect::<Vec<_>>())
        })
        .await?;
        let apps = Arc::new(apps);
        let home = &self.uninstall.roots.home;
        let dev_detected = rules::TOOLS
            .iter()
            .chain(rules::DOWNLOAD_TOOLS)
            .any(|rule| {
                let path = home.join(rule.path);
                match fs::symlink_metadata(&path) {
                    Ok(metadata) => metadata.is_dir() && uninstall::rules::parents_safe(&path),
                    // A TCC-protected path (CoreDevice's cache lives in Library/Containers) is unreadable
                    // without Full Disk Access. Keep the category so the collector can report the permission.
                    Err(error) => error.kind() == std::io::ErrorKind::PermissionDenied,
                }
            })
            || rules::DEVICE_PLATFORMS.iter().any(|platform| {
                fs::symlink_metadata(
                    home.join(format!("Library/Developer/Xcode/{platform} DeviceSupport")),
                )
                .is_ok_and(|m| m.is_dir() && !m.is_symlink())
            })
            || self
                .processes
                .user_cache_dir()
                .map(|root| {
                    root.is_some_and(|root| {
                        rules::CLANG_LEAVES.iter().any(|leaf| {
                            fs::symlink_metadata(root.join(leaf))
                                .is_ok_and(|m| m.is_dir() && !m.is_symlink())
                        })
                    })
                })
                .unwrap_or(true); // Let this collector report discovery failures without failing the whole scan.
        if !dev_detected {
            categories.remove(&CleanupCategory::DevCaches);
        }
        let progress = Arc::new(super::progress::Progress::new(
            request.clone(),
            categories.len(),
            self.uninstall.sink.clone(),
        ));
        let time = uninstall::now();
        let volume = volume(&self.uninstall.roots.home)?;
        let activity_engine = self.clone();
        let activity =
            crate::blocking(move || Ok(super::owner::Activity::read(&activity_engine))).await?;
        let mut jobs = tokio::task::JoinSet::new();
        let configured = core
            .as_ref()
            .and_then(|core| core.current_settings().ok())
            .map(|settings| settings.cleanup_project_roots)
            .unwrap_or_default();
        let project_roots = project_roots(&self.uninstall.roots.home, &configured);
        for key in rules::AVAILABLE
            .iter()
            .copied()
            .filter(|c| categories.contains(c))
        {
            let project_roots = project_roots.clone();
            let engine = self.clone();
            let apps = apps.clone();
            let request = request.clone();
            let flag = flag.clone();
            let core = core.clone();
            let progress = progress.clone();
            let activity = activity.clone();
            jobs.spawn(async move {
                let started = Instant::now();
                let result = match key {
                    CleanupCategory::Leftovers => {
                        engine
                            .collect_leftovers(
                                &request,
                                permissions,
                                &apps,
                                flag,
                                progress,
                                activity,
                            )
                            .await
                    }
                    CleanupCategory::Homebrew => {
                        engine.collect_brew(core, flag, progress, activity).await
                    }
                    CleanupCategory::Docker => {
                        crate::blocking(move || {
                            engine.collect_docker(&apps, &flag, progress, &activity)
                        })
                        .await
                    }
                    _ => {
                        crate::blocking(move || {
                            let deadline = Instant::now() + engine.category_timeout;
                            let mut collector = Collector {
                                engine: &engine,
                                apps: &apps,
                                rules: engine.protected_list()?,
                                permissions,
                                progress,
                                flag: &flag,
                                deadline,
                                result: Collected::new(key),
                                activity: &activity,
                                pending: vec![],
                                project_roots,
                            };
                            collector.progress(None);
                            let result = match key {
                                CleanupCategory::AppCaches => collector.app_caches(),
                                CleanupCategory::Logs => collector.logs(),
                                CleanupCategory::BrowserCaches => collector.browser_caches(),
                                CleanupCategory::DevCaches => collector.dev_caches(),
                                CleanupCategory::AiCaches => collector.ai_caches(),
                                CleanupCategory::AiHistory => collector.ai_history(),
                                CleanupCategory::LocalModels => collector.local_models(),
                                CleanupCategory::Temp => collector.temp(),
                                CleanupCategory::Installers => collector.installers(),
                                CleanupCategory::ProjectArtifacts => collector.project_artifacts(),
                                CleanupCategory::ProjectCheckouts => collector.checkouts(),
                                CleanupCategory::Trash => collector.trash(),
                                CleanupCategory::DeviceBackups => collector.device_backups(),
                                _ => unreachable!(),
                            };
                            if let Err(error) = result {
                                if error.code == "E_CANCELED" {
                                    return Err(error);
                                }
                                let home = engine.uninstall.roots.home.clone();
                                collector.result.incomplete(
                                    &home,
                                    if error.code == "E_TIMEOUT" {
                                        SkippedLocationReason::Timeout
                                    } else {
                                        SkippedLocationReason::Permission
                                    },
                                );
                            }
                            collector.measure_candidates()?;
                            collector.progress(None);
                            Ok(collector.result)
                        })
                        .await
                    }
                };
                (
                    key,
                    result,
                    started.elapsed().as_millis().min(u64::MAX as u128) as u64,
                )
            });
        }
        let mut entry = Entry {
            category_millis: BTreeMap::new(),
            report: CleanupReport {
                report_id: uuid::Uuid::now_v7().to_string(),
                scanned_at: time,
                expires_at: 0,
                volume,
                categories: vec![],
                incomplete: vec![],
            },
            items: BTreeMap::new(),
            derived: false,
        };
        let mut errors = vec![];
        // Drain all collectors even after cancellation; never leave a detached filesystem scan running.
        while let Some(result) = jobs.join_next().await {
            match result {
                Ok((key, Ok(collected), millis)) => {
                    entry.category_millis.insert(key, millis);
                    progress.finish(key, collected.category.bytes)?;
                    entry.report.categories.push(collected.category);
                    entry.report.incomplete.extend(collected.incomplete);
                    entry.items.extend(collected.items);
                }
                Ok((_, Err(error), _)) => errors.push(error),
                Err(error) => errors.push(
                    AppError::new("E_UNKNOWN", "cleanup_collector_join")
                        .with_detail(error.to_string()),
                ),
            }
        }
        if flag.load(Ordering::Acquire) {
            return Err(AppError::new("E_CANCELED", "cleanup_canceled"));
        }
        if let Some(error) = errors.into_iter().next() {
            return Err(error);
        }
        entry
            .report
            .categories
            .sort_by_key(|c| rules::AVAILABLE.iter().position(|key| key == &c.key));
        deduplicate(&mut entry);
        let _operation = self.operation.lock().map_err(poison)?;
        let protected = self.protected_list()?;
        entry
            .items
            .retain(|_, item| !protect::entry_is_protected(self, &protected, item));
        reconcile(&mut entry);
        entry
            .report
            .categories
            .retain(|c| !c.groups.is_empty() || !c.skipped.is_empty() || !c.complete);
        entry.report.scanned_at = uninstall::now();
        entry.report.expires_at = entry.report.scanned_at + 600_000;
        let mut reports = self.reports.lock().map_err(poison)?;
        reports.retain(|_, r| r.report.expires_at > uninstall::now());
        self.consumed
            .lock()
            .map_err(poison)?
            .retain(|id| reports.contains_key(id));
        if reports.len() >= 16
            && let Some(id) = reports
                .values()
                .min_by_key(|e| e.report.scanned_at)
                .map(|e| e.report.report_id.clone())
        {
            reports.remove(&id);
        }
        self.save_summary(&entry.report)?;
        let report = entry.report.clone();
        reports.insert(report.report_id.clone(), entry);
        Ok(report)
    }
    /// Docker's reclaimable space as Docker itself reports it. Nothing is listed when Docker is not installed or the
    /// user keeps it; when it is installed but not running, one line says so. Every prune starts unchecked.
    fn collect_docker(
        &self,
        apps: &[CachedApp],
        flag: &AtomicBool,
        progress: Arc<super::progress::Progress>,
        activity: &Result<super::owner::Activity, AppError>,
    ) -> Result<Collected, AppError> {
        let mut result = Collected::new(CleanupCategory::Docker);
        progress.update(CleanupCategory::Docker, None, 0)?;
        let home = &self.uninstall.roots.home;
        if protect::is_protected(&self.protected_list()?, &home.join(".docker"), None) {
            return Ok(result);
        }
        let Some(docker) = self.processes.docker(home) else {
            return Ok(result);
        };
        let mut owner = Owner::tool(&[]);
        owner.group_key = Some("docker".into());
        owner.tool_key = Some("Docker".into());
        // Docker Desktop or OrbStack: its icon, and something the user can open.
        let app = apps.iter().find(|a| {
            matches!(
                a.app.bundle_id.as_deref(),
                Some("com.docker.docker" | "dev.kdrag0n.MacVirt")
            )
        });
        let processes = activity
            .as_ref()
            .ok()
            .filter(|a| a.processes_complete)
            .map(|a| a.processes.as_slice());
        if !super::docker::engine_running(processes) {
            // "Open it and scan again" needs an app to open; a bare CLI (remote contexts, Colima stopped) stays quiet.
            if app.is_some() {
                result.skip(
                    &owner,
                    "Docker".into(),
                    None,
                    SkippedGroupReason::ToolStopped,
                    vec![],
                );
            }
            return Ok(result);
        }
        let (endpoint, report) = match super::docker::scan(
            &docker,
            home,
            self.category_timeout.min(Duration::from_secs(30)),
            flag,
        ) {
            Ok(report) => report,
            Err(error) if error.code == "E_CANCELED" => return Err(error),
            Err(_) => {
                result.skip(
                    &owner,
                    "Docker".into(),
                    None,
                    SkippedGroupReason::ToolStopped,
                    vec![],
                );
                return Ok(result);
            }
        };
        let mut items = vec![];
        for (reason, args) in super::docker::PRUNES {
            let bytes = report.get(*reason).unwrap_or_default().reclaimable;
            if bytes == 0 {
                continue;
            }
            let item = CleanupItem {
                id: uuid::Uuid::now_v7().to_string(),
                path: String::new(),
                kind: CleanupItemKind::Command,
                command: Some(format!("docker {}", args.join(" "))),
                size_bytes: Some(bytes),
                size_complete: true,
                kept_open_files: 0,
                kept_open_bytes: 0,
                modified_at: None,
                reason: *reason,
                restore: CleanupRestore::for_reason(*reason),
                selected: false,
                delete_mode: DeleteMode::Delete,
                needs_admin: false,
                note: None,
            };
            result.items.insert(
                item.id.clone(),
                EntryItem {
                    docker_endpoint: Some(endpoint.clone()),
                    item: item.clone(),
                    owner: owner.clone(),
                    title: "Docker".into(),
                    tree: None,
                    action: ItemAction::ToolCommand,
                },
            );
            items.push(item);
        }
        if report.volumes.reclaimable > 0 {
            result.skip(
                &owner,
                "Docker".into(),
                Some(report.volumes.reclaimable),
                SkippedGroupReason::Volumes,
                vec![],
            );
        }
        if !items.is_empty() {
            result.category.bytes = items.iter().filter_map(|i| i.size_bytes).sum();
            result.category.groups.push(CleanupGroup {
                id: "docker".into(),
                title: "Docker".into(),
                subtitle: None,
                app_id: app.map(|a| a.app.id.clone()),
                bundle_id: app.and_then(|a| a.app.bundle_id.clone()),
                items,
            });
        }
        progress.update(CleanupCategory::Docker, None, result.category.bytes)?;
        Ok(result)
    }
    async fn collect_brew(
        &self,
        core: Option<Arc<DesktopCore>>,
        flag: Arc<AtomicBool>,
        progress: Arc<super::progress::Progress>,
        activity: Result<super::owner::Activity, AppError>,
    ) -> Result<Collected, AppError> {
        let mut result = Collected::new(CleanupCategory::Homebrew);
        progress.update(CleanupCategory::Homebrew, None, 0)?;
        // brew itself has no interactive owner; skip while another brew process exists, and fail closed if process enumeration fails.
        let mut owner = Owner::tool(&["brew", "brew.rb"]);
        owner.arguments = Some(rules::ArgumentMatch::Brew);
        if let Some(reason) = owner.status_in(&activity) {
            let path = self.uninstall.roots.home.join("Library/Caches/Homebrew");
            let protected = self.protected_list()?;
            if protect::is_protected(&protected, &path, None) {
                return Ok(result);
            }
            let until = Instant::now() + self.category_timeout;
            let (bytes, incomplete) = crate::blocking(move || {
                tree::measure_filtered(&path, &flag, until, |p| {
                    protect::is_protected(&protected, p, None)
                })
            })
            .await?;
            if let Some(reason) = incomplete {
                result.incomplete(
                    &self.uninstall.roots.home.join("Library/Caches/Homebrew"),
                    reason,
                );
            }
            let processes = owner.blocking_processes(&activity, Path::new(""), reason);
            result.skip(&owner, "Homebrew".into(), Some(bytes), reason, processes);
            return Ok(result);
        }
        let Some(core) = core else {
            return Ok(result);
        };
        let mut interval = tokio::time::interval(Duration::from_millis(25));
        let future = async {
            if core.brew_info().await.is_err() {
                return Ok(None);
            }
            crate::maintenance::estimate(core).await.map(Some)
        };
        tokio::pin!(future);
        let deadline = tokio::time::sleep(self.category_timeout);
        tokio::pin!(deadline);
        let estimate = loop {
            tokio::select! {
                result = &mut future => break Some(result),
                _ = &mut deadline => break None,
                _ = interval.tick() => if flag.load(Ordering::Acquire) { return Err(AppError::new("E_CANCELED", "cleanup_canceled")); },
            }
        };
        match estimate {
            Some(Ok(Some(estimate))) => {
                let rules = self.protected_list()?;
                if protect::is_protected(
                    &rules,
                    &self.uninstall.roots.home.join("Library/Caches/Homebrew"),
                    None,
                ) || (estimate.file_count as usize > estimate.items.len() && !rules.is_empty())
                {
                    return Ok(result);
                }

                // A fixed brew command cannot honor per-path exclusions. Suppress the whole command if any estimated path is protected or forbidden.
                if estimate.items.iter().any(|i| {
                    protect::is_protected(&rules, Path::new(&i.path), None)
                        || (Path::new(&i.path).starts_with(&self.uninstall.roots.home)
                            && rules::never_touch(&self.uninstall.roots.home, Path::new(&i.path)))
                }) {
                    return Ok(result);
                }
                let item = CleanupItem {
                    id: uuid::Uuid::now_v7().to_string(),
                    path: String::new(),
                    kind: CleanupItemKind::Command,
                    command: Some("brew cleanup --prune=all".into()),
                    size_bytes: Some(estimate.bytes),
                    size_complete: true,
                    kept_open_files: 0,
                    kept_open_bytes: 0,
                    modified_at: None,
                    reason: CleanupReason::BrewCleanup,
                    restore: CleanupRestore::Costly,
                    selected: true,
                    delete_mode: DeleteMode::Delete,
                    needs_admin: false,
                    note: None,
                };
                result.category.bytes = estimate.bytes;
                result.category.groups.push(CleanupGroup {
                    id: "homebrew".into(),
                    title: "Homebrew".into(),
                    subtitle: None,
                    app_id: None,
                    bundle_id: None,
                    items: vec![item.clone()],
                });
                result.items.insert(
                    item.id.clone(),
                    EntryItem {
                        docker_endpoint: None,
                        item,
                        owner,
                        title: "Homebrew".into(),
                        tree: None,
                        action: ItemAction::BrewStep,
                    },
                );
            }
            Some(Ok(None)) => {}
            Some(Err(_)) => result.incomplete(
                &self.uninstall.roots.home.join("Library/Caches/Homebrew"),
                SkippedLocationReason::Permission,
            ),
            None => result.incomplete(
                &self.uninstall.roots.home.join("Library/Caches/Homebrew"),
                SkippedLocationReason::Timeout,
            ),
        }
        progress.update(CleanupCategory::Homebrew, None, result.category.bytes)?;
        Ok(result)
    }
    async fn collect_leftovers(
        self: &Arc<Self>,
        request: &str,
        permissions: Permissions,
        apps: &[CachedApp],
        flag: Arc<AtomicBool>,
        progress: Arc<super::progress::Progress>,
        activity: Result<super::owner::Activity, AppError>,
    ) -> Result<Collected, AppError> {
        let until = Instant::now() + self.category_timeout;
        let mut result = Collected::new(CleanupCategory::Leftovers);
        let private = self.leftover_request(request)?;
        progress.update(CleanupCategory::Leftovers, None, 0)?;
        let future = self.uninstall.scan_residuals(private.clone(), permissions);
        tokio::pin!(future);
        let deadline = tokio::time::sleep(self.category_timeout);
        tokio::pin!(deadline);
        let mut interval = tokio::time::interval(Duration::from_millis(25));
        let mut stopped = false;
        let report = loop {
            tokio::select! {
                report = &mut future => break report,
                _ = &mut deadline, if !stopped => { stopped = true; self.uninstall.cancel(&private)?; },
                _ = interval.tick() => if flag.load(Ordering::Acquire) { self.uninstall.cancel(&private)?; },
            }
        };
        if flag.load(Ordering::Acquire) {
            return Err(AppError::new("E_CANCELED", "cleanup_canceled"));
        }
        if stopped {
            result.incomplete(
                &self.uninstall.roots.home.join("Library"),
                SkippedLocationReason::Timeout,
            );
            return Ok(result);
        }
        let (report, plan) = report?;
        let engine = self.clone();
        let apps = apps.to_vec();
        crate::blocking(move || {
            engine.convert_leftovers(
                (report, plan),
                result,
                &progress,
                &apps,
                (&flag, &activity),
                until,
            )
        })
        .await
    }
    fn convert_leftovers(
        &self,
        residual: (uninstall::leftovers::ResidualReport, uninstall::PlanEntry),
        mut result: Collected,
        progress: &super::progress::Progress,
        apps: &[CachedApp],
        control: (&AtomicBool, &Result<super::owner::Activity, AppError>),
        until: Instant,
    ) -> Result<Collected, AppError> {
        let (flag, activity) = control;
        let (report, plan) = residual;
        let settings = self.uninstall.settings.read().map_err(poison)?.clone();
        let protected = self.protected_list()?;
        // Only user locations are in P0; do not surface system paths as actionable.
        result.incomplete = report
            .incomplete
            .into_iter()
            .filter(|i| Path::new(&i.path).starts_with(&self.uninstall.roots.home))
            .collect();
        result.category.complete = result.incomplete.is_empty();
        let engine = self.uninstall.clone();
        for group in report.groups {
            let mut owner = group
                .bundle_id
                .as_deref()
                .map(|id| Owner::app(id, apps))
                .unwrap_or_default();
            owner.known = true;
            for old in group.items {
                let path = PathBuf::from(&old.path);
                if owner.protected
                    || old.needs_admin
                    || !path.starts_with(&engine.roots.home)
                    || rules::never_touch(&engine.roots.home, &path)
                    || protect::is_protected(&protected, &path, owner.bundle.as_deref())
                {
                    continue;
                }
                let captured = match tree::estimate(
                    &path,
                    flag,
                    until,
                    self.max_tree_nodes,
                    |p| {
                        rules::never_touch(&engine.roots.home, p)
                            || protect::is_protected(&protected, p, owner.bundle.as_deref())
                    },
                    &[],
                ) {
                    Ok(captured) => captured,
                    Err(error) if error.code == "E_CANCELED" => return Err(error),
                    Err(error) if error.code == "E_TIMEOUT" => {
                        result.incomplete(&path, SkippedLocationReason::Timeout);
                        continue;
                    }
                    Err(error) if error.code == "E_PROTECTED" => continue,
                    Err(_) => {
                        result.incomplete(&path, SkippedLocationReason::Permission);
                        continue;
                    }
                };
                let captured = if captured.compact && captured.incomplete.is_none() {
                    match tree::capture(&path, flag, until) {
                        Ok(strict) => strict,
                        Err(error) if error.code == "E_CANCELED" => return Err(error),
                        Err(_) => {
                            let mut partial = captured;
                            partial.incomplete = Some(SkippedLocationReason::Timeout);
                            partial
                        }
                    }
                } else {
                    captured
                };
                if let Some(reason) = captured.incomplete {
                    result.incomplete(&path, reason);
                    if captured.bytes == 0 {
                        continue;
                    }
                }
                // Keep the original scan's identity. A replacement during conversion must not acquire permission to delete.
                if plan
                    .snapshots
                    .get(&old.id)
                    .is_none_or(|s| !s.matches(&path))
                {
                    continue;
                }
                if captured.snapshots.keys().any(|p| {
                    rules::never_touch(&engine.roots.home, p)
                        || protect::is_protected(&protected, p, owner.bundle.as_deref())
                }) {
                    continue;
                }
                let action = plan
                    .actions
                    .get(&old.id)
                    .cloned()
                    .ok_or_else(super::cached_error)?;
                let active = matches!(&action, ItemAction::Path { bootout: Some((label, false)), .. } if engine.probe.loaded(label, false));
                let rule = rules::in_use_rule(
                    &engine.roots.home,
                    &path,
                    if active {
                        CleanupReason::OrphanService
                    } else {
                        CleanupReason::Orphan
                    },
                    owner.tool_key.as_deref(),
                );
                // Leftover data of a removed app is deleted even while something still runs from it; only a
                // background service that has to be unloaded first is held.
                if rule.policy == rules::InUsePolicy::Refuse {
                    // The removal refuses a refused item when the open-file probe failed, so the scan must not
                    // recommend it in that state.
                    let open_complete = activity.as_ref().is_ok_and(|a| a.open_complete);
                    let held = if open_complete {
                        owner.status_in(activity).or_else(|| match activity {
                            Ok(activity) if activity.in_use(&path) => {
                                Some(SkippedGroupReason::InUse)
                            }
                            _ => None,
                        })
                    } else {
                        Some(SkippedGroupReason::InUse)
                    };
                    if let Some(reason) = held {
                        result.skip(
                            &owner,
                            owner.display_title(activity, &group.name),
                            Some(captured.bytes),
                            reason,
                            owner.blocking_processes(activity, &path, reason),
                        );
                        continue;
                    }
                }
                let item = CleanupItem {
                    id: old.id.clone(),
                    path: old.path.clone(),
                    kind: if old.kind == PlanItemKind::Dir {
                        CleanupItemKind::Dir
                    } else {
                        CleanupItemKind::File
                    },
                    command: None,
                    size_bytes: Some(captured.bytes),
                    size_complete: captured.incomplete.is_none(),
                    kept_open_files: 0,
                    kept_open_bytes: 0,
                    modified_at: Some(captured.modified_at),
                    reason: if active {
                        CleanupReason::OrphanService
                    } else {
                        CleanupReason::Orphan
                    },
                    restore: if active {
                        CleanupRestore::Irreversible
                    } else {
                        CleanupRestore::Auto
                    },
                    selected: captured.incomplete.is_none()
                        && (active
                            || (old.confidence == PlanItemConfidence::High
                                && captured.modified_at <= uninstall::now() - 30 * 86_400_000)),
                    delete_mode: settings.cleanup_delete_mode,
                    needs_admin: false,
                    note: old.note,
                };
                let position = result
                    .category
                    .groups
                    .iter()
                    .position(|g| g.id == group.id)
                    .unwrap_or_else(|| {
                        result.category.groups.push(CleanupGroup {
                            id: group.id.clone(),
                            title: group.name.clone(),
                            subtitle: None,
                            app_id: owner.app_id.clone(),
                            bundle_id: owner.bundle.clone(),
                            items: vec![],
                        });
                        result.category.groups.len() - 1
                    });
                result.category.groups[position].items.push(item.clone());
                result.items.insert(
                    item.id.clone(),
                    EntryItem {
                        docker_endpoint: None,
                        item,
                        owner: owner.clone(),
                        title: group.name.clone(),
                        tree: Some(captured),
                        action,
                    },
                );
            }
        }
        result.category.bytes = result
            .items
            .values()
            .filter_map(|i| i.item.size_bytes)
            .sum();
        progress.update(CleanupCategory::Leftovers, None, result.category.bytes)?;
        Ok(result)
    }
}
fn deduplicate(entry: &mut Entry) {
    let mut seen = BTreeSet::new();
    let mut paths = BTreeSet::new();
    // Prefer specialized collectors over generic application caches, then residual items.
    for key in [
        CleanupCategory::BrowserCaches,
        CleanupCategory::DevCaches,
        CleanupCategory::Logs,
        CleanupCategory::AppCaches,
        CleanupCategory::Homebrew,
        CleanupCategory::Leftovers,
    ] {
        let ids: Vec<_> = entry
            .report
            .categories
            .iter()
            .filter(|c| c.key == key)
            .flat_map(|c| &c.groups)
            .flat_map(|g| &g.items)
            .map(|i| i.id.clone())
            .collect();
        for id in ids {
            let Some(item) = entry.items.get(&id) else {
                continue;
            };
            let Some(tree) = &item.tree else {
                continue;
            };
            let path = PathBuf::from(&item.item.path);
            if paths
                .iter()
                .any(|p: &PathBuf| path.starts_with(p) || p.starts_with(&path))
                || tree
                    .snapshots
                    .values()
                    .any(|s| seen.contains(&(s.device, s.inode)))
            {
                entry.items.remove(&id);
                continue;
            }
            seen.extend(tree.snapshots.values().map(|s| (s.device, s.inode)));
            paths.insert(path);
        }
    }
    reconcile(entry);
}
pub(super) fn volume(home: &Path) -> Result<CleanupVolume, AppError> {
    #[cfg(unix)]
    {
        let stat = nix::sys::statfs::statfs(home)
            .map_err(|e| AppError::new("E_UNKNOWN", "cleanup_volume").with_detail(e.to_string()))?;
        Ok(CleanupVolume {
            name: volume_name(home),
            total_bytes: stat.blocks().saturating_mul(u64::from(stat.block_size())),
            free_bytes: stat
                .blocks_available()
                .saturating_mul(u64::from(stat.block_size())),
        })
    }
    #[cfg(not(unix))]
    {
        let _ = home;
        Err(AppError::new("E_UNKNOWN", "unsupported_platform"))
    }
}

#[cfg(target_os = "macos")]
fn volume_name(home: &Path) -> String {
    use objc2_foundation::{NSArray, NSString, NSURL};
    objc2::rc::autoreleasepool(|_| {
        let url = NSURL::fileURLWithPath(&NSString::from_str(&home.to_string_lossy()));
        // Foundation's constant is immutable and the returned resource value is checked before use.
        let key = unsafe { objc2_foundation::NSURLVolumeNameKey };
        url.resourceValuesForKeys_error(&NSArray::from_slice(&[key]))
            .ok()
            .and_then(|values| values.objectForKey(key))
            .and_then(|name| name.downcast::<NSString>().ok())
            .map(|name| name.to_string())
            .unwrap_or_else(|| home.to_string_lossy().into_owned())
    })
}
#[cfg(not(target_os = "macos"))]
fn volume_name(home: &Path) -> String {
    home.to_string_lossy().into_owned()
}

#[cfg(test)]
mod leaf_scan_tests {
    use super::*;
    use crate::{
        cleanup::owner::{CommandProcess, ProcessProbe},
        model::{PermissionState, Permissions},
        running_apps::NativeApps,
        uninstall::{Engine as UninstallEngine, EngineConfig, identity::NativeProbe, rules::Roots},
    };
    use std::time::{Duration, SystemTime};

    /// No process is running: the guard is exercised by `owner` tests, not by whatever this machine runs.
    struct NoProcesses;
    impl ProcessProbe for NoProcesses {
        fn list(&self) -> Result<Vec<CommandProcess>, AppError> {
            Ok(vec![])
        }
    }

    fn engine(home: &Path) -> Arc<Engine> {
        let base = home.parent().unwrap();
        fs::create_dir_all(base.join("Applications")).unwrap();
        let uninstall = UninstallEngine::new(EngineConfig {
            database: crate::db::Database::open(&base.join("db.sqlite")).unwrap(),
            settings: Arc::new(std::sync::RwLock::new(crate::model::Settings::default())),
            sink: Arc::new(|_| {}),
            roots: Roots {
                home: home.to_path_buf(),
                applications: vec![base.join("Applications")],
                system_library: base.join("Library"),
                bins: vec![],
                receipts: base.join("Receipts"),
                temporary: vec![],
                caskrooms: vec![],
            },
            control: Arc::new(NativeApps),
            probe: Arc::new(NativeProbe),
            icon_cache: base.join("icons"),
            askpass: base.join("askpass"),
        });
        Engine::with_processes(uninstall, Arc::new(NoProcesses), Duration::from_secs(30))
    }

    fn granted() -> Permissions {
        Permissions {
            app_management: PermissionState::Granted,
            app_management_switch: PermissionState::Granted,
            full_disk_access: PermissionState::Granted,
            relaunch_required: false,
            relaunch_ineffective: false,
            app_management_pending: false,
            full_disk_access_pending: false,
        }
    }

    /// Moves a tree's mtimes into the past so age-gated rules admit it without sleeping.
    fn age(path: &Path, days: u64) {
        let time = SystemTime::now() - Duration::from_secs(days * 86_400);
        fs::File::open(path).unwrap().set_modified(time).unwrap();
        if path.is_dir() {
            for child in fs::read_dir(path).unwrap() {
                age(&child.unwrap().path(), days);
            }
        }
    }

    fn write(path: &Path, bytes: usize) {
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, vec![0u8; bytes]).unwrap();
    }

    fn allocated(path: &Path) -> u64 {
        tree::measure_filtered(
            path,
            &std::sync::atomic::AtomicBool::new(false),
            std::time::Instant::now() + Duration::from_secs(10),
            |_| false,
        )
        .unwrap()
        .0
    }

    /// Whole history stores are listed with their measured size so the space is accounted for, but no layer removes
    /// them; only the per-file rows covered below are selectable.
    #[tokio::test]
    async fn ai_history_stores_are_listed_read_only() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("User");
        let sessions = home.join(".codex/sessions/2026/rollout.jsonl");
        write(&sessions, 4_000);
        let projects = home.join(".claude/projects/demo/transcript.jsonl");
        write(&projects, 6_000);

        let report = engine(&home)
            .scan(
                "history-test".into(),
                Some(vec![CleanupCategory::AiHistory]),
                granted(),
                None,
            )
            .await
            .unwrap();

        let history = report
            .categories
            .iter()
            .find(|c| c.key == CleanupCategory::AiHistory)
            .expect("the history category must be reported");
        assert_eq!(history.risk, CleanupRisk::Review);
        let items: Vec<&CleanupItem> = history.groups.iter().flat_map(|g| &g.items).collect();
        assert_eq!(items.len(), 2, "{items:#?}");
        for item in &items {
            assert_eq!(item.reason, CleanupReason::AiHistory);
            assert_eq!(item.restore, CleanupRestore::Never);
            assert!(!item.selected);
            assert!(item.size_bytes.is_some_and(|bytes| bytes > 0));
        }
        assert!(
            items
                .iter()
                .all(|i| i.path.contains(".codex/sessions") || i.path.contains(".claude/projects"))
        );
    }

    #[tokio::test]
    async fn old_history_transcripts_are_offered_and_recent_ones_are_not() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("User");
        let old = home.join(".codex/sessions/2026/01/old.jsonl");
        write(&old, 4_000);
        age(&old, 60);
        let recent = home.join(".codex/sessions/2026/01/recent.jsonl");
        write(&recent, 1_000);
        let memory = home.join(".claude/projects/demo/memory/old.jsonl");
        write(&memory, 2_000);
        age(&memory, 60);

        let report = engine(&home)
            .scan(
                "history-files".into(),
                Some(vec![CleanupCategory::AiHistory]),
                granted(),
                None,
            )
            .await
            .unwrap();
        let history = report
            .categories
            .iter()
            .find(|c| c.key == CleanupCategory::AiHistory)
            .unwrap();
        let files: Vec<&CleanupItem> = history
            .groups
            .iter()
            .flat_map(|g| &g.items)
            .filter(|item| item.reason == CleanupReason::AiHistoryFile)
            .collect();
        assert_eq!(files.len(), 1, "{files:#?}");
        assert_eq!(files[0].kind, CleanupItemKind::File);
        assert!(files[0].path.ends_with("old.jsonl"), "{files:#?}");
        assert_eq!(files[0].restore, CleanupRestore::Irreversible);
        assert!(!files[0].selected);
        assert_eq!(files[0].size_bytes, Some(4_000));
        // The read-only store row keeps the full measured size; `disjoint` drops its file children from the
        // category total, so the title must be the store total, not a remainder left after the listed file.
        let expected =
            allocated(&home.join(".codex/sessions")) + allocated(&home.join(".claude/projects"));
        assert_eq!(
            history.bytes, expected,
            "the category keeps the whole store total: {} != {expected}",
            history.bytes
        );
        assert!(
            history.bytes >= 7_000,
            "the store rows keep recent and protected files in the total: {}",
            history.bytes
        );
        assert!(history.skipped.is_empty());
    }

    #[tokio::test]
    async fn history_global_limit_keeps_the_oldest_across_buckets_and_tools() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("User");
        for month in 1..=10 {
            for index in 0..20 {
                let path = home.join(format!(
                    ".codex/sessions/2025/{month:02}/old-{index:02}.jsonl"
                ));
                write(&path, 1);
                age(&path, 100);
            }
        }
        let codex_oldest = home.join(".codex/sessions/2025/11/oldest.jsonl");
        write(&codex_oldest, 1);
        age(&codex_oldest, 400);
        let claude_oldest = home.join(".claude/projects/demo/oldest.jsonl");
        write(&claude_oldest, 1);
        age(&claude_oldest, 500);

        let report = engine(&home)
            .scan(
                "history-cap".into(),
                Some(vec![CleanupCategory::AiHistory]),
                granted(),
                None,
            )
            .await
            .unwrap();
        let history = report
            .categories
            .iter()
            .find(|c| c.key == CleanupCategory::AiHistory)
            .unwrap();
        let files: Vec<&CleanupItem> = history
            .groups
            .iter()
            .flat_map(|g| &g.items)
            .filter(|item| item.reason == CleanupReason::AiHistoryFile)
            .collect();
        assert_eq!(files.len(), 200, "{files:#?}");
        assert!(
            files
                .iter()
                .any(|item| item.path.ends_with("2025/11/oldest.jsonl")),
            "the global cap must keep the older November file: {files:#?}"
        );
        assert!(
            files
                .iter()
                .any(|item| item.path.ends_with("demo/oldest.jsonl")),
            "the global cap must keep the older Claude file: {files:#?}"
        );
        assert_eq!(
            history
                .skipped
                .iter()
                .filter(|group| group.reason == SkippedGroupReason::TooMany)
                .map(|group| group.count)
                .sum::<u32>(),
            2,
            "{:#?}",
            history.skipped
        );
    }

    /// A project nobody touched for a month offers its whole output checked, and the leaf is not listed next to it.
    #[tokio::test]
    async fn a_stale_project_offers_its_whole_target_checked() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("User");
        let project = home.join("Documents/code/old");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("Cargo.toml"), "[package]\nname = \"old\"\n").unwrap();
        write(&project.join("target/debug/incremental/x.o"), 9_000);
        write(&project.join("target/debug/deps/libx.rlib"), 7_000);
        age(&project, 60);

        let report = engine(&home)
            .scan(
                "stale-test".into(),
                Some(vec![CleanupCategory::ProjectArtifacts]),
                granted(),
                None,
            )
            .await
            .unwrap();
        let projects = report
            .categories
            .iter()
            .find(|c| c.key == CleanupCategory::ProjectArtifacts)
            .unwrap();
        let items: Vec<&CleanupItem> = projects.groups.iter().flat_map(|g| &g.items).collect();
        assert_eq!(items.len(), 1, "{items:#?}");
        let whole = items[0];
        assert!(whole.path.ends_with("target"));
        assert_eq!(whole.reason, CleanupReason::BuildArtifact);
        assert_eq!(whole.restore, CleanupRestore::Costly);
        assert!(
            whole.selected,
            "an abandoned project's output starts checked"
        );
        assert!(projects.skipped.is_empty());
        assert_eq!(projects.bytes, whole.size_bytes.unwrap());
    }

    /// 7–30 days: the whole `target` is offered but unchecked, its leaf stays checked, and the category total counts
    /// the parent's bytes once.
    #[tokio::test]
    async fn a_middle_aged_project_offers_the_whole_target_unchecked() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("User");
        let project = home.join("Documents/code/middle");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("Cargo.toml"), "[package]\nname = \"middle\"\n").unwrap();
        write(&project.join("target/debug/incremental/x.o"), 9_000);
        write(&project.join("target/debug/deps/libx.rlib"), 7_000);
        age(&project, 10);

        let report = engine(&home)
            .scan(
                "middle-test".into(),
                Some(vec![CleanupCategory::ProjectArtifacts]),
                granted(),
                None,
            )
            .await
            .unwrap();
        let projects = report
            .categories
            .iter()
            .find(|c| c.key == CleanupCategory::ProjectArtifacts)
            .unwrap();
        let items: Vec<&CleanupItem> = projects.groups.iter().flat_map(|g| &g.items).collect();
        let whole = items
            .iter()
            .find(|i| i.path.ends_with("target"))
            .expect("whole target offered");
        assert_eq!(whole.reason, CleanupReason::BuildArtifact);
        assert_eq!(whole.restore, CleanupRestore::Costly);
        assert!(!whole.selected, "the middle tier is never preselected");
        let whole_bytes = whole.size_bytes.unwrap();
        assert!(whole_bytes > 0);
        let leaf = items
            .iter()
            .find(|i| i.path.ends_with("target/debug/incremental"))
            .expect("cheap leaf still offered");
        assert_eq!(leaf.reason, CleanupReason::BuildLeaf);
        assert!(leaf.selected);
        assert_eq!(
            projects.bytes, whole_bytes,
            "the parent's bytes are counted once, not added to its leaf"
        );
        assert!(
            projects.bytes < whole_bytes + leaf.size_bytes.unwrap(),
            "the leaf must not be added on top of the parent"
        );
    }

    /// Editing `src/main.rs` does not touch `src/`; the deep activity walk must still see the fresh file and keep the
    /// whole `target` unchecked.
    #[tokio::test]
    async fn editing_a_source_file_keeps_an_old_project_active() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("User");
        let project = home.join("Documents/code/old-but-active");
        fs::create_dir_all(project.join("src")).unwrap();
        fs::write(project.join("Cargo.toml"), "[package]\nname = \"active\"\n").unwrap();
        let source = project.join("src/main.rs");
        fs::write(&source, "fn main() {}\n").unwrap();
        write(&project.join("target/debug/incremental/x.o"), 9_000);
        age(&project, 60);
        // The edit that the shallow check misses: the file is fresh, its folder is not.
        fs::File::open(&source)
            .unwrap()
            .set_modified(SystemTime::now())
            .unwrap();

        let report = engine(&home)
            .scan(
                "old-active-test".into(),
                Some(vec![CleanupCategory::ProjectArtifacts]),
                granted(),
                None,
            )
            .await
            .unwrap();
        let projects = report
            .categories
            .iter()
            .find(|c| c.key == CleanupCategory::ProjectArtifacts)
            .unwrap();
        let items: Vec<&CleanupItem> = projects.groups.iter().flat_map(|g| &g.items).collect();
        assert!(
            items.iter().all(|i| i.reason == CleanupReason::BuildLeaf),
            "the whole target must not be offered for an edited project: {items:#?}"
        );
        assert!(
            projects
                .skipped
                .iter()
                .any(|g| g.reason == SkippedGroupReason::Recent),
            "the whole target stays recent"
        );
        assert!(items.iter().any(|i| i.selected));
    }

    /// A stale Node project offers `node_modules`, but only `target` may start checked.
    #[tokio::test]
    async fn node_modules_is_never_preselected() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("User");
        let project = home.join("Documents/code/old-node");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("package.json"), "{\"name\":\"old\"}").unwrap();
        write(&project.join("node_modules/lib/index.js"), 5_000);
        age(&project, 60);

        let report = engine(&home)
            .scan(
                "stale-node-test".into(),
                Some(vec![CleanupCategory::ProjectArtifacts]),
                granted(),
                None,
            )
            .await
            .unwrap();
        let projects = report
            .categories
            .iter()
            .find(|c| c.key == CleanupCategory::ProjectArtifacts)
            .unwrap();
        let item = projects
            .groups
            .iter()
            .flat_map(|g| &g.items)
            .find(|i| i.path.ends_with("node_modules"))
            .expect("node_modules is offered");
        assert_eq!(item.reason, CleanupReason::BuildArtifact);
        assert!(!item.selected, "only a stale target may start checked");
    }

    /// A recent Cargo project keeps its whole `target`, but its incremental leaf is still offered; an AI tool's
    /// cache is offered while its session store stays out of the report.
    #[tokio::test]
    async fn generated_leaves_and_ai_caches_reach_the_report_without_double_counting() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("User");
        let project = home.join("Documents/code/demo");
        fs::create_dir_all(&project).unwrap();
        fs::write(project.join("Cargo.toml"), "[package]\nname = \"demo\"\n").unwrap();
        write(&project.join("target/debug/incremental/x.o"), 9_000);
        write(&project.join("target/debug/deps/libx.rlib"), 7_000);
        age(&project.join("target/debug/incremental"), 60);

        let cache = home.join(".codex/cache/remote_plugin_catalog");
        write(&cache.join("catalog.json"), 5_000);
        age(&cache, 2);
        let sessions = home.join(".codex/sessions/2026/rollout.jsonl");
        write(&sessions, 1_000);
        age(sessions.parent().unwrap(), 2);

        let report = engine(&home)
            .scan(
                "leaf-test".into(),
                Some(vec![
                    CleanupCategory::AiCaches,
                    CleanupCategory::ProjectArtifacts,
                ]),
                granted(),
                None,
            )
            .await
            .unwrap();

        let ai = report
            .categories
            .iter()
            .find(|c| c.key == CleanupCategory::AiCaches)
            .unwrap();
        assert_eq!(ai.risk, CleanupRisk::Rebuildable);
        let ai_items: Vec<&CleanupItem> = ai.groups.iter().flat_map(|g| &g.items).collect();
        assert!(
            ai_items
                .iter()
                .any(|i| i.path.ends_with(".codex/cache/remote_plugin_catalog")),
            "the cache rule must be collected: {ai_items:#?} skipped={:?} bytes={}",
            ai.skipped,
            ai.bytes
        );
        assert!(
            !ai_items.iter().any(|i| i.path.contains("sessions")),
            "a session store must never be offered"
        );
        assert!(ai_items.iter().all(|i| i.restore == CleanupRestore::Auto));

        let projects = report
            .categories
            .iter()
            .find(|c| c.key == CleanupCategory::ProjectArtifacts)
            .unwrap_or_else(|| {
                panic!(
                    "categories: {:?}",
                    report.categories.iter().map(|c| c.key).collect::<Vec<_>>()
                )
            });
        let leaves: Vec<&CleanupItem> = projects
            .groups
            .iter()
            .flat_map(|g| &g.items)
            .filter(|i| i.reason == CleanupReason::BuildLeaf)
            .collect();
        assert!(
            leaves
                .iter()
                .any(|i| i.path.ends_with("target/debug/incremental")),
            "the leaf of a recent project must be collected: {leaves:#?}"
        );
        // Whole `target` is skipped as recent, so only the leaf's bytes count.
        let leaf_bytes: u64 = leaves.iter().filter_map(|i| i.size_bytes).sum();
        assert_eq!(leaves.len(), 1, "{leaves:#?}");
        assert_eq!(projects.bytes, leaf_bytes);
        assert!(leaf_bytes > 0);
        assert!(
            projects
                .skipped
                .iter()
                .any(|g| g.reason == SkippedGroupReason::Recent),
            "the whole artifact folder must stay listed as recent"
        );
    }
    #[tokio::test]
    async fn linked_worktrees_are_listed_as_opt_in_removals() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("User");
        let repo = home.join("code/app");
        fs::create_dir_all(&repo).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let status = std::process::Command::new("git")
                .current_dir(dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("Cargo.toml"), "[package]\nname = \"app\"\n").unwrap();
        fs::write(repo.join("main.rs"), "fn main() {}\n").unwrap();
        git(&repo, &["add", "."]);
        git(&repo, &["commit", "-m", "init"]);
        let worktree = home.join("code/app-wt");
        git(
            &repo,
            &[
                "worktree",
                "add",
                worktree.to_str().unwrap(),
                "-b",
                "feature",
            ],
        );
        let report = engine(&home)
            .scan(
                "checkouts".into(),
                Some(vec![CleanupCategory::ProjectCheckouts]),
                granted(),
                None,
            )
            .await
            .unwrap();
        let category = report
            .categories
            .iter()
            .find(|category| category.key == CleanupCategory::ProjectCheckouts)
            .expect("the checkouts category must be reported");
        assert_eq!(category.risk, CleanupRisk::Review);
        let group = category
            .groups
            .iter()
            .find(|group| group.items.iter().any(|item| item.path.ends_with("app-wt")))
            .expect("the linked worktree must be listed");
        assert_eq!(
            group.title, "app",
            "the group is named after the repository"
        );
        let item = group
            .items
            .iter()
            .find(|item| item.path.ends_with("app-wt"))
            .unwrap();
        assert_eq!(item.reason, CleanupReason::Worktree);
        assert_eq!(item.restore, CleanupRestore::Irreversible);
        assert!(!item.selected);
        assert_eq!(item.delete_mode, DeleteMode::Delete);
        assert!(item.size_bytes.is_some_and(|bytes| bytes > 0));
    }
    #[tokio::test]
    async fn a_long_worktree_list_is_capped_with_a_count() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("User");
        let repo = home.join("code/app");
        fs::create_dir_all(&repo).unwrap();
        checkout_git(&repo, &["init", "-b", "main"]);
        fs::write(repo.join("README.md"), "main\n").unwrap();
        checkout_git(&repo, &["add", "."]);
        checkout_git(&repo, &["commit", "-m", "init"]);
        for index in 0..21 {
            let path = home.join(format!("code/app-{index}"));
            checkout_git(
                &repo,
                &[
                    "worktree",
                    "add",
                    path.to_str().unwrap(),
                    "-b",
                    &format!("cap-{index}"),
                ],
            );
            fs::write(path.join("README.md"), "worktree\n").unwrap();
        }
        let report = engine(&home)
            .scan(
                "checkouts-cap".into(),
                Some(vec![CleanupCategory::ProjectCheckouts]),
                granted(),
                None,
            )
            .await
            .unwrap();
        let category = report
            .categories
            .iter()
            .find(|category| category.key == CleanupCategory::ProjectCheckouts)
            .unwrap();
        assert_eq!(
            category
                .groups
                .iter()
                .flat_map(|group| &group.items)
                .count(),
            20,
            "only the first 20 worktrees are listed"
        );
        let skipped = category
            .skipped
            .iter()
            .find(|group| group.reason == SkippedGroupReason::TooMany)
            .expect("the rest are counted");
        assert_eq!(skipped.count, 1);
    }
    fn checkout_git(dir: &Path, args: &[&str]) {
        let status = std::process::Command::new("git")
            .current_dir(dir)
            .args(args)
            .env("GIT_AUTHOR_NAME", "t")
            .env("GIT_AUTHOR_EMAIL", "t@example.com")
            .env("GIT_COMMITTER_NAME", "t")
            .env("GIT_COMMITTER_EMAIL", "t@example.com")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap();
        assert!(status.success(), "git {args:?}");
    }
    fn idle_clones(home: &Path) -> PathBuf {
        let code = home.join("code");
        fs::create_dir_all(&code).unwrap();
        let git = checkout_git;
        let origin = code.join("origin.git");
        git(&code, &["init", "--bare", origin.to_str().unwrap()]);
        let seed = home.join("seed");
        fs::create_dir_all(&seed).unwrap();
        git(&seed, &["init", "-b", "main"]);
        fs::write(seed.join("README.md"), "seed\n").unwrap();
        git(&seed, &["add", "."]);
        git(&seed, &["commit", "-m", "init"]);
        git(
            &seed,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&seed, &["push", "-u", "origin", "main"]);
        for name in ["a", "b"] {
            let clone = code.join(name);
            git(
                &code,
                &[
                    "clone",
                    "-b",
                    "main",
                    origin.to_str().unwrap(),
                    clone.to_str().unwrap(),
                ],
            );
            git(&clone, &["status", "--porcelain"]);
            let old = SystemTime::now() - Duration::from_secs(31 * 86_400);
            fs::File::options()
                .write(true)
                .open(clone.join(".git/index"))
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(old))
                .unwrap();
        }
        code
    }
    #[tokio::test]
    async fn a_worktree_with_a_missing_common_dir_is_listed_as_an_orphan() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("User");
        let orphan = home.join("code/app-wt");
        fs::create_dir_all(&orphan).unwrap();
        fs::write(
            orphan.join(".git"),
            "gitdir: /nonexistent/repo/.git/worktrees/app-wt\n",
        )
        .unwrap();
        fs::write(orphan.join("README.md"), "orphan\n").unwrap();
        let report = engine(&home)
            .scan(
                "checkouts-orphan".into(),
                Some(vec![CleanupCategory::ProjectCheckouts]),
                granted(),
                None,
            )
            .await
            .unwrap();
        let category = report
            .categories
            .iter()
            .find(|category| category.key == CleanupCategory::ProjectCheckouts)
            .unwrap();
        let item = category
            .groups
            .iter()
            .flat_map(|group| &group.items)
            .find(|item| item.path.ends_with("app-wt"))
            .expect("the orphan is listed");
        assert_eq!(item.reason, CleanupReason::OrphanWorktree);
        assert_eq!(item.restore, CleanupRestore::Never);
        assert!(!item.selected);
    }
    #[tokio::test]
    async fn duplicate_clones_are_listed_only_when_clean_and_idle() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("User");
        let code = idle_clones(&home);
        let git = checkout_git;
        let scan = |home: &Path| {
            let home = home.to_path_buf();
            async move {
                engine(&home)
                    .scan(
                        "checkouts".into(),
                        Some(vec![CleanupCategory::ProjectCheckouts]),
                        granted(),
                        None,
                    )
                    .await
                    .unwrap()
            }
        };
        let report = scan(&home).await;
        let category = report
            .categories
            .iter()
            .find(|category| category.key == CleanupCategory::ProjectCheckouts)
            .expect("the checkouts category must be reported");
        let listed: Vec<&str> = category
            .groups
            .iter()
            .flat_map(|group| &group.items)
            .filter(|item| item.reason == CleanupReason::DuplicateCheckout)
            .map(|item| item.path.as_str())
            .collect();
        assert_eq!(listed.len(), 2, "both clean idle clones: {listed:?}");
        assert!(
            category
                .groups
                .iter()
                .flat_map(|g| &g.items)
                .all(|item| { item.restore == CleanupRestore::Auto && !item.selected })
        );

        git(
            &code.join("a"),
            &["config", "status.showUntrackedFiles", "no"],
        );
        fs::write(code.join("a/dirty.txt"), "dirty\n").unwrap();
        let report = scan(&home).await;
        let category = report
            .categories
            .iter()
            .find(|category| category.key == CleanupCategory::ProjectCheckouts)
            .unwrap();
        let listed: Vec<&str> = category
            .groups
            .iter()
            .flat_map(|group| &group.items)
            .filter(|item| item.reason == CleanupReason::DuplicateCheckout)
            .map(|item| item.path.as_str())
            .collect();
        assert_eq!(
            listed.len(),
            1,
            "the dirty clone must be skipped: {listed:?}"
        );
        assert!(listed[0].ends_with("/b"));
    }
    #[tokio::test]
    async fn duplicate_clones_with_case_distinct_remote_paths_are_not_grouped() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("User");
        let code = idle_clones(&home);
        for (name, remote) in [
            ("a", "ssh://git@example.com/repos/App.git"),
            ("b", "ssh://git@example.com/repos/app.git"),
        ] {
            checkout_git(&code.join(name), &["remote", "set-url", "origin", remote]);
        }
        let report = engine(&home)
            .scan(
                "case-distinct-checkouts".into(),
                Some(vec![CleanupCategory::ProjectCheckouts]),
                granted(),
                None,
            )
            .await
            .unwrap();
        let category = report
            .categories
            .iter()
            .find(|category| category.key == CleanupCategory::ProjectCheckouts);
        // Complete categories without items are omitted from the report.
        assert!(report.incomplete.is_empty(), "{report:#?}");
        assert!(
            category.is_none_or(|category| category.complete && category.groups.is_empty()),
            "{report:#?}"
        );
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn duplicate_clones_timeout_on_the_last_clone_is_incomplete() {
        use std::os::unix::fs::PermissionsExt;
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("User");
        let code = idle_clones(&home);
        let slow = code.join("b");
        let hook = slow.join(".git/hooks/slow-fsmonitor");
        fs::write(&hook, "#!/bin/sh\nexec sleep 3\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o700)).unwrap();
        checkout_git(&slow, &["config", "core.fsmonitor", hook.to_str().unwrap()]);
        let engine = engine(&home);
        let engine = Engine::with_processes(
            engine.uninstall.clone(),
            Arc::new(NoProcesses),
            Duration::from_secs(1),
        );
        let report = engine
            .scan(
                "last-checkout-timeout".into(),
                Some(vec![CleanupCategory::ProjectCheckouts]),
                granted(),
                None,
            )
            .await
            .unwrap();
        let category = report
            .categories
            .iter()
            .find(|category| category.key == CleanupCategory::ProjectCheckouts)
            .unwrap();
        let listed: Vec<_> = category
            .groups
            .iter()
            .flat_map(|group| &group.items)
            .collect();
        assert_eq!(listed.len(), 1, "the first clone stays listed: {report:#?}");
        assert!(listed[0].path.ends_with("/a"));
        assert!(!category.complete, "{report:#?}");
        assert!(
            report.incomplete.iter().any(|location| {
                location.path == slow.to_string_lossy()
                    && location.reason == SkippedLocationReason::Timeout
            }),
            "{report:#?}"
        );
    }
    #[cfg(unix)]
    #[tokio::test]
    async fn checkout_metadata_timeouts_on_the_last_repository_are_incomplete() {
        use nix::{sys::stat::Mode, unistd::mkfifo};
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("User");
        let repo = home.join("code/app");
        fs::create_dir_all(&repo).unwrap();
        checkout_git(&repo, &["init", "-b", "main"]);
        // Reading this include blocks the very first rev-parse; there are no discovered repos to check later.
        let include = repo.join(".git/slow-config");
        mkfifo(&include, Mode::S_IRUSR | Mode::S_IWUSR).unwrap();
        checkout_git(
            &repo,
            &["config", "include.path", include.to_str().unwrap()],
        );
        let engine = engine(&home);
        // Exercise both the category budget and the per-command cap (before the category deadline).
        for timeout in [Duration::from_secs(1), Duration::from_secs(30)] {
            let engine =
                Engine::with_processes(engine.uninstall.clone(), Arc::new(NoProcesses), timeout);
            let report = engine
                .scan(
                    "checkout-metadata-timeout".into(),
                    Some(vec![CleanupCategory::ProjectCheckouts]),
                    granted(),
                    None,
                )
                .await
                .unwrap();
            let category = report
                .categories
                .iter()
                .find(|category| category.key == CleanupCategory::ProjectCheckouts)
                .expect("a timed-out category must be reported even without items");
            assert!(category.groups.is_empty());
            assert!(!category.complete, "{report:#?}");
            assert!(
                report.incomplete.iter().any(|location| {
                    location.path == repo.to_string_lossy()
                        && location.reason == SkippedLocationReason::Timeout
                }),
                "{report:#?}"
            );
        }
    }
    #[tokio::test]
    async fn a_linked_worktree_is_found_when_its_main_checkout_is_outside_the_roots() {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap().join("User");
        let main = home.join("outside/app");
        let worktree = home.join("code/app-wt");
        fs::create_dir_all(&main).unwrap();
        fs::create_dir_all(worktree.parent().unwrap()).unwrap();
        let git = |dir: &Path, args: &[&str]| {
            let status = std::process::Command::new("git")
                .current_dir(dir)
                .args(args)
                .env("GIT_AUTHOR_NAME", "t")
                .env("GIT_AUTHOR_EMAIL", "t@example.com")
                .env("GIT_COMMITTER_NAME", "t")
                .env("GIT_COMMITTER_EMAIL", "t@example.com")
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap();
            assert!(status.success(), "git {args:?}");
        };
        git(&main, &["init", "-b", "main"]);
        fs::write(main.join("README.md"), "main\n").unwrap();
        git(&main, &["add", "."]);
        git(&main, &["commit", "-m", "init"]);
        git(
            &main,
            &[
                "worktree",
                "add",
                worktree.to_str().unwrap(),
                "-b",
                "feature",
            ],
        );
        let report = engine(&home)
            .scan(
                "checkouts-outside".into(),
                Some(vec![CleanupCategory::ProjectCheckouts]),
                granted(),
                None,
            )
            .await
            .unwrap();
        let category = report
            .categories
            .iter()
            .find(|category| category.key == CleanupCategory::ProjectCheckouts)
            .unwrap();
        let group = category
            .groups
            .iter()
            .find(|group| group.items.iter().any(|item| item.path.ends_with("app-wt")))
            .expect("the worktree inside the project root must be listed");
        assert_eq!(group.title, "app", "named after the main checkout");
        let item = group
            .items
            .iter()
            .find(|item| item.path.ends_with("app-wt"))
            .unwrap();
        assert_eq!(item.reason, CleanupReason::Worktree);
        assert_eq!(item.restore, CleanupRestore::Irreversible);
    }
}
