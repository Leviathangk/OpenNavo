//! Fixed native commands with separate, bounded output streams and streaming line support.
use crate::AppError;
use std::{
    io::{BufRead, BufReader, Read},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const LIMIT: u64 = 4 * 1024 * 1024;
const TRUNCATED_KEEP: usize = 64 * 1024;
const MAX_LINE_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub struct Output {
    pub code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
}
impl Output {
    /// Only for human-readable diagnostics, including tools such as codesign
    /// and spctl whose result is written to stderr. Do not use this for XML,
    /// file lists, numbers or other structured stdout formats.
    pub fn text(&self) -> String {
        [self.stdout.trim_end(), self.stderr.trim_end()]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join("\n")
    }
    pub fn success(self) -> Result<Self, AppError> {
        if self.code == Some(0) {
            Ok(self)
        } else {
            Err(AppError::new("E_UNKNOWN", "command_exit").with_detail(
                serde_json::json!({
                    "exitCode": self.code,
                    "stdout": self.stdout.chars().take(4096).collect::<String>(),
                    "stderr": self.stderr.chars().take(4096).collect::<String>()
                })
                .to_string(),
            ))
        }
    }
}
struct OwnedChild(Child);
impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn program_label(program: &str) -> &str {
    Path::new(program)
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or(program)
}

fn first_flag<'a>(args: &[&'a str]) -> Option<&'a str> {
    args.iter().copied().find(|a| a.starts_with('-'))
}

fn drain_bounded<R: Read>(
    mut reader: R,
    keep_limit: usize,
) -> Result<(Vec<u8>, u64), std::io::Error> {
    let mut kept = Vec::new();
    let mut total: u64 = 0;
    let mut buf = [0u8; 8192];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if kept.len() < keep_limit {
            let take = (keep_limit - kept.len()).min(n);
            kept.extend_from_slice(&buf[..take]);
        }
    }
    Ok((kept, total))
}

/// Run a command with strict 4 MiB stdout/stderr limits (for structured documents like XML plists or
/// signature descriptions where oversized output is abnormal and must not be parsed truncated).
pub fn output(program: &str, args: &[&str], timeout: Duration) -> Result<Output, AppError> {
    let mut child = OwnedChild(
        Command::new(program)
            .args(args)
            // Keep diagnostics predictable without escaping UTF-8 archive paths.
            .env("LC_ALL", "en_US.UTF-8")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?,
    );
    let read = |pipe: Box<dyn Read + Send>| {
        std::thread::spawn(move || {
            let mut bytes = Vec::new();
            pipe.take(LIMIT + 1).read_to_end(&mut bytes)?;
            Ok::<_, std::io::Error>(bytes)
        })
    };
    let out =
        read(Box::new(child.0.stdout.take().ok_or_else(|| {
            AppError::new("E_UNKNOWN", "command_stdout")
        })?));
    let err =
        read(Box::new(child.0.stderr.take().ok_or_else(|| {
            AppError::new("E_UNKNOWN", "command_stderr")
        })?));
    let start = Instant::now();
    let mut poll_sleep = Duration::from_micros(200);
    let status = loop {
        if let Some(status) = child.0.try_wait()?
            && out.is_finished()
            && err.is_finished()
        {
            break status;
        }
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            return Err(AppError::new("E_TIMEOUT", "command_timeout").with_detail(
                serde_json::json!({
                    "program": program_label(program),
                    "flag": first_flag(args),
                    "timeoutMs": timeout.as_millis() as u64,
                })
                .to_string(),
            ));
        }
        let remaining = timeout.saturating_sub(elapsed);
        std::thread::sleep(poll_sleep.min(remaining));
        poll_sleep = (poll_sleep * 2).min(Duration::from_millis(10));
    };
    let bytes = out
        .join()
        .map_err(|_| AppError::new("E_UNKNOWN", "command_reader"))??;
    let error = err
        .join()
        .map_err(|_| AppError::new("E_UNKNOWN", "command_reader"))??;
    if bytes.len() as u64 > LIMIT || error.len() as u64 > LIMIT {
        return Err(
            AppError::new("E_UNKNOWN", "command_output_limit").with_detail(
                serde_json::json!({
                    "program": program_label(program),
                    "flag": first_flag(args),
                    "stdoutBytes": bytes.len(),
                    "stderrBytes": error.len(),
                    "limitBytes": LIMIT,
                })
                .to_string(),
            ),
        );
    }
    Ok(Output {
        code: status.code(),
        stdout: String::from_utf8_lossy(&bytes).into_owned(),
        stderr: String::from_utf8_lossy(&error).into_owned(),
    })
}

/// Run a command whose exit status or leading diagnostic lines matter (e.g. `installer`, `ditto`,
/// `tar -xf`, `pkgutil --expand`, `codesign --verify`, `spctl --assess`). Drains both pipes to EOF
/// without failing on large output, retaining up to 64 KiB of each stream for diagnostics.
pub fn output_truncated(
    program: &str,
    args: &[&str],
    timeout: Duration,
) -> Result<Output, AppError> {
    let mut child = OwnedChild(
        Command::new(program)
            .args(args)
            .env("LC_ALL", "en_US.UTF-8")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?,
    );
    let out_pipe = child
        .0
        .stdout
        .take()
        .ok_or_else(|| AppError::new("E_UNKNOWN", "command_stdout"))?;
    let err_pipe = child
        .0
        .stderr
        .take()
        .ok_or_else(|| AppError::new("E_UNKNOWN", "command_stderr"))?;
    let out = std::thread::spawn(move || drain_bounded(out_pipe, TRUNCATED_KEEP));
    let err = std::thread::spawn(move || drain_bounded(err_pipe, TRUNCATED_KEEP));
    let start = Instant::now();
    let mut poll_sleep = Duration::from_micros(200);
    let status = loop {
        if let Some(status) = child.0.try_wait()?
            && out.is_finished()
            && err.is_finished()
        {
            break status;
        }
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            return Err(AppError::new("E_TIMEOUT", "command_timeout").with_detail(
                serde_json::json!({
                    "program": program_label(program),
                    "flag": first_flag(args),
                    "timeoutMs": timeout.as_millis() as u64,
                })
                .to_string(),
            ));
        }
        let remaining = timeout.saturating_sub(elapsed);
        std::thread::sleep(poll_sleep.min(remaining));
        poll_sleep = (poll_sleep * 2).min(Duration::from_millis(10));
    };
    let (bytes, _) = out
        .join()
        .map_err(|_| AppError::new("E_UNKNOWN", "command_reader"))??;
    let (error, _) = err
        .join()
        .map_err(|_| AppError::new("E_UNKNOWN", "command_reader"))??;
    Ok(Output {
        code: status.code(),
        stdout: String::from_utf8_lossy(&bytes).into_owned(),
        stderr: String::from_utf8_lossy(&error).into_owned(),
    })
}

/// Stream stdout line-by-line in O(1) memory (for large file listings such as `pkgutil --payload-files`,
/// `tar -tf`, or `pkgutil --files`), draining stderr into a bounded 64 KiB buffer. Stops and kills the
/// child immediately if `on_line` returns `Err`, a line exceeds 64 KiB, `max_lines` is exceeded, or
/// `timeout` elapses.
pub fn stream_stdout_lines<S, F>(
    program: &str,
    args: &[&str],
    timeout: Duration,
    max_lines: usize,
    mut state: S,
    mut on_line: F,
) -> Result<S, AppError>
where
    S: Send + 'static,
    F: FnMut(&mut S, &str) -> Result<(), AppError> + Send + 'static,
{
    let mut child = OwnedChild(
        Command::new(program)
            .args(args)
            .env("LC_ALL", "en_US.UTF-8")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()?,
    );
    let out_pipe = child
        .0
        .stdout
        .take()
        .ok_or_else(|| AppError::new("E_UNKNOWN", "command_stdout"))?;
    let err_pipe = child
        .0
        .stderr
        .take()
        .ok_or_else(|| AppError::new("E_UNKNOWN", "command_stderr"))?;
    let aborted = Arc::new(AtomicBool::new(false));
    let aborted_reader = aborted.clone();
    let label = program_label(program).to_owned();
    let flag = first_flag(args).map(str::to_owned);
    let out = std::thread::spawn(move || -> Result<S, AppError> {
        let mut reader = BufReader::new(out_pipe);
        let mut buf = Vec::new();
        let mut lines = 0usize;
        loop {
            buf.clear();
            let mut total = 0usize;
            let mut saw_newline = false;
            loop {
                let chunk = reader.fill_buf()?;
                if chunk.is_empty() {
                    break;
                }
                let take = if let Some(pos) = chunk.iter().position(|&b| b == b'\n') {
                    saw_newline = true;
                    pos + 1
                } else {
                    chunk.len()
                };
                total = total.saturating_add(take);
                if total > MAX_LINE_BYTES {
                    aborted_reader.store(true, Ordering::Release);
                    return Err(
                        AppError::new("E_UNKNOWN", "command_output_limit").with_detail(
                            serde_json::json!({
                                "program": label,
                                "flag": flag,
                                "lineBytes": total,
                                "limitBytes": MAX_LINE_BYTES,
                            })
                            .to_string(),
                        ),
                    );
                }
                buf.extend_from_slice(&chunk[..take]);
                reader.consume(take);
                if saw_newline {
                    break;
                }
            }
            if buf.is_empty() {
                break;
            }
            lines += 1;
            if lines > max_lines {
                aborted_reader.store(true, Ordering::Release);
                return Err(
                    AppError::new("E_UNKNOWN", "command_output_limit").with_detail(
                        serde_json::json!({
                            "program": label,
                            "flag": flag,
                            "lines": lines,
                            "maxLines": max_lines,
                        })
                        .to_string(),
                    ),
                );
            }
            if buf.last() == Some(&b'\n') {
                buf.pop();
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            let line = String::from_utf8_lossy(&buf);
            if let Err(error) = on_line(&mut state, &line) {
                aborted_reader.store(true, Ordering::Release);
                return Err(error);
            }
        }
        Ok(state)
    });
    let err = std::thread::spawn(move || drain_bounded(err_pipe, TRUNCATED_KEEP));
    let start = Instant::now();
    let mut poll_sleep = Duration::from_micros(200);
    let status = loop {
        if aborted.load(Ordering::Acquire) && out.is_finished() {
            // Stop the child immediately before returning the callback/limit error.
            // Do not block on `err.join()` in case a descendant holds stderr open.
            drop(child);
            return out
                .join()
                .map_err(|_| AppError::new("E_UNKNOWN", "command_reader"))?;
        }
        if let Some(status) = child.0.try_wait()?
            && out.is_finished()
            && err.is_finished()
        {
            break status;
        }
        let elapsed = start.elapsed();
        if elapsed >= timeout {
            return Err(AppError::new("E_TIMEOUT", "command_timeout").with_detail(
                serde_json::json!({
                    "program": program_label(program),
                    "flag": first_flag(args),
                    "timeoutMs": timeout.as_millis() as u64,
                })
                .to_string(),
            ));
        }
        let remaining = timeout.saturating_sub(elapsed);
        std::thread::sleep(poll_sleep.min(remaining));
        poll_sleep = (poll_sleep * 2).min(Duration::from_millis(10));
    };
    let stream_res = out
        .join()
        .map_err(|_| AppError::new("E_UNKNOWN", "command_reader"))?;
    let (stderr_bytes, _) = err
        .join()
        .map_err(|_| AppError::new("E_UNKNOWN", "command_reader"))??;
    let state = stream_res?;
    if status.code() != Some(0) {
        return Err(AppError::new("E_UNKNOWN", "command_exit").with_detail(
            serde_json::json!({
                "program": program_label(program),
                "flag": first_flag(args),
                "exitCode": status.code(),
                "stdout": "",
                "stderr": String::from_utf8_lossy(&stderr_bytes)
                    .chars()
                    .take(4096)
                    .collect::<String>(),
            })
            .to_string(),
        ));
    }
    Ok(state)
}
