//! Download-ahead for queued Homebrew cask updates (06 §6.3).
//!
//! Installs still run one at a time. While one task installs, the next few queued cask upgrades fetch their
//! installers into the cache their own install will use, so the queue no longer waits download-by-download. A
//! prefetch can never fail an update: whatever it does not download, the install downloads when its turn comes.
use super::*;
use tokio::sync::OwnedMutexGuard;

/// How many queued cask updates may be downloaded (or waiting to install) ahead of the running task. Ten lets
/// the queue run well ahead of a slow install; each cache is removed as soon as its task installs or is canceled.
const WINDOW: usize = 10;

/// One claimed download-ahead. `gate` is held from the moment the prefetch is registered until it finishes, so the
/// task's install waits for it instead of sharing the same cache with it. `released` makes returning the window slot
/// a single atomic decision between the worker and a cancel, so exactly one of them removes the registration.
#[derive(Clone)]
pub(super) struct Prefetch {
    pub(super) cancel: Arc<AtomicBool>,
    pub(super) gate: Arc<tokio::sync::Mutex<()>>,
    pub(super) released: Arc<AtomicBool>,
}

impl Prefetch {
    fn new() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            gate: Arc::new(tokio::sync::Mutex::new(())),
            released: Arc::new(AtomicBool::new(false)),
        }
    }
}

/// Queue order, matching `next()`: manual work before scheduled work, then creation order.
fn order(task: &Task) -> (u8, i64, String) {
    (
        if matches!(task.trigger, TaskTrigger::Schedule | TaskTrigger::Bundle) {
            1
        } else {
            0
        },
        task.created_at,
        task.id.clone(),
    )
}

fn is_cask_upgrade(task: &Task) -> bool {
    task.op == TaskOp::Upgrade
        && task
            .target
            .as_ref()
            .is_some_and(|target| target.kind == TaskKind::Cask)
}

impl TaskQueue {
    /// Wake whenever the queue changes; the window slides as tasks start and finish.
    pub(super) async fn prefetch_loop(self: Arc<Self>) {
        loop {
            if self.is_stopping() {
                return;
            }
            if !self.is_paused() {
                self.start_prefetches();
            }
            if self.is_stopping() {
                return;
            }
            self.prefetch_wake.notified().await;
        }
    }

    /// Starts downloads for queued cask upgrades while the window has room. The whole selection, registration and
    /// gate acquisition happen under the task lock: a task that starts installing either sees the registered gate
    /// (and waits) or is no longer queued (and gets no prefetch), never neither.
    pub(super) fn start_prefetches(self: &Arc<Self>) {
        // A quit may arrive between the loop's check and this call; never register new work after it.
        if self.is_stopping() {
            return;
        }
        let Ok(tasks) = self.tasks.lock() else {
            return;
        };
        // A single update gains nothing from a separate fetch: the install downloads it either way.
        let active = tasks
            .iter()
            .filter(|task| {
                is_cask_upgrade(task)
                    && matches!(task.state, TaskState::Queued | TaskState::Running)
            })
            .count();
        if active < 2 {
            return;
        }
        let Ok(mut prefetches) = self.prefetches.lock() else {
            return;
        };
        // Every registered entry still owns (or waits for) a cache, including scheduled tasks that a manual task
        // pushed out of the ordering, so the capacity comes from the registrations, never from the ordering alone.
        let mut capacity = WINDOW.saturating_sub(prefetches.len());
        if capacity == 0 {
            return;
        }
        let mut queued: Vec<&Task> = tasks
            .iter()
            .filter(|task| {
                task.state == TaskState::Queued
                    && is_cask_upgrade(task)
                    && !prefetches.contains_key(&task.id)
            })
            .collect();
        queued.sort_by_key(|task| order(task));
        let mut started = Vec::new();
        for task in queued {
            if capacity == 0 {
                break;
            }
            let entry = Prefetch::new();
            // Take the gate before publishing the entry: from then on an install that reaches `await_prefetch`
            // cannot pass it until this fetch is done.
            let Ok(gate) = entry.gate.clone().try_lock_owned() else {
                continue;
            };
            prefetches.insert(task.id.clone(), entry.clone());
            started.push((task.clone(), entry, gate));
            capacity -= 1;
        }
        drop(prefetches);
        drop(tasks);
        for (task, entry, gate) in started {
            let queue = self.clone();
            tauri::async_runtime::spawn(async move {
                queue.run_prefetch(task, entry, gate).await;
            });
        }
    }

    async fn run_prefetch(self: Arc<Self>, task: Task, entry: Prefetch, gate: OwnedMutexGuard<()>) {
        if self.is_stopping() {
            return;
        }
        self.set_download(&task.id, TaskDownload::Downloading, false);
        let result = self.prefetch(&task, entry.cancel.clone()).await;
        self.finish_prefetch(&task.id, result);
        // Release the gate before deciding: from here an abort can take the gate and hand the slot back itself,
        // while this check still observes the cancel flag it set. Either way the slot outlives the process.
        drop(gate);
        if entry.cancel.load(Ordering::Acquire) {
            self.release_slot(&task.id, &entry, !self.queued_or_running(&task.id));
        } else if !self.queued_or_running(&task.id) {
            self.release_slot(&task.id, &entry, true);
        }
        // A finished prefetch keeps its slot until its task starts installing or is canceled.
    }

    /// Hands a window slot back exactly once. Aborted downloads ask for `discard`; a normal start does not.
    fn release_slot(&self, id: &str, entry: &Prefetch, discard: bool) {
        if entry.released.swap(true, Ordering::AcqRel) {
            return;
        }
        if discard {
            let _ = self.security.discard_install_cache(id);
        }
        if let Ok(mut prefetches) = self.prefetches.lock() {
            prefetches.remove(id);
        }
        self.prefetch_wake.notify_one();
    }

    /// Whether the task is still in the active queue and can therefore install from its prefetched cache.
    fn queued_or_running(&self, id: &str) -> bool {
        self.tasks
            .lock()
            .map(|tasks| tasks.iter().any(|task| task.id == id))
            // A poisoned lock must not delete a cache an install may be using.
            .unwrap_or(true)
    }

    /// Whether Homebrew's shared cache is attributable to one task while it runs. Download-ahead only starts with
    /// two or more active cask updates, and then several brew processes write the same cache; with fewer, this
    /// execution is the only download. A task-private scan cache is attributable either way and replaces this.
    pub(super) fn shared_cache_attributable(&self) -> bool {
        self.tasks
            .lock()
            .map(|tasks| {
                tasks
                    .iter()
                    .filter(|task| {
                        is_cask_upgrade(task)
                            && matches!(task.state, TaskState::Queued | TaskState::Running)
                    })
                    .count()
                    < 2
            })
            .unwrap_or(false)
    }

    async fn prefetch(
        self: &Arc<Self>,
        task: &Task,
        cancel: Arc<AtomicBool>,
    ) -> Result<(), AppError> {
        let settings = self.settings()?;
        // Read the installed cask identity with update tasks, but let the download itself run alongside them:
        // holding this gate for a whole fetch would delay `brew update` by however long the download takes.
        let request = {
            let _read = self.read_gate.read().await;
            self.brew_request(task, &settings, &cancel).await?
        };
        let queue = self.clone();
        let id = task.id.clone();
        crate::blocking(move || {
            queue
                .security
                .prefetch_install(&id, &request, |lines, progress| {
                    let _ = queue.download_progress(&id, lines, progress);
                })
        })
        .await
    }

    /// Progress and log lines of a queued download. The task keeps its queued state; only the download stage moves.
    fn download_progress(
        &self,
        id: &str,
        lines: &[String],
        progress: &Progress,
    ) -> Result<(), AppError> {
        if !lines.is_empty() {
            (self.sink)(CoreEvent::Log(TaskLogEvent {
                id: id.into(),
                lines: lines.to_vec(),
            }));
        }
        let mut tasks = self.tasks.lock().map_err(poison)?;
        if let Some(task) = tasks.iter_mut().find(|task| task.id == id) {
            task.download = TaskDownload::Downloading;
            // The task may already be running and waiting for this download; its card then says so.
            task.phase = Some(TaskPhase::Downloading);
            task.step_index = Some(1);
            task.bytes_done = progress.bytes;
            task.bytes_total = progress.total;
            task.speed_bps = progress.speed;
            (self.sink)(CoreEvent::Task(Box::new(task.clone())));
        }
        Ok(())
    }

    fn set_download(&self, id: &str, state: TaskDownload, clear: bool) {
        let Ok(mut tasks) = self.tasks.lock() else {
            return;
        };
        if let Some(task) = tasks.iter_mut().find(|task| task.id == id) {
            task.download = state;
            if clear {
                task.percent = None;
                task.bytes_done = None;
                task.bytes_total = None;
                task.speed_bps = None;
                if task.state == TaskState::Queued {
                    task.phase = None;
                    task.step_index = None;
                }
            }
            (self.sink)(CoreEvent::Task(Box::new(task.clone())));
        }
    }

    fn finish_prefetch(&self, id: &str, result: Result<(), AppError>) {
        if !self.queued_or_running(id) {
            // The task was canceled or removed while the fetch ran: no install will ever read this cache.
            let _ = self.security.discard_install_cache(id);
            self.prefetch_wake.notify_one();
            return;
        }
        match result {
            Ok(()) => self.set_download(id, TaskDownload::Ready, false),
            Err(error) => {
                if error.code == "E_INTERRUPTED" {
                    let _ = self.security.discard_install_cache(id);
                }
                self.set_download(id, TaskDownload::Pending, true);
                // The install will try again; this line only explains why nothing was waiting for it.
                let line = format!("[prefetch] {}: {}", error.code, error.message);
                let _ = self.append_log(id, std::slice::from_ref(&line));
                (self.sink)(CoreEvent::Log(TaskLogEvent {
                    id: id.into(),
                    lines: vec![line],
                }));
            }
        }
        self.prefetch_wake.notify_one();
    }

    /// Stops a task's download-ahead. Returns whether a worker still holds it (and therefore still owns its cache).
    /// The window slot stays taken until that worker exits, so a process that is still terminating never lets a new
    /// download start on top of it.
    pub(super) fn abort_prefetch(&self, id: &str) -> bool {
        let entry = self
            .prefetches
            .lock()
            .ok()
            .and_then(|prefetches| prefetches.get(id).cloned());
        let Some(entry) = entry else {
            return false;
        };
        entry.cancel.store(true, Ordering::Release);
        if entry.gate.try_lock().is_err() {
            // The worker still holds the gate, so it releases the slot itself after its process ends.
            return true;
        }
        // No worker holds the gate: it is already past its own check, and this path hands the slot back.
        self.release_slot(id, &entry, !self.queued_or_running(id));
        false
    }

    /// The task starts running: it no longer counts against the download window, and the cache stays for its install.
    pub(super) fn release_prefetch(&self, id: &str) {
        let entry = self
            .prefetches
            .lock()
            .ok()
            .and_then(|prefetches| prefetches.get(id).cloned());
        // Claim the slot first so a concurrent abort cannot delete a cache the install is about to use.
        if entry.is_some_and(|entry| entry.released.swap(true, Ordering::AcqRel)) {
            return;
        }
        if let Ok(mut prefetches) = self.prefetches.lock() {
            prefetches.remove(id);
        }
        self.prefetch_wake.notify_one();
    }

    /// Waits for the task's download-ahead to end so its install reuses that cache. Returns true when the task
    /// was canceled while waiting (the install must not start).
    pub(super) async fn await_prefetch(
        &self,
        id: &str,
        cancel: &Arc<AtomicBool>,
        notify: &Notify,
    ) -> bool {
        loop {
            let gate = {
                let Ok(prefetches) = self.prefetches.lock() else {
                    return false;
                };
                match prefetches.get(id) {
                    Some(prefetch) => prefetch.gate.clone(),
                    None => return false,
                }
            };
            if cancel.load(Ordering::Acquire) {
                return true;
            }
            tokio::select! {
                guard = gate.lock() => {
                    drop(guard);
                    return cancel.load(Ordering::Acquire);
                }
                _ = notify.notified() => {
                    if cancel.load(Ordering::Acquire) {
                        return true;
                    }
                }
            }
        }
    }
}
