use super::super::types::*;
use super::{
    bridge,
    control::{Reply, Request},
    hardware::Family,
};
use crate::AppError;
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
pub trait Transport: Send {
    fn state(&self) -> FanHelperState;
    fn install(&mut self) -> Result<(), AppError>;
    fn uninstall(&mut self) -> Result<(), AppError>;
    fn exchange(&mut self, request: Request) -> Result<Reply, AppError>;
    /// Additional probes `(retries, interval)` after `install()` while a freshly registered,
    /// already-approved daemon finishes starting up.
    fn startup_wait(&self) -> (usize, Duration) {
        (0, Duration::ZERO)
    }
}
/// Negative domain-aware codes returned by `fan_bridge.m` (`on_service_change`).
pub const SERVICE_ERR_INVALID_SIGNATURE: i32 = -2;
pub const SERVICE_ERR_NOT_FOUND: i32 = -3;
pub const SERVICE_ERR_TIMEOUT: i32 = -4;

pub fn service_state(bundled: bool, raw: i32) -> FanHelperState {
    if !bundled {
        return FanHelperState::NotInstalled;
    }
    match raw {
        0 => FanHelperState::NotInstalled,
        1 => FanHelperState::Enabled,
        2 => FanHelperState::RequiresApproval,
        // notFound (3) is a lookup/registration error, not evidence it was never installed.
        _ => FanHelperState::Error,
    }
}
pub fn service_error(action: &'static str, code: i32) -> AppError {
    if code == SERVICE_ERR_INVALID_SIGNATURE {
        AppError::new("E_FAN_UNAUTHORIZED", action)
    } else {
        AppError::new("E_FAN_HELPER_UNAVAILABLE", action)
    }
}
pub fn unregister_outcome(code: i32) -> Result<(), AppError> {
    if code == 0 || code == SERVICE_ERR_NOT_FOUND {
        if code == SERVICE_ERR_NOT_FOUND {
            log::info!("Fan helper was already absent during unregistration; continuing");
        }
        Ok(())
    } else {
        log::warn!("Fan helper unregistration failed: SMAppService error {code}");
        Err(service_error("unregister", code))
    }
}
pub struct NativeTransport;
impl Transport for NativeTransport {
    fn state(&self) -> FanHelperState {
        #[cfg(target_os = "macos")]
        {
            if unsafe { bridge::on_helper_bundled() } != 1 {
                return FanHelperState::NotInstalled;
            }
            service_state(true, unsafe { bridge::on_service_status() })
        }
        #[cfg(not(target_os = "macos"))]
        {
            FanHelperState::Unsupported
        }
    }
    fn install(&mut self) -> Result<(), AppError> {
        #[cfg(target_os = "macos")]
        {
            if unsafe { bridge::on_helper_bundled() } != 1 {
                return Err(AppError::new("E_FAN_HELPER_UNSIGNED", "helper_bundle"));
            }
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(6);
            register(
                || unsafe { bridge::on_service_change(1) },
                || self.state(),
                || {
                    let more = std::time::Instant::now() < deadline;
                    if more {
                        std::thread::sleep(std::time::Duration::from_millis(250));
                    }
                    more
                },
            )
            .map_err(|code| {
                log::warn!("Fan helper registration failed: SMAppService error {code}");
                service_error("register", code)
            })
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(unavailable())
        }
    }
    fn uninstall(&mut self) -> Result<(), AppError> {
        #[cfg(target_os = "macos")]
        {
            unregister_outcome(unsafe { bridge::on_service_change(0) })
        }
        #[cfg(not(target_os = "macos"))]
        {
            Err(unavailable())
        }
    }
    fn startup_wait(&self) -> (usize, Duration) {
        (12, Duration::from_millis(250))
    }
    fn exchange(&mut self, request: Request) -> Result<Reply, AppError> {
        #[cfg(target_os = "macos")]
        unsafe {
            let json =
                std::ffi::CString::new(serde_json::to_string(&request).map_err(|_| unavailable())?)
                    .map_err(|_| unavailable())?;
            let response = bridge::on_xpc_exchange(json.as_ptr());
            if response.is_null() {
                return Err(unavailable());
            }
            let value = serde_json::from_slice::<Result<Reply, AppError>>(
                std::ffi::CStr::from_ptr(response).to_bytes(),
            )
            .map_err(|_| unavailable());
            bridge::on_bridge_free(response);
            value?
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = request;
            Err(unavailable())
        }
    }
}
pub fn unavailable() -> AppError {
    AppError::new("E_FAN_HELPER_UNAVAILABLE", "xpc")
}
/// Registers the helper; `attempt` returns 0 or the SMAppService error code. Right after an unregister
/// (reinstall), launchd is still stopping the old job and refuses the new one ("not allowed to bootstrap") while
/// the state already reads not installed. The old helper exits on its next one-second tick, or launchd kills it
/// after its 5 s exit timeout, so `wait` pauses before each new attempt until that has surely passed.
pub fn register(
    mut attempt: impl FnMut() -> i32,
    state: impl Fn() -> FanHelperState,
    mut wait: impl FnMut() -> bool,
) -> Result<(), i32> {
    loop {
        let code = attempt();
        if code == 0 {
            return Ok(());
        }
        if code == SERVICE_ERR_INVALID_SIGNATURE {
            return Err(code);
        }
        match state() {
            // A daemon's first registration reports an error while macOS waits for the user's approval.
            FanHelperState::RequiresApproval | FanHelperState::Enabled => return Ok(()),
            FanHelperState::NotInstalled => {
                if !wait() {
                    return Err(code);
                }
            }
            _ => return Err(code),
        }
    }
}
pub type Changed = Arc<dyn Fn(FanChange) + Send + Sync>;
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Session {
    /// No session reset has reached the helper yet; send Reset on the next start_session.
    Unstarted,
    /// A Reset reached the helper, but its reply either returned E_FAN_WRITE_FAILED (restore failed
    /// or post-reset readback failed) or still showed a manual fan. Re-check actual fan modes on the
    /// next Status reply: finish once all fans read Auto, or retry Reset if any fan is still Manual.
    PendingConfirm,
    /// Session reset has been confirmed automatic.
    Started,
}
pub struct Client<T: Transport> {
    pub transport: T,
    pub support: FanControlSupport,
    epoch: Option<u64>,
    sequence: u64,
    sink: Changed,
    session: Session,
    silent: bool,
    /// The service state as last read; heartbeats reuse it between launchd queries.
    known: Option<FanHelperState>,
    ticks: u32,
}
/// Heartbeats between launchd queries: about a minute at the five-second tick.
pub const STATE_EVERY: u32 = 12;
/// A helper from an older build (still running after an update) reports a write with the reading from before it, and
/// that reply is what the App shows and saves as "restore last". Read the state again while it catches up — the App-side
/// counterpart of the current helper's own readback before it answers, with the same budget (`CONFIRM_BUDGET`).
const SETTLE_READS: u32 = 20;
const SETTLE_INTERVAL: Duration = Duration::from_millis(50);
/// The target the helper writes for `rpm` on `fan`; `None` for an impossible range.
fn clamped_target(fan: &FanState, rpm: u32) -> Option<u32> {
    let min = fan.min_rpm.max(1);
    (min <= fan.max_rpm).then(|| rpm.clamp(min, fan.max_rpm))
}
/// Whether every fan is present and reported in automatic mode.
fn all_auto(fans: &[FanState]) -> bool {
    !fans.is_empty() && fans.iter().all(|fan| fan.mode == FanMode::Auto)
}
/// Whether every fan the command targets reports `check` (and a named fan is present at all).
fn confirms(fans: &[FanState], id: Option<u32>, check: impl Fn(&FanState) -> bool) -> bool {
    let mut found = id.is_none();
    fans.iter()
        .filter(|fan| id.is_none_or(|id| fan.id == id))
        .all(|fan| {
            found = true;
            check(fan)
        })
        && found
}
impl<T: Transport> Client<T> {
    pub fn new(transport: T, support: FanControlSupport, sink: Changed) -> Self {
        Self {
            transport,
            support,
            epoch: None,
            sequence: 0,
            sink,
            session: Session::Unstarted,
            silent: false,
            known: None,
            ticks: 0,
        }
    }
    pub fn allowed(&self) -> bool {
        super::super::manual_allowed(self.support)
    }
    /// Each SMAppService query makes smd validate OpenNavo's signature again.
    fn state(&mut self) -> FanHelperState {
        let state = self.transport.state();
        self.known = Some(state);
        state
    }
    fn enabled(&mut self) -> Result<(), AppError> {
        if self.state() != FanHelperState::Enabled {
            Err(AppError::new("E_FAN_HELPER_NOT_ENABLED", "helper"))
        } else {
            Ok(())
        }
    }
    /// Advances the cursor and returns the reasons the reply records for the first time.
    fn record(&mut self, reply: &Reply) -> Vec<FanReason> {
        if self.epoch != Some(reply.epoch) {
            self.sequence = 0;
            self.epoch = Some(reply.epoch);
        }
        let mut reasons = vec![];
        for event in &reply.changes {
            if event.sequence > self.sequence {
                reasons.push(event.reason);
                self.sequence = event.sequence;
            }
        }
        self.sequence = self.sequence.max(reply.sequence);
        reasons
    }
    fn consume(&mut self, reply: &Reply) {
        for reason in self.record(reply) {
            (self.sink)(FanChange {
                fans: reply.fans.clone(),
                reason,
            });
        }
    }
    fn send(&mut self, request: Request) -> Result<Reply, AppError> {
        self.enabled()?;
        self.exchange(request)
    }
    /// For a caller that has just seen the helper enabled.
    fn exchange(&mut self, request: Request) -> Result<Reply, AppError> {
        let reply = self.transport.exchange(request)?;
        self.consume(&reply);
        Ok(reply)
    }
    fn status_once(&mut self) -> (FanHelperState, FanHelperStatus) {
        let raw = self.state();
        let mut status = raw;
        if self.support == FanControlSupport::Unsupported {
            status = FanHelperState::Unsupported;
        }
        if status == FanHelperState::Enabled && !self.answered() {
            status = FanHelperState::Error;
        }
        (
            raw,
            FanHelperStatus {
                status,
                support: self.support,
                manual_allowed: self.allowed(),
            },
        )
    }
    pub fn status(&mut self) -> Result<FanHelperStatus, AppError> {
        Ok(self.status_once().1)
    }
    /// The background tick: keeps an enabled helper's session alive (its watchdog restores
    /// automatic control after 15 s without a message) and collects its safety events.
    /// An answering helper, or none at all, is looked up only every `STATE_EVERY` ticks;
    /// the tick used to ask launchd three times. A failed exchange, a pending approval or
    /// a lookup error is read again every tick, as before. Commands and `status` read the
    /// state themselves, and what they read applies here at once.
    pub fn heartbeat(&mut self) {
        if self.support == FanControlSupport::Unsupported {
            return;
        }
        let known = match self.known {
            Some(FanHelperState::Enabled) => self.known,
            // Nothing of ours is running: only this App's own install registers the helper.
            Some(FanHelperState::NotInstalled) if self.session == Session::Unstarted => self.known,
            _ => None,
        };
        let state = match known {
            Some(state) if !self.ticks.is_multiple_of(STATE_EVERY) => state,
            _ => self.state(),
        };
        self.ticks = self.ticks.wrapping_add(1);
        if state == FanHelperState::Enabled {
            self.answered();
        }
    }
    /// Approved but not answering (it failed to start, or was replaced): say so instead of
    /// failing the query, once, and ask launchd again next time.
    fn answered(&mut self) -> bool {
        let answer = self.start_session(false);
        let reachable = match &answer {
            Ok(()) => true,
            // The helper answered and armed its own watchdog recovery (`restore_pending`); an SMC write
            // failure does not mean the daemon is unreachable or needs reinstalling.
            Err(error) if error.code == "E_FAN_WRITE_FAILED" => true,
            Err(error) => {
                if !self.silent {
                    log::warn!("Fan helper is enabled but not answering: {}", error.code);
                }
                false
            }
        };
        self.silent = !reachable;
        if self.silent {
            self.known = None;
        }
        reachable
    }
    fn start_session(&mut self, checked: bool) -> Result<(), AppError> {
        let status = Request::Status {
            after: self.sequence,
            epoch: self.epoch,
        };
        let reply = if checked {
            self.send(status)?
        } else {
            self.exchange(status)?
        };
        // A fresh App session always starts in automatic, including a still-running helper.
        // After an unconfirmed or failed Reset, confirm the actual fan modes once Status succeeds:
        // stop retrying when every fan reads Auto, and retry Reset if any fan is still Manual.
        let needs_reset = match self.session {
            Session::Started => false,
            Session::Unstarted => true,
            Session::PendingConfirm => {
                if all_auto(&reply.fans) {
                    self.session = Session::Started;
                    false
                } else {
                    true
                }
            }
        };
        if needs_reset {
            match self.transport.exchange(Request::Reset {
                reason: FanReason::User,
            }) {
                Ok(reset_reply) => {
                    let mut reasons = self.record(&reset_reply);
                    if all_auto(&reset_reply.fans) {
                        for reason in reasons {
                            (self.sink)(FanChange {
                                fans: reset_reply.fans.clone(),
                                reason,
                            });
                        }
                        self.session = Session::Started;
                    } else if checked {
                        // A user command is about to run: settle a lagging reset reply before proceeding so
                        // a later heartbeat cannot mistake the user's new manual mode for an unfinished reset.
                        let (fans, more, confirmed) = self.settle(reset_reply.fans, all_auto);
                        reasons.extend(more);
                        for reason in reasons {
                            (self.sink)(FanChange {
                                fans: fans.clone(),
                                reason,
                            });
                        }
                        if confirmed {
                            self.session = Session::Started;
                        } else {
                            self.session = Session::PendingConfirm;
                            return Err(super::super::smc::error());
                        }
                    } else {
                        for reason in reasons {
                            (self.sink)(FanChange {
                                fans: reset_reply.fans.clone(),
                                reason,
                            });
                        }
                        self.session = Session::PendingConfirm;
                    }
                }
                // The Reset reached the helper, but either restore failed or post-reset readback failed.
                // Wait for the next Status reply to verify actual fan modes instead of blindly looping Reset.
                Err(error) if error.code == "E_FAN_WRITE_FAILED" => {
                    self.session = Session::PendingConfirm;
                    return Err(error);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
    pub fn poll(&mut self) -> Result<Reply, AppError> {
        self.send(Request::Status {
            after: self.sequence,
            epoch: self.epoch,
        })
    }
    fn manual_gate(&self) -> Result<(), AppError> {
        if !self.allowed() {
            Err(AppError::new("E_FAN_UNSUPPORTED", "fan_control"))
        } else {
            Ok(())
        }
    }
    pub fn install(&mut self) -> Result<FanHelperStatus, AppError> {
        self.manual_gate()?;
        self.transport.install()?;
        self.known = None;
        self.session = Session::Unstarted;
        self.silent = false;
        let (retries, interval) = self.transport.startup_wait();
        let deadline = std::time::Instant::now() + Duration::from_secs(3);
        let mut attempts = 0;
        loop {
            let (raw, status) = self.status_once();
            if status.status != FanHelperState::Error
                || raw != FanHelperState::Enabled
                || attempts >= retries
            {
                return Ok(status);
            }
            let now = std::time::Instant::now();
            if !interval.is_zero() && now >= deadline {
                return Ok(status);
            }
            attempts += 1;
            if !interval.is_zero() {
                std::thread::sleep(interval.min(deadline - now));
            }
        }
    }
    pub fn uninstall(&mut self) -> Result<(), AppError> {
        match self.state() {
            FanHelperState::NotInstalled => return Ok(()),
            FanHelperState::Enabled => {
                let status = Request::Status {
                    after: self.sequence,
                    epoch: self.epoch,
                };
                match self
                    .exchange(status)
                    .and_then(|_| self.exchange(Request::Uninstall))
                {
                    Ok(_) => {}
                    // It answered but could not restore automatic control: keep it, its watchdog keeps retrying.
                    Err(error) if error.code == "E_FAN_WRITE_FAILED" => return Err(error),
                    // Not answering or rejecting us (e.g. stale helper after an update): launchd stops it on
                    // unregister, and it hands the fans back on SIGTERM.
                    Err(error) => {
                        log::warn!(
                            "Fan helper did not confirm the uninstall ({}); unregistering anyway",
                            error.code
                        );
                    }
                }
            }
            _ => {}
        }
        self.transport.uninstall()?;
        self.known = None;
        self.session = Session::Unstarted;
        self.silent = false;
        Ok(())
    }
    /// Reads the state again while a write's reply still shows the state before it. A current helper confirms the
    /// write itself, so this costs nothing; an older helper's reply is replaced before the App saves it. Returns the
    /// last state read, the safety events seen meanwhile, and whether the requested state was seen at all.
    fn settle(
        &mut self,
        mut fans: Vec<FanState>,
        mut settled: impl FnMut(&[FanState]) -> bool,
    ) -> (Vec<FanState>, Vec<FanReason>, bool) {
        let mut reasons = vec![];
        for _ in 0..SETTLE_READS {
            if settled(&fans) {
                return (fans, reasons, true);
            }
            std::thread::sleep(SETTLE_INTERVAL);
            let status = Request::Status {
                after: self.sequence,
                epoch: self.epoch,
            };
            match self.transport.exchange(status) {
                Ok(reply) => {
                    reasons.extend(self.record(&reply));
                    fans = reply.fans;
                }
                Err(_) => break,
            }
        }
        let confirmed = settled(&fans);
        (fans, reasons, confirmed)
    }
    /// A write is published only once the state it asked for is visible, so neither the sampler nor the windows cache
    /// the reading from before it. A write that cannot be sent may still have landed, so it is never retried.
    fn write(
        &mut self,
        request: Request,
        settled: impl FnMut(&[FanState]) -> bool,
    ) -> Result<Vec<FanState>, AppError> {
        self.enabled()?;
        let reply = match self.transport.exchange(request) {
            Ok(reply) => reply,
            Err(error) => return self.hand_back(vec![], error),
        };
        let mut reasons = self.record(&reply);
        let (fans, more, confirmed) = self.settle(reply.fans, settled);
        reasons.extend(more);
        if !confirmed {
            return self.hand_back(reasons, super::super::smc::error());
        }
        for reason in reasons {
            (self.sink)(FanChange {
                fans: fans.clone(),
                reason,
            });
        }
        self.session = Session::Started;
        Ok(fans)
    }
    /// An unconfirmed write hands the fans back to the system, as the helper does for its own, and publishes the
    /// events with the reading of that hand-back. The wire protocol only accepts a user, app-quit or sleep reset
    /// reason — `write_failed` is the helper's own internal one — so an older helper gets a user hand-back.
    fn hand_back(
        &mut self,
        mut reasons: Vec<FanReason>,
        failure: AppError,
    ) -> Result<Vec<FanState>, AppError> {
        if let Err(error) = self.poll() {
            log::warn!(
                "Fan helper did not answer status before hand-back: {} (write: {})",
                error.code,
                failure.code
            );
            // Reset was never sent because the status poll failed (even on E_FAN_WRITE_FAILED from a failed
            // read), so the next heartbeat must retry the session reset.
            self.session = Session::Unstarted;
            return Err(failure);
        }
        let fans = match self.send(Request::Reset {
            reason: FanReason::User,
        }) {
            // The reset reply can lag like the write's did; settle it before publishing the hand-back.
            Ok(reply) => {
                let (fans, more, confirmed) = self.settle(reply.fans, all_auto);
                reasons.extend(more);
                if !confirmed {
                    // Not visible yet: a fresh session resets the helper again on the next heartbeat.
                    self.session = Session::Unstarted;
                } else {
                    self.session = Session::Started;
                }
                fans
            }
            Err(error) => {
                log::warn!(
                    "Fan helper did not hand the fans back after an unconfirmed write: {} (write: {})",
                    error.code,
                    failure.code
                );
                // Reset reached the helper and returned E_FAN_WRITE_FAILED (either restore failed or the
                // post-reset readback failed): verify actual fan modes on the next Status reply and retry
                // Reset if any fan is still Manual. For any other error, force Reset on the next heartbeat.
                self.session = if error.code == "E_FAN_WRITE_FAILED" {
                    Session::PendingConfirm
                } else {
                    Session::Unstarted
                };
                return Err(failure);
            }
        };
        // The reset's own reply may have shown the state before it, so the settled reading is published again.
        reasons.push(FanReason::User);
        for reason in reasons {
            (self.sink)(FanChange {
                fans: fans.clone(),
                reason,
            });
        }
        Err(failure)
    }
    pub fn mode(&mut self, id: Option<u32>, mode: FanMode) -> Result<Vec<FanState>, AppError> {
        if mode == FanMode::Manual {
            self.manual_gate()?;
        }
        // The first command must still reset a previous app session. Once started, the command's
        // reply already carries current fans and all unseen safety events; no status round trips.
        if self.session != Session::Started {
            self.start_session(true)?;
        }
        self.write(Request::SetMode { fan_id: id, mode }, |fans| {
            confirms(fans, id, |fan| fan.mode == mode)
        })
    }
    pub fn speed(&mut self, id: Option<u32>, rpm: u32) -> Result<Vec<FanState>, AppError> {
        self.manual_gate()?;
        if self.session != Session::Started {
            self.start_session(true)?;
        }
        self.write(Request::SetSpeed { fan_id: id, rpm }, |fans| {
            confirms(fans, id, |fan| {
                fan.mode == FanMode::Manual && fan.target_rpm == clamped_target(fan, rpm)
            })
        })
    }
    fn reset_to(&mut self, reason: FanReason) -> Result<Reply, AppError> {
        self.poll()?;
        self.send(Request::Reset { reason })
    }
    pub fn reset(&mut self, reason: FanReason) -> Result<(), AppError> {
        self.reset_to(reason).map(|_| ())
    }
    /// Sleeping hands the fans back to the system for good: waking keeps them automatic. The last
    /// manual speed stays in `Settings::fan_last_manual` for an explicit `fan_restore_last`.
    pub fn sleep(&mut self) {
        // Drain pending events first when readable, but never let a transient status read failure
        // block sending Reset(Sleep) right before the Mac sleeps.
        let _ = self.poll();
        match self.send(Request::Reset {
            reason: FanReason::Sleep,
        }) {
            Ok(reply) if all_auto(&reply.fans) => {}
            Ok(_) => self.session = Session::PendingConfirm,
            Err(error) if error.code == "E_FAN_WRITE_FAILED" => {
                self.session = Session::PendingConfirm;
            }
            Err(_) => self.session = Session::Unstarted,
        }
    }
    /// Drains the safety events the helper recorded while the Mac slept. It deliberately does not
    /// reapply the manual speed the user had before sleeping.
    pub fn wake(&mut self) {
        let _ = self.poll();
    }
}
pub type FanClient = Arc<Mutex<Client<NativeTransport>>>;
pub fn install(app: &tauri::AppHandle, chip: &str, fan_count: usize) {
    use tauri::Manager;
    let ui = app.clone();
    let support = Family::from_chip(chip).support(fan_count);
    let client = Arc::new(Mutex::new(Client::new(
        NativeTransport,
        support,
        Arc::new(move |change| {
            use tauri_specta::Event;
            // Before the windows hear of it, so no later sample shows the fans as they were.
            if let Some(sampler) = ui.try_state::<Arc<super::super::sampler::Sampler>>() {
                sampler.fan_changed(&change);
            }
            let _ = crate::events::FanChanged(change).emit(&ui);
        }),
    )));
    app.manage(client.clone());
    // Without fan control (no fans, or an unsupported chip) status() never talks to the helper,
    // so there is no heartbeat to keep: the loop only made smd re-check our signature each tick.
    if support == FanControlSupport::Unsupported {
        return;
    }
    tauri::async_runtime::spawn(async move {
        loop {
            let handle = client.clone();
            let _ = crate::blocking(move || {
                handle.lock().map_err(|_| unavailable())?.heartbeat();
                Ok(())
            })
            .await;
            tokio::time::sleep(std::time::Duration::from_secs(5)).await;
        }
    });
}
pub fn power(app: &tauri::AppHandle, sleep: bool) {
    use tauri::Manager;
    if let Some(client) = app.try_state::<FanClient>() {
        let client = client.inner().clone();
        tauri::async_runtime::spawn_blocking(move || {
            if let Ok(mut client) = client.lock() {
                if sleep {
                    client.sleep();
                } else {
                    client.wake();
                }
            }
        });
    }
}
pub async fn shutdown<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::Manager;
    if let Some(client) = app.try_state::<FanClient>() {
        let client = client.inner().clone();
        let _ = crate::blocking(move || {
            let mut client = client.lock().map_err(|_| unavailable())?;
            if client.transport.state() == FanHelperState::Enabled {
                client.reset(FanReason::AppQuit)?;
            }
            Ok(())
        })
        .await;
    }
}
