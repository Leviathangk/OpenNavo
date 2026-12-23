mod history;
mod native;
mod plan;
mod prefetch;
use crate::{
    AppError,
    brew::{
        args::{write_args, write_args_in_tap},
        env::{Ask, Reason, construct, explain},
        locate,
        pty::{Execution, Progress, execute},
    },
    db::{Database, MAS_BATCH_PREFIX, TASK_INSTALL_PLAN_PREFIX, TASK_RETRY_PARENT_PREFIX},
    events::{CoreEvent, EventSink},
    model::*,
};
pub(crate) use native::NATIVE_STAGING;
pub use plan::{ResolvedInstallPlan, ordered_install_plans_digest};
use std::{
    collections::{BTreeMap, HashMap},
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex, RwLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::sync::Notify;

type Completion = Arc<dyn Fn(Task) -> Pin<Box<dyn Future<Output = ()> + Send>> + Send + Sync>;

/// The brew operations whose sudo prompt gets a sentence of its own; the rest keep the neutral one.
fn password_reason(op: TaskOp) -> Option<Reason> {
    match op {
        TaskOp::Install | TaskOp::Reinstall => Some(Reason::Install),
        TaskOp::Upgrade => Some(Reason::Update),
        TaskOp::Uninstall => Some(Reason::Uninstall),
        TaskOp::InstallHomebrew => Some(Reason::Homebrew),
        _ => None,
    }
}
struct Control {
    cancel: Arc<AtomicBool>,
    notify: Arc<Notify>,
}
pub struct TaskQueue {
    enqueue_gate: Mutex<()>,
    native_runtime: Mutex<native::Runtime>,
    pub appstore: Arc<crate::appstore::Service>,
    pub updater: Arc<crate::updater::Service>,
    pub security: Arc<crate::security::Service>,
    pub database: Database,
    pub cleanup_engine: Arc<crate::cleanup::Engine>,
    pub uninstall_engine: Arc<crate::uninstall::Engine>,
    pub app_control: Arc<dyn crate::running_apps::AppControl>,
    pub settings: Arc<RwLock<Settings>>,
    tasks: Mutex<Vec<Task>>,
    controls: Mutex<HashMap<String, Control>>,
    logs: PathBuf,
    pub(crate) askpass: PathBuf,
    sink: EventSink,
    wake: Notify,
    paused: AtomicBool,
    stopping: AtomicBool,
    started: AtomicBool,
    pub read_gate: Arc<tokio::sync::RwLock<()>>,
    completion: Mutex<Option<Completion>>,
    retry_delay: Duration,
    extra_env: Mutex<BTreeMap<String, String>>,
    installer_url: Mutex<Option<String>>,
    /// Downloads started ahead of a queued update (06 §6.3), keyed by task id.
    prefetches: Mutex<HashMap<String, prefetch::Prefetch>>,
    prefetch_wake: Notify,
    /// Coordinates native archive downloads and installs by cache key so foreground installs never hit `E_BUSY`.
    native_archives: Arc<native::NativeArchiveCoordinator>,
    /// Reserves disk space within `CACHE_BUDGET` before native downloads and stage copies start.
    native_budget: Arc<native::NativeDiskBudget>,
    /// Bounds concurrent in-memory native archive verification and extraction during background prefetches.
    native_extract_limit: Arc<tokio::sync::Semaphore>,
    /// Brew processes currently writing Homebrew's shared cache; pty sampling is only attributable when one runs.
    shared_cache: Arc<crate::brew::pty::SharedCache>,
}
impl TaskQueue {
    pub fn new(
        database: Database,
        settings: Arc<RwLock<Settings>>,
        logs: PathBuf,
        askpass: PathBuf,
        sink: EventSink,
    ) -> Result<Arc<Self>, AppError> {
        let tasks = database.recover_tasks(chrono::Utc::now().timestamp_millis())?;
        let paused = !tasks.is_empty();
        let uninstall_engine = crate::uninstall::Engine::new(crate::uninstall::EngineConfig {
            database: database.clone(),
            settings: settings.clone(),
            sink: sink.clone(),
            roots: crate::uninstall::rules::Roots::native(),
            control: Arc::new(crate::running_apps::NativeApps),
            probe: Arc::new(crate::uninstall::identity::NativeProbe),
            icon_cache: logs.parent().unwrap_or(&logs).join("local-app-icons"),
            askpass: askpass.clone(),
        });
        let security_data = uninstall_engine.admin_root().with_file_name("security");
        let security = crate::security::Service::new(
            database.clone(),
            settings.clone(),
            sink.clone(),
            uninstall_engine.roots.home.clone(),
            security_data.clone(),
            crate::security::av::Config::native(&security_data),
            Arc::new(crate::security::NativeCommands),
        );
        *security.admin.write().map_err(poison)? = Some(Arc::new(
            crate::security::admin::NativeActions(uninstall_engine.clone()),
        ));
        // Install caches exist only while their task runs; nothing here outlives a restart (including a crash).
        security.clear_install_cache();
        Ok(Arc::new(Self {
            security,
            enqueue_gate: Mutex::new(()),
            native_runtime: Mutex::new(native::Runtime::default()),
            appstore: Arc::new(crate::appstore::Service::new(
                database.clone(),
                settings.clone(),
                sink.clone(),
            )?),
            updater: Arc::new(crate::updater::Service::new(
                database.clone(),
                uninstall_engine.clone(),
                settings.clone(),
                sink.clone(),
            )?),
            cleanup_engine: crate::cleanup::Engine::new(uninstall_engine.clone()),
            uninstall_engine,
            database,
            app_control: Arc::new(crate::running_apps::NativeApps),
            settings,
            tasks: Mutex::new(tasks),
            controls: Mutex::new(HashMap::new()),
            logs,
            askpass,
            sink,
            wake: Notify::new(),
            paused: AtomicBool::new(paused),
            stopping: AtomicBool::new(false),
            started: AtomicBool::new(false),
            read_gate: Arc::new(tokio::sync::RwLock::new(())),
            completion: Mutex::new(None),
            retry_delay: Duration::from_secs(30),
            extra_env: Mutex::new(BTreeMap::new()),
            installer_url: Mutex::new(None),
            prefetches: Mutex::new(HashMap::new()),
            prefetch_wake: Notify::new(),
            native_archives: Arc::new(native::NativeArchiveCoordinator::default()),
            native_budget: Arc::new(native::NativeDiskBudget::new(
                crate::updater::transfer::CACHE_BUDGET,
            )),
            native_extract_limit: Arc::new(tokio::sync::Semaphore::new(
                native::NATIVE_PREFETCH_EXTRACT_LIMIT,
            )),
            shared_cache: Arc::new(crate::brew::pty::SharedCache::default()),
        }))
    }
    pub fn set_completion(&self, hook: Completion) -> Result<(), AppError> {
        *self.completion.lock().map_err(poison)? = Some(hook);
        Ok(())
    }
    pub fn start(self: &Arc<Self>) {
        if self.started.swap(true, Ordering::AcqRel) {
            return;
        }
        let queue = self.clone();
        tauri::async_runtime::spawn(async move {
            queue.run().await;
        });
        let prefetch = self.clone();
        tauri::async_runtime::spawn(async move {
            prefetch.prefetch_loop().await;
        });
    }
    pub fn settings(&self) -> Result<Settings, AppError> {
        Ok(self.settings.read().map_err(poison)?.clone())
    }
    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::Acquire)
    }
    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Acquire)
    }
    pub fn enqueue(
        &self,
        op: TaskOp,
        target: Option<TaskTarget>,
        options: TaskOptions,
        trigger: TaskTrigger,
    ) -> Result<Task, AppError> {
        let _gate = self.enqueue_gate.lock().map_err(poison)?;
        self.enqueue_unlocked(op, target, options, trigger, None)
    }

    /// Only Rust callers can hand the queue an already reviewed execution plan.
    pub fn enqueue_resolved_install(
        &self,
        plan: ResolvedInstallPlan,
        trigger: TaskTrigger,
    ) -> Result<Task, AppError> {
        let _gate = self.enqueue_gate.lock().map_err(poison)?;
        self.enqueue_unlocked(
            TaskOp::Install,
            Some(plan.target().clone()),
            plan.options().clone(),
            trigger,
            Some(plan),
        )
    }

    pub fn enqueue_resolved_installs(
        &self,
        plans: Vec<ResolvedInstallPlan>,
        trigger: TaskTrigger,
    ) -> Result<Vec<Task>, AppError> {
        if plans.len() > 200 {
            return Err(AppError::new("E_INVALID_ARG", "too_many_targets"));
        }
        let _gate = self.enqueue_gate.lock().map_err(poison)?;
        plans
            .into_iter()
            .map(|plan| {
                self.enqueue_unlocked(
                    TaskOp::Install,
                    Some(plan.target().clone()),
                    plan.options().clone(),
                    trigger,
                    Some(plan),
                )
            })
            .collect()
    }

    fn install_plan(&self, task: &Task) -> Result<Option<ResolvedInstallPlan>, AppError> {
        self.database
            .meta(&format!("{TASK_INSTALL_PLAN_PREFIX}{}", task.id))?
            .map(|json| {
                let plan: ResolvedInstallPlan = serde_json::from_str(&json)?;
                plan.validate_task(task)?;
                Ok(plan)
            })
            .transpose()
    }

    fn task_digest(&self, task: &Task) -> Result<String, AppError> {
        Ok(self.install_plan(task)?.map_or_else(
            || plan::request_digest(task.op, task.target.as_ref(), &task.options),
            |plan| plan.digest(),
        ))
    }

    fn enqueue_unlocked(
        &self,
        op: TaskOp,
        target: Option<TaskTarget>,
        options: TaskOptions,
        trigger: TaskTrigger,
        resolved: Option<ResolvedInstallPlan>,
    ) -> Result<Task, AppError> {
        // Reject before stopping-state checks, validation, deduplication or any DB
        // write. A link is never a queued task, including with uninstall plans.
        if let Some(target) = target.as_ref() {
            crate::catalog::links::reject_write(&self.database, target)?;
        }
        if self.is_stopping() {
            return Err(AppError::new("E_INTERRUPTED", "queue_stopped"));
        }
        if options.rollback_of.is_some() != (op == TaskOp::Rollback)
            || (op == TaskOp::Rollback && target.as_ref().is_none_or(|t| t.kind != TaskKind::App))
        {
            return Err(AppError::new("E_INVALID_ARG", "rollback_options"));
        }
        if (options.unsigned_update.is_some() || options.verification.is_some())
            && (op != TaskOp::Upgrade
                || target.as_ref().is_none_or(|t| t.kind != TaskKind::App)
                || matches!(trigger, TaskTrigger::Schedule | TaskTrigger::Bundle))
        {
            return Err(AppError::new(
                "E_INVALID_ARG",
                "unsigned_confirmation_scope",
            ));
        }
        let native = target
            .as_ref()
            .map(|t| self.validate_native(op, t, &options))
            .transpose()?
            .unwrap_or(false);
        let planned = if op == TaskOp::AvDbUpdate {
            if target.is_some() || options != TaskOptions::default() {
                return Err(AppError::new("E_INVALID_ARG", "av_update_options"));
            }
            self.security.av.check_update()?;
            None
        } else if native {
            None
        } else if op == TaskOp::Clean {
            self.cleanup_engine
                .validate_task(target.as_ref(), &options)?;
            None
        } else if options.plan_id.is_some() {
            Some(
                self.uninstall_engine
                    .task_plan(op, target.as_ref(), &options)?,
            )
        } else {
            write_args(op, target.as_ref(), &options)?;
            None
        };

        if options.adopt && trigger == TaskTrigger::Schedule {
            return Err(AppError::new("E_INVALID_ARG", "unattended_adopt"));
        }
        if matches!(trigger, TaskTrigger::Schedule | TaskTrigger::Bundle)
            && (options.quit_running || options.reopen)
        {
            return Err(AppError::new("E_INVALID_ARG", "unattended_quit"));
        }
        let resolved = if resolved.is_some() {
            resolved
        } else if op == TaskOp::Install && !native {
            Some(ResolvedInstallPlan::resolve(
                &self.database,
                target
                    .clone()
                    .ok_or_else(|| AppError::new("E_INVALID_ARG", "target"))?,
                options.clone(),
            )?)
        } else {
            None
        };
        let digest = resolved.as_ref().map_or_else(
            || plan::request_digest(op, target.as_ref(), &options),
            |plan| plan.digest(),
        );
        let mut tasks = self.tasks.lock().map_err(poison)?;
        if self.is_stopping() {
            return Err(AppError::new("E_INTERRUPTED", "queue_stopped"));
        }
        if matches!(
            trigger,
            TaskTrigger::Manual | TaskTrigger::Deeplink | TaskTrigger::Mcp | TaskTrigger::Retry
        ) {
            self.paused.store(false, Ordering::Release);
        }
        for existing in tasks.iter().filter(|task| {
            matches!(task.state, TaskState::Queued | TaskState::Running) && task.op == op
        }) {
            if self.task_digest(existing)? == digest {
                let task = existing.clone();
                drop(tasks);
                self.wake.notify_one();
                self.prefetch_wake.notify_one();
                return Ok(task);
            }
        }
        let now = chrono::Utc::now().timestamp_millis();
        let id = uuid::Uuid::now_v7().to_string();
        let task = Task {
            target_name: if op == TaskOp::Clean {
                Some("cleanup".into())
            } else {
                planned
                    .as_ref()
                    .filter(|_| target.as_ref().is_some_and(|t| t.kind == TaskKind::App))
                    .map(|(_, a)| a.name.clone())
            },
            outcome: None,
            id: id.clone(),
            op,
            target,
            options,
            trigger,
            state: TaskState::Queued,
            phase: None,
            download: TaskDownload::default(),
            percent: None,
            bytes_done: None,
            bytes_total: None,
            speed_bps: None,
            step_index: Some(0),
            step_count: match op {
                TaskOp::Uninstall | TaskOp::RemoveLeftovers | TaskOp::Clean => Some(4),
                TaskOp::Install | TaskOp::Upgrade | TaskOp::Reinstall => Some(4),
                TaskOp::Rollback => Some(2),
                _ => None,
            },
            from_version: None,
            to_version: None,
            error: None,
            exit_code: None,
            log_path: Some(self.logs.join(format!("{id}.log")).to_string_lossy().into()),
            created_at: now,
            started_at: None,
            finished_at: None,
        };
        if let Some(plan) = &resolved {
            plan.validate_task(&task)?;
            // Save before the task: recovery can never find a persisted task without its plan.
            self.database.set_meta(
                &format!("{TASK_INSTALL_PLAN_PREFIX}{id}"),
                &serde_json::to_string(plan)?,
            )?;
        }
        if trigger == TaskTrigger::Retry
            && let Some(parent_id) = self
                .database
                .latest_failed_task_id(op, task.target.as_ref())?
        {
            self.database
                .set_meta(&format!("{TASK_RETRY_PARENT_PREFIX}{id}"), &parent_id)?;
        }
        if let Some((entry, app)) = &planned {
            self.uninstall_engine
                .reserve(&entry.plan.plan_id, &app.app_id)?;
        }
        if let Err(error) = self.database.save_task(&task) {
            if let Some((entry, app)) = &planned {
                self.uninstall_engine
                    .release(&entry.plan.plan_id, &app.app_id);
            }
            // Both relationships are written before the task on purpose; a failed save must not leave them behind.
            for key in [
                format!("{TASK_INSTALL_PLAN_PREFIX}{id}"),
                format!("{TASK_RETRY_PARENT_PREFIX}{id}"),
            ] {
                if let Err(cleanup) = self.database.delete_meta(&key) {
                    tracing::warn!(task_id = %id, key = %key, error = %cleanup, "failed to remove orphaned task metadata");
                }
            }
            return Err(error);
        }
        tasks.push(task.clone());
        drop(tasks);
        (self.sink)(CoreEvent::Task(Box::new(task.clone())));
        self.wake.notify_one();
        self.prefetch_wake.notify_one();
        Ok(task)
    }
    pub fn enqueue_many(
        &self,
        op: TaskOp,
        targets: Vec<TaskTarget>,
        options: TaskOptions,
        trigger: TaskTrigger,
    ) -> Result<Vec<Task>, AppError> {
        if targets.len() > 200 || targets.iter().filter(|t| t.kind == TaskKind::Mas).count() > 100 {
            return Err(AppError::new("E_INVALID_ARG", "too_many_targets"));
        }
        // A rollback names one recorded update; it is never a batch.
        if op == TaskOp::Rollback {
            return Err(AppError::new("E_INVALID_ARG", "rollback_options"));
        }
        let _gate = self.enqueue_gate.lock().map_err(poison)?;
        for target in &targets {
            crate::catalog::links::reject_write(&self.database, target)?;
            if !self.validate_native(op, target, &options)? {
                write_args(op, Some(target), &options)?;
            }
        }
        let group = uuid::Uuid::now_v7().to_string();
        let tasks = targets
            .into_iter()
            .map(|target| self.enqueue_unlocked(op, Some(target), options.clone(), trigger, None))
            .collect::<Result<Vec<_>, _>>()?;
        for task in &tasks {
            if task
                .target
                .as_ref()
                .is_some_and(|t| t.kind == TaskKind::Mas)
            {
                self.database
                    .set_meta(&format!("{MAS_BATCH_PREFIX}{}", task.id), &group)?;
            }
        }
        Ok(tasks)
    }

    pub fn active(&self) -> Result<Vec<Task>, AppError> {
        Ok(self
            .tasks
            .lock()
            .map_err(poison)?
            .iter()
            .filter(|t| matches!(t.state, TaskState::Queued | TaskState::Running))
            .cloned()
            .collect())
    }
    /// Whether work this queue started is still running: an executing task, or a download-ahead worker whose process
    /// has not exited yet. The quit path waits on both so a canceled prefetch cannot outlive the app.
    pub fn work_running(&self) -> bool {
        let running = self
            .tasks
            .lock()
            .map(|tasks| tasks.iter().any(|task| task.state == TaskState::Running))
            .unwrap_or(false);
        running
            || self
                .prefetches
                .lock()
                .map(|prefetches| {
                    prefetches
                        .values()
                        .any(|prefetch| prefetch.gate.try_lock().is_err())
                })
                .unwrap_or(false)
    }
    pub fn cancel(&self, id: &str) -> Result<(), AppError> {
        let mut tasks = self.tasks.lock().map_err(poison)?;
        let queued = tasks
            .iter()
            .find(|t| t.id == id)
            .ok_or_else(|| AppError::new("E_INVALID_ARG", "unknown_task"))?
            .state
            == TaskState::Queued;
        let canceled = if queued {
            let task = tasks
                .iter_mut()
                .find(|t| t.id == id)
                .ok_or_else(|| AppError::new("E_INVALID_ARG", "unknown_task"))?;
            task.state = TaskState::Canceled;
            task.finished_at = Some(chrono::Utc::now().timestamp_millis());
            self.database.save_task(task)?;
            let task = task.clone();
            tasks.retain(|item| item.id != id);
            Some(task)
        } else {
            if let Some(control) = self.controls.lock().map_err(poison)?.get(id) {
                control.cancel.store(true, Ordering::Release);
                control.notify.notify_one();
            }
            None
        };
        drop(tasks);
        if let Some(task) = canceled {
            (self.sink)(CoreEvent::Task(Box::new(task)));
        }
        // A queued task never installs, so its download-ahead stops and whatever it cached goes away. A running
        // task owns its cache until it stops; the prefetch only stops.
        let running_prefetch = self.abort_prefetch(id);
        if queued && !running_prefetch {
            let _ = self.security.discard_install_cache(id);
        }
        Ok(())
    }
    pub async fn wait_terminal(&self, id: &str) -> Result<Task, AppError> {
        loop {
            let task = self
                .tasks
                .lock()
                .map_err(poison)?
                .iter()
                .find(|t| t.id == id)
                .cloned();
            // Terminal tasks live in SQLite, not the active queue. Drop the queue
            // lock before reading the database, preserving the enqueue lock order.
            let task = match task {
                Some(task) => task,
                None => self
                    .database
                    .task(id)?
                    .ok_or_else(|| AppError::new("E_NOT_FOUND", "task_id"))?,
            };
            if !matches!(task.state, TaskState::Queued | TaskState::Running) {
                return Ok(task);
            }
            if self.stopping.load(Ordering::Acquire) {
                return Err(AppError::new("E_INTERRUPTED", "queue_stopped"));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }
    pub fn shutdown(&self) {
        // Share the next/enqueue lock so selected tasks already have cancellation handles and no child starts after quit.
        let _tasks = self.tasks.lock().ok();
        self.stopping.store(true, Ordering::Release);
        if let Ok(controls) = self.controls.lock() {
            for control in controls.values() {
                control.cancel.store(true, Ordering::Release);
                control.notify.notify_one();
            }
        }
        if let Ok(prefetches) = self.prefetches.lock() {
            for prefetch in prefetches.values() {
                prefetch.cancel.store(true, Ordering::Release);
            }
        }
        self.wake.notify_one();
        self.prefetch_wake.notify_one();
        self.security.shutdown();
    }
    pub fn prepare_exit(&self) -> Result<QuitRequested, AppError> {
        let tasks = self.tasks.lock().map_err(poison)?;
        let counts = crate::lifecycle::counts(&tasks);
        if counts.running == 0 && counts.queued == 0 {
            // Atomically reject new enqueues on idle quit so a task cannot start after the count check.
            self.stopping.store(true, Ordering::Release);
            self.wake.notify_one();
        }
        Ok(counts)
    }
    pub fn log(&self, id: &str, tail: Option<u32>) -> Result<String, AppError> {
        if tail.is_some_and(|n| n > 10_000) {
            return Err(AppError::new("E_INVALID_ARG", "log_tail"));
        }
        let task = self
            .database
            .task(id)?
            .ok_or_else(|| AppError::new("E_INVALID_ARG", "unknown_task"))?;
        let content = match task
            .log_path
            .as_ref()
            .map(std::fs::read_to_string)
            .transpose()
        {
            Ok(s) => s.unwrap_or_default(),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
            Err(e) => return Err(e.into()),
        };
        // Older tasks can have no process log. At least show their persisted
        // error; new failures write the full cause in finish() before it is lost.
        let content = if content.trim().is_empty()
            && let Some(error) = task.error
        {
            format!(
                "{}\n{}: {}\n{}",
                content.trim_end(),
                error.code,
                error.message,
                error.detail.unwrap_or_default()
            )
            .trim()
            .to_owned()
        } else {
            content
        };
        Ok(if let Some(tail) = tail {
            content
                .lines()
                .skip(content.lines().count().saturating_sub(tail as usize))
                .collect::<Vec<_>>()
                .join("\n")
        } else {
            content
        })
    }
    fn next(&self) -> Result<Option<Task>, AppError> {
        let _gate = self.enqueue_gate.lock().map_err(poison)?;
        if self.paused.load(Ordering::Acquire) {
            return Ok(None);
        }
        let mut tasks = self.tasks.lock().map_err(poison)?;
        if self.is_stopping() {
            return Ok(None);
        }
        let selected = tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.state == TaskState::Queued)
            .min_by_key(|(_, t)| {
                (
                    if matches!(t.trigger, TaskTrigger::Schedule | TaskTrigger::Bundle) {
                        1
                    } else {
                        0
                    },
                    t.created_at,
                    t.id.clone(),
                )
            })
            .map(|(index, _)| index);
        let Some(index) = selected else {
            return Ok(None);
        };
        let task = &mut tasks[index];
        if let Some(target) = &task.target {
            let cached = self
                .database
                .meta("installed_cache")?
                .and_then(|s| serde_json::from_str::<Vec<InstalledItem>>(&s).ok())
                .unwrap_or_default();
            let installed = cached
                .iter()
                .find(|i| i.kind == target.kind && i.matches_token(&target.token));
            task.from_version = installed.map(|i| {
                i.actual_version
                    .clone()
                    .unwrap_or_else(|| i.installed_version.clone())
            });
            task.to_version = if matches!(task.op, TaskOp::Pin | TaskOp::Unpin) {
                task.from_version.clone()
            } else if matches!(
                task.op,
                TaskOp::Uninstall | TaskOp::RemoveLeftovers | TaskOp::Clean
            ) {
                None
            } else {
                match target.kind {
                    TaskKind::Cask | TaskKind::Formula => crate::catalog::get(
                        &self.database,
                        target.kind.brew_kind()?,
                        &target.token,
                    )?
                    .map(|i| i.version),
                    _ => None,
                }
            };
        }
        task.state = TaskState::Running;
        task.phase = Some(TaskPhase::Preparing);
        // A download-ahead belongs to the queued state; the task's own progress starts clean when it runs.
        task.download = TaskDownload::Pending;
        task.percent = None;
        task.bytes_done = None;
        task.bytes_total = None;
        task.speed_bps = None;
        task.started_at = Some(chrono::Utc::now().timestamp_millis());
        self.controls.lock().map_err(poison)?.insert(
            task.id.clone(),
            Control {
                cancel: Arc::new(AtomicBool::new(false)),
                notify: Arc::new(Notify::new()),
            },
        );
        self.database.save_task(task)?;
        (self.sink)(CoreEvent::Task(Box::new(task.clone())));
        self.prefetch_wake.notify_one();
        Ok(Some(task.clone()))
    }
    fn progress(
        &self,
        id: &str,
        lines: &[String],
        progress: &Progress,
        emit: bool,
    ) -> Result<(), AppError> {
        if !lines.is_empty() {
            (self.sink)(CoreEvent::Log(TaskLogEvent {
                id: id.into(),
                lines: lines.to_vec(),
            }));
        }
        let mut tasks = self.tasks.lock().map_err(poison)?;
        if let Some(task) = tasks.iter_mut().find(|t| t.id == id) {
            if let Some(phase) = progress.phase {
                task.phase = Some(phase);
            }
            task.percent = progress.percent;
            task.step_index = progress.step_index.or(task.step_index);
            task.bytes_done = progress.bytes;
            task.bytes_total = progress.total;
            task.speed_bps = progress.speed;
            if progress.from.is_some() {
                task.from_version = progress.from.clone();
            }
            if progress.to.is_some() {
                task.to_version = progress.to.clone();
            }
            if emit {
                (self.sink)(CoreEvent::Task(Box::new(task.clone())));
            }
        }
        Ok(())
    }
    /// What the password dialog calls a package: the catalog's name for it, else its token. Only decoration, so a
    /// failed lookup never fails the task.
    async fn dialog_name(&self, target: Option<&TaskTarget>, locale: Locale) -> Option<String> {
        let target = target?;
        let kind = target.kind.brew_kind().ok()?;
        let database = self.database.clone();
        let token = target.token.clone();
        let item = crate::blocking({
            let token = token.clone();
            move || crate::catalog::get(&database, kind, &token)
        })
        .await
        .ok()?;
        Some(crate::library::display_name(item.as_ref(), &token, locale))
    }
    /// The brew execution a task would run, with the same arguments and environment its install uses. The
    /// download-ahead prefetches through this so a queued cask upgrade downloads into the cache its install reuses.
    async fn brew_request(
        &self,
        task: &Task,
        settings: &Settings,
        cancel: &Arc<AtomicBool>,
    ) -> Result<Execution, AppError> {
        let brew = locate::locate(settings).await?;
        let cache = locate::read(&brew, settings, crate::brew::args::ReadOp::Cache, None)
            .await
            .ok()
            .map(PathBuf::from);
        let args = if let Some(plan) = self.install_plan(task)? {
            // Execute exactly the immutable snapshot that was reviewed, including aliases and options.
            plan.args().to_vec()
        } else {
            if task.op == TaskOp::Install
                && matches!(task.trigger, TaskTrigger::Deeplink | TaskTrigger::Mcp)
            {
                return Err(AppError::new(
                    "E_CONFIRMATION_MISMATCH",
                    "install_plan_missing",
                ));
            }
            // Legacy UI tasks may lack snapshots. Upgrades/reinstalls retain the installed source and reject conflicts.
            let catalog_cask = match &task.target {
                Some(target) if target.kind == Kind::Cask => {
                    let database = self.database.clone();
                    let token = target.token.clone();
                    crate::blocking(move || crate::catalog::get(&database, Kind::Cask, &token))
                        .await?
                }
                _ => None,
            };
            let catalog_tap = catalog_cask.as_ref().map(|i| i.tap.clone());
            let command_target = task
                .target
                .as_ref()
                .map(|target| crate::brew::args::catalog_target(target, catalog_cask.as_ref()))
                .transpose()?;
            let mut tap = catalog_tap.clone().flatten();
            if matches!(task.op, TaskOp::Upgrade | TaskOp::Reinstall)
                && let Some(target) = &command_target
                && target.kind == Kind::Cask
            {
                let json =
                    locate::read(&brew, settings, crate::brew::args::ReadOp::Installed, None)
                        .await?;
                let installed: crate::brew::json::Info = serde_json::from_str(&json)?;
                tap = verify_installed_cask_tap(
                    &installed,
                    &target.token,
                    catalog_tap.as_ref().map(|tap| tap.as_deref()),
                )?;
            }
            write_args_in_tap(
                task.op,
                command_target.as_ref(),
                &task.options,
                tap.as_deref(),
            )?
        };
        self.execution_request(
            task,
            settings,
            PathBuf::from(brew.path),
            args,
            brew.prefix,
            cache,
            cancel,
        )
        .await
    }
    /// The parts of a brew execution every operation shares: environment, logging, cancellation and download size.
    #[allow(clippy::too_many_arguments)]
    async fn execution_request(
        &self,
        task: &Task,
        settings: &Settings,
        executable: PathBuf,
        args: Vec<String>,
        prefix: String,
        cache: Option<PathBuf>,
        cancel: &Arc<AtomicBool>,
    ) -> Result<Execution, AppError> {
        if cancel.load(Ordering::Acquire) {
            return Err(AppError::new("E_INTERRUPTED", "task_canceled"));
        }
        let mut env = construct(settings, &prefix, &self.askpass);
        // sudo may ask for the password mid-task; the dialog should say what this task is doing.
        if let Some(reason) = password_reason(task.op) {
            let name = self
                .dialog_name(task.target.as_ref(), settings.locale)
                .await;
            explain(
                &mut env,
                settings.locale,
                Ask {
                    reason,
                    name: name.as_deref(),
                },
            );
        }
        env.extend(self.extra_env.lock().map_err(poison)?.clone());
        #[cfg(debug_assertions)]
        if std::env::var_os("OPENNAVO_BREW_PATH").is_some() {
            for key in [
                "FAKE_BREW_SCENARIO",
                "FAKE_BREW_PREFIX",
                "FAKE_BREW_CACHE",
                "FAKE_BREW_JSON",
            ] {
                if let Ok(value) = std::env::var(key) {
                    env.insert(key.into(), value);
                }
            }
        }
        Ok(Execution {
            executable,
            args,
            env,
            log_path: PathBuf::from(
                task.log_path
                    .as_ref()
                    .ok_or_else(|| AppError::new("E_UNKNOWN", "missing_task_log"))?,
            ),
            op: task.op,
            cancel: cancel.clone(),
            grace: Duration::from_secs(5),
            // Homebrew's shared cache can only be sampled for bytes when this execution is the only download
            // writing to it; otherwise another task's `.incomplete` files would be reported as this task's. A
            // pre-install scan replaces this with the task's private cache, where every byte is attributable.
            cache_dir: if self.shared_cache_attributable() {
                cache
            } else {
                None
            },
            // Every brew process may write Homebrew's shared cache, so all of them count; the security step clears
            // this when it switches the execution to a task-private cache (where the bytes are always this task's).
            shared_cache: (task.op != TaskOp::InstallHomebrew).then(|| self.shared_cache.clone()),
            download_total: {
                let database = self.database.clone();
                let target = task.target.clone();
                crate::blocking(move || match target {
                    Some(target) => Ok(crate::catalog::get(
                        &database,
                        target.kind.brew_kind()?,
                        &target.token,
                    )?
                    .and_then(|i| i.download_size)),
                    None => Ok(None),
                })
                .await?
            },
        })
    }
    async fn execute_task(
        self: &Arc<Self>,
        task: &Task,
    ) -> Result<crate::brew::pty::Outcome, AppError> {
        // The catalog may have changed while an otherwise valid task was waiting.
        if let Some(target) = &task.target {
            crate::catalog::links::reject_write(&self.database, target)?;
        }
        let settings = self.settings()?;
        let (cancel, notify) = {
            let controls = self.controls.lock().map_err(poison)?;
            let control = controls
                .get(&task.id)
                .ok_or_else(|| AppError::new("E_UNKNOWN", "missing_task_control"))?;
            (control.cancel.clone(), control.notify.clone())
        };
        if task
            .target
            .as_ref()
            .is_some_and(|t| t.kind == TaskKind::App)
            && task.op == TaskOp::Upgrade
        {
            return self.execute_app_update(task, cancel, notify).await;
        }
        if task.op == TaskOp::Rollback {
            return self.execute_app_rollback(task, cancel, notify).await;
        }
        if task.op == TaskOp::AvDbUpdate {
            let engine = self.security.av.clone();
            return crate::blocking(move || {
                engine.update(&cancel)?;
                Ok(crate::brew::pty::Outcome {
                    code: 0,
                    canceled: false,
                    #[cfg(test)]
                    signal: None,
                    parser: Default::default(),
                })
            })
            .await;
        }
        if task.op == TaskOp::Clean {
            return crate::cleanup::execute::run(self.clone(), task, cancel, notify).await;
        }
        if task.options.plan_id.is_some() {
            return crate::uninstall::execute::run(self.clone(), task, cancel, notify).await;
        }
        let (request, installer) = if task.op == TaskOp::InstallHomebrew {
            let sources = self
                .installer_url
                .lock()
                .map_err(poison)?
                .clone()
                .map(|url| vec![url])
                .unwrap_or_else(|| {
                    crate::installer::source(&settings)
                        .iter()
                        .map(|url| (*url).into())
                        .collect()
                });
            let directory = self.logs.join("installers");
            let artifact = crate::installer::download_candidates(
                &directory,
                &sources,
                cancel.clone(),
                notify.clone(),
                std::path::Path::new(
                    task.log_path
                        .as_deref()
                        .ok_or_else(|| AppError::new("E_UNKNOWN", "missing_task_log"))?,
                ),
                |line| {
                    (self.sink)(CoreEvent::Log(TaskLogEvent {
                        id: task.id.clone(),
                        lines: vec![line],
                    }))
                },
            )
            .await?;
            let args = vec![artifact.path.to_string_lossy().into()];
            let prefix = if std::env::consts::ARCH == "aarch64" {
                "/opt/homebrew"
            } else {
                "/usr/local"
            }
            .to_owned();
            let mut request = self
                .execution_request(
                    task,
                    &settings,
                    PathBuf::from("/bin/bash"),
                    args,
                    prefix,
                    None,
                    &cancel,
                )
                .await?;
            request.env.insert("NONINTERACTIVE".into(), "1".into());
            (request, Some(artifact))
        } else {
            (self.brew_request(task, &settings, &cancel).await?, None)
        };
        // A queued download-ahead may still be fetching this package: let it finish so the install reuses that
        // cache instead of downloading the same artifact again.
        if self.await_prefetch(&task.id, &cancel, &notify).await {
            return Err(AppError::new("E_INTERRUPTED", "task_canceled"));
        }
        self.release_prefetch(&task.id);
        if cancel.load(Ordering::Acquire) {
            return Err(AppError::new("E_INTERRUPTED", "task_canceled"));
        }
        let (request, install_scan) = {
            let security = self.security.clone();
            let queue = self.clone();
            let id = task.id.clone();
            crate::blocking(move || {
                let mut request = request;
                let prepared = security.prepare_install(&id, &mut request, |lines, progress| {
                    let _ = queue.progress(&id, lines, progress, true);
                })?;
                Ok((request, prepared))
            })
            .await?
        };
        let install_scan = install_scan.map(Arc::new);
        let identity = if task.op == TaskOp::Upgrade {
            let target = task
                .target
                .as_ref()
                .ok_or_else(|| AppError::new("E_INVALID_ARG", "target"))?;
            Some(Arc::new(
                crate::running_apps::identity(&self.database, &settings, target).await?,
            ))
        } else {
            None
        };
        let mut reopen = Vec::new();
        let mut attempts = 0;
        loop {
            if let Some(identity) = &identity {
                let paths = crate::running_apps::prepare(
                    identity.clone(),
                    self.app_control.clone(),
                    task.options.quit_running
                        && attempts == 0
                        && !matches!(task.trigger, TaskTrigger::Schedule | TaskTrigger::Bundle),
                    cancel.clone(),
                    notify.clone(),
                    Duration::from_secs(15),
                )
                .await?;
                reopen.extend(paths);
                // Reopened apps do not inherit quit consent; lock retries must recheck too.
                crate::running_apps::prepare(
                    identity.clone(),
                    self.app_control.clone(),
                    false,
                    cancel.clone(),
                    notify.clone(),
                    Duration::ZERO,
                )
                .await?;
            }
            if let Some(prepared) = &install_scan {
                let prepared = prepared.clone();
                let scan_cancel = cancel.clone();
                crate::blocking(move || prepared.revalidate(&scan_cancel)).await?;
            }
            let queue = self.clone();
            let id = task.id.clone();
            let mut last_emit = Instant::now();
            let request = request.clone();
            let scan_observer = install_scan.clone();
            let result = tokio::task::spawn_blocking(move || {
                let outcome = execute(request, |lines, progress| {
                    let emit = last_emit.elapsed() >= Duration::from_millis(200);
                    if emit {
                        last_emit = Instant::now();
                    }
                    let _ = queue.progress(&id, lines, progress, emit);
                    if scan_observer.is_some() {
                        let extra = crate::security::preinstall::Prepared::download_logs(lines);
                        if !extra.is_empty() {
                            let _ = queue.append_log(&id, &extra);
                            let _ = queue.progress(&id, &extra, progress, true);
                        }
                    }
                });
                // Also record files from hooks which do not print Homebrew's
                // usual download headings. Observation never changes outcome.
                if let Some(prepared) = &scan_observer {
                    let extra = prepared.additional_file_logs();
                    let _ = queue.append_log(&id, &extra);
                    let _ = queue.progress(
                        &id,
                        &extra,
                        &crate::brew::pty::Progress {
                            phase: None,
                            percent: None,
                            step_index: None,
                            from: None,
                            to: None,
                            bytes: None,
                            total: None,
                            speed: None,
                        },
                        true,
                    );
                }
                outcome
            })
            .await
            .map_err(|e| {
                AppError::new("E_UNKNOWN", "executor_panicked").with_detail(e.to_string())
            })??;
            if result
                .parser
                .error
                .as_ref()
                .is_some_and(|e| e.code == "E_LOCKED")
                && attempts < 3
                && !cancel.load(Ordering::Acquire)
            {
                attempts += 1;
                tokio::select! {_=tokio::time::sleep(self.retry_delay)=>{},_=notify.notified()=>{}}
                if cancel.load(Ordering::Acquire) {
                    return Ok(crate::brew::pty::Outcome {
                        canceled: true,
                        ..result
                    });
                }
            } else {
                drop(installer);
                if result.code == 0
                    && !result.canceled
                    && !cancel.load(Ordering::Acquire)
                    && task.options.reopen
                {
                    for path in &reopen {
                        let native = self.app_control.clone();
                        let path = path.clone();
                        if crate::blocking(move || native.reopen(&path)).await.is_err() {
                            log::warn!("Update succeeded, but reopening the app failed");
                        }
                    }
                }
                return Ok(result);
            }
        }
    }
    fn append_log(&self, id: &str, lines: &[String]) -> Result<(), AppError> {
        if lines.is_empty() {
            return Ok(());
        }
        use std::io::Write;
        std::fs::create_dir_all(&self.logs)?;
        let path = self.logs.join(format!("{id}.log"));
        let mut options = std::fs::OpenOptions::new();
        options.append(true).create(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut file = options.open(path)?;
        for line in lines {
            writeln!(file, "{line}")?;
        }
        Ok(())
    }
    pub(crate) fn uninstall_progress(
        &self,
        id: &str,
        phase: TaskPhase,
        step: u8,
        percent: f32,
        line: Option<String>,
    ) -> Result<(), AppError> {
        let lines: Vec<_> = line.into_iter().collect();
        self.append_log(id, &lines)?;
        self.progress(
            id,
            &lines,
            &Progress {
                phase: Some(phase),
                percent: Some(percent),
                step_index: Some(step),
                from: None,
                to: None,
                bytes: None,
                total: None,
                speed: None,
            },
            true,
        )
    }
    /// Cleanup progress with the bytes freed so far out of the selected size; `lines` are logged and announced once.
    pub(crate) fn cleanup_progress(
        &self,
        id: &str,
        phase: TaskPhase,
        percent: f32,
        (freed, selected): (u64, u64),
        lines: Vec<String>,
    ) -> Result<(), AppError> {
        self.append_log(id, &lines)?;
        self.progress(
            id,
            &lines,
            &Progress {
                phase: Some(phase),
                percent: Some(percent),
                step_index: Some(if phase == TaskPhase::Finishing { 3 } else { 2 }),
                from: None,
                to: None,
                bytes: Some(freed),
                total: Some(selected),
                speed: None,
            },
            true,
        )
    }
    /// Persists the outcome so far without an event of its own; the next progress event carries it.
    pub(crate) fn store_uninstall_outcome(
        &self,
        id: &str,
        outcome: &UninstallOutcome,
    ) -> Result<(), AppError> {
        let mut tasks = self.tasks.lock().map_err(poison)?;
        let task = tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| AppError::new("E_UNKNOWN", "missing_task"))?;
        task.outcome = Some(outcome.clone());
        self.database.save_task(task)
    }
    pub(crate) fn set_uninstall_outcome(
        &self,
        id: &str,
        outcome: UninstallOutcome,
    ) -> Result<(), AppError> {
        let mut tasks = self.tasks.lock().map_err(poison)?;
        let task = tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| AppError::new("E_UNKNOWN", "missing_task"))?;
        task.outcome = Some(outcome);
        self.database.save_task(task)?;
        (self.sink)(CoreEvent::Task(Box::new(task.clone())));
        Ok(())
    }
    fn finish(
        &self,
        id: &str,
        result: Result<crate::brew::pty::Outcome, AppError>,
    ) -> Result<Task, AppError> {
        let mut tasks = self.tasks.lock().map_err(poison)?;
        let task = tasks
            .iter_mut()
            .find(|t| t.id == id)
            .ok_or_else(|| AppError::new("E_UNKNOWN", "missing_task"))?;
        let needs_error_log = result.is_err();
        match result {
            Ok(result) => {
                task.exit_code = Some(result.code);
                task.state = if result.canceled {
                    TaskState::Canceled
                } else if result.code == 0 {
                    TaskState::Succeeded
                } else {
                    TaskState::Failed
                };
                if task.state == TaskState::Failed {
                    task.error = Some(result.parser.error.unwrap_or_else(|| {
                        AppError::new("E_UNKNOWN", "brew_exit").with_detail(result.code.to_string())
                    }));
                }
                if task.state == TaskState::Succeeded {
                    task.percent = Some(100.0);
                    task.phase = Some(TaskPhase::Finishing);
                    task.step_index = task.step_count.map(|n| n - 1);
                }
                task.from_version = result.parser.from_version.or(task.from_version.take());
                task.to_version = result.parser.to_version.or(task.to_version.take());
            }
            Err(error) => {
                let canceled = self
                    .controls
                    .lock()
                    .map_err(poison)?
                    .get(id)
                    .is_some_and(|control| control.cancel.load(Ordering::Acquire));
                task.state = if canceled || crate::running_apps::deferred(&error) {
                    TaskState::Canceled
                } else {
                    TaskState::Failed
                };
                if !canceled {
                    task.error = Some(error);
                }
            }
        }
        // Process outcomes already have a log. Direct failures need their cause
        // written here: task history only stores the code/message, not detail.
        if needs_error_log && let Some(error) = &task.error {
            let mut lines = vec![format!("{}: {}", error.code, error.message)];
            if let Some(detail) = &error.detail {
                lines.push(detail.clone());
            }
            if let Err(failure) = self.append_log(id, &lines) {
                log::warn!("Task failure log could not be saved: {}", failure.code);
            }
        }
        task.finished_at = Some(chrono::Utc::now().timestamp_millis());
        self.database.save_task(task)?;
        self.controls.lock().map_err(poison)?.remove(id);
        let task = task.clone();
        tasks.retain(|item| item.id != id);
        drop(tasks);
        // The prefetch gate made sure any download-ahead ended before this task ran; forget it and remove a cache
        // the install itself did not consume (it failed before scanning, or it never had one).
        self.abort_prefetch(id);
        let _ = self.security.discard_install_cache(id);
        (self.sink)(CoreEvent::Task(Box::new(task.clone())));
        Ok(task)
    }
    async fn run(self: Arc<Self>) {
        while !self.stopping.load(Ordering::Acquire) {
            let notified = self.wake.notified();
            let queue = self.clone();
            let task = match crate::blocking(move || queue.next()).await {
                Ok(Some(task)) => task,
                Ok(None) => {
                    notified.await;
                    continue;
                }
                Err(error) => {
                    log::error!("Task queue stopped: {}", error.code);
                    break;
                }
            };
            if task
                .target
                .as_ref()
                .is_some_and(|t| t.kind == TaskKind::Mas)
            {
                let batch = match self.mas_batch(&task) {
                    Ok(batch) => batch,
                    Err(error) => {
                        let _ = self.finish(&task.id, Err(error));
                        continue;
                    }
                };
                let outcomes = self.execute_mas_batch(&batch).await;
                for (task, outcome) in batch.into_iter().zip(outcomes) {
                    if let Ok(task) = self.finish(&task.id, outcome) {
                        let completion = self.completion.lock().ok().and_then(|hook| hook.clone());
                        if let Some(completion) = completion {
                            completion(task).await;
                        }
                    }
                }
                continue;
            }
            let gate = if task.op == TaskOp::Update {
                Some(self.read_gate.clone().write_owned().await)
            } else {
                None
            };
            let result = self.execute_task(&task).await;
            drop(gate);
            let queue = self.clone();
            let id = task.id.clone();
            if let Ok(task) = crate::blocking(move || queue.finish(&id, result)).await {
                let completion = self.completion.lock().ok().and_then(|hook| hook.clone());
                if !self.is_stopping()
                    && let Some(completion) = completion
                {
                    completion(task.clone()).await;
                }
                if task.op == TaskOp::Cleanup && task.state == TaskState::Succeeded {
                    let database = self.database.clone();
                    let _ = tokio::task::spawn_blocking(move || {
                        database.prune(chrono::Utc::now().timestamp_millis())
                    })
                    .await;
                }
            }
        }
    }
}
fn poison<T>(_: std::sync::PoisonError<T>) -> AppError {
    AppError::new("E_UNKNOWN", "queue_poisoned")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;
    fn fixture(
        scenario: &str,
    ) -> (
        tempfile::TempDir,
        Arc<TaskQueue>,
        Arc<Mutex<Vec<CoreEvent>>>,
    ) {
        let directory = tempfile::tempdir().expect("directory");
        let database = Database::open(&directory.path().join("test.db")).expect("database");
        let wrapper = directory.path().join("brew");
        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-brew/brew");
        std::fs::write(&wrapper, format!(r#"#!/usr/bin/python3 -I
import json, os, sys
if sys.argv[1:] == ['info', '--json=v2', '--installed']:
    print(json.dumps({{'casks': [{{'token': token, 'tap': 'homebrew/cask', 'version': '1', 'installed': '1'}} for token in ['calibre', 'target', 'other']]}}))
else:
    os.execv({fake:?}, [{fake:?}] + sys.argv[1:])
"#)).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
        let settings = Settings {
            brew_path: Some(wrapper.to_string_lossy().into()),
            ..Default::default()
        };
        let events = Arc::new(Mutex::new(Vec::new()));
        let output = events.clone();
        let mut queue = TaskQueue::new(
            database,
            Arc::new(RwLock::new(settings)),
            directory.path().join("logs"),
            directory.path().join("askpass"),
            Arc::new(move |event| output.lock().expect("events").push(event)),
        )
        .expect("queue");
        crate::running_apps::tests::cache_apps(&queue.database, &["calibre"]);
        Arc::get_mut(&mut queue).expect("unique queue").app_control =
            Arc::new(crate::running_apps::tests::FakeApps::default());
        Arc::get_mut(&mut queue).expect("unique queue").retry_delay = Duration::from_millis(20);
        queue
            .extra_env
            .lock()
            .expect("environment")
            .insert("FAKE_BREW_SCENARIO".into(), scenario.into());
        (directory, queue, events)
    }
    fn target(token: &str) -> TaskTarget {
        TaskTarget {
            kind: Kind::Cask.into(),
            token: token.into(),
        }
    }

    #[test]
    fn resolved_install_dedup_binds_tap_arguments_and_all_options() {
        let (_directory, queue, _) = fixture("install_ok");
        let mut item = catalog_alias(&queue, "reviewed-app", "owner/original", "original");
        let original = ResolvedInstallPlan::resolve(
            &queue.database,
            target("reviewed-app"),
            Default::default(),
        )
        .unwrap();
        let first = queue
            .enqueue_resolved_install(original.clone(), TaskTrigger::Deeplink)
            .unwrap();
        assert_eq!(
            queue
                .enqueue_resolved_install(original.clone(), TaskTrigger::Deeplink)
                .unwrap()
                .id,
            first.id
        );

        item.tap = Some("owner/changed".into());
        queue
            .database
            .with(|c| crate::catalog::upsert(c, &item))
            .unwrap();
        let changed_tap = ResolvedInstallPlan::resolve(
            &queue.database,
            target("reviewed-app"),
            Default::default(),
        )
        .unwrap();
        let second = queue
            .enqueue_resolved_install(changed_tap.clone(), TaskTrigger::Deeplink)
            .unwrap();
        assert_ne!(first.id, second.id);
        assert_ne!(original.digest(), changed_tap.digest());

        item.brew_token = Some("different-argument".into());
        queue
            .database
            .with(|c| crate::catalog::upsert(c, &item))
            .unwrap();
        let changed_args = queue
            .enqueue(
                TaskOp::Install,
                Some(target("reviewed-app")),
                Default::default(),
                TaskTrigger::Manual,
            )
            .unwrap();
        assert_ne!(changed_args.id, second.id);
        let changed_options = queue
            .enqueue(
                TaskOp::Install,
                Some(target("reviewed-app")),
                TaskOptions {
                    adopt: true,
                    ..Default::default()
                },
                TaskTrigger::Manual,
            )
            .unwrap();
        assert_ne!(changed_args.id, changed_options.id);
        // Even options without a brew flag must be part of the resolved plan's dedup key.
        let other_options = queue
            .enqueue(
                TaskOp::Install,
                Some(target("reviewed-app")),
                TaskOptions {
                    source: Some(UpdateSource::Mas),
                    ..Default::default()
                },
                TaskTrigger::Manual,
            )
            .unwrap();
        assert_ne!(changed_args.id, other_options.id);
        assert_eq!(queue.active().unwrap().len(), 5);
    }

    fn catalog_alias(queue: &TaskQueue, token: &str, tap: &str, brew_token: &str) -> CatalogItem {
        let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../apps/server/testdata/desktop/v2/catalog.json.gz");
        let file = std::fs::File::open(fixture_path).unwrap();
        let json: serde_json::Value =
            serde_json::from_reader(flate2::read::GzDecoder::new(file)).unwrap();
        let mut json = json["items"][0].clone();
        json["kind"] = "cask".into();
        json["token"] = token.into();
        json["brewToken"] = brew_token.into();
        json["tap"] = tap.into();
        let item: CatalogItem = serde_json::from_value(json).unwrap();
        queue
            .database
            .with(|c| crate::catalog::upsert(c, &item))
            .unwrap();
        item
    }

    async fn assert_confirmed_install_snapshot(batch: bool) {
        let (directory, queue, _) = fixture("install_ok");
        let wrapper = directory.path().join("brew");
        let argv_path = directory.path().join("executed-args.jsonl");
        let source = std::fs::read_to_string(&wrapper).unwrap();
        let capture = format!(
            "    if sys.argv[1] == 'install':\n        with open({argv_path:?}, 'a') as output: output.write(json.dumps(sys.argv[1:]) + '\\n')\n    os.execv"
        );
        std::fs::write(&wrapper, source.replace("    os.execv", &capture)).unwrap();
        let mut item = catalog_alias(&queue, "reviewed-app", "owner/confirmed", "confirmed-token");
        let options = TaskOptions {
            adopt: true,
            ..Default::default()
        };
        // This is the snapshot handed to native confirmation. Change the catalog on both sides of enqueue.
        let plan =
            ResolvedInstallPlan::resolve(&queue.database, target("reviewed-app"), options).unwrap();
        let expected = plan.args().to_vec();
        let digest = plan.digest();
        item.tap = Some("owner/before-enqueue".into());
        item.brew_token = Some("before-enqueue".into());
        queue
            .database
            .with(|c| crate::catalog::upsert(c, &item))
            .unwrap();
        let tasks = if batch {
            let other = ResolvedInstallPlan::resolve(
                &queue.database,
                target("other-app"),
                Default::default(),
            )
            .unwrap();
            queue
                .enqueue_resolved_installs(vec![plan, other], TaskTrigger::Deeplink)
                .unwrap()
        } else {
            vec![
                queue
                    .enqueue_resolved_install(plan, TaskTrigger::Deeplink)
                    .unwrap(),
            ]
        };
        assert_eq!(queue.task_digest(&tasks[0]).unwrap(), digest);
        item.tap = Some("owner/before-execution".into());
        item.brew_token = Some("before-execution".into());
        queue
            .database
            .with(|c| crate::catalog::upsert(c, &item))
            .unwrap();
        // A recovered collection must retain its reviewed plan too.
        let queue = if batch {
            let recovered = TaskQueue::new(
                queue.database.clone(),
                queue.settings.clone(),
                queue.logs.clone(),
                queue.askpass.clone(),
                Arc::new(|_| {}),
            )
            .unwrap();
            *recovered.extra_env.lock().unwrap() = queue.extra_env.lock().unwrap().clone();
            let restored_plan = recovered.install_plan(&tasks[0]).unwrap().unwrap();
            assert_eq!(
                recovered
                    .enqueue_resolved_install(restored_plan, TaskTrigger::Deeplink)
                    .unwrap()
                    .id,
                tasks[0].id,
            );
            recovered
        } else {
            queue
        };
        queue.start();
        for task in &tasks {
            let ended = terminal(&queue, &task.id).await;
            assert_eq!(ended.state, TaskState::Succeeded, "{:?}", ended.error);
        }
        queue.shutdown();
        let executed: Vec<Vec<String>> = std::fs::read_to_string(argv_path)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(
            executed[0], expected,
            "only the reviewed tap, token and arguments may run"
        );
    }

    #[tokio::test]
    async fn confirmed_install_runs_the_reviewed_tap_and_arguments() {
        assert_confirmed_install_snapshot(false).await;
    }

    #[tokio::test]
    async fn confirmed_collection_runs_reviewed_plans_after_catalog_change_and_recovery() {
        assert_confirmed_install_snapshot(true).await;
    }

    #[tokio::test]
    async fn confirmed_install_refuses_a_missing_or_modified_execution_plan() {
        for modified in [false, true] {
            let (_directory, queue, _) = fixture("install_ok");
            let plan = ResolvedInstallPlan::resolve(
                &queue.database,
                target("calibre"),
                Default::default(),
            )
            .unwrap();
            let task = queue
                .enqueue_resolved_install(plan, TaskTrigger::Deeplink)
                .unwrap();
            let key = format!("{TASK_INSTALL_PLAN_PREFIX}{}", task.id);
            if modified {
                let mut json: serde_json::Value =
                    serde_json::from_str(&queue.database.meta(&key).unwrap().unwrap()).unwrap();
                json["args"] = serde_json::json!(["install", "--cask", "unreviewed"]);
                queue.database.set_meta(&key, &json.to_string()).unwrap();
            } else {
                queue
                    .database
                    .with(|c| {
                        c.execute("DELETE FROM meta WHERE key=?1", [&key])?;
                        Ok(())
                    })
                    .unwrap();
            }
            queue.start();
            let ended = terminal(&queue, &task.id).await;
            assert_eq!(ended.state, TaskState::Failed);
            assert_eq!(ended.error.unwrap().code, "E_CONFIRMATION_MISMATCH");
            assert_eq!(ended.exit_code, None);
            queue.shutdown();
        }
    }

    #[test]
    fn active_task_dedup_includes_operation_type() {
        let (_directory, queue, _events) = fixture("install_ok");
        let target = target("same-target");
        let install = queue
            .enqueue(
                TaskOp::Install,
                Some(target.clone()),
                TaskOptions::default(),
                TaskTrigger::Manual,
            )
            .expect("install");
        let upgrade = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(target.clone()),
                TaskOptions::default(),
                TaskTrigger::Manual,
            )
            .expect("upgrade is a distinct operation");
        assert_ne!(install.id, upgrade.id);
        assert_eq!(
            queue
                .enqueue(
                    TaskOp::Install,
                    Some(target),
                    TaskOptions::default(),
                    TaskTrigger::Manual,
                )
                .expect("same operation deduplicates")
                .id,
            install.id
        );
    }

    #[test]
    fn unsigned_consent_is_rejected_outside_manual_app_upgrades_before_persistence() {
        let (_directory, queue, events) = fixture("install_ok");
        for (op, kind, trigger) in [
            (TaskOp::Upgrade, TaskKind::App, TaskTrigger::Schedule),
            (TaskOp::Upgrade, TaskKind::App, TaskTrigger::Bundle),
            (TaskOp::Install, TaskKind::App, TaskTrigger::Manual),
            (TaskOp::Upgrade, TaskKind::Cask, TaskTrigger::Manual),
        ] {
            for options in [
                TaskOptions {
                    unsigned_update: Some("release-consent".into()),
                    ..Default::default()
                },
                TaskOptions {
                    verification: Some(crate::updater::UpdateConsent {
                        key: "a".repeat(64),
                        warnings: vec![crate::updater::UpdateWarning::NonNewer],
                    }),
                    ..Default::default()
                },
            ] {
                let error = queue
                    .enqueue(
                        op,
                        Some(TaskTarget {
                            kind,
                            token: "fixture".into(),
                        }),
                        options,
                        trigger,
                    )
                    .unwrap_err();
                assert_eq!(error.message, "unsigned_confirmation_scope");
            }
        }
        assert!(queue.active().unwrap().is_empty());
        assert!(events.lock().unwrap().is_empty());
    }

    #[test]
    fn links_are_rejected_before_queue_persistence_deduplication_or_plan_validation() {
        let (_directory, queue, events) = fixture("install_ok");
        let item = crate::catalog::links::tests::item();
        crate::catalog::links::apply(
            &queue.database,
            &crate::catalog::links::LinkCatalog {
                etag: "\"queue\"".into(),
                items: vec![item.clone()],
            },
            None,
            1,
        )
        .unwrap();
        for kind in [TaskKind::Link, TaskKind::Cask] {
            for op in [
                TaskOp::Install,
                TaskOp::Upgrade,
                TaskOp::Reinstall,
                TaskOp::Uninstall,
            ] {
                for options in [
                    TaskOptions::default(),
                    TaskOptions {
                        plan_id: Some("invalid-plan".into()),
                        ..Default::default()
                    },
                ] {
                    let error = queue
                        .enqueue(
                            op,
                            Some(TaskTarget {
                                kind,
                                token: item.token.clone(),
                            }),
                            options,
                            TaskTrigger::Manual,
                        )
                        .unwrap_err();
                    assert_eq!(error.code, "E_NOT_INSTALLABLE");
                    assert!(queue.database.tasks().unwrap().is_empty());
                    assert!(queue.tasks.lock().unwrap().is_empty());
                }
            }
        }
        assert!(events.lock().unwrap().is_empty());
        // Even malformed tokens and a stopping queue must hit the link guard first.
        queue.stopping.store(true, Ordering::Release);
        assert_eq!(
            queue
                .enqueue(
                    TaskOp::Install,
                    Some(TaskTarget {
                        kind: TaskKind::Link,
                        token: "../invalid".into()
                    }),
                    TaskOptions::default(),
                    TaskTrigger::Manual
                )
                .unwrap_err()
                .code,
            "E_NOT_INSTALLABLE"
        );
        assert!(queue.database.tasks().unwrap().is_empty());
    }
    async fn terminal(queue: &TaskQueue, id: &str) -> Task {
        // Generous bound: retrying scenarios on loaded CI runners can exceed 5 s (#101).
        tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                let task = queue
                    .database
                    .tasks()
                    .expect("task")
                    .into_iter()
                    .find(|t| t.id == id)
                    .expect("exists");
                if !matches!(task.state, TaskState::Queued | TaskState::Running) {
                    return task;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("terminal state timeout")
    }
    #[tokio::test]
    async fn mas_batch_uses_one_admin_prompt_and_preserves_typed_errors() {
        use crate::updater::admin;
        struct FakeAdmin {
            calls: Mutex<Vec<Vec<String>>>,
            cancel: bool,
        }
        impl admin::Actions for FakeAdmin {
            fn run(&self, requests: &[admin::Request]) -> Result<Vec<admin::ResultItem>, AppError> {
                self.calls
                    .lock()
                    .unwrap()
                    .push(requests.iter().map(|r| r.id.clone()).collect());
                if self.cancel {
                    return Err(AppError::new("E_ADMIN_CANCELED", "fixture_cancel"));
                }
                Ok(requests
                    .iter()
                    .map(|r| {
                        let admin::Action::MasInstallPkg { request } = &r.action else {
                            panic!("wrong action")
                        };
                        request.validate(unsafe { nix::libc::getuid() }).unwrap();
                        assert!(
                            request
                                .pkg
                                .starts_with(std::env::temp_dir().canonicalize().unwrap())
                        );
                        admin::ResultItem {
                            id: r.id.clone(),
                            error: None,
                            backup: None,
                        }
                    })
                    .collect())
            }
        }
        for (scenario, admin_cancel, expected) in [
            ("success", false, None),
            ("201", false, None),
            ("201_then_error", false, None),
            ("201", true, Some("E_ADMIN_CANCELED")),
            ("error:E_MAS_NOT_OWNED", false, Some("E_MAS_NOT_OWNED")),
        ] {
            let (_directory, mut queue, events) = fixture("install_ok");
            let (_server, service) = crate::appstore::tests::queue_service(
                queue.database.clone(),
                queue.settings.clone(),
            )
            .await;
            Arc::get_mut(&mut queue).unwrap().appstore = service;
            let admin = Arc::new(FakeAdmin {
                calls: Mutex::new(vec![]),
                cancel: admin_cancel,
            });
            *queue.native_runtime.lock().unwrap() = native::Runtime {
                store: Some(crate::appstore::install::Runner {
                    executable: Path::new(env!("CARGO_MANIFEST_DIR"))
                        .join("tests/fake-store/store"),
                    environment: [
                        ("OPENNAVO_FAKE_STORE_SCENARIO".into(), scenario.into()),
                        ("OPENNAVO_FAKE_STORE_FIXTURES".into(), "1".into()),
                    ]
                    .into(),
                }),
                admin: Some(admin.clone()),
                ..Default::default()
            };
            let tasks = queue
                .enqueue_many(
                    TaskOp::Install,
                    [42, 43]
                        .map(|id| TaskTarget {
                            kind: TaskKind::Mas,
                            token: id.to_string(),
                        })
                        .into(),
                    TaskOptions::default(),
                    TaskTrigger::Manual,
                )
                .unwrap();
            queue.start();
            for (index, task) in tasks.iter().enumerate() {
                let expected = if scenario == "201_then_error" && index == 1 {
                    Some("E_MAS_NOT_OWNED")
                } else {
                    expected
                };
                let result = terminal(&queue, &task.id).await;
                assert_eq!(
                    result.error.as_ref().map(|e| e.code.as_str()),
                    expected,
                    "{scenario}: {result:?}"
                );
                assert_eq!(
                    result.state,
                    if expected.is_some() {
                        TaskState::Failed
                    } else {
                        TaskState::Succeeded
                    }
                );
            }
            let calls = admin.calls.lock().unwrap();
            assert_eq!(
                calls.len(),
                usize::from(matches!(scenario, "201" | "201_then_error"))
            );
            if let Some(batch) = calls.first() {
                assert_eq!(
                    batch.len(),
                    if scenario == "201_then_error" { 1 } else { 2 }
                );
                if scenario == "201_then_error" {
                    assert_eq!(batch, &vec![tasks[0].id.clone()]);
                }
            }
            assert!(
                events.lock().unwrap().iter().any(
                    |e| matches!(e, CoreEvent::Task(t) if t.phase == Some(TaskPhase::Preparing))
                )
            );
            queue.shutdown();
        }
    }
    #[tokio::test]
    async fn mas_batch_cancel_preserves_completed_item() {
        let (_directory, mut queue, _) = fixture("install_ok");
        let (_server, service) =
            crate::appstore::tests::queue_service(queue.database.clone(), queue.settings.clone())
                .await;
        Arc::get_mut(&mut queue).unwrap().appstore = service;
        let apps = Arc::new(crate::running_apps::tests::FakeApps::default());
        apps.processes
            .lock()
            .unwrap()
            .push(crate::running_apps::Process {
                pid: 42,
                path: "/Applications/Fixture.app".into(),
                bundle_id: "test.app".into(),
            });
        Arc::get_mut(&mut queue).unwrap().app_control = apps.clone();
        queue.native_runtime.lock().unwrap().store = Some(crate::appstore::install::Runner {
            executable: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-store/store"),
            environment: [(
                "OPENNAVO_FAKE_STORE_SCENARIO".into(),
                "partial_cancel".into(),
            )]
            .into(),
        });
        let tasks = queue
            .enqueue_many(
                TaskOp::Install,
                [42, 43]
                    .into_iter()
                    .map(|id| TaskTarget {
                        kind: TaskKind::Mas,
                        token: id.to_string(),
                    })
                    .collect(),
                TaskOptions {
                    quit_running: true,
                    reopen: true,
                    ..Default::default()
                },
                TaskTrigger::Manual,
            )
            .unwrap();
        queue.start();
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let rows = queue.active().unwrap();
                if rows
                    .iter()
                    .any(|t| t.id == tasks[0].id && t.percent == Some(100.0))
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        queue.cancel(&tasks[1].id).unwrap();
        assert_eq!(
            terminal(&queue, &tasks[0].id).await.state,
            TaskState::Succeeded
        );
        assert_eq!(
            terminal(&queue, &tasks[1].id).await.state,
            TaskState::Canceled
        );
        assert_eq!(
            *apps.reopened.lock().unwrap(),
            vec![std::path::PathBuf::from("/Applications/Fixture.app")]
        );
        queue.shutdown();
    }

    #[tokio::test]
    async fn mas_batch_signal_exit_preserves_completed_item() {
        let (_directory, mut queue, _) = fixture("install_ok");
        let (_server, service) =
            crate::appstore::tests::queue_service(queue.database.clone(), queue.settings.clone())
                .await;
        Arc::get_mut(&mut queue).unwrap().appstore = service;
        let apps = Arc::new(crate::running_apps::tests::FakeApps::default());
        apps.processes
            .lock()
            .unwrap()
            .push(crate::running_apps::Process {
                pid: 42,
                path: "/Applications/Fixture.app".into(),
                bundle_id: "test.app".into(),
            });
        Arc::get_mut(&mut queue).unwrap().app_control = apps.clone();
        queue.native_runtime.lock().unwrap().store = Some(crate::appstore::install::Runner {
            executable: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-store/store"),
            environment: [(
                "OPENNAVO_FAKE_STORE_SCENARIO".into(),
                "partial_signal".into(),
            )]
            .into(),
        });
        let tasks = queue
            .enqueue_many(
                TaskOp::Install,
                [42, 43]
                    .into_iter()
                    .map(|id| TaskTarget {
                        kind: TaskKind::Mas,
                        token: id.to_string(),
                    })
                    .collect(),
                TaskOptions {
                    quit_running: true,
                    reopen: true,
                    ..Default::default()
                },
                TaskTrigger::Manual,
            )
            .unwrap();
        queue.start();
        assert_eq!(
            terminal(&queue, &tasks[0].id).await.state,
            TaskState::Succeeded
        );
        assert_eq!(
            terminal(&queue, &tasks[1].id).await.state,
            TaskState::Failed
        );
        assert_eq!(
            *apps.reopened.lock().unwrap(),
            vec![std::path::PathBuf::from("/Applications/Fixture.app")]
        );
        queue.shutdown();
    }

    #[tokio::test]
    async fn mas_cancel_stops_sidecar_and_oversized_batch_never_persists() {
        let (_directory, mut queue, _) = fixture("install_ok");
        let (_server, service) =
            crate::appstore::tests::queue_service(queue.database.clone(), queue.settings.clone())
                .await;
        Arc::get_mut(&mut queue).unwrap().appstore = service;
        queue.native_runtime.lock().unwrap().store = Some(crate::appstore::install::Runner {
            executable: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-store/store"),
            environment: [("OPENNAVO_FAKE_STORE_SCENARIO".into(), "cancel".into())].into(),
        });
        assert_eq!(
            queue
                .enqueue_many(
                    TaskOp::Install,
                    (1..=101)
                        .map(|id| TaskTarget {
                            kind: TaskKind::Mas,
                            token: id.to_string()
                        })
                        .collect(),
                    TaskOptions::default(),
                    TaskTrigger::Manual
                )
                .unwrap_err()
                .code,
            "E_INVALID_ARG"
        );
        assert!(queue.database.tasks().unwrap().is_empty());
        let task = queue
            .enqueue(
                TaskOp::Install,
                Some(TaskTarget {
                    kind: TaskKind::Mas,
                    token: "42".into(),
                }),
                TaskOptions::default(),
                TaskTrigger::Manual,
            )
            .unwrap();
        queue.start();
        tokio::time::timeout(Duration::from_secs(20), async {
            while queue.database.tasks().unwrap()[0].state != TaskState::Running {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .unwrap();
        queue.cancel(&task.id).unwrap();
        assert_eq!(terminal(&queue, &task.id).await.state, TaskState::Canceled);
        queue.shutdown();
    }
    #[test]
    fn native_failure_is_visible_in_history_log_even_before_process_output() {
        let (directory, queue, _) = fixture("install_ok");
        let task = queue
            .enqueue(
                TaskOp::Install,
                Some(target("fixture")),
                TaskOptions::default(),
                TaskTrigger::Manual,
            )
            .unwrap();
        let cause = AppError::new("E_UNKNOWN", "command_exit")
            .with_detail(r#"{"exitCode":7,"stderr":"mount denied"}"#);
        queue
            .finish(
                &task.id,
                Err(cause.context("E_UPDATE_ARCHIVE", "dmg_mount_failed")),
            )
            .unwrap();
        let log = queue.log(&task.id, Some(2000)).unwrap();
        for expected in [
            "E_UPDATE_ARCHIVE",
            "dmg_mount_failed",
            "command_exit",
            "exitCode",
            "mount denied",
        ] {
            assert!(log.contains(expected), "{log}");
        }
        drop(queue);
        let reopened = TaskQueue::new(
            Database::open(&directory.path().join("test.db")).unwrap(),
            Arc::new(RwLock::new(Settings::default())),
            directory.path().join("logs"),
            directory.path().join("askpass"),
            Arc::new(|_| {}),
        )
        .unwrap();
        assert_eq!(reopened.log(&task.id, Some(2000)).unwrap(), log);
    }

    #[tokio::test]
    async fn five_scenarios_cancel_retry_and_logs() {
        for (scenario, code) in [
            ("install_ok", None),
            ("checksum_fail", Some("E_CHECKSUM")),
            ("sudo_cancel", Some("E_SUDO")),
            ("locked", Some("E_LOCKED")),
            ("slow", None),
        ] {
            let (_directory, queue, events) = fixture(scenario);
            let task = queue
                .enqueue(
                    TaskOp::Install,
                    Some(target("inkscape")),
                    TaskOptions::default(),
                    TaskTrigger::Manual,
                )
                .expect("enqueue");
            let duplicate = queue
                .enqueue(
                    TaskOp::Upgrade,
                    Some(target("inkscape")),
                    TaskOptions::default(),
                    TaskTrigger::Manual,
                )
                .expect("different operation is allowed");
            assert_ne!(task.id, duplicate.id);
            let same_operation = queue
                .enqueue(
                    TaskOp::Install,
                    Some(target("inkscape")),
                    TaskOptions::default(),
                    TaskTrigger::Manual,
                )
                .expect("same operation deduplicates");
            assert_eq!(task.id, same_operation.id);
            queue.start();
            if scenario == "slow" {
                tokio::time::timeout(Duration::from_secs(20), async {
                    loop {
                        if queue.active().expect("active")[0].state == TaskState::Running {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("start");
                // Wait for actual simulator output to avoid canceling before process startup on busy machines.
                tokio::time::timeout(Duration::from_secs(15), async {
                    loop {
                        if queue
                            .log(&task.id, None)
                            .expect("logs")
                            .contains("==> Downloading")
                        {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("simulator starts downloading");
                queue.cancel(&task.id).expect("cancel");
            }
            let result = terminal(&queue, &task.id).await;
            assert_eq!(
                result.error.as_ref().map(|e| e.code.as_str()),
                code,
                "{scenario}"
            );
            assert_eq!(
                result.state,
                if scenario == "slow" {
                    TaskState::Canceled
                } else if code.is_some() {
                    TaskState::Failed
                } else {
                    TaskState::Succeeded
                }
            );
            let log = queue.log(&task.id, None).expect("logs");
            assert!(log.contains("==> Downloading"));
            if scenario == "locked" {
                assert_eq!(
                    log.matches("Another active Homebrew process").count(),
                    4,
                    "Initial attempt plus three retries"
                );
            }
            // `finish()` persists the terminal state before emitting the task event,
            // so `terminal()` can observe it slightly before the event lands (#101).
            tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    {
                        let events = events.lock().expect("events");
                        if events.iter().any(|e| matches!(e, CoreEvent::Log(_)))
                            && events.iter().any(
                                |e| matches!(e, CoreEvent::Task(t) if t.id == task.id && t.state == result.state),
                            )
                        {
                            break;
                        }
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap_or_else(|_| panic!("{scenario}: log and terminal task events"));
            if scenario == "checksum_fail" {
                queue
                    .extra_env
                    .lock()
                    .expect("environment")
                    .insert("FAKE_BREW_SCENARIO".into(), "install_ok".into());
                let retry = queue
                    .enqueue(
                        TaskOp::Install,
                        Some(target("inkscape")),
                        TaskOptions::default(),
                        TaskTrigger::Retry,
                    )
                    .expect("retry");
                assert_ne!(retry.id, task.id);
                assert_eq!(
                    queue
                        .database
                        .meta(&format!("task_retry_parent:{}", retry.id))
                        .expect("relationship"),
                    Some(task.id.clone())
                );
                assert_eq!(
                    terminal(&queue, &retry.id).await.state,
                    TaskState::Succeeded
                );
            }
            queue.shutdown();
        }
    }
    #[tokio::test]
    async fn priorities_serial_execution_and_queued_cancellation() {
        let (_directory, queue, events) = fixture("install_ok");
        let bundle = queue
            .enqueue(
                TaskOp::Install,
                Some(target("bundle")),
                TaskOptions::default(),
                TaskTrigger::Bundle,
            )
            .expect("batch");
        let scheduled = queue
            .enqueue(
                TaskOp::Install,
                Some(target("schedule")),
                TaskOptions::default(),
                TaskTrigger::Schedule,
            )
            .expect("scheduled");
        let manual = queue
            .enqueue(
                TaskOp::Install,
                Some(target("manual")),
                TaskOptions::default(),
                TaskTrigger::Manual,
            )
            .expect("manual");
        queue.cancel(&scheduled.id).expect("cancel queued task");
        queue.start();
        assert_eq!(
            terminal(&queue, &bundle.id).await.state,
            TaskState::Succeeded
        );
        assert_eq!(
            terminal(&queue, &manual.id).await.state,
            TaskState::Succeeded
        );
        let mut running: Vec<_> = events
            .lock()
            .expect("events")
            .iter()
            .filter_map(|e| {
                if let CoreEvent::Task(t) = e {
                    if t.state == TaskState::Running && t.phase == Some(TaskPhase::Preparing) {
                        Some((t.id.clone(), t.started_at))
                    } else {
                        None
                    }
                } else {
                    None
                }
            })
            .collect();
        // Progress heartbeats may repeat Preparing before the simulator produces output.
        // Compare execution transitions, retaining started_at so a second start is not hidden.
        running.dedup();
        assert_eq!(
            running.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
            vec![manual.id.clone(), bundle.id.clone()]
        );
        let ended = queue.database.tasks().expect("persist");
        let manual = ended.iter().find(|t| t.id == manual.id).expect("manual");
        let bundle = ended.iter().find(|t| t.id == bundle.id).expect("batch");
        assert!(bundle.started_at >= manual.finished_at);
        queue.shutdown();
    }
    fn cask_update(target: &str) -> (TaskTarget, TaskOptions) {
        (
            TaskTarget {
                kind: Kind::Cask.into(),
                token: target.into(),
            },
            TaskOptions {
                greedy: true,
                ..Default::default()
            },
        )
    }
    #[tokio::test]
    async fn queued_cask_updates_download_while_another_installs() {
        let (_directory, queue, _) = fixture("slow");
        crate::running_apps::tests::cache_apps(&queue.database, &["calibre", "other"]);
        // The second cask's fetch outlasts the first cask's, so it can only become ready while the first installs.
        queue
            .extra_env
            .lock()
            .expect("environment")
            .insert("FAKE_BREW_FETCH_DELAY_OTHER".into(), "2".into());
        let (first_target, first_options) = cask_update("calibre");
        let (second_target, second_options) = cask_update("other");
        let first = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(first_target),
                first_options,
                TaskTrigger::Manual,
            )
            .expect("first");
        let second = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(second_target),
                second_options,
                TaskTrigger::Manual,
            )
            .expect("second");
        queue.start();
        let overlapped = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                let active = queue.active().expect("active");
                let installing = active
                    .iter()
                    .any(|task| task.id == first.id && task.state == TaskState::Running)
                    && queue
                        .log(&first.id, None)
                        .expect("log")
                        .contains("FAKE_BREW_READY");
                let ready = active
                    .iter()
                    .any(|task| task.id == second.id && task.download == TaskDownload::Ready);
                if installing && ready {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            overlapped.is_ok(),
            "the second cask never downloaded during the first install"
        );
        // The install of the first task is still the only one running.
        assert!(
            queue
                .active()
                .expect("active")
                .iter()
                .any(|task| task.id == first.id && task.state == TaskState::Running)
        );
        queue.cancel(&first.id).expect("cancel first");
        queue.cancel(&second.id).expect("cancel second");
        assert_eq!(terminal(&queue, &first.id).await.state, TaskState::Canceled);
        assert_eq!(
            terminal(&queue, &second.id).await.state,
            TaskState::Canceled
        );
        queue.shutdown();
    }
    #[tokio::test]
    async fn failed_download_ahead_does_not_fail_the_update() {
        let (_directory, queue, _) = fixture("install_ok");
        crate::running_apps::tests::cache_apps(&queue.database, &["calibre", "other"]);
        queue
            .extra_env
            .lock()
            .expect("environment")
            .insert("FAKE_BREW_FETCH_FAIL".into(), "1".into());
        let (first_target, first_options) = cask_update("calibre");
        let (second_target, second_options) = cask_update("other");
        let first = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(first_target),
                first_options,
                TaskTrigger::Manual,
            )
            .expect("first");
        let second = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(second_target),
                second_options,
                TaskTrigger::Manual,
            )
            .expect("second");
        // Register both downloads before the worker can take either task, so the failure below is deterministic.
        queue.start_prefetches();
        let failed = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                for task in [&first, &second] {
                    if queue
                        .log(&task.id, None)
                        .unwrap_or_default()
                        .contains("[prefetch] E_PREFETCH")
                    {
                        return task.id.clone();
                    }
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("prefetch failure was logged");
        queue.start();
        for task in [&first, &second] {
            let ended = terminal(&queue, &task.id).await;
            assert_eq!(ended.state, TaskState::Succeeded, "{ended:?}");
        }
        assert!(
            queue
                .log(&failed, None)
                .expect("log")
                .contains("[prefetch] E_PREFETCH")
        );
        queue.shutdown();
    }
    #[tokio::test]
    async fn a_single_cask_update_does_not_start_a_download_ahead() {
        let (directory, queue, _) = fixture("install_ok");
        let fetches = directory.path().join("fetches.log");
        queue.extra_env.lock().expect("environment").insert(
            "FAKE_BREW_FETCH_LOG".into(),
            fetches.to_string_lossy().into(),
        );
        let (target, options) = cask_update("calibre");
        let task = queue
            .enqueue(TaskOp::Upgrade, Some(target), options, TaskTrigger::Manual)
            .expect("task");
        queue.start();
        assert_eq!(terminal(&queue, &task.id).await.state, TaskState::Succeeded);
        assert!(!fetches.exists(), "a single update started a fetch");
        queue.shutdown();
    }
    #[tokio::test]
    async fn download_window_never_exceeds_its_registered_tasks() {
        let (_directory, queue, _) = fixture("install_ok");
        crate::running_apps::tests::cache_apps(&queue.database, &["calibre", "other"]);
        // Simulate a full window whose tasks are no longer first in the ordering, as when a manual task is queued
        // after scheduled work: the capacity must come from the registrations, not from the ordering.
        {
            let mut prefetches = queue.prefetches.lock().expect("prefetches");
            for index in 0..10 {
                prefetches.insert(format!("held-{index}"), super::prefetch::Prefetch::new());
            }
        }
        let (first_target, first_options) = cask_update("calibre");
        let (second_target, second_options) = cask_update("other");
        let first = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(first_target),
                first_options,
                TaskTrigger::Manual,
            )
            .expect("first");
        let second = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(second_target),
                second_options,
                TaskTrigger::Manual,
            )
            .expect("second");
        queue.start();
        tokio::time::sleep(Duration::from_millis(300)).await;
        let prefetches = queue.prefetches.lock().expect("prefetches");
        assert_eq!(prefetches.len(), 10);
        assert!(!prefetches.contains_key(&first.id));
        assert!(!prefetches.contains_key(&second.id));
        drop(prefetches);
        queue.shutdown();
    }
    #[test]
    fn an_aborted_download_keeps_its_slot_until_its_worker_exits() {
        let (_directory, queue, _) = fixture("install_ok");
        let worker_gate = Arc::new(tokio::sync::Mutex::new(()));
        let worker = worker_gate.clone().try_lock_owned().expect("worker gate");
        {
            let mut prefetches = queue.prefetches.lock().expect("prefetches");
            prefetches.insert(
                "working".into(),
                super::prefetch::Prefetch {
                    cancel: Arc::new(AtomicBool::new(false)),
                    gate: worker_gate,
                    released: Arc::new(AtomicBool::new(false)),
                    cache_budget: Arc::new(Mutex::new(None)),
                },
            );
            prefetches.insert("finished".into(), super::prefetch::Prefetch::new());
        }
        // A worker still winding down keeps its registration, so the window cannot start a replacement on top.
        assert!(queue.abort_prefetch("working"));
        assert!(
            queue
                .prefetches
                .lock()
                .expect("prefetches")
                .contains_key("working")
        );
        // No worker holds this one any more: the slot returns immediately.
        assert!(!queue.abort_prefetch("finished"));
        assert!(
            !queue
                .prefetches
                .lock()
                .expect("prefetches")
                .contains_key("finished")
        );
        drop(worker);
        // Once the worker is gone the slot is handed back instead of staying taken forever.
        assert!(!queue.abort_prefetch("working"));
        assert!(
            !queue
                .prefetches
                .lock()
                .expect("prefetches")
                .contains_key("working")
        );
        queue.shutdown();
    }
    #[test]
    fn quitting_waits_for_a_winding_down_download() {
        let (_directory, queue, _) = fixture("install_ok");
        let gate = Arc::new(tokio::sync::Mutex::new(()));
        let worker = gate.clone().try_lock_owned().expect("worker gate");
        queue.prefetches.lock().expect("prefetches").insert(
            "download".into(),
            super::prefetch::Prefetch {
                cancel: Arc::new(AtomicBool::new(false)),
                gate,
                released: Arc::new(AtomicBool::new(false)),
                cache_budget: Arc::new(Mutex::new(None)),
            },
        );
        // The process has not exited yet, so quitting must keep waiting even though no task is running.
        assert!(queue.work_running());
        drop(worker);
        assert!(!queue.work_running());
        queue.shutdown();
    }
    #[tokio::test]
    async fn startup_marks_interrupted_and_requires_manual_resume() {
        let (directory, queue, _) = fixture("install_ok");
        let mut interrupted = queue
            .enqueue(
                TaskOp::Install,
                Some(target("interrupted")),
                TaskOptions::default(),
                TaskTrigger::Manual,
            )
            .expect("task");
        interrupted.state = TaskState::Running;
        queue.database.save_task(&interrupted).expect("persist");
        let queued = queue
            .enqueue(
                TaskOp::Install,
                Some(target("queued")),
                TaskOptions::default(),
                TaskTrigger::Bundle,
            )
            .expect("queued");
        let recovered = TaskQueue::new(
            queue.database.clone(),
            queue.settings.clone(),
            directory.path().join("logs"),
            directory.path().join("askpass"),
            Arc::new(|_| {}),
        )
        .expect("recover");
        let ended = queue
            .database
            .tasks()
            .expect("record")
            .into_iter()
            .find(|t| t.id == interrupted.id)
            .expect("interrupt");
        assert_eq!(ended.error.expect("error").code, "E_INTERRUPTED");
        assert_eq!(ended.state, TaskState::Failed);
        recovered.start();
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(
            recovered.active().expect("paused")[0].state,
            TaskState::Queued
        );
        let resumed = recovered
            .enqueue(
                TaskOp::Install,
                Some(target("queued")),
                TaskOptions::default(),
                TaskTrigger::Manual,
            )
            .expect("continue");
        assert_eq!(resumed.id, queued.id);
        assert_eq!(
            terminal(&recovered, &queued.id).await.state,
            TaskState::Succeeded
        );
        recovered.shutdown();
        queue.shutdown();
    }
    #[test]
    fn history_clear_preserves_active_tasks() {
        let (_directory, queue, _) = fixture("install_ok");
        let task = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(target("calibre")),
                TaskOptions::default(),
                TaskTrigger::Manual,
            )
            .expect("queued");
        for (index, state) in [
            TaskState::Succeeded,
            TaskState::Failed,
            TaskState::Canceled,
            TaskState::Running,
        ]
        .into_iter()
        .enumerate()
        {
            let mut copy = task.clone();
            copy.id = format!("clear-{index}");
            copy.state = state;
            queue.database.save_task(&copy).expect("save");
        }
        assert_eq!(
            queue.clear_history().expect("clear"),
            HistoryCleared {
                cleared: 3,
                kept: 0
            }
        );
        let retained = queue.database.tasks().expect("read");
        assert_eq!(retained.len(), 2);
        assert!(
            retained
                .iter()
                .all(|task| matches!(task.state, TaskState::Queued | TaskState::Running))
        );
        assert_eq!(
            queue.clear_history().expect("clear again"),
            HistoryCleared {
                cleared: 0,
                kept: 0
            }
        );
    }

    #[test]
    fn history_clear_removes_install_plan_metadata_only_for_deleted_tasks() {
        let (_directory, queue, _) = fixture("install_ok");
        let resolved = |token: &str| {
            ResolvedInstallPlan::resolve(&queue.database, target(token), Default::default())
                .expect("plan")
        };
        let finished = queue
            .enqueue_resolved_install(resolved("calibre"), TaskTrigger::Deeplink)
            .expect("finished task");
        let queued = queue
            .enqueue_resolved_install(resolved("other"), TaskTrigger::Deeplink)
            .expect("queued task");
        let mut ended = finished.clone();
        ended.state = TaskState::Succeeded;
        ended.finished_at = Some(chrono::Utc::now().timestamp_millis());
        queue.database.save_task(&ended).expect("finish");
        let finished_key = format!("{TASK_INSTALL_PLAN_PREFIX}{}", finished.id);
        let queued_key = format!("{TASK_INSTALL_PLAN_PREFIX}{}", queued.id);
        assert!(queue.database.meta(&finished_key).unwrap().is_some());
        assert!(queue.database.meta(&queued_key).unwrap().is_some());

        assert_eq!(
            queue.clear_history().expect("clear"),
            HistoryCleared {
                cleared: 1,
                kept: 0
            }
        );

        assert!(queue.database.task(&finished.id).expect("read").is_none());
        assert!(queue.database.meta(&finished_key).expect("read").is_none());
        assert!(queue.database.task(&queued.id).expect("read").is_some());
        assert!(queue.database.meta(&queued_key).expect("read").is_some());
    }

    #[test]
    fn prune_removes_install_plan_metadata_with_its_task() {
        let (_directory, queue, _) = fixture("install_ok");
        let resolved = |token: &str| {
            ResolvedInstallPlan::resolve(&queue.database, target(token), Default::default())
                .expect("plan")
        };
        let old = queue
            .enqueue_resolved_install(resolved("calibre"), TaskTrigger::Deeplink)
            .expect("old task");
        let recent = queue
            .enqueue_resolved_install(resolved("other"), TaskTrigger::Deeplink)
            .expect("recent task");
        let now = chrono::Utc::now().timestamp_millis();
        let day: i64 = 86_400_000;
        for (task, finished_at) in [(&old, now - 731 * day), (&recent, now - day)] {
            let mut ended = task.clone();
            ended.state = TaskState::Succeeded;
            ended.finished_at = Some(finished_at);
            queue.database.save_task(&ended).expect("finish");
        }
        let old_key = format!("{TASK_INSTALL_PLAN_PREFIX}{}", old.id);
        let recent_key = format!("{TASK_INSTALL_PLAN_PREFIX}{}", recent.id);
        assert!(queue.database.meta(&old_key).unwrap().is_some());
        assert!(queue.database.meta(&recent_key).unwrap().is_some());

        queue.database.prune(now).expect("prune");

        assert!(queue.database.task(&old.id).expect("read").is_none());
        assert!(queue.database.meta(&old_key).expect("read").is_none());
        assert!(queue.database.task(&recent.id).expect("read").is_some());
        assert!(queue.database.meta(&recent_key).expect("read").is_some());
    }

    #[test]
    fn history_clear_removes_retry_parent_metadata_with_its_task() {
        let (_directory, queue, _) = fixture("install_ok");
        let parent = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(target("calibre")),
                TaskOptions::default(),
                TaskTrigger::Manual,
            )
            .expect("parent task");
        let mut failed = parent.clone();
        failed.state = TaskState::Failed;
        failed.error = Some(AppError::new("E_FAKE", "fixture_failure"));
        failed.finished_at = Some(chrono::Utc::now().timestamp_millis());
        queue.database.save_task(&failed).expect("fail parent");
        // A real retry writes the relationship; the test never fabricates the meta key.
        // The queued parent still lives in memory, so the retry request differs in its options to
        // avoid the in-flight dedupe; the failed parent in the database is what the retry links to.
        let task = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(target("calibre")),
                TaskOptions {
                    quit_running: true,
                    ..TaskOptions::default()
                },
                TaskTrigger::Retry,
            )
            .expect("retry task");
        assert_eq!(task.trigger, TaskTrigger::Retry);
        queue.shutdown();
        let key = format!("{TASK_RETRY_PARENT_PREFIX}{}", task.id);
        assert_eq!(
            queue.database.meta(&key).expect("read").as_deref(),
            Some(parent.id.as_str())
        );
        let mut ended = task.clone();
        ended.state = TaskState::Succeeded;
        ended.finished_at = Some(chrono::Utc::now().timestamp_millis());
        queue.database.save_task(&ended).expect("finish");

        queue
            .database
            .delete_finished(std::slice::from_ref(&task.id))
            .expect("clear");

        assert!(queue.database.task(&task.id).expect("read").is_none());
        assert!(queue.database.meta(&key).expect("read").is_none());
    }

    #[test]
    fn prune_removes_retry_parent_metadata_with_its_task_and_keeps_active_ones() {
        let (_directory, queue, _) = fixture("install_ok");
        let failed_parent = |name: &str| {
            let parent = queue
                .enqueue(
                    TaskOp::Upgrade,
                    Some(target(name)),
                    TaskOptions::default(),
                    TaskTrigger::Manual,
                )
                .expect("parent task");
            let mut failed = parent.clone();
            failed.state = TaskState::Failed;
            failed.error = Some(AppError::new("E_FAKE", "fixture_failure"));
            failed.finished_at = Some(chrono::Utc::now().timestamp_millis());
            queue.database.save_task(&failed).expect("fail parent");
        };
        failed_parent("calibre");
        failed_parent("other");
        let retry_options = || TaskOptions {
            quit_running: true,
            ..TaskOptions::default()
        };
        let old = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(target("calibre")),
                retry_options(),
                TaskTrigger::Retry,
            )
            .expect("old task");
        let active = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(target("other")),
                retry_options(),
                TaskTrigger::Retry,
            )
            .expect("active task");
        queue.shutdown();
        let now = chrono::Utc::now().timestamp_millis();
        let day: i64 = 86_400_000;
        let old_key = format!("{TASK_RETRY_PARENT_PREFIX}{}", old.id);
        let active_key = format!("{TASK_RETRY_PARENT_PREFIX}{}", active.id);
        assert!(queue.database.meta(&old_key).expect("read").is_some());
        assert!(queue.database.meta(&active_key).expect("read").is_some());
        let mut ended = old.clone();
        ended.state = TaskState::Succeeded;
        ended.finished_at = Some(now - 731 * day);
        queue.database.save_task(&ended).expect("finish old");

        queue.database.prune(now).expect("prune");

        assert!(queue.database.task(&old.id).expect("read").is_none());
        assert!(queue.database.meta(&old_key).expect("read").is_none());
        assert!(queue.database.task(&active.id).expect("read").is_some());
        assert!(queue.database.meta(&active_key).expect("read").is_some());
    }

    #[test]
    fn history_clear_removes_mas_batch_metadata_with_its_task() {
        let (_directory, queue, _) = fixture("install_ok");
        *queue.native_runtime.lock().unwrap() = native::Runtime {
            store: Some(crate::appstore::install::Runner {
                executable: Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-store/store"),
                environment: [
                    ("OPENNAVO_FAKE_STORE_SCENARIO".into(), "install_ok".into()),
                    ("OPENNAVO_FAKE_STORE_FIXTURES".into(), "1".into()),
                ]
                .into(),
            }),
            admin: None,
            ..Default::default()
        };
        let tasks = queue
            .enqueue_many(
                TaskOp::Install,
                vec![TaskTarget {
                    kind: TaskKind::Mas,
                    token: "42".into(),
                }],
                TaskOptions::default(),
                TaskTrigger::Manual,
            )
            .expect("mas task");
        queue.shutdown();
        let task = &tasks[0];
        let key = format!("{MAS_BATCH_PREFIX}{}", task.id);
        assert!(queue.database.meta(&key).expect("read").is_some());
        let mut ended = task.clone();
        ended.state = TaskState::Succeeded;
        ended.finished_at = Some(chrono::Utc::now().timestamp_millis());
        queue.database.save_task(&ended).expect("finish");

        queue
            .database
            .delete_finished(std::slice::from_ref(&task.id))
            .expect("clear");

        assert!(queue.database.task(&task.id).expect("read").is_none());
        assert!(queue.database.meta(&key).expect("read").is_none());
    }

    #[test]
    fn failed_save_task_removes_install_plan_and_retry_parent_metadata() {
        let (_directory, queue, _) = fixture("install_ok");
        let count = |queue: &TaskQueue, prefix: &str| {
            queue
                .database
                .with(|c| {
                    Ok(c.query_row(
                        "SELECT COUNT(*) FROM meta WHERE key LIKE ?1",
                        [format!("{prefix}%")],
                        |row| row.get::<_, i64>(0),
                    )?)
                })
                .expect("count")
        };
        let parent = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(target("calibre")),
                TaskOptions::default(),
                TaskTrigger::Manual,
            )
            .expect("parent task");
        let mut failed = parent.clone();
        failed.state = TaskState::Failed;
        failed.error = Some(AppError::new("E_FAKE", "fixture_failure"));
        failed.finished_at = Some(chrono::Utc::now().timestamp_millis());
        queue.database.save_task(&failed).expect("fail parent");
        let plans_before = count(&queue, TASK_INSTALL_PLAN_PREFIX);
        let retries_before = count(&queue, TASK_RETRY_PARENT_PREFIX);
        queue
            .database
            .with(|c| {
                c.execute_batch(
                    "CREATE TRIGGER fail_task_insert BEFORE INSERT ON tasks BEGIN SELECT RAISE(ABORT,'fail'); END;",
                )?;
                Ok(())
            })
            .expect("trigger");
        let resolved =
            ResolvedInstallPlan::resolve(&queue.database, target("calibre"), Default::default())
                .expect("plan");

        let error = queue
            .enqueue_resolved_install(resolved, TaskTrigger::Retry)
            .expect_err("insert must fail");

        assert_eq!(error.code, "E_UNKNOWN");
        assert_eq!(count(&queue, TASK_INSTALL_PLAN_PREFIX), plans_before);
        assert_eq!(count(&queue, TASK_RETRY_PARENT_PREFIX), retries_before);
    }

    #[test]
    fn history_clear_keeps_runs_whose_trash_items_can_still_be_put_back() {
        use crate::uninstall::{manifest, rules::Snapshot};
        let (directory, queue, _) = fixture("install_ok");
        let root = directory.path().canonicalize().expect("root");
        let template = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(target("calibre")),
                TaskOptions::default(),
                TaskTrigger::Manual,
            )
            .expect("queued");
        let moved = |name: &str| {
            let path = root.join(name);
            std::fs::write(&path, name).expect("file");
            path
        };
        let in_trash = moved("in-trash.txt");
        let emptied = moved("emptied.txt");
        let unflagged = moved("unflagged.txt");
        for (id, op, path, restorable) in [
            ("run-in-trash", TaskOp::Uninstall, &in_trash, true),
            ("run-cleanup-in-trash", TaskOp::Clean, &in_trash, true),
            ("run-emptied", TaskOp::Uninstall, &emptied, true),
            ("run-unflagged", TaskOp::Uninstall, &unflagged, false),
        ] {
            let snapshot = Snapshot::capture(path).expect("snapshot");
            let item = PlanItem {
                id: "item".into(),
                path: path.to_string_lossy().into(),
                category: ItemCategory::AppData,
                kind: PlanItemKind::File,
                count: 1,
                size_bytes: Some(4),
                reason: MatchReason::ZapRule,
                confidence: PlanItemConfidence::High,
                selected: true,
                required: false,
                needs_admin: false,
                shared_with: vec![],
                note: None,
            };
            manifest::pending(&queue.database, id, &item, &snapshot, Some(path)).expect("pending");
            manifest::finish(&queue.database, id, "item", "trash", Some(path), &snapshot)
                .expect("moved");
            let mut run = template.clone();
            run.id = id.into();
            run.op = op;
            run.state = TaskState::Succeeded;
            run.target = None;
            run.outcome = Some(UninstallOutcome {
                freed_bytes: 4,
                held_open_bytes: 0,
                trashed_bytes: 4,
                trashed: 1,
                deleted: 0,
                skipped: vec![],
                restorable,
                planned: vec![],
            });
            queue.database.save_task(&run).expect("save");
        }
        // The Trash was emptied behind OpenNavo's back, so this run's flag is stale.
        std::fs::remove_file(&emptied).expect("emptied");
        assert_eq!(
            queue.clear_history().expect("clear"),
            HistoryCleared {
                cleared: 2,
                kept: 2
            }
        );
        let mut left: Vec<_> = queue
            .database
            .tasks()
            .expect("read")
            .into_iter()
            .map(|task| task.id)
            .collect();
        left.sort();
        let mut expected = vec![
            template.id.clone(),
            "run-cleanup-in-trash".to_owned(),
            "run-in-trash".to_owned(),
        ];
        expected.sort();
        assert_eq!(left, expected);
        // Putting the items back leaves nothing to keep: the next clear takes the records too.
        std::fs::remove_file(&in_trash).expect("put back");
        assert_eq!(
            queue.clear_history().expect("clear again"),
            HistoryCleared {
                cleared: 2,
                kept: 0
            }
        );
    }

    #[tokio::test]
    async fn terminal_tasks_release_queue_memory_and_remain_queryable() {
        let (_directory, queue, events) = fixture("install_ok");
        for index in 0..100 {
            let task = queue
                .enqueue(
                    TaskOp::Install,
                    Some(target("inkscape")),
                    TaskOptions::default(),
                    TaskTrigger::Manual,
                )
                .expect("enqueue");
            let expected = match index % 3 {
                0 => {
                    queue.cancel(&task.id).expect("cancel queued");
                    TaskState::Canceled
                }
                1 => {
                    queue.next().expect("start task").expect("queued task");
                    queue
                        .finish(&task.id, Err(AppError::new("E_UNKNOWN", "test_failure")))
                        .expect("finish failed");
                    TaskState::Failed
                }
                _ => {
                    queue.next().expect("start task").expect("queued task");
                    queue
                        .finish(
                            &task.id,
                            Ok(crate::brew::pty::Outcome {
                                code: 0,
                                canceled: false,
                                signal: None,
                                parser: crate::brew::parse::Parser::default(),
                            }),
                        )
                        .expect("finish succeeded");
                    TaskState::Succeeded
                }
            };
            assert!(queue.tasks.lock().expect("tasks").is_empty());
            assert!(queue.controls.lock().expect("controls").is_empty());
            let ended = queue
                .wait_terminal(&task.id)
                .await
                .expect("persisted result");
            assert_eq!(ended.state, expected);
            assert!(ended.finished_at.is_some());
            assert!(events.lock().expect("events").iter().any(|event| {
                matches!(event, CoreEvent::Task(ended) if ended.id == task.id && ended.state == expected)
            }));
        }
        assert_eq!(queue.database.tasks().expect("history").len(), 100);
        assert!(queue.database.task("missing").expect("query").is_none());
        assert_eq!(
            queue
                .wait_terminal("missing")
                .await
                .expect_err("unknown")
                .code,
            "E_NOT_FOUND"
        );
    }

    #[tokio::test]
    async fn unknown_installed_source_never_executes_upgrade_or_reinstall() {
        for op in [TaskOp::Upgrade, TaskOp::Reinstall] {
            let (directory, queue, _) = fixture("install_ok");
            let wrapper = directory.path().join("brew");
            let source = std::fs::read_to_string(&wrapper).unwrap();
            std::fs::write(&wrapper, source.replace("'homebrew/cask'", "None")).unwrap();
            let task = queue
                .enqueue(
                    op,
                    Some(target("calibre")),
                    TaskOptions::default(),
                    TaskTrigger::Manual,
                )
                .unwrap();
            queue.start();
            let ended = terminal(&queue, &task.id).await;
            assert_eq!(ended.state, TaskState::Failed);
            assert_eq!(ended.error.unwrap().code, "E_INVALID_ARG");
            assert_eq!(ended.exit_code, None);
            assert!(queue.log(&task.id, None).unwrap().contains("E_INVALID_ARG"));
            queue.shutdown();
        }
    }

    #[tokio::test]
    async fn uncatalogued_third_party_cask_keeps_installed_tap() {
        for op in [TaskOp::Upgrade, TaskOp::Reinstall] {
            let (directory, queue, _) = fixture("install_ok");
            let wrapper = directory.path().join("brew");
            let source = std::fs::read_to_string(&wrapper).unwrap();
            let source = source.replace("homebrew/cask", "owner/tap");
            // Make the fake write fail if the selected repository is lost or changed.
            let source = source.replace("    os.execv", "    if sys.argv[1] in ['upgrade', 'reinstall'] and sys.argv[-1] != 'owner/tap/calibre': sys.exit(99)\n    os.execv");
            std::fs::write(&wrapper, source).unwrap();
            assert!(
                crate::catalog::get(&queue.database, Kind::Cask, "calibre")
                    .unwrap()
                    .is_none()
            );
            let task = queue
                .enqueue(
                    op,
                    Some(target("calibre")),
                    TaskOptions::default(),
                    TaskTrigger::Manual,
                )
                .unwrap();
            queue.start();
            assert_eq!(terminal(&queue, &task.id).await.state, TaskState::Succeeded);
            queue.shutdown();
        }
    }

    #[tokio::test]
    async fn site_alias_install_uses_upstream_token() {
        let (directory, queue, _) = fixture("install_ok");
        let wrapper = directory.path().join("brew");
        let source = std::fs::read_to_string(&wrapper).unwrap();
        let source = source.replace("    os.execv", "    if sys.argv[1] == 'install' and sys.argv[-1] != 'stablyai/orca/orca': sys.exit(99)\n    os.execv");
        std::fs::write(&wrapper, source).unwrap();
        let fixture_path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../apps/server/testdata/desktop/v2/catalog.json.gz");
        let file = std::fs::File::open(fixture_path).unwrap();
        let json: serde_json::Value =
            serde_json::from_reader(flate2::read::GzDecoder::new(file)).unwrap();
        let mut json = json["items"][0].clone();
        json["kind"] = "cask".into();
        json["token"] = "stablyai-orca".into();
        json["brewToken"] = "orca".into();
        json["tap"] = "stablyai/orca".into();
        let item: CatalogItem = serde_json::from_value(json).unwrap();
        queue
            .database
            .with(|c| crate::catalog::upsert(c, &item))
            .unwrap();
        let task = queue
            .enqueue(
                TaskOp::Install,
                Some(target("stablyai-orca")),
                TaskOptions::default(),
                TaskTrigger::Manual,
            )
            .unwrap();
        queue.start();
        let ended = terminal(&queue, &task.id).await;
        assert_eq!(ended.state, TaskState::Succeeded, "{:?}", ended.error);
        assert_eq!(ended.target.unwrap().token, "stablyai-orca");
        queue.shutdown();
    }

    #[tokio::test]
    async fn history_export_is_persistent_and_filtered() {
        let (directory, queue, _) = fixture("install_ok");
        let task = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(target("calibre")),
                TaskOptions::default(),
                TaskTrigger::Manual,
            )
            .expect("update");
        queue.start();
        terminal(&queue, &task.id).await;
        let query = HistoryQuery {
            q: Some("CALIBRE".into()),
            ops: vec![TaskOp::Upgrade],
            states: vec![TaskState::Succeeded],
            target: None,
            include_scheduled_updates: false,
            from: None,
            to: None,
            limit: 20,
            offset: 0,
        };
        let page = queue.database.history(&query).expect("history");
        assert_eq!(page.total, 1);
        assert_eq!(page.items[0].from_version.as_deref(), Some("5.4.2"));
        assert!(
            queue
                .database
                .history(&HistoryQuery {
                    states: vec![TaskState::Running],
                    ..query
                })
                .is_err()
        );
        let path = directory.path().join("history.csv");
        assert_eq!(
            crate::commands::tasks::export_csv(&queue.database, &path).expect("export"),
            1
        );
        assert!(
            std::fs::read_to_string(path)
                .expect("CSV")
                .contains("5.5.0")
        );
        queue.shutdown();
    }
    #[tokio::test]
    async fn catalog_and_installed_cache_supply_task_versions_and_download_size() {
        let (_tmp, queue, events) = fixture("install_ok");
        let path =
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../apps/server/testdata/desktop");
        let info: crate::catalog::SnapshotInfo =
            serde_json::from_slice(&std::fs::read(path.join("latest.json")).unwrap()).unwrap();
        crate::catalog::import_file(&queue.database, &path.join("catalog.json.gz"), &info, 1)
            .unwrap();
        let catalog = crate::catalog::get(&queue.database, Kind::Cask, "visual-studio-code")
            .unwrap()
            .unwrap();
        let task = queue
            .enqueue(
                TaskOp::Install,
                Some(target("visual-studio-code")),
                TaskOptions::default(),
                TaskTrigger::Manual,
            )
            .unwrap();
        queue.start();
        let result = terminal(&queue, &task.id).await;
        assert_eq!(result.to_version, Some(catalog.version));
        assert!(events.lock().unwrap().iter().any(|event|matches!(event,CoreEvent::Task(t) if t.id==task.id && t.bytes_total==catalog.download_size && t.bytes_total.is_some())));
        queue.shutdown();
    }
    #[tokio::test]
    async fn homebrew_installer_downloads_local_file_executes_and_refreshes_environment() {
        use std::io::{Read, Write};
        let tmp = tempfile::tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let saved = events.clone();
        let core = crate::core::DesktopCore::open(
            tmp.path().join("data"),
            tmp.path().join("cache"),
            tmp.path().join("askpass"),
            Arc::new(move |event| saved.lock().unwrap().push(event)),
        )
        .unwrap();
        let destination = tmp.path().join("prefix/bin/brew");
        {
            let mut settings = core.settings.write().unwrap();
            settings.brew_path = Some(destination.to_string_lossy().into());
            settings.mirror = MirrorChoice {
                key: "local_test".into(),
                api_domain: Some("https://api.example.test".into()),
                brew_git_remote: Some("https://git.example.test/brew".into()),
                bottle_domain: None,
                core_git_remote: None,
            };
        }
        let server = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/install.sh", server.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let (mut socket, _) = server.accept().unwrap();
            socket
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let mut input = [0; 8192];
            assert!(socket.read(&mut input).unwrap() > 0);
            let body = include_str!("../tests/fixtures/install_homebrew.sh");
            write!(
                socket,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            )
            .unwrap();
        });
        *core.queue.installer_url.lock().unwrap() = Some(url);
        {
            let mut env = core.queue.extra_env.lock().unwrap();
            env.insert(
                "FAKE_INSTALL_DEST".into(),
                destination.to_string_lossy().into(),
            );
            env.insert(
                "FAKE_INSTALL_SOURCE".into(),
                Path::new(env!("CARGO_MANIFEST_DIR"))
                    .join("tests/fake-brew/brew")
                    .to_string_lossy()
                    .into(),
            );
        }
        core.queue.start();
        let task = core
            .queue
            .enqueue(
                TaskOp::InstallHomebrew,
                None,
                TaskOptions::default(),
                TaskTrigger::Manual,
            )
            .unwrap();
        let result = terminal(&core.queue, &task.id).await;
        assert_eq!(result.state, TaskState::Succeeded, "{:?}", result.error);
        tokio::time::timeout(Duration::from_secs(20),async { while !events.lock().unwrap().iter().any(|e| matches!(e,CoreEvent::Env(info) if info.brew.as_ref().is_some_and(|brew| brew.path==destination.to_string_lossy()))) { tokio::time::sleep(Duration::from_millis(10)).await; } }).await.unwrap();
        assert!(
            core.queue
                .log(&task.id, None)
                .unwrap()
                .contains("Installation successful")
        );
        assert!(
            write_args(
                TaskOp::InstallHomebrew,
                Some(&target("foo")),
                &TaskOptions::default()
            )
            .is_err()
        );
        assert_eq!(
            crate::installer::source(&Settings::default()),
            &[crate::installer::OFFICIAL]
        );
        assert_eq!(
            crate::installer::source(&core.current_settings().unwrap()),
            &[crate::installer::OFFICIAL, crate::installer::MIRROR]
        );
        worker.join().unwrap();
        core.queue.shutdown();
    }
    #[tokio::test]
    async fn installer_download_can_cancel_and_sudo_failure_is_mapped() {
        use std::io::{Read, Write};
        for canceled in [true, false] {
            let (_tmp, queue, _) = fixture("install_ok");
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let url = format!("http://{}/install.sh", listener.local_addr().unwrap());
            let accepted = Arc::new(AtomicBool::new(false));
            let flag = accepted.clone();
            let server = std::thread::spawn(move || {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(5)))
                    .unwrap();
                let mut input = [0; 4096];
                assert!(socket.read(&mut input).unwrap() > 0);
                flag.store(true, Ordering::Release);
                if canceled {
                    std::thread::sleep(Duration::from_millis(200));
                }
                let body = "#!/bin/bash\n# Homebrew test installer\nprintf 'sudo: a password is required\\n'\nexit 1\n";
                let _ = write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
            });
            *queue.installer_url.lock().unwrap() = Some(url);
            queue.start();
            let task = queue
                .enqueue(
                    TaskOp::InstallHomebrew,
                    None,
                    TaskOptions::default(),
                    TaskTrigger::Manual,
                )
                .unwrap();
            if canceled {
                tokio::time::timeout(Duration::from_secs(20), async {
                    while !accepted.load(Ordering::Acquire) {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .unwrap();
                queue.cancel(&task.id).unwrap();
            }
            let result = terminal(&queue, &task.id).await;
            if canceled {
                assert_eq!(result.state, TaskState::Canceled);
            } else {
                assert_eq!(result.state, TaskState::Failed);
                assert_eq!(result.error.unwrap().code, "E_SUDO");
            }
            server.join().unwrap();
            queue.shutdown();
        }
    }
    #[tokio::test]
    async fn permission_failure_then_upgrade_emits_only_changes_and_survives_restart() {
        let tmp = tempfile::tempdir().unwrap();
        let events = Arc::new(Mutex::new(Vec::new()));
        let output = events.clone();
        // Test only outcome-based inference/persistence, without system preflight.
        let open = || {
            let core = crate::core::DesktopCore::open(
                tmp.path().join("data"),
                tmp.path().join("cache"),
                tmp.path().join("askpass"),
                Arc::new(|_| {}),
            )
            .unwrap();
            core.infer_permissions_only();
            core
        };
        let core = crate::core::DesktopCore::open(
            tmp.path().join("data"),
            tmp.path().join("cache"),
            tmp.path().join("askpass"),
            Arc::new(move |event| output.lock().unwrap().push(event)),
        )
        .unwrap();
        core.infer_permissions_only();
        core.install_permission_test_completion();
        // Sync scans also read simulated app metadata so completion callbacks cannot replace running-state preflight cache with an empty directory.
        let app_path = tmp.path().join("Example.app");
        std::fs::create_dir_all(app_path.join("Contents")).unwrap();
        std::fs::write(app_path.join("Contents/Info.plist"), "<?xml version=\"1.0\"?><plist version=\"1.0\"><dict><key>CFBundleIdentifier</key><string>test.example</string></dict></plist>").unwrap();
        let wrapper = tmp.path().join("brew");
        let fake = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fake-brew/brew");
        std::fs::write(&wrapper, format!(r#"#!/usr/bin/python3 -I
import json, os, sys
if sys.argv[1:2] == ['info']:
    print(json.dumps({{'casks':[{{'token':'example','tap':'homebrew/cask','version':'1','installed':'1','artifacts':[{{'app':[{app_path:?}]}}]}}]}}))
else:
    os.execv({fake:?}, [{fake:?}] + sys.argv[1:])
"#)).unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&wrapper, std::fs::Permissions::from_mode(0o700)).unwrap();
        core.settings.write().unwrap().brew_path = Some(wrapper.to_string_lossy().into());
        crate::settings::save_file(
            &core.data_dir.join("settings.json"),
            &core.current_settings().unwrap(),
        )
        .unwrap();
        assert_eq!(
            core.detect_environment().await.unwrap().app_management,
            PermissionState::Unknown
        );
        core.queue.start();
        for (scenario, op, state, count) in [
            (
                "permission_denied",
                TaskOp::Upgrade,
                PermissionState::Denied,
                1,
            ),
            (
                "permission_denied",
                TaskOp::Upgrade,
                PermissionState::Denied,
                1,
            ),
            ("install_ok", TaskOp::Install, PermissionState::Denied, 1),
            ("install_ok", TaskOp::Upgrade, PermissionState::Granted, 2),
            ("install_ok", TaskOp::Uninstall, PermissionState::Granted, 2),
        ] {
            crate::running_apps::tests::cache_apps(&core.database, &["example"]);
            core.queue
                .extra_env
                .lock()
                .unwrap()
                .insert("FAKE_BREW_SCENARIO".into(), scenario.into());
            let task = core
                .queue
                .enqueue(
                    op,
                    Some(target("example")),
                    TaskOptions::default(),
                    TaskTrigger::Manual,
                )
                .unwrap();
            let ended = terminal(&core.queue, &task.id).await;
            if scenario == "permission_denied" {
                assert_eq!(ended.error.as_ref().unwrap().code, "E_PERMISSION");
                assert!(
                    core.queue
                        .log(&task.id, None)
                        .unwrap()
                        .contains("/Applications/Example.app: Operation not permitted")
                );
            } else {
                assert_eq!(ended.state, TaskState::Succeeded);
            }
            // Do not start the next task before its predecessor's completion callback; await this callback's final notification.
            tokio::time::timeout(Duration::from_secs(20), async {
                loop {
                    if core.database.meta("app_management").unwrap().as_deref()
                        == Some(if state == PermissionState::Denied {
                            "denied"
                        } else {
                            "granted"
                        })
                        && events
                            .lock()
                            .unwrap()
                            .iter()
                            .filter(|event| matches!(event, CoreEvent::Env(_)))
                            .count()
                            == count
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .unwrap();
            assert_eq!(
                core.detect_environment().await.unwrap().app_management,
                state
            );
            assert_eq!(
                open().detect_environment().await.unwrap().app_management,
                state
            );
        }
        core.queue.shutdown();
    }
    #[tokio::test]
    async fn running_update_is_deferred_without_brew_and_next_task_continues() {
        use crate::running_apps::tests::{FakeApps, cache_apps, process};
        let (_tmp, mut queue, _) = fixture("install_ok");
        cache_apps(&queue.database, &["target", "other"]);
        let apps = Arc::new(FakeApps::default());
        apps.processes.lock().unwrap().push(process("target", 1));
        Arc::get_mut(&mut queue).unwrap().app_control = apps.clone();
        let blocked = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(target("target")),
                TaskOptions::default(),
                TaskTrigger::Schedule,
            )
            .unwrap();
        let next = queue
            .enqueue(
                TaskOp::Upgrade,
                Some(target("other")),
                TaskOptions::default(),
                TaskTrigger::Schedule,
            )
            .unwrap();
        queue.start();
        let ended = terminal(&queue, &blocked.id).await;
        assert_eq!(ended.state, TaskState::Canceled);
        assert_eq!(ended.error.unwrap().code, "E_APP_RUNNING");
        assert_eq!(ended.exit_code, None);
        assert!(
            queue
                .log(&blocked.id, None)
                .unwrap()
                .contains("E_APP_RUNNING")
        );
        assert_eq!(terminal(&queue, &next.id).await.state, TaskState::Succeeded);
        assert!(apps.quits.lock().unwrap().is_empty());
        queue.shutdown();
    }

    #[tokio::test]
    async fn confirmed_update_reopens_only_on_success_and_refusal_skips_brew() {
        use crate::running_apps::tests::{FakeApps, cache_apps, process};
        for (scenario, refused, expected) in [
            ("install_ok", false, TaskState::Succeeded),
            ("checksum_fail", false, TaskState::Failed),
            ("install_ok", true, TaskState::Canceled),
        ] {
            let (_tmp, mut queue, _) = fixture(scenario);
            cache_apps(&queue.database, &["target"]);
            let apps = Arc::new(FakeApps::default());
            apps.processes.lock().unwrap().push(process("target", 1));
            apps.refuse.store(refused, Ordering::Release);
            Arc::get_mut(&mut queue).unwrap().app_control = apps.clone();
            let options = TaskOptions {
                quit_running: true,
                reopen: true,
                ..Default::default()
            };
            assert!(
                queue
                    .enqueue(
                        TaskOp::Upgrade,
                        Some(target("target")),
                        options.clone(),
                        TaskTrigger::Schedule
                    )
                    .is_err()
            );
            let task = queue
                .enqueue(
                    TaskOp::Upgrade,
                    Some(target("target")),
                    options,
                    TaskTrigger::Manual,
                )
                .unwrap();
            queue.start();
            let ended = terminal(&queue, &task.id).await;
            assert_eq!(ended.state, expected);
            assert_eq!(
                apps.reopened.lock().unwrap().len(),
                usize::from(expected == TaskState::Succeeded)
            );
            if refused {
                assert_eq!(ended.exit_code, None);
                assert!(
                    queue
                        .log(&task.id, None)
                        .unwrap()
                        .contains("E_APP_QUIT_FAILED")
                );
            }
            queue.shutdown();
        }
    }

    #[test]
    fn restart_drops_quit_authorization() {
        let (_tmp, queue, _) = fixture("install_ok");
        queue
            .enqueue(
                TaskOp::Upgrade,
                Some(target("target")),
                TaskOptions {
                    quit_running: true,
                    reopen: true,
                    ..Default::default()
                },
                TaskTrigger::Manual,
            )
            .unwrap();
        let recovered = queue.database.recover_tasks(1).unwrap();
        assert!(!recovered[0].options.quit_running);
        assert!(!recovered[0].options.reopen);
    }
}

// Fail closed when brew cannot establish the installed source. Never let catalog metadata
// silently authorize a different repository for an existing installation.
// catalog_tap: None means absent from the catalog; Some(None) means an official cask.
fn verify_installed_cask_tap(
    installed: &crate::brew::json::Info,
    token: &str,
    catalog_tap: Option<Option<&str>>,
) -> Result<Option<String>, AppError> {
    let source = installed
        .casks
        .iter()
        .find(|cask| {
            cask.token == token
                && catalog_tap
                    .is_none_or(|tap| cask.tap.as_deref() == Some(tap.unwrap_or("homebrew/cask")))
        })
        .and_then(|cask| cask.tap.as_deref());
    if source.is_none()
        || catalog_tap.is_some_and(|tap| source != Some(tap.unwrap_or("homebrew/cask")))
    {
        return Err(AppError::new(
            "E_INVALID_ARG",
            "installed_cask_tap_mismatch",
        ));
    }
    match source {
        Some("homebrew/cask") => Ok(None),
        Some(tap) => {
            crate::brew::args::validate_tap(tap)?;
            Ok(Some(tap.to_owned()))
        }
        None => unreachable!("unknown source rejected above"),
    }
}

#[cfg(test)]
mod tap_source_tests {
    use super::*;
    #[test]
    fn alias_upgrade_selects_the_installed_tap_among_same_named_casks() {
        let info = serde_json::from_value(serde_json::json!({"casks": [
            {"token": "orca", "tap": "homebrew/cask", "version": "1", "installed": "1"},
            {"token": "orca", "tap": "stablyai/orca", "version": "2", "installed": "2"}
        ]}))
        .unwrap();
        let mut alias = crate::catalog::links::tests::item();
        alias.kind = Kind::Cask;
        alias.token = "stablyai-orca".into();
        alias.tap = Some("stablyai/orca".into());
        alias.brew_token = Some("orca".into());
        let target = crate::brew::args::catalog_target(
            &TaskTarget {
                kind: TaskKind::Cask,
                token: alias.token.clone(),
            },
            Some(&alias),
        )
        .unwrap();
        let tap =
            verify_installed_cask_tap(&info, &target.token, Some(Some("stablyai/orca"))).unwrap();
        for op in [TaskOp::Upgrade, TaskOp::Reinstall] {
            let args =
                write_args_in_tap(op, Some(&target), &TaskOptions::default(), tap.as_deref())
                    .unwrap();
            assert_eq!(args.last().unwrap(), "stablyai/orca/orca");
        }
    }
    #[test]
    fn upgrade_and_reinstall_require_known_matching_installed_source() {
        for (source, catalog, allowed) in [
            (Some("owner/tap"), Some(Some("owner/tap")), true),
            (Some("homebrew/cask"), None, true),
            (Some("other/tap"), Some(Some("owner/tap")), false),
            (Some("homebrew/cask"), Some(Some("owner/tap")), false),
            (Some("owner/tap"), Some(None), false),
            (Some("owner/tap"), None, true),
            (Some("homebrew/cask"), Some(None), true),
            (Some("invalid/tap/extra"), None, false),
            (None, None, false),
            (None, Some(Some("owner/tap")), false),
        ] {
            let info = serde_json::from_value(serde_json::json!({
                "casks": [{"token": "example", "tap": source, "version": "1", "installed": "1"}]
            }))
            .unwrap();
            let result = verify_installed_cask_tap(&info, "example", catalog);
            assert_eq!(result.is_ok(), allowed);
            if allowed {
                let tap = result.unwrap();
                assert_eq!(tap.as_deref(), source.filter(|s| *s != "homebrew/cask"));
                for op in [TaskOp::Upgrade, TaskOp::Reinstall] {
                    let target = TaskTarget {
                        kind: Kind::Cask.into(),
                        token: "example".into(),
                    };
                    let args = write_args_in_tap(
                        op,
                        Some(&target),
                        &TaskOptions::default(),
                        tap.as_deref(),
                    )
                    .unwrap();
                    let expected = tap
                        .as_ref()
                        .map(|tap| format!("{tap}/example"))
                        .unwrap_or("example".into());
                    assert_eq!(args.last(), Some(&expected));
                }
            }
        }
        assert!(
            verify_installed_cask_tap(&crate::brew::json::Info::default(), "missing", None)
                .is_err()
        );
    }
}
