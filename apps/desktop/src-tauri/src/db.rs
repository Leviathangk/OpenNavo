use crate::{AppError, model::*};
use rusqlite::{Connection, OptionalExtension, Row, params};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

/// Clones share one serialized SQLite connection, not a connection pool.
/// SQLite alone owns the database/WAL/SHM lifecycle: never open these files for
/// raw reads, truncate, rename or unlink them while the connection is alive.
/// Even a raw read's close() can drop this process's POSIX locks. For the path,
/// inspect Connection::path() under with(), without opening another file.
#[derive(Clone)]
pub struct Database(Arc<Mutex<Connection>>);

/// Meta keys that store a resolved install plan are `<prefix><task id>`. The queue writes and
/// reads them, and task deletion must remove them together with their task, so the prefix lives
/// here where the cleanup SQL can reference it.
pub const TASK_INSTALL_PLAN_PREFIX: &str = "task_install_plan:";
/// Retry and MAS batch relationships are also `<prefix><task id>`, written and read by the queue and
/// deleted together with the task. Keep the prefixes here, where the cleanup SQL can reference them.
pub const TASK_RETRY_PARENT_PREFIX: &str = "task_retry_parent:";
pub const MAS_BATCH_PREFIX: &str = "mas_batch:";
impl Database {
    pub fn open(path: &Path) -> Result<Self, AppError> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let mut connection = Connection::open(path)?;
        connection.busy_timeout(std::time::Duration::from_secs(5))?;
        connection.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=NORMAL;
             PRAGMA foreign_keys=ON;
             PRAGMA temp_store=MEMORY;
             PRAGMA cache_size=-8000;",
        )?;
        let exists: bool = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name='meta')",
            [],
            |r| r.get(0),
        )?;
        let version = if exists {
            connection
                .query_row(
                    "SELECT value FROM meta WHERE key='schema_version'",
                    [],
                    |r| r.get::<_, String>(0),
                )
                .optional()?
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(0)
        } else {
            0
        };
        if version > 8 {
            return Err(AppError::new("E_UNKNOWN", "newer_database_schema"));
        }
        if version == 0 {
            let transaction = connection.transaction()?;
            transaction.execute_batch(include_str!("../migrations/001_initial.sql"))?;
            transaction.execute(
                "INSERT INTO meta(key,value) VALUES('schema_version','1')",
                [],
            )?;
            transaction.commit()?;
        }
        if version < 2 {
            let tx = connection.transaction()?;
            tx.execute_batch(include_str!("../migrations/002_catalog_texts.sql"))?;
            tx.execute("INSERT INTO meta(key,value) VALUES('schema_version','2') ON CONFLICT(key) DO UPDATE SET value='2'", [])?;
            tx.commit()?;
        }
        if version < 3 {
            let tx = connection.transaction()?;
            tx.execute_batch(include_str!("../migrations/003_uninstall.sql"))?;
            tx.execute("INSERT INTO meta(key,value) VALUES('schema_version','3') ON CONFLICT(key) DO UPDATE SET value='3'", [])?;
            tx.commit()?;
        }
        if version < 4 {
            let tx = connection.transaction()?;
            tx.execute_batch(include_str!("../migrations/004_cleanup.sql"))?;
            tx.execute("INSERT INTO meta(key,value) VALUES('schema_version','4') ON CONFLICT(key) DO UPDATE SET value='4'", [])?;
            tx.commit()?;
        }
        if version < 5 {
            let tx = connection.transaction()?;
            tx.execute_batch(include_str!("../migrations/005_links.sql"))?;
            tx.execute("INSERT INTO meta(key,value) VALUES('schema_version','5') ON CONFLICT(key) DO UPDATE SET value='5'", [])?;
            tx.commit()?;
        }
        if version < 6 {
            let tx = connection.transaction()?;
            tx.execute_batch(include_str!("../migrations/006_update_prefs.sql"))?;
            tx.execute("INSERT INTO meta(key,value) VALUES('schema_version','6') ON CONFLICT(key) DO UPDATE SET value='6'", [])?;
            tx.commit()?;
        }
        if version < 7 {
            let tx = connection.transaction()?;
            tx.execute_batch(include_str!("../migrations/007_security.sql"))?;
            tx.execute("INSERT INTO meta(key,value) VALUES('schema_version','7') ON CONFLICT(key) DO UPDATE SET value='7'", [])?;
            tx.commit()?;
        }
        if version < 8 {
            let tx = connection.transaction()?;
            tx.execute_batch(include_str!("../migrations/008_iphone.sql"))?;
            tx.execute("INSERT INTO meta(key,value) VALUES('schema_version','8') ON CONFLICT(key) DO UPDATE SET value='8'", [])?;
            tx.commit()?;
        }
        // Idempotent performance indexes that preserve schema_version = 7 compatibility.
        connection.execute_batch(
            "CREATE INDEX IF NOT EXISTS security_findings_scan ON security_findings(scan_id);
             CREATE INDEX IF NOT EXISTS security_findings_status ON security_findings(json_extract(value, '$.status'));
             CREATE INDEX IF NOT EXISTS catalog_items_brew_cask ON catalog_items(kind, json_extract(data, '$.brewToken'), json_extract(data, '$.tap'));",
        )?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
        }
        Ok(Self(Arc::new(Mutex::new(connection))))
    }
    pub fn with<T>(
        &self,
        f: impl FnOnce(&mut Connection) -> Result<T, AppError>,
    ) -> Result<T, AppError> {
        let mut connection = self
            .0
            .lock()
            .map_err(|_| AppError::new("E_UNKNOWN", "database_poisoned"))?;
        // Do not replay this closure on BUSY/PROTOCOL: callers may perform writes
        // or other side effects. SQLite's busy handler already waits for locks;
        // a returned database error must remain a recoverable AppError.
        f(&mut connection)
    }
    pub fn meta(&self, key: &str) -> Result<Option<String>, AppError> {
        self.with(|c| {
            let mut stmt = c.prepare_cached("SELECT value FROM meta WHERE key=?1")?;
            Ok(stmt.query_row([key], |r| r.get(0)).optional()?)
        })
    }
    pub fn set_meta(&self, key: &str, value: &str) -> Result<(), AppError> {
        self.with(|c| {
            let mut stmt = c.prepare_cached(
                "INSERT INTO meta(key,value) VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value",
            )?;
            stmt.execute(params![key, value])?;
            Ok(())
        })
    }
    pub fn delete_meta(&self, key: &str) -> Result<(), AppError> {
        self.with(|c| {
            let mut stmt = c.prepare_cached("DELETE FROM meta WHERE key=?1")?;
            stmt.execute([key])?;
            Ok(())
        })
    }
    pub fn save_task(&self, task: &Task) -> Result<(), AppError> {
        self.with(|c| save_task_on(c, task))
    }
    pub fn tasks(&self) -> Result<Vec<Task>, AppError> {
        self.with(|c| {
            let mut statement = c.prepare_cached("SELECT * FROM tasks ORDER BY created_at,id")?;
            Ok(statement
                .query_map([], task_row)?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
    }
    pub fn task(&self, id: &str) -> Result<Option<Task>, AppError> {
        self.with(|c| {
            let mut statement = c.prepare_cached("SELECT * FROM tasks WHERE id=?1")?;
            Ok(statement.query_row([id], task_row).optional()?)
        })
    }
    pub fn latest_failed_task_id(
        &self,
        op: TaskOp,
        target: Option<&TaskTarget>,
    ) -> Result<Option<String>, AppError> {
        let op_str = task_op_str(op);
        self.with(|c| match target {
            Some(target) => {
                let mut stmt = c.prepare_cached(
                    "SELECT id FROM tasks WHERE state='failed' AND op=?1 AND kind=?2 AND token=?3 ORDER BY created_at DESC, rowid DESC LIMIT 1",
                )?;
                Ok(stmt
                    .query_row(params![op_str, target.kind.as_str(), target.token], |r| {
                        r.get(0)
                    })
                    .optional()?)
            }
            None => {
                let mut stmt = c.prepare_cached(
                    "SELECT id FROM tasks WHERE state='failed' AND op=?1 AND kind IS NULL AND token IS NULL ORDER BY created_at DESC, rowid DESC LIMIT 1",
                )?;
                Ok(stmt.query_row([op_str], |r| r.get(0)).optional()?)
            }
        })
    }
    pub fn recover_tasks(&self, now: i64) -> Result<Vec<Task>, AppError> {
        self.with(|c| {
            let active: Vec<Task> = {
                let mut stmt = c.prepare_cached(
                    "SELECT * FROM tasks WHERE state IN ('running','queued') ORDER BY created_at,id",
                )?;
                stmt.query_map([], task_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
            };
            if active.is_empty() {
                return Ok(Vec::new());
            }
            let tx = c.transaction()?;
            let mut queued = Vec::new();
            for mut task in active {
                if task.state == TaskState::Running {
                    task.state = TaskState::Failed;
                    task.error = Some(AppError::new("E_INTERRUPTED", "application_restarted"));
                    task.finished_at = Some(now);
                    save_task_on(&tx, &task)?;
                } else if task.state == TaskState::Queued && task.op == TaskOp::Clean {
                    // Cleanup reports exist only in memory and cannot be resumed after restart.
                    task.state = TaskState::Failed;
                    task.error = Some(AppError::new("E_PLAN_EXPIRED", "cleanup_report_expired"));
                    task.finished_at = Some(now);
                    save_task_on(&tx, &task)?;
                } else if task.state == TaskState::Queued {
                    task.options.quit_running = false;
                    task.options.reopen = false;
                    queued.push(task);
                }
            }
            tx.commit()?;
            Ok(queued)
        })
    }
    /// Deletes these finished records. The caller read the history once and chose them, so a task that finishes in the
    /// meantime is never touched, and neither is one that is queued or running.
    pub fn delete_finished(&self, ids: &[String]) -> Result<u32, AppError> {
        self.with(|c| {
            let tx = c.transaction()?;
            let mut deleted = 0;
            for chunk in ids.chunks(500) {
                let marks = vec!["?"; chunk.len()].join(",");
                // Remove task metadata first, and only for rows the task delete below really
                // removes: a queued or running task must keep its plan and relationships.
                for prefix in [
                    TASK_INSTALL_PLAN_PREFIX,
                    TASK_RETRY_PARENT_PREFIX,
                    MAS_BATCH_PREFIX,
                ] {
                    tx.execute(
                        &format!(
                            "DELETE FROM meta WHERE key IN (SELECT ?1 || id FROM tasks WHERE state IN ('succeeded','failed','canceled') AND id IN ({marks}))"
                        ),
                        rusqlite::params_from_iter(
                            std::iter::once(prefix).chain(chunk.iter().map(String::as_str)),
                        ),
                    )?;
                }
                deleted += tx.execute(
                    &format!(
                        "DELETE FROM tasks WHERE state IN ('succeeded','failed','canceled') AND id IN ({marks})"
                    ),
                    rusqlite::params_from_iter(chunk),
                )? as u32;
            }
            tx.commit()?;
            Ok(deleted)
        })
    }
    pub fn history(&self, query: &HistoryQuery) -> Result<Page<Task>, AppError> {
        if query.limit > 200
            || query.q.as_ref().is_some_and(|q| q.chars().count() > 128)
            || query
                .states
                .iter()
                .any(|s| matches!(s, TaskState::Running | TaskState::Queued))
            || query.from.zip(query.to).is_some_and(|(a, b)| a > b)
        {
            return Err(AppError::new("E_INVALID_ARG", "history_query"));
        }
        if let Some(target) = &query.target {
            if target.kind == TaskKind::Cask {
                crate::brew::args::split_cask_token(&target.token)?;
            } else {
                crate::brew::args::validate_token(&target.token)?;
            }
        }
        let q = query.q.as_ref().map(|q| q.to_lowercase());
        self.with(|connection| {
            let mut where_sql = String::from("state IN ('succeeded','failed','canceled')");
            let mut bind_values: Vec<rusqlite::types::Value> = Vec::new();
            if !query.ops.is_empty() {
                let marks = std::iter::repeat_n("?", query.ops.len())
                    .collect::<Vec<_>>()
                    .join(",");
                where_sql.push_str(&format!(" AND op IN ({marks})"));
                for op in &query.ops {
                    bind_values.push(task_op_str(*op).to_owned().into());
                }
            }
            if !query.states.is_empty() {
                let marks = std::iter::repeat_n("?", query.states.len())
                    .collect::<Vec<_>>()
                    .join(",");
                where_sql.push_str(&format!(" AND state IN ({marks})"));
                for state in &query.states {
                    bind_values.push(task_state_str(*state).to_owned().into());
                }
            }
            if let Some(target) = &query.target {
                where_sql.push_str(" AND kind=? AND token=?");
                bind_values.push(target.kind.as_str().to_owned().into());
                bind_values.push(target.token.clone().into());
            }
            if !query.include_scheduled_updates {
                where_sql.push_str(" AND (op != 'update' OR trigger != 'schedule')");
            }
            if let Some(from) = query.from {
                where_sql.push_str(" AND COALESCE(finished_at, 0) >= ?");
                bind_values.push(from.into());
            }
            if let Some(to) = query.to {
                where_sql.push_str(" AND COALESCE(finished_at, 0) <= ?");
                bind_values.push(to.into());
            }

            if let Some(q) = &q {
                let escaped = q
                    .replace('\\', "\\\\")
                    .replace('%', "\\%")
                    .replace('_', "\\_");
                let matching_names: std::collections::HashSet<(String, String)> = {
                    let mut statement = connection.prepare_cached("SELECT kind,token FROM catalog_items WHERE lower(name) LIKE '%'||?1||'%' ESCAPE '\\' OR EXISTS(SELECT 1 FROM catalog_texts n WHERE n.kind=catalog_items.kind AND n.token=catalog_items.token AND lower(n.display_name) LIKE '%'||?1||'%' ESCAPE '\\')")?;
                    statement
                        .query_map([escaped], |row| Ok((row.get(0)?, row.get(1)?)))?
                        .collect::<rusqlite::Result<_>>()?
                };
                let sql = format!(
                    "SELECT * FROM tasks WHERE {where_sql} ORDER BY finished_at DESC, id DESC"
                );
                let mut stmt = connection.prepare(&sql)?;
                let filtered: Vec<Task> = stmt
                    .query_map(rusqlite::params_from_iter(bind_values.iter()), task_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?
                    .into_iter()
                    .filter(|task| {
                        task.target_name
                            .as_deref()
                            .is_some_and(|name| contains_lowercase(name, q))
                            || task.target.as_ref().is_some_and(|t| {
                                contains_lowercase(&t.token, q)
                                    || matching_names
                                        .contains(&(t.kind.as_str().to_owned(), t.token.clone()))
                            })
                    })
                    .collect();
                let total = filtered.len() as u32;
                let items = filtered
                    .into_iter()
                    .skip(query.offset as usize)
                    .take(query.limit as usize)
                    .collect();
                Ok(Page { total, items })
            } else {
                let count_sql = format!("SELECT COUNT(*) FROM tasks WHERE {where_sql}");
                let total: u32 = connection.query_row(
                    &count_sql,
                    rusqlite::params_from_iter(bind_values.iter()),
                    |r| r.get(0),
                )?;
                if total == 0 || query.limit == 0 {
                    return Ok(Page {
                        total,
                        items: Vec::new(),
                    });
                }
                let page_sql = format!(
                    "SELECT * FROM tasks WHERE {where_sql} ORDER BY finished_at DESC, id DESC LIMIT ? OFFSET ?"
                );
                bind_values.push(i64::from(query.limit).into());
                bind_values.push(i64::from(query.offset).into());
                let mut stmt = connection.prepare(&page_sql)?;
                let items = stmt
                    .query_map(rusqlite::params_from_iter(bind_values.iter()), task_row)?
                    .collect::<rusqlite::Result<Vec<_>>>()?;
                Ok(Page { total, items })
            }
        })
    }
    pub fn prune(&self, now: i64) -> Result<(), AppError> {
        let day = 86_400_000;
        let log_cutoff = now - 90 * day;
        let task_cutoff = now - 730 * day;
        let stale_logs: Vec<(String, String)> = self.with(|c| {
            let mut stmt = c.prepare_cached(
                "SELECT id, log_path FROM tasks WHERE finished_at < ?1 AND log_path IS NOT NULL",
            )?;
            Ok(stmt
                .query_map([log_cutoff], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })?;
        for (_, path) in &stale_logs {
            match std::fs::remove_file(path) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(e.into()),
            }
        }
        self.with(|c| {
            let tx = c.transaction()?;
            if !stale_logs.is_empty() {
                let mut clear_stmt =
                    tx.prepare_cached("UPDATE tasks SET log_path = NULL WHERE id = ?1")?;
                for (id, _) in &stale_logs {
                    clear_stmt.execute([id])?;
                }
            }
            // Task metadata must go before the task rows, while the subquery can still find them.
            for prefix in [
                TASK_INSTALL_PLAN_PREFIX,
                TASK_RETRY_PARENT_PREFIX,
                MAS_BATCH_PREFIX,
            ] {
                tx.execute(
                    "DELETE FROM meta WHERE key IN (SELECT ?1 || id FROM tasks WHERE finished_at < ?2)",
                    params![prefix, task_cutoff],
                )?;
            }
            tx.execute("DELETE FROM tasks WHERE finished_at < ?1", [task_cutoff])?;
            tx.commit()?;
            Ok(())
        })
    }
}

fn save_task_on(c: &Connection, task: &Task) -> Result<(), AppError> {
    let mut stmt = c.prepare_cached(
        "INSERT INTO tasks(id,op,kind,token,options,trigger,state,from_version,to_version,error_code,error_message,exit_code,log_path,created_at,started_at,finished_at,target_name,outcome) VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18) ON CONFLICT(id) DO UPDATE SET state=excluded.state,from_version=excluded.from_version,to_version=excluded.to_version,error_code=excluded.error_code,error_message=excluded.error_message,exit_code=excluded.exit_code,log_path=excluded.log_path,started_at=excluded.started_at,finished_at=excluded.finished_at,target_name=excluded.target_name,outcome=excluded.outcome",
    )?;
    stmt.execute(params![
        task.id,
        task_op_str(task.op),
        task.target.as_ref().map(|t| t.kind.as_str()),
        task.target.as_ref().map(|t| t.token.as_str()),
        serde_json::to_string(&task.options)?,
        task_trigger_str(task.trigger),
        task_state_str(task.state),
        task.from_version,
        task.to_version,
        task.error.as_ref().map(|e| &e.code),
        task.error.as_ref().map(|e| &e.message),
        task.exit_code,
        task.log_path,
        task.created_at,
        task.started_at,
        task.finished_at,
        task.target_name,
        task.outcome
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?
    ])?;
    Ok(())
}

fn contains_lowercase(haystack: &str, needle_lower: &str) -> bool {
    if needle_lower.is_empty() {
        return true;
    }
    if haystack.is_ascii() && needle_lower.is_ascii() {
        let h = haystack.as_bytes();
        let n = needle_lower.as_bytes();
        return h.len() >= n.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n));
    }
    haystack.to_lowercase().contains(needle_lower)
}

fn task_op_str(op: TaskOp) -> &'static str {
    match op {
        TaskOp::Install => "install",
        TaskOp::Upgrade => "upgrade",
        TaskOp::Uninstall => "uninstall",
        TaskOp::RemoveLeftovers => "remove_leftovers",
        TaskOp::Reinstall => "reinstall",
        TaskOp::Pin => "pin",
        TaskOp::Unpin => "unpin",
        TaskOp::Cleanup => "cleanup",
        TaskOp::Clean => "clean",
        TaskOp::Update => "update",
        TaskOp::InstallHomebrew => "install_homebrew",
        TaskOp::AvDbUpdate => "av_db_update",
        TaskOp::Rollback => "rollback",
    }
}

fn parse_task_op(value: &str) -> Option<TaskOp> {
    Some(match value {
        "install" => TaskOp::Install,
        "upgrade" => TaskOp::Upgrade,
        "uninstall" => TaskOp::Uninstall,
        "remove_leftovers" => TaskOp::RemoveLeftovers,
        "reinstall" => TaskOp::Reinstall,
        "pin" => TaskOp::Pin,
        "unpin" => TaskOp::Unpin,
        "cleanup" => TaskOp::Cleanup,
        "clean" => TaskOp::Clean,
        "update" => TaskOp::Update,
        "install_homebrew" => TaskOp::InstallHomebrew,
        "av_db_update" => TaskOp::AvDbUpdate,
        "rollback" => TaskOp::Rollback,
        _ => return None,
    })
}

fn task_trigger_str(trigger: TaskTrigger) -> &'static str {
    match trigger {
        TaskTrigger::Manual => "manual",
        TaskTrigger::Schedule => "schedule",
        TaskTrigger::Deeplink => "deeplink",
        TaskTrigger::Mcp => "mcp",
        TaskTrigger::Bundle => "bundle",
        TaskTrigger::Retry => "retry",
    }
}

fn parse_task_trigger(value: &str) -> Option<TaskTrigger> {
    Some(match value {
        "manual" => TaskTrigger::Manual,
        "schedule" => TaskTrigger::Schedule,
        "deeplink" => TaskTrigger::Deeplink,
        "mcp" => TaskTrigger::Mcp,
        "bundle" => TaskTrigger::Bundle,
        "retry" => TaskTrigger::Retry,
        _ => return None,
    })
}

fn task_state_str(state: TaskState) -> &'static str {
    match state {
        TaskState::Queued => "queued",
        TaskState::Running => "running",
        TaskState::Succeeded => "succeeded",
        TaskState::Failed => "failed",
        TaskState::Canceled => "canceled",
    }
}

fn parse_task_state(value: &str) -> Option<TaskState> {
    Some(match value {
        "queued" => TaskState::Queued,
        "running" => TaskState::Running,
        "succeeded" => TaskState::Succeeded,
        "failed" => TaskState::Failed,
        "canceled" => TaskState::Canceled,
        _ => return None,
    })
}

fn parse_task_kind(value: &str) -> Option<TaskKind> {
    Some(match value {
        "cask" => TaskKind::Cask,
        "formula" => TaskKind::Formula,
        "app" => TaskKind::App,
        "mas" => TaskKind::Mas,
        "link" => TaskKind::Link,
        _ => return None,
    })
}

fn invalid_enum(name: &'static str) -> rusqlite::Error {
    rusqlite::Error::FromSqlConversionFailure(
        0,
        rusqlite::types::Type::Text,
        Box::new(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("invalid task enum: {name}"),
        )),
    )
}

fn task_row(row: &Row<'_>) -> rusqlite::Result<Task> {
    fn parse<T: serde::de::DeserializeOwned>(text: &str) -> rusqlite::Result<T> {
        serde_json::from_str(text).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(0, rusqlite::types::Type::Text, Box::new(e))
        })
    }
    let kind = row.get_ref("kind")?.as_str_or_null()?;
    let token: Option<String> = row.get("token")?;
    let target = match (kind, token) {
        (Some(kind), Some(token)) => Some(TaskTarget {
            kind: parse_task_kind(kind).ok_or_else(|| invalid_enum("kind"))?,
            token,
        }),
        _ => None,
    };
    let op_raw = row.get_ref("op")?.as_str()?;
    let trigger_raw = row.get_ref("trigger")?.as_str()?;
    let state_raw = row.get_ref("state")?.as_str()?;
    let options_raw = row.get_ref("options")?.as_str()?;
    let outcome_raw = row.get_ref("outcome")?.as_str_or_null()?;
    let code: Option<String> = row.get("error_code")?;
    Ok(Task {
        target_name: row.get("target_name")?,
        outcome: outcome_raw.map(parse).transpose()?,
        id: row.get("id")?,
        op: parse_task_op(op_raw).ok_or_else(|| invalid_enum("op"))?,
        target,
        options: parse(options_raw)?,
        trigger: parse_task_trigger(trigger_raw).ok_or_else(|| invalid_enum("trigger"))?,
        state: parse_task_state(state_raw).ok_or_else(|| invalid_enum("state"))?,
        phase: None,
        download: TaskDownload::default(),
        percent: None,
        bytes_done: None,
        bytes_total: None,
        speed_bps: None,
        step_index: None,
        step_count: None,
        from_version: row.get("from_version")?,
        to_version: row.get("to_version")?,
        error: code.map(|code| AppError {
            code,
            message: row.get("error_message").unwrap_or_default(),
            detail: None,
        }),
        exit_code: row.get("exit_code")?,
        log_path: row.get("log_path")?,
        created_at: row.get("created_at")?,
        started_at: row.get("started_at")?,
        finished_at: row.get("finished_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_task(
        id: &str,
        op: TaskOp,
        state: TaskState,
        target: Option<(&str, TaskKind)>,
        created_at: i64,
        finished_at: Option<i64>,
    ) -> Task {
        Task {
            id: id.into(),
            op,
            target: target.map(|(token, kind)| TaskTarget {
                kind,
                token: token.into(),
            }),
            target_name: target.map(|(token, _)| format!("Display {token}")),
            options: TaskOptions::default(),
            trigger: TaskTrigger::Manual,
            state,
            phase: None,
            download: TaskDownload::default(),
            percent: None,
            bytes_done: None,
            bytes_total: None,
            speed_bps: None,
            step_index: None,
            step_count: None,
            from_version: None,
            to_version: Some("1.0.0".into()),
            error: (state == TaskState::Failed).then(|| AppError::new("E_FAIL", "boom")),
            outcome: None,
            exit_code: Some(if state == TaskState::Succeeded { 0 } else { 1 }),
            log_path: None,
            created_at,
            started_at: Some(created_at),
            finished_at,
        }
    }

    #[test]
    fn sql_pushdown_history_latest_failed_and_recover_preserve_semantics() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(&dir.path().join("test.db")).unwrap();

        let t1 = sample_task(
            "t1",
            TaskOp::Install,
            TaskState::Failed,
            Some(("firefox", TaskKind::Cask)),
            100,
            Some(150),
        );
        let t2 = sample_task(
            "t2",
            TaskOp::Install,
            TaskState::Failed,
            Some(("firefox", TaskKind::Cask)),
            200,
            Some(250),
        );
        let t3 = sample_task(
            "t3",
            TaskOp::Upgrade,
            TaskState::Succeeded,
            Some(("ripgrep", TaskKind::Formula)),
            300,
            Some(350),
        );
        let t4 = sample_task(
            "t4",
            TaskOp::Install,
            TaskState::Running,
            Some(("vlc", TaskKind::Cask)),
            400,
            None,
        );
        let t5 = sample_task(
            "t5",
            TaskOp::Upgrade,
            TaskState::Queued,
            Some(("jq", TaskKind::Formula)),
            500,
            None,
        );

        for task in [&t1, &t2, &t3, &t4, &t5] {
            db.save_task(task).unwrap();
        }

        let target = TaskTarget {
            kind: TaskKind::Cask,
            token: "firefox".into(),
        };
        assert_eq!(
            db.latest_failed_task_id(TaskOp::Install, Some(&target))
                .unwrap()
                .as_deref(),
            Some("t2")
        );

        let page = db
            .history(&HistoryQuery {
                q: None,
                ops: vec![],
                states: vec![],
                target: None,
                include_scheduled_updates: false,
                from: None,
                to: None,
                limit: 2,
                offset: 0,
            })
            .unwrap();
        assert_eq!(page.total, 3);
        assert_eq!(
            page.items.iter().map(|t| t.id.as_str()).collect::<Vec<_>>(),
            vec!["t3", "t2"]
        );

        let recovered = db.recover_tasks(999).unwrap();
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].id, "t5");
        let interrupted = db.task("t4").unwrap().unwrap();
        assert_eq!(interrupted.state, TaskState::Failed);
        assert_eq!(interrupted.finished_at, Some(999));
    }
}
