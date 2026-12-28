//! The five-command helper protocol and fail-safe state machine, driven by an injected monotonic clock.
use super::{super::types::*, hardware::Hardware};
use crate::AppError;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    time::{Duration, Instant},
};

/// The App's bridge waits this long for a reply (`fan_bridge.m`). Stop retrying reads before it: a successful write
/// must not be reported as a timeout while the helper still applies it and stays manual.
const XPC_BUDGET: Duration = Duration::from_millis(7000);
/// How long a readback may take to show the requested state. A slow write shortens it to the remaining XPC budget.
const CONFIRM_BUDGET: Duration = Duration::from_millis(1000);
const CONFIRM_INTERVAL: Duration = Duration::from_millis(50);
/// How long after a hand-back or failed manual write the watchdog watches for a delayed manual
/// readback to materialize, without permanently interfering with third-party fan tools later.
const ROLLBACK_GUARD_MS: u64 = 60_000;

/// Per-fan rollback guard state with a fixed expiry deadline.
/// `deadline == None` is anchored to `now + ROLLBACK_GUARD_MS` on the first timestamped call,
/// and internal retries never extend an existing deadline.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RollbackGuard {
    deadline: Option<u64>,
    failed: bool,
}
impl RollbackGuard {
    fn new(now: Option<u64>) -> Self {
        Self {
            deadline: now.map(|t| t.saturating_add(ROLLBACK_GUARD_MS)),
            failed: false,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(
    tag = "command",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Request {
    Status { after: u64, epoch: Option<u64> },
    SetMode { fan_id: Option<u32>, mode: FanMode },
    SetSpeed { fan_id: Option<u32>, rpm: u32 },
    Reset { reason: FanReason },
    Uninstall,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Change {
    pub sequence: u64,
    pub reason: FanReason,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Reply {
    pub epoch: u64,
    pub sequence: u64,
    pub fans: Vec<FanState>,
    pub changes: Vec<Change>,
    pub support: FanControlSupport,
}
pub struct Controller<H: Hardware> {
    pub hardware: H,
    pub support: FanControlSupport,
    epoch: u64,
    sequence: u64,
    journal: VecDeque<Change>,
    last_heartbeat: u64,
    hot_since: Option<u64>,
    temperature_at: Option<u64>,
    temperature: Option<f64>,
    restore_pending: bool,
    manual_active: bool,
    known_fan_ids: BTreeSet<u32>,
    rollback_guards: BTreeMap<u32, RollbackGuard>,
}
impl<H: Hardware> Controller<H> {
    pub fn new(hardware: H, support: FanControlSupport, now: u64, epoch: u64) -> Self {
        let mut control = Self {
            hardware,
            support,
            epoch,
            sequence: 0,
            journal: VecDeque::new(),
            last_heartbeat: now,
            hot_since: None,
            temperature_at: None,
            temperature: None,
            restore_pending: false,
            manual_active: false,
            known_fan_ids: BTreeSet::new(),
            rollback_guards: BTreeMap::new(),
        };
        let _ = control.recover_inner(FanReason::HelperStarted, None, Some(now), false);
        control
    }
    fn remember_fans(&mut self, fans: &[FanState]) {
        for fan in fans {
            self.known_fan_ids.insert(fan.id);
        }
    }
    fn prune_guards(&mut self, now: u64) {
        for guard in self.rollback_guards.values_mut() {
            if guard.deadline.is_none() {
                guard.deadline = Some(now.saturating_add(ROLLBACK_GUARD_MS));
            }
        }
        self.rollback_guards
            .retain(|_, guard| guard.failed || guard.deadline.is_some_and(|until| now < until));
    }
    fn arm_guards(&mut self, fan_ids: impl IntoIterator<Item = u32>, now: Option<u64>) {
        let guard = RollbackGuard::new(now);
        for id in fan_ids {
            self.rollback_guards.insert(id, guard);
        }
    }
    fn record(&mut self, reason: FanReason) {
        self.sequence = self.sequence.wrapping_add(1);
        if self.journal.len() == 64 {
            // Prefer dropping old user operations or redundant reasons, preserving every safety category.
            let index = self
                .journal
                .iter()
                .position(|e| e.reason == FanReason::User)
                .or_else(|| {
                    self.journal.iter().enumerate().find_map(|(i, e)| {
                        self.journal
                            .iter()
                            .skip(i + 1)
                            .any(|other| other.reason == e.reason)
                            .then_some(i)
                    })
                })
                .unwrap_or(0);
            self.journal.remove(index);
        }
        self.journal.push_back(Change {
            sequence: self.sequence,
            reason,
        });
    }
    pub fn recover(&mut self, reason: FanReason) {
        let arm = self.manual_active || reason == FanReason::WriteFailed;
        let _ = self.recover_inner(reason, None, None, arm);
    }
    fn recover_inner(
        &mut self,
        reason: FanReason,
        confirm_deadline: Option<Instant>,
        now: Option<u64>,
        arm_new_guard: bool,
    ) -> Result<Option<Vec<FanState>>, AppError> {
        let was_restore_pending = self.restore_pending;
        let pre_fans = self.hardware.fans().ok();
        if let Some(fans) = &pre_fans {
            self.remember_fans(fans);
        }
        let redundant_sleep = reason == FanReason::Sleep
            && !self.manual_active
            && pre_fans
                .as_ref()
                .is_some_and(|fans| fans.iter().all(|f| f.mode == FanMode::Auto));
        let reset_err = self.hardware.reset().err();
        let confirmed = if let Some(error) = reset_err.clone() {
            Err(error)
        } else if let Some(deadline) = confirm_deadline {
            self.confirm("automatic fan mode", deadline, |fans| {
                !fans.is_empty() && fans.iter().all(|f| f.mode == FanMode::Auto)
            })
            .map(Some)
        } else {
            self.hardware.fans().and_then(|fans| {
                if !fans.is_empty() && fans.iter().all(|f| f.mode == FanMode::Auto) {
                    Ok(Some(fans))
                } else {
                    Err(super::super::smc::error())
                }
            })
        };
        if let Ok(Some(fans)) = &confirmed {
            self.remember_fans(fans);
        }
        self.restore_pending = confirmed.is_err();
        self.manual_active = false;
        if arm_new_guard {
            let ids: Vec<u32> = self.known_fan_ids.iter().copied().collect();
            self.arm_guards(ids, now);
        }
        if !self.restore_pending {
            self.hot_since = None;
            for guard in self.rollback_guards.values_mut() {
                guard.failed = false;
            }
        }
        let still_pending = was_restore_pending && self.restore_pending;
        let new_failure = self.restore_pending && !was_restore_pending;
        if new_failure || !(redundant_sleep || still_pending) {
            self.record(reason);
        }
        if new_failure && reason != FanReason::WriteFailed {
            self.record(FanReason::WriteFailed);
        }
        confirmed
    }
    fn targets(&mut self, id: Option<u32>) -> Result<Vec<FanState>, AppError> {
        let fans = self.hardware.fans()?;
        self.remember_fans(&fans);
        if let Some(id) = id {
            let fan = fans
                .into_iter()
                .find(|f| f.id == id)
                .ok_or_else(|| AppError::new("E_INVALID_ARG", "fan_id"))?;
            Ok(vec![fan])
        } else if fans.is_empty() {
            Err(AppError::new("E_INVALID_ARG", "no_fans"))
        } else {
            Ok(fans)
        }
    }
    /// A successful SMC write can precede the new state becoming visible to a read. Retry only the read and keep the
    /// first snapshot that confirms every requested fan, so the reply never describes the state before the command.
    /// The wait never runs past the XPC budget: the Apple unlock path alone can use most of the bridge's 8 seconds, and
    /// a reply that arrives too late is read as a helper failure even though the write went through.
    fn confirm(
        &mut self,
        what: &str,
        xpc_deadline: Instant,
        mut confirmed: impl FnMut(&[FanState]) -> bool,
    ) -> Result<Vec<FanState>, AppError> {
        let deadline = xpc_deadline.min(Instant::now() + CONFIRM_BUDGET);
        loop {
            let fans = self.hardware.fans()?;
            if confirmed(&fans) {
                return Ok(fans);
            }
            let now = Instant::now();
            if now >= deadline {
                break;
            }
            std::thread::sleep(CONFIRM_INTERVAL.min(deadline - now));
        }
        log::warn!("SMC did not report the requested {what} within the XPC budget");
        Err(super::super::smc::error())
    }
    fn confirm_mode(
        &mut self,
        targets: &[FanState],
        mode: FanMode,
        xpc_deadline: Instant,
    ) -> Result<Vec<FanState>, AppError> {
        self.confirm("fan mode", xpc_deadline, |fans| {
            targets.iter().all(|target| {
                fans.iter()
                    .any(|fan| fan.id == target.id && fan.mode == mode)
            })
        })
    }
    /// The speed write also enters manual mode and changes the target the UI shows and the App saves for
    /// "restore last"; both must be visible before the reply, not one sample later.
    fn confirm_speed(
        &mut self,
        wanted: &[(u32, u32)],
        xpc_deadline: Instant,
    ) -> Result<Vec<FanState>, AppError> {
        self.confirm("manual fan speed", xpc_deadline, |fans| {
            wanted.iter().all(|(id, target)| {
                fans.iter().any(|fan| {
                    fan.id == *id && fan.mode == FanMode::Manual && fan.target_rpm == Some(*target)
                })
            })
        })
    }

    pub fn request(
        &mut self,
        request: Request,
        now: u64,
        authorized: bool,
    ) -> Result<Reply, AppError> {
        if !authorized {
            return Err(AppError::new("E_FAN_UNAUTHORIZED", "audit_token"));
        }
        let xpc_deadline = Instant::now() + XPC_BUDGET;
        self.last_heartbeat = now;
        self.prune_guards(now);
        let mut after = 0;
        match request {
            Request::Status {
                after: cursor,
                epoch,
            } => {
                after = if epoch == Some(self.epoch) { cursor } else { 0 };
            }
            Request::SetMode { fan_id, mode } => {
                if mode == FanMode::Manual && !super::super::manual_allowed(self.support) {
                    return Err(AppError::new("E_FAN_UNSUPPORTED", "fan_control"));
                }
                if self.restore_pending {
                    return Err(super::super::smc::error());
                }
                let targets = self.targets(fan_id)?;
                if mode == FanMode::Manual {
                    self.validate_thermal(now)?;
                }
                for fan in &targets {
                    let safe = fan
                        .target_rpm
                        .unwrap_or(fan.rpm)
                        .clamp(fan.min_rpm.max(1), fan.max_rpm);
                    if let Err(e) = self.hardware.set_mode(fan.id, mode).and_then(|_| {
                        if mode == FanMode::Manual {
                            self.hardware.set_speed(fan.id, safe)
                        } else {
                            Ok(())
                        }
                    }) {
                        let _ = self.recover_inner(FanReason::WriteFailed, None, Some(now), true);
                        return Err(e);
                    }
                }
                let fans = match self.confirm_mode(&targets, mode, xpc_deadline) {
                    Ok(fans) => fans,
                    Err(error) => {
                        let _ = self.recover_inner(FanReason::WriteFailed, None, Some(now), true);
                        return Err(error);
                    }
                };
                self.remember_fans(&fans);
                for fan in &targets {
                    if mode == FanMode::Manual {
                        // Only release the rollback guard for fan(s) the user explicitly moved to Manual.
                        self.rollback_guards.remove(&fan.id);
                    } else {
                        self.rollback_guards
                            .insert(fan.id, RollbackGuard::new(Some(now)));
                    }
                }
                self.manual_active = fans.iter().any(|fan| fan.mode == FanMode::Manual);
                if mode == FanMode::Auto
                    && !self.manual_active
                    && let Err(error) = self.hardware.release_idle()
                {
                    let _ = self.recover_inner(FanReason::WriteFailed, None, Some(now), true);
                    return Err(error);
                }
                self.record(FanReason::User);
                return Ok(self.reply(after, fans));
            }
            Request::SetSpeed { fan_id, rpm } => {
                if !super::super::manual_allowed(self.support) {
                    return Err(AppError::new("E_FAN_UNSUPPORTED", "fan_control"));
                }
                if self.restore_pending {
                    return Err(super::super::smc::error());
                }
                let targets = self.targets(fan_id)?;
                // Reject off; clamp a synchronized positive target independently to each system range.
                if rpm == 0
                    || targets
                        .iter()
                        .any(|f| f.max_rpm == 0 || f.min_rpm > f.max_rpm)
                {
                    return Err(AppError::new("E_INVALID_ARG", "fan_rpm"));
                }
                self.validate_thermal(now)?;
                self.manual_active = true;
                let mut wanted = Vec::with_capacity(targets.len());
                for fan in &targets {
                    let target = rpm.clamp(fan.min_rpm.max(1), fan.max_rpm);
                    if let Err(e) = self
                        .hardware
                        .set_mode(fan.id, FanMode::Manual)
                        .and_then(|_| self.hardware.set_speed(fan.id, target))
                    {
                        let _ = self.recover_inner(FanReason::WriteFailed, None, Some(now), true);
                        return Err(e);
                    }
                    wanted.push((fan.id, target));
                }
                let fans = match self.confirm_speed(&wanted, xpc_deadline) {
                    Ok(fans) => fans,
                    Err(error) => {
                        let _ = self.recover_inner(FanReason::WriteFailed, None, Some(now), true);
                        return Err(error);
                    }
                };
                self.remember_fans(&fans);
                for fan in &targets {
                    // Only release the rollback guard for fan(s) the user explicitly targeted.
                    self.rollback_guards.remove(&fan.id);
                }
                self.manual_active = true;
                self.record(FanReason::User);
                return Ok(self.reply(after, fans));
            }
            Request::Reset { reason } => {
                if !matches!(
                    reason,
                    FanReason::User | FanReason::AppQuit | FanReason::Sleep
                ) {
                    return Err(AppError::new("E_INVALID_ARG", "fan_reset_reason"));
                }
                let arm = self.manual_active;
                let fans = self
                    .recover_inner(reason, Some(xpc_deadline), Some(now), arm)?
                    .ok_or_else(super::super::smc::error)?;
                return Ok(self.reply(after, fans));
            }
            Request::Uninstall => {
                let arm = self.manual_active;
                let fans = self
                    .recover_inner(
                        FanReason::HelperUninstalled,
                        Some(xpc_deadline),
                        Some(now),
                        arm,
                    )?
                    .ok_or_else(super::super::smc::error)?;
                return Ok(self.reply(after, fans));
            }
        }
        let fans = self.hardware.fans();
        if let Ok(fans) = &fans {
            self.remember_fans(fans);
        }
        if fans.is_err() && self.manual_active {
            let _ = self.recover_inner(FanReason::WriteFailed, None, Some(now), true);
        }
        fans.map(|fans| self.reply(after, fans))
    }
    /// Heat never blocks manual control: boosting the fans is what it is for when the chip runs hot, and the watchdog
    /// keeps manual fans at full speed while it stays hot. Only an unreadable temperature leaves nothing to protect by.
    fn validate_thermal(&mut self, now: u64) -> Result<(), AppError> {
        let temperature = self.hardware.temperature().filter(|t| t.is_finite());
        self.temperature = temperature;
        self.temperature_at = Some(now);
        if temperature.is_none() {
            return Err(AppError::new("E_FAN_SENSOR_UNAVAILABLE", "thermal_safety"));
        }
        Ok(())
    }
    fn reply(&self, after: u64, fans: Vec<FanState>) -> Reply {
        Reply {
            epoch: self.epoch,
            sequence: self.sequence,
            fans,
            changes: self
                .journal
                .iter()
                .filter(|c| c.sequence > after)
                .cloned()
                .collect(),
            support: self.support,
        }
    }
    pub fn watchdog(&mut self, now: u64) {
        self.prune_guards(now);
        if self.restore_pending {
            let confirmed = self.hardware.reset().is_ok()
                && self.hardware.fans().is_ok_and(|fans| {
                    !fans.is_empty() && fans.iter().all(|f| f.mode == FanMode::Auto)
                });
            self.restore_pending = !confirmed;
            if confirmed {
                self.hot_since = None;
                self.temperature_at = None;
                self.temperature = None;
                for guard in self.rollback_guards.values_mut() {
                    guard.failed = false;
                }
                self.prune_guards(now);
                // If overheat protection engaged while restore_pending kept fans manual, emit a
                // handback event now so HealthTracker clears its critical protection alert.
                if self
                    .journal
                    .back()
                    .is_some_and(|event| event.reason == FanReason::Overheat)
                {
                    self.record(FanReason::WriteFailed);
                }
                return;
            }
            // Reset has not recovered yet: fall through to thermal protection whenever any fan
            // can still be confirmed manual so a stuck low-RPM fan is still boosted on overheat.
        }
        let fans = match self.hardware.fans() {
            Ok(fans) => {
                self.remember_fans(&fans);
                fans
            }
            Err(_) => {
                if self.manual_active {
                    let _ = self.recover_inner(FanReason::WriteFailed, None, Some(now), true);
                }
                return;
            }
        };
        // Any guarded fan that is now observed Auto is no longer in a failed recovery state;
        // clear `failed` and prune so its guard expires on its original deadline.
        let mut cleared_failed = false;
        for fan in &fans {
            if fan.mode == FanMode::Auto
                && let Some(guard) = self.rollback_guards.get_mut(&fan.id)
                && guard.failed
            {
                guard.failed = false;
                cleared_failed = true;
            }
        }
        if cleared_failed {
            self.prune_guards(now);
        }
        if !self.restore_pending && !self.rollback_guards.is_empty() {
            let guarded_manual: Vec<u32> = fans
                .iter()
                .filter(|f| f.mode == FanMode::Manual && self.rollback_guards.contains_key(&f.id))
                .map(|f| f.id)
                .collect();
            if !guarded_manual.is_empty() {
                // Recover ONLY the guarded fan(s) without disturbing other fans the user
                // legitimately put into manual mode, and without extending guard deadlines.
                let mut any_failed = false;
                let mut new_failure = false;
                let mut had_previous_failure = false;
                for &id in &guarded_manual {
                    let was_failed = self
                        .rollback_guards
                        .get(&id)
                        .is_some_and(|guard| guard.failed);
                    had_previous_failure |= was_failed;
                    if self.hardware.set_mode(id, FanMode::Auto).is_err() {
                        any_failed = true;
                        if let Some(guard) = self.rollback_guards.get_mut(&id) {
                            guard.failed = true;
                        }
                        if !was_failed {
                            new_failure = true;
                        }
                    }
                }
                let other_manual = fans.iter().any(|f| {
                    f.mode == FanMode::Manual && !self.rollback_guards.contains_key(&f.id)
                });
                if !any_failed {
                    match self.hardware.fans() {
                        Ok(after) => {
                            let still_manual: Vec<u32> = after
                                .iter()
                                .filter(|f| {
                                    f.mode == FanMode::Manual
                                        && self.rollback_guards.contains_key(&f.id)
                                })
                                .map(|f| f.id)
                                .collect();
                            if still_manual.is_empty() {
                                for id in guarded_manual {
                                    if let Some(guard) = self.rollback_guards.get_mut(&id) {
                                        guard.failed = false;
                                    }
                                }
                                self.manual_active =
                                    after.iter().any(|f| f.mode == FanMode::Manual);
                                if !self.manual_active {
                                    if self.hardware.release_idle().is_err() {
                                        let _ = self.recover_inner(
                                            FanReason::WriteFailed,
                                            None,
                                            Some(now),
                                            false,
                                        );
                                        return;
                                    }
                                    self.hot_since = None;
                                    self.temperature_at = None;
                                    self.temperature = None;
                                }
                                self.record(FanReason::WriteFailed);
                                return;
                            }
                            for id in still_manual {
                                if let Some(guard) = self.rollback_guards.get_mut(&id) {
                                    if !guard.failed {
                                        new_failure = true;
                                    }
                                    guard.failed = true;
                                }
                            }
                        }
                        Err(_) => {
                            // Post-recovery readback failed; keep guarded fans marked failed so
                            // they are retried instead of expiring unconfirmed.
                            for id in guarded_manual {
                                if let Some(guard) = self.rollback_guards.get_mut(&id) {
                                    if !guard.failed {
                                        new_failure = true;
                                    }
                                    guard.failed = true;
                                }
                            }
                        }
                    }
                }
                if !other_manual {
                    // Preserve original guard deadlines (arm_new_guard = false).
                    let _ = self.recover_inner(FanReason::WriteFailed, None, Some(now), false);
                    return;
                }
                if new_failure && !had_previous_failure {
                    self.record(FanReason::WriteFailed);
                }
            }
        }
        let manual = fans.iter().any(|f| f.mode == FanMode::Manual);
        if !manual {
            if self.manual_active && self.hardware.release_idle().is_ok() {
                self.manual_active = false;
            } else if !self.manual_active
                && !self.restore_pending
                && !self.rollback_guards.is_empty()
            {
                // Release any lagging Apple Ftst=1 that surfaced after rollback while all fans are Auto.
                let _ = self.hardware.release_idle();
            }
            self.hot_since = None;
            self.temperature_at = None;
            self.temperature = None;
            return;
        }
        if !self.restore_pending && now.saturating_sub(self.last_heartbeat) >= 15000 {
            let _ = self.recover_inner(FanReason::HeartbeatLost, None, Some(now), true);
            return;
        }
        if self
            .temperature_at
            .is_none_or(|at| now.saturating_sub(at) >= 5000)
        {
            self.temperature = self.hardware.temperature().filter(|t| t.is_finite());
            self.temperature_at = Some(now);
            if self.temperature.is_none() {
                if !self.restore_pending {
                    let _ = self.recover_inner(
                        FanReason::WriteFailed,
                        None,
                        Some(now),
                        self.manual_active,
                    );
                }
                return;
            }
        }
        if self.temperature.is_some_and(|t| t >= 95.0) {
            let start = *self.hot_since.get_or_insert(now);
            if now.saturating_sub(start) >= 10000 {
                self.overheat(now);
                return;
            }
        } else {
            self.hot_since = None;
        }
        if self.hardware.serious_pressure() {
            self.overheat(now);
        }
    }
    /// Too hot for a manual speed: manual fans below their maximum go to full speed and stay manual, so cooling only
    /// goes up and a boost the user chose is kept. A failed write hands the fans back to the system instead.
    fn overheat(&mut self, now: u64) {
        let Ok(fans) = self.hardware.fans() else {
            if !self.restore_pending {
                let _ =
                    self.recover_inner(FanReason::WriteFailed, None, Some(now), self.manual_active);
            }
            return;
        };
        let mut raised = false;
        let mut failed = false;
        // A target read back within 100 rpm of the maximum counts as full speed (no rewrite every second).
        for fan in fans.iter().filter(|f| {
            f.mode == FanMode::Manual
                && f.target_rpm.unwrap_or(f.rpm) < f.max_rpm.saturating_sub(100)
        }) {
            if self.hardware.set_speed(fan.id, fan.max_rpm).is_err() {
                failed = true;
            } else {
                raised = true;
            }
        }
        if failed {
            if !self.restore_pending {
                let _ =
                    self.recover_inner(FanReason::WriteFailed, None, Some(now), self.manual_active);
            } else if raised {
                // Only some manual fans could be boosted while another failed; do not record
                // Overheat (which announces all fans reached full speed).
                self.record(FanReason::WriteFailed);
            }
        } else if raised {
            self.record(FanReason::Overheat);
        }
    }
}
