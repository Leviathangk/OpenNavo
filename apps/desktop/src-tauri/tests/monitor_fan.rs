use opennavo_desktop_lib::{
    AppError,
    monitor::{
        fan::{
            client::{
                Client, SERVICE_ERR_INVALID_SIGNATURE, SERVICE_ERR_NOT_FOUND, SERVICE_ERR_TIMEOUT,
                STATE_EVERY, Transport, register, service_error, service_state, unregister_outcome,
            },
            control::{Change, Controller, Reply, Request},
            daemon::Executable,
            hardware::{Delay, Family, Hardware, SmcHardware, encoded, read_fans},
        },
        sensors::aggregate,
        smc::{Smc, Value},
        types::*,
    },
};
use std::{
    cell::Cell,
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
fn fan(id: u32) -> FanState {
    FanState {
        id,
        name: format!("Fan {}", id + 1),
        rpm: 2000,
        min_rpm: 1200,
        max_rpm: 6000,
        target_rpm: Some(2000),
        mode: FanMode::Auto,
    }
}
#[derive(Default)]
struct FakeHardware {
    fans: Vec<FanState>,
    temperature: Option<f64>,
    serious: bool,
    fail_write: bool,
    fail_reset: bool,
    fail_read: bool,
    resets: u32,
    writes: Vec<(u32, u32)>,
    mode_read_lag: usize,
    speed_read_lag: usize,
    stale_reads: usize,
    pending_modes: BTreeMap<u32, FanMode>,
    pending_targets: BTreeMap<u32, u32>,
}
impl FakeHardware {
    fn new() -> Self {
        Self {
            fans: vec![fan(0), fan(1)],
            temperature: Some(50.0),
            ..Default::default()
        }
    }
}
impl Hardware for FakeHardware {
    fn fans(&mut self) -> Result<Vec<FanState>, AppError> {
        if self.fail_read {
            return Err(AppError::new("E_FAN_WRITE_FAILED", "fake"));
        }
        if self.stale_reads > 0 {
            self.stale_reads -= 1;
        } else {
            for (id, mode) in std::mem::take(&mut self.pending_modes) {
                self.fans[id as usize].mode = mode;
            }
            for (id, target) in std::mem::take(&mut self.pending_targets) {
                self.fans[id as usize].target_rpm = Some(target);
            }
        }
        Ok(self.fans.clone())
    }
    fn set_mode(&mut self, id: u32, mode: FanMode) -> Result<(), AppError> {
        if self.fail_write {
            return Err(AppError::new("E_FAN_WRITE_FAILED", "fake"));
        }
        if self.mode_read_lag == 0 {
            self.fans[id as usize].mode = mode;
        } else {
            self.pending_modes.insert(id, mode);
            self.stale_reads = self.mode_read_lag;
        }
        Ok(())
    }
    fn set_speed(&mut self, id: u32, rpm: u32) -> Result<(), AppError> {
        self.writes.push((id, rpm));
        if self.fail_write {
            return Err(AppError::new("E_FAN_WRITE_FAILED", "fake"));
        }
        if self.speed_read_lag == 0 {
            self.fans[id as usize].target_rpm = Some(rpm);
        } else {
            self.pending_targets.insert(id, rpm);
            self.stale_reads = self.speed_read_lag;
        }
        Ok(())
    }
    fn reset(&mut self) -> Result<(), AppError> {
        self.resets += 1;
        if self.fail_reset {
            return Err(AppError::new("E_FAN_WRITE_FAILED", "fake"));
        }
        self.pending_modes.clear();
        self.pending_targets.clear();
        self.stale_reads = 0;
        for f in &mut self.fans {
            f.mode = FanMode::Auto;
        }
        Ok(())
    }
    fn temperature(&mut self) -> Option<f64> {
        self.temperature
    }
    fn serious_pressure(&self) -> bool {
        self.serious
    }
}
fn control() -> Controller<FakeHardware> {
    Controller::new(FakeHardware::new(), FanControlSupport::Unverified, 0, 123)
}
fn speed(rpm: u32) -> Request {
    Request::SetSpeed { fan_id: None, rpm }
}
fn status(c: &mut Controller<FakeHardware>, at: u64) -> Reply {
    c.request(
        Request::Status {
            after: 0,
            epoch: None,
        },
        at,
        true,
    )
    .unwrap()
}

#[test]
fn mode_switch_publishes_the_confirmed_reading_in_both_directions() {
    let mut c = control();
    c.hardware.mode_read_lag = 2;
    for (now, mode) in [(100, FanMode::Manual), (200, FanMode::Auto)] {
        let reply = c
            .request(Request::SetMode { fan_id: None, mode }, now, true)
            .unwrap();
        assert_eq!(
            reply.fans.iter().map(|fan| fan.mode).collect::<Vec<_>>(),
            [mode; 2]
        );
        assert_eq!(reply.changes.last().unwrap().reason, FanReason::User);
    }
}

#[test]
fn speed_write_publishes_the_confirmed_manual_mode_in_its_reply() {
    let mut c = control();
    c.hardware.mode_read_lag = 2;
    let reply = c.request(speed(3000), 100, true).unwrap();
    assert!(reply.fans.iter().all(|fan| fan.mode == FanMode::Manual));
    assert!(reply.fans.iter().all(|fan| fan.target_rpm == Some(3000)));
    assert_eq!(reply.changes.last().unwrap().reason, FanReason::User);
}

#[test]
fn speed_confirmation_waits_for_the_target_when_the_fan_is_already_manual() {
    let mut c = control();
    c.request(
        Request::SetMode {
            fan_id: None,
            mode: FanMode::Manual,
        },
        10,
        true,
    )
    .unwrap();
    // The mode reads back at once, but the target still shows the previous speed for two reads.
    c.hardware.speed_read_lag = 2;
    let reply = c.request(speed(3000), 20, true).unwrap();
    assert!(
        reply
            .fans
            .iter()
            .all(|fan| fan.mode == FanMode::Manual && fan.target_rpm == Some(3000))
    );
}

#[test]
fn unconfirmed_speed_write_attempts_to_restore_automatic_control() {
    let mut c = control();
    c.hardware.mode_read_lag = usize::MAX;
    let error = c.request(speed(3000), 100, true).unwrap_err();
    assert_eq!(error.code, "E_FAN_WRITE_FAILED");
    // The constructor already reset once; the failed write hands the fans back again.
    assert_eq!(c.hardware.resets, 2);
    let reply = status(&mut c, 1500);
    assert!(reply.fans.iter().all(|fan| fan.mode == FanMode::Auto));
    assert_eq!(reply.changes.last().unwrap().reason, FanReason::WriteFailed);
}

#[test]
fn unconfirmed_mode_switch_attempts_to_restore_automatic_control() {
    let mut c = control();
    c.hardware.mode_read_lag = usize::MAX;
    let error = c
        .request(
            Request::SetMode {
                fan_id: None,
                mode: FanMode::Manual,
            },
            100,
            true,
        )
        .unwrap_err();
    assert_eq!(error.code, "E_FAN_WRITE_FAILED");
    assert_eq!(c.hardware.resets, 2);
    let reply = status(&mut c, 1500);
    assert!(reply.fans.iter().all(|fan| fan.mode == FanMode::Auto));
    assert_eq!(reply.changes.last().unwrap().reason, FanReason::WriteFailed);
}

#[test]
fn startup_and_unauthorized_do_not_write_or_extend_heartbeat() {
    let mut c = control();
    assert_eq!(c.hardware.resets, 1);
    assert_eq!(
        status(&mut c, 0).changes[0].reason,
        FanReason::HelperStarted
    );
    c.request(speed(2000), 0, true).unwrap();
    let writes = c.hardware.writes.len();
    assert_eq!(
        c.request(speed(3000), 14999, false).unwrap_err().code,
        "E_FAN_UNAUTHORIZED"
    );
    assert_eq!(c.hardware.writes.len(), writes);
    c.watchdog(15000);
    assert_eq!(
        status(&mut c, 15001).changes.last().unwrap().reason,
        FanReason::HeartbeatLost
    );
}
#[test]
fn unsupported_gate_and_validate_every_target_before_writing() {
    let mut c = Controller::new(FakeHardware::new(), FanControlSupport::Unsupported, 0, 1);
    for request in [
        speed(2000),
        Request::SetMode {
            fan_id: None,
            mode: FanMode::Manual,
        },
    ] {
        assert_eq!(
            c.request(request, 0, true).unwrap_err().code,
            "E_FAN_UNSUPPORTED"
        );
    }
    assert!(c.hardware.writes.is_empty());
    // Every known chip is unverified, and that alone no longer blocks manual control.
    let mut c = control();
    assert_eq!(
        c.request(speed(0), 1, true).unwrap_err().code,
        "E_INVALID_ARG"
    );
    assert!(c.hardware.writes.is_empty());
    c.request(speed(1199), 2, true).unwrap();
    assert!(c.hardware.fans.iter().all(|f| f.target_rpm == Some(1200)));
    c.request(speed(6001), 3, true).unwrap();
    assert!(c.hardware.fans.iter().all(|f| f.target_rpm == Some(6000)));
    c.hardware.fans[1].min_rpm = 3000;
    c.request(speed(2000), 4, true).unwrap();
    assert_eq!(c.hardware.fans[1].target_rpm, Some(3000));
    assert_eq!(
        c.request(
            Request::SetMode {
                fan_id: Some(99),
                mode: FanMode::Auto,
            },
            3,
            true
        )
        .unwrap_err()
        .code,
        "E_INVALID_ARG"
    );
}
#[test]
fn heartbeat_exact_boundary_and_authenticated_status_keepalive() {
    let mut c = control();
    c.request(speed(3000), 0, true).unwrap();
    c.watchdog(14999);
    assert_eq!(c.hardware.fans[0].mode, FanMode::Manual);
    status(&mut c, 14999);
    c.watchdog(29998);
    assert_eq!(c.hardware.fans[0].mode, FanMode::Manual);
    c.watchdog(29999);
    assert_eq!(c.hardware.fans[0].mode, FanMode::Auto);
}
#[test]
fn overheat_after_ten_seconds_raises_manual_fans_to_maximum_and_keeps_them_manual() {
    let mut c = control();
    c.request(speed(2000), 0, true).unwrap();
    c.hardware.temperature = Some(95.0);
    c.watchdog(5000);
    status(&mut c, 10000);
    c.watchdog(14999);
    assert_eq!(c.hardware.fans[0].target_rpm, Some(2000));
    c.watchdog(15000);
    assert!(c.hardware.writes.ends_with(&[(0, 6000), (1, 6000)]));
    // Cooling only goes up: the fans stay manual at full speed instead of going back to a slower system curve.
    assert!(c.hardware.fans.iter().all(|f| f.mode == FanMode::Manual));
    let reply = status(&mut c, 15001);
    assert_eq!(reply.changes.last().unwrap().reason, FanReason::Overheat);
    // Already at full speed: nothing more to write or announce.
    let writes = c.hardware.writes.len();
    c.watchdog(16000);
    assert_eq!(c.hardware.writes.len(), writes);
    assert_eq!(status(&mut c, 16001).sequence, reply.sequence);
    // Lowered while it is still hot: back to full speed on the next check.
    c.request(speed(3000), 16500, true).unwrap();
    c.watchdog(17000);
    assert_eq!(c.hardware.fans[0].target_rpm, Some(6000));
    // Once it cools down, a lower manual speed stays.
    c.hardware.temperature = Some(80.0);
    c.watchdog(22000);
    c.request(speed(3000), 22500, true).unwrap();
    c.watchdog(23000);
    assert_eq!(c.hardware.fans[0].target_rpm, Some(3000));
}
#[test]
fn heat_never_blocks_entering_manual_or_boosting() {
    let mut c = control();
    c.hardware.temperature = Some(99.0);
    c.hardware.serious = true;
    c.request(
        Request::SetMode {
            fan_id: None,
            mode: FanMode::Manual,
        },
        0,
        true,
    )
    .unwrap();
    // Manual starts from the speed the system had chosen, then serious pressure raises it to full at once.
    assert_eq!(c.hardware.fans[0].target_rpm, Some(2000));
    c.watchdog(1000);
    assert!(
        c.hardware
            .fans
            .iter()
            .all(|f| f.mode == FanMode::Manual && f.target_rpm == Some(6000))
    );
    c.request(speed(6000), 1500, true).unwrap();
}
#[test]
fn cooling_resets_duration_serious_pressure_is_immediate() {
    let mut c = control();
    c.request(speed(2000), 0, true).unwrap();
    c.hardware.temperature = Some(96.0);
    c.watchdog(5000);
    c.hardware.temperature = Some(80.0);
    status(&mut c, 10000);
    c.watchdog(10000);
    c.hardware.temperature = Some(96.0);
    c.watchdog(15000);
    status(&mut c, 19000);
    c.watchdog(19999);
    assert_eq!(c.hardware.fans[0].mode, FanMode::Manual);
    c.hardware.serious = true;
    c.watchdog(20000);
    assert_eq!(c.hardware.fans[0].mode, FanMode::Manual);
    assert_eq!(c.hardware.fans[0].target_rpm, Some(6000));
}
#[test]
fn write_failure_returns_reason_and_failed_restore_blocks_manual_until_watchdog_recovers() {
    let mut c = control();
    c.hardware.fail_write = true;
    c.hardware.fail_reset = true;
    assert_eq!(
        c.request(speed(2000), 1, true).unwrap_err().code,
        "E_FAN_WRITE_FAILED"
    );
    assert_eq!(
        status(&mut c, 2).changes.last().unwrap().reason,
        FanReason::WriteFailed
    );
    let writes = c.hardware.writes.len();
    assert!(c.request(speed(2000), 3, true).is_err());
    assert_eq!(c.hardware.writes.len(), writes);
    c.watchdog(4);
    c.hardware.fail_reset = false;
    c.watchdog(5);
    c.hardware.fail_write = false;
    c.request(speed(2000), 6, true).unwrap();
}
#[test]
fn missing_temperature_refuses_manual_and_loss_during_manual_recovers() {
    let mut c = control();
    c.hardware.temperature = None;
    assert_eq!(
        c.request(speed(2000), 1, true).unwrap_err().code,
        "E_FAN_SENSOR_UNAVAILABLE"
    );
    assert!(c.hardware.writes.is_empty());
    c.hardware.temperature = Some(50.0);
    c.request(speed(2000), 2, true).unwrap();
    c.hardware.temperature = None;
    c.watchdog(5002);
    assert_eq!(c.hardware.fans[0].mode, FanMode::Auto);
}
#[test]
fn sleep_uninstall_and_user_reset_have_distinct_reasons() {
    let mut c = control();
    for reason in [FanReason::Sleep, FanReason::AppQuit, FanReason::User] {
        c.request(speed(2000), 1, true).unwrap();
        let r = c.request(Request::Reset { reason }, 2, true).unwrap();
        assert_eq!(r.changes.last().unwrap().reason, reason);
        assert!(r.fans.iter().all(|f| f.mode == FanMode::Auto));
    }
    assert_eq!(
        c.request(Request::Uninstall, 3, true)
            .unwrap()
            .changes
            .last()
            .unwrap()
            .reason,
        FanReason::HelperUninstalled
    );
    assert_eq!(
        c.request(
            Request::Reset {
                reason: FanReason::Overheat
            },
            4,
            true
        )
        .unwrap_err()
        .code,
        "E_INVALID_ARG"
    );
}
struct FakeTransport {
    control: Controller<FakeHardware>,
    state: FanHelperState,
    now: u64,
    /// The helper is registered but does not answer (crashed at start, killed, replaced).
    down: bool,
    exchanges: usize,
    /// SMAppService queries (each one makes smd validate the App's signature).
    reads: Cell<usize>,
}
impl Transport for FakeTransport {
    fn state(&self) -> FanHelperState {
        self.reads.set(self.reads.get() + 1);
        self.state
    }
    fn install(&mut self) -> Result<(), AppError> {
        self.state = FanHelperState::RequiresApproval;
        Ok(())
    }
    fn uninstall(&mut self) -> Result<(), AppError> {
        self.state = FanHelperState::NotInstalled;
        Ok(())
    }
    fn exchange(&mut self, request: Request) -> Result<Reply, AppError> {
        self.exchanges += 1;
        if self.down {
            return Err(AppError::new("E_FAN_HELPER_UNAVAILABLE", "xpc"));
        }
        self.control.request(request, self.now, true)
    }
}
fn client(state: FanHelperState) -> Client<FakeTransport> {
    Client::new(
        FakeTransport {
            control: control(),
            state,
            now: 0,
            down: false,
            exchanges: 0,
            reads: Cell::new(0),
        },
        FanControlSupport::Unverified,
        Arc::new(|_| {}),
    )
}
#[test]
fn allowed_is_independent_of_helper_and_approval() {
    let mut client = client(FanHelperState::NotInstalled);
    assert!(client.status().unwrap().manual_allowed);
    assert_eq!(
        client.install().unwrap().status,
        FanHelperState::RequiresApproval
    );
    assert!(client.allowed());
    assert_eq!(
        client.speed(None, 2000).unwrap_err().code,
        "E_FAN_HELPER_NOT_ENABLED"
    );
}
#[test]
fn heartbeats_ask_launchd_once_a_minute_and_again_after_a_failure() {
    let mut client = client(FanHelperState::Enabled);
    client.heartbeat();
    assert_eq!(client.transport.reads.get(), 1);
    // Status, then the session reset.
    assert_eq!(client.transport.exchanges, 2);
    for _ in 1..STATE_EVERY {
        client.heartbeat();
    }
    // Every tick still reached the helper, without asking launchd again.
    assert_eq!(client.transport.reads.get(), 1);
    assert_eq!(client.transport.exchanges, 1 + STATE_EVERY as usize);
    client.heartbeat();
    assert_eq!(client.transport.reads.get(), 2);
    client.transport.down = true;
    client.heartbeat();
    assert_eq!(client.transport.reads.get(), 2);
    // A helper that stopped answering (uninstalled, replaced) is looked up again at once.
    client.transport.state = FanHelperState::NotInstalled;
    let exchanges = client.transport.exchanges;
    client.heartbeat();
    assert_eq!(client.transport.reads.get(), 3);
    assert_eq!(client.transport.exchanges, exchanges);
}
#[test]
fn without_a_helper_launchd_is_asked_once_a_minute_and_pending_states_every_tick() {
    let mut client = client(FanHelperState::NotInstalled);
    for _ in 0..STATE_EVERY {
        client.heartbeat();
    }
    assert_eq!(client.transport.reads.get(), 1);
    assert_eq!(client.transport.exchanges, 0);
    for state in [FanHelperState::RequiresApproval, FanHelperState::Error] {
        client.transport.state = state;
        let reads = client.transport.reads.get();
        client.heartbeat();
        client.heartbeat();
        assert_eq!(client.transport.reads.get(), reads + 2, "{state:?}");
    }
    assert_eq!(client.transport.exchanges, 0);
}
#[test]
fn approval_seen_by_a_status_query_reaches_the_next_heartbeat() {
    let mut client = client(FanHelperState::RequiresApproval);
    client.heartbeat();
    assert_eq!(client.transport.exchanges, 0);
    // The user approves in System Settings; the page's status query sees it.
    client.transport.state = FanHelperState::Enabled;
    assert_eq!(client.status().unwrap().status, FanHelperState::Enabled);
    let (reads, exchanges) = (client.transport.reads.get(), client.transport.exchanges);
    client.heartbeat();
    assert_eq!(client.transport.reads.get(), reads);
    assert_eq!(client.transport.exchanges, exchanges + 1);
}
#[test]
fn heartbeats_keep_manual_control_past_the_watchdog_between_state_queries() {
    let mut client = client(FanHelperState::Enabled);
    client.mode(None, FanMode::Manual).unwrap();
    for tick in 1..=3 * u64::from(STATE_EVERY) {
        client.transport.now = tick * 5000;
        client.transport.control.watchdog(client.transport.now);
        client.heartbeat();
    }
    let modes = |client: &Client<FakeTransport>| {
        client
            .transport
            .control
            .hardware
            .fans
            .iter()
            .map(|fan| fan.mode)
            .collect::<Vec<_>>()
    };
    assert_eq!(modes(&client), [FanMode::Manual; 2]);
    // Without heartbeats the helper hands the fans back.
    client.transport.now += 15000;
    client.transport.control.watchdog(client.transport.now);
    assert_eq!(modes(&client), [FanMode::Auto; 2]);
}
#[test]
fn established_control_uses_one_exchange_and_replays_safety_events() {
    let mut client = client(FanHelperState::Enabled);
    client.status().unwrap();
    let before = client.transport.exchanges;
    let fans = client.mode(None, FanMode::Manual).unwrap();
    assert!(fans.iter().all(|fan| fan.mode == FanMode::Manual));
    assert_eq!(client.transport.exchanges - before, 1);

    client.transport.control.watchdog(15000);
    client.transport.now = 15000;
    let before = client.transport.exchanges;
    let fans = client.speed(None, 3000).unwrap();
    assert!(fans.iter().all(|fan| fan.target_rpm == Some(3000)));
    assert_eq!(client.transport.exchanges - before, 1);
    // Sleeping hands the fans back, and waking keeps them automatic instead of restoring 3000.
    client.sleep();
    client.wake();
    assert!(
        client
            .transport
            .control
            .hardware
            .fans
            .iter()
            .all(|fan| fan.mode == FanMode::Auto)
    );

    let before = client.transport.exchanges;
    client.mode(None, FanMode::Auto).unwrap();
    assert_eq!(client.transport.exchanges - before, 1);
}

/// An older helper binary: the write lands, but its reply still carries the reading from before it. Replaying the
/// older binary's wire behavior matters here: it records the `user` change in that same reply.
struct LaggingTransport {
    mode: FanMode,
    target: u32,
    exchanges: usize,
    sequence: u64,
    /// Never catches up: every reply still describes automatic fans.
    frozen: bool,
    /// The next request lands in the helper but its reply never reaches the App.
    fail_next: bool,
    /// How many replies after a reset still describe the state before it.
    lag_after_reset: u32,
    stale_reads: u32,
    stale_mode: FanMode,
    stale_target: u32,
    /// The next reset never reaches the helper.
    fail_reset: bool,
    /// Resets the helper applied.
    resets: usize,
}
impl LaggingTransport {
    fn new() -> Self {
        Self {
            mode: FanMode::Auto,
            target: 2000,
            exchanges: 0,
            sequence: 0,
            frozen: false,
            fail_next: false,
            lag_after_reset: 0,
            stale_reads: 0,
            stale_mode: FanMode::Auto,
            stale_target: 2000,
            fail_reset: false,
            resets: 0,
        }
    }
    fn record(&mut self, reason: FanReason) -> Vec<Change> {
        self.sequence += 1;
        vec![Change {
            sequence: self.sequence,
            reason,
        }]
    }
    fn reply(&self, mode: FanMode, target: u32, changes: Vec<Change>) -> Reply {
        Reply {
            epoch: 1,
            sequence: self.sequence,
            fans: [0, 1]
                .map(|id| FanState {
                    mode,
                    target_rpm: (mode == FanMode::Manual).then_some(target),
                    ..fan(id)
                })
                .to_vec(),
            changes,
            support: FanControlSupport::Unverified,
        }
    }
}
impl Transport for LaggingTransport {
    fn state(&self) -> FanHelperState {
        FanHelperState::Enabled
    }
    fn install(&mut self) -> Result<(), AppError> {
        Ok(())
    }
    fn uninstall(&mut self) -> Result<(), AppError> {
        Ok(())
    }
    fn exchange(&mut self, request: Request) -> Result<Reply, AppError> {
        self.exchanges += 1;
        if self.fail_next {
            self.fail_next = false;
            if let Request::SetSpeed { rpm, .. } = request {
                self.mode = FanMode::Manual;
                self.target = rpm;
                self.sequence += 1;
            }
            return Err(AppError::new("E_FAN_HELPER_UNAVAILABLE", "xpc"));
        }
        if self.stale_reads > 0 {
            self.stale_reads -= 1;
            return Ok(self.reply(self.stale_mode, self.stale_target, vec![]));
        }
        let (mode, target) = if self.frozen {
            (FanMode::Auto, 0)
        } else {
            (self.mode, self.target)
        };
        let mut changes = vec![];
        match request {
            Request::SetMode { mode, .. } => {
                self.mode = mode;
                changes = self.record(FanReason::User);
            }
            Request::SetSpeed { rpm, .. } => {
                self.mode = FanMode::Manual;
                self.target = rpm;
                changes = self.record(FanReason::User);
            }
            Request::Reset { reason } => {
                // The wire protocol accepts only these, as the real helper does.
                if !matches!(
                    reason,
                    FanReason::User | FanReason::AppQuit | FanReason::Sleep
                ) {
                    return Err(AppError::new("E_INVALID_ARG", "fan_reset_reason"));
                }
                if self.fail_reset {
                    self.fail_reset = false;
                    return Err(AppError::new("E_FAN_HELPER_UNAVAILABLE", "xpc"));
                }
                self.stale_mode = self.mode;
                self.stale_target = self.target;
                self.stale_reads = self.lag_after_reset;
                self.mode = FanMode::Auto;
                self.resets += 1;
                changes = self.record(reason);
            }
            _ => {}
        }
        Ok(self.reply(mode, target, changes))
    }
}
fn lagging(frozen: bool) -> (Client<LaggingTransport>, Arc<Mutex<Vec<FanChange>>>) {
    let published = Arc::new(Mutex::new(Vec::new()));
    let sink = published.clone();
    let mut transport = LaggingTransport::new();
    transport.frozen = frozen;
    let client = Client::new(
        transport,
        FanControlSupport::Unverified,
        Arc::new(move |change| sink.lock().unwrap().push(change)),
    );
    (client, published)
}
#[test]
fn a_stale_write_reply_is_read_again_before_the_app_publishes_or_saves_it() {
    let (mut client, published) = lagging(false);
    // Initial status, session reset, the write (whose reply is stale), then the confirming status.
    let fans = client.mode(None, FanMode::Manual).unwrap();
    assert!(fans.iter().all(|fan| fan.mode == FanMode::Manual));
    assert_eq!(client.transport.exchanges, 4);
    // The stale reply's own `user` event is not published as is: the sampler would cache it for five seconds.
    let last = published.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.reason, FanReason::User);
    assert!(last.fans.iter().all(|fan| fan.mode == FanMode::Manual));
    // Already manual: only the target shows that this write landed.
    published.lock().unwrap().clear();
    let before = client.transport.exchanges;
    let fans = client.speed(None, 3000).unwrap();
    assert!(
        fans.iter()
            .all(|fan| fan.mode == FanMode::Manual && fan.target_rpm == Some(3000))
    );
    assert_eq!(client.transport.exchanges - before, 2);
    let last = published.lock().unwrap().last().cloned().unwrap();
    assert_eq!(last.reason, FanReason::User);
    assert!(
        last.fans
            .iter()
            .all(|fan| fan.target_rpm == Some(3000) && fan.mode == FanMode::Manual)
    );
}

#[test]
fn an_unconfirmed_write_returns_to_automatic_instead_of_reporting_a_stale_reply() {
    let (mut client, published) = lagging(true);
    assert_eq!(
        client.mode(None, FanMode::Manual).unwrap_err().code,
        "E_FAN_WRITE_FAILED"
    );
    // The write is not reported as done: the App hands the fans back with a reason the helper accepts, so they are
    // not left manual unseen.
    assert_eq!(client.transport.mode, FanMode::Auto);
    // Nothing from the stale write reply is published as the latest reading; the hand-back is.
    let last = published.lock().unwrap().last().cloned().unwrap();
    assert!(last.fans.iter().all(|fan| fan.mode == FanMode::Auto));
}

#[test]
fn a_write_that_cannot_be_sent_still_hands_the_fans_back() {
    let (mut client, published) = lagging(false);
    client.mode(None, FanMode::Manual).unwrap();
    published.lock().unwrap().clear();
    // The helper applies the speed but its reply never reaches the App.
    client.transport.fail_next = true;
    assert_eq!(
        client.speed(None, 3000).unwrap_err().code,
        "E_FAN_HELPER_UNAVAILABLE"
    );
    assert_eq!(client.transport.mode, FanMode::Auto);
    let last = published.lock().unwrap().last().cloned().unwrap();
    assert!(last.fans.iter().all(|fan| fan.mode == FanMode::Auto));
}

#[test]
fn a_failed_hand_back_is_reset_again_by_the_next_heartbeat() {
    let (mut client, _) = lagging(false);
    // The first control starts the session with its own reset.
    client.mode(None, FanMode::Auto).unwrap();
    assert_eq!(client.transport.resets, 1);
    client.transport.fail_next = true;
    client.transport.fail_reset = true;
    assert_eq!(
        client.speed(None, 3000).unwrap_err().code,
        "E_FAN_HELPER_UNAVAILABLE"
    );
    assert_eq!(client.transport.resets, 1);
    // A temporary XPC failure must not leave the helper manual for as long as the App keeps heartbeating.
    client.heartbeat();
    assert_eq!(client.transport.resets, 2);
    assert_eq!(client.transport.mode, FanMode::Auto);
}

#[test]
fn a_hand_back_that_reads_stale_is_reset_again_by_the_next_heartbeat() {
    let (mut client, _) = lagging(false);
    client.mode(None, FanMode::Manual).unwrap();
    // The speed reply is lost, and so are the reads after the reset that should show it.
    client.transport.lag_after_reset = 20;
    client.transport.fail_next = true;
    assert_eq!(
        client.speed(None, 3000).unwrap_err().code,
        "E_FAN_HELPER_UNAVAILABLE"
    );
    assert_eq!(client.transport.mode, FanMode::Auto);
    // The first control's session reset, then the hand-back's own.
    assert_eq!(client.transport.resets, 2);
    // The next session start resets the helper again once its reads have caught up.
    client.heartbeat();
    assert_eq!(client.transport.resets, 3);
    assert_eq!(client.transport.mode, FanMode::Auto);
}

#[test]
fn first_control_resets_previous_session_and_failure_does_not_retry_writes() {
    let mut client = client(FanHelperState::Enabled);
    client.mode(None, FanMode::Manual).unwrap();
    // Initial status, mandatory session reset, then the requested control command.
    assert_eq!(client.transport.exchanges, 3);
    client.transport.down = true;
    let before = client.transport.exchanges;
    assert_eq!(
        client.mode(None, FanMode::Auto).unwrap_err().code,
        "E_FAN_HELPER_UNAVAILABLE"
    );
    // The failed write itself is never retried; the App probes the helper once to hand control back.
    assert_eq!(client.transport.exchanges - before, 2);
}

#[test]
fn silent_helper_reads_as_error_and_can_still_be_uninstalled() {
    let mut client = client(FanHelperState::Enabled);
    client.transport.down = true;
    assert_eq!(client.status().unwrap().status, FanHelperState::Error);
    // launchd stops it on unregister; the helper itself hands the fans back on SIGTERM.
    client.uninstall().unwrap();
    assert_eq!(client.transport.state, FanHelperState::NotInstalled);

    // One that answers but cannot restore automatic control stays registered, so its watchdog keeps trying.
    let mut client = self::client(FanHelperState::Enabled);
    client.status().unwrap();
    client.speed(None, 3000).unwrap();
    client.transport.control.hardware.fail_reset = true;
    assert_eq!(client.uninstall().unwrap_err().code, "E_FAN_WRITE_FAILED");
    assert_eq!(client.transport.state, FanHelperState::Enabled);
}
#[test]
fn reinstall_retries_registration_only_while_launchd_still_removes_the_old_job() {
    // Codes per attempt (the last one repeats), the state after a refusal, and how many waits remain.
    let run = |codes: &[i32], state: FanHelperState, waits: usize| {
        let (attempts, waited) = (Cell::new(0), Cell::new(0));
        let result = register(
            || {
                attempts.set(attempts.get() + 1);
                codes[(attempts.get() - 1).min(codes.len() - 1)]
            },
            || state,
            || {
                waited.set(waited.get() + 1);
                waited.get() <= waits
            },
        );
        (result, attempts.get(), waited.get())
    };
    // launchd refuses the new job until the old helper is gone, then accepts it.
    assert_eq!(
        run(&[1, 1, 0], FanHelperState::NotInstalled, 24),
        (Ok(()), 3, 2)
    );
    // A first registration waits for the user's approval instead.
    assert_eq!(
        run(&[1], FanHelperState::RequiresApproval, 24),
        (Ok(()), 1, 0)
    );
    // Still refused once the wait is over, or any other failure: report its code.
    assert_eq!(run(&[1], FanHelperState::NotInstalled, 3), (Err(1), 4, 4));
    assert_eq!(run(&[8], FanHelperState::Error, 24), (Err(8), 1, 0));
    // An invalid signature cannot recover by waiting for launchd teardown.
    assert_eq!(
        run(
            &[SERVICE_ERR_INVALID_SIGNATURE],
            FanHelperState::NotInstalled,
            24
        ),
        (Err(SERVICE_ERR_INVALID_SIGNATURE), 1, 0)
    );
}

#[test]
fn unbundled_state_and_service_errors_do_not_misreport_helper_not_enabled() {
    // Dev/unsigned builds have no bundled plist; SMAppServiceStatusNotFound (3) must read as not installed,
    // not as an installed-but-broken helper stuck in a failing reinstall loop.
    assert_eq!(service_state(false, 3), FanHelperState::NotInstalled);
    assert_eq!(service_state(false, 1), FanHelperState::NotInstalled);
    assert_eq!(service_state(true, 0), FanHelperState::NotInstalled);
    assert_eq!(service_state(true, 1), FanHelperState::Enabled);
    assert_eq!(service_state(true, 2), FanHelperState::RequiresApproval);
    assert_eq!(service_state(true, 3), FanHelperState::Error);

    // Unregistering an absent/NotFound job succeeds so reinstall can proceed to registration.
    assert!(unregister_outcome(0).is_ok());
    assert!(unregister_outcome(SERVICE_ERR_NOT_FOUND).is_ok());

    // Signature failures report E_FAN_UNAUTHORIZED; other register/unregister failures report
    // E_FAN_HELPER_UNAVAILABLE rather than the contradictory E_FAN_HELPER_NOT_ENABLED.
    assert_eq!(
        unregister_outcome(SERVICE_ERR_INVALID_SIGNATURE)
            .unwrap_err()
            .code,
        "E_FAN_UNAUTHORIZED"
    );
    assert_eq!(
        unregister_outcome(SERVICE_ERR_TIMEOUT).unwrap_err().code,
        "E_FAN_HELPER_UNAVAILABLE"
    );
    assert_eq!(
        unregister_outcome(1).unwrap_err().code,
        "E_FAN_HELPER_UNAVAILABLE"
    );
    assert_eq!(
        service_error("register", SERVICE_ERR_INVALID_SIGNATURE).code,
        "E_FAN_UNAUTHORIZED"
    );
    assert_eq!(
        service_error("register", 1).code,
        "E_FAN_HELPER_UNAVAILABLE"
    );
}

#[test]
fn unauthorized_helper_and_slow_startup_recover_across_reinstall() {
    struct ReinstallTransport {
        control: Controller<FakeHardware>,
        state: FanHelperState,
        unauthorized_on_exchange: bool,
        boot_failures: usize,
        unregistered: usize,
    }
    impl Transport for ReinstallTransport {
        fn state(&self) -> FanHelperState {
            self.state
        }
        fn install(&mut self) -> Result<(), AppError> {
            self.state = FanHelperState::Enabled;
            Ok(())
        }
        fn uninstall(&mut self) -> Result<(), AppError> {
            self.unregistered += 1;
            self.state = FanHelperState::NotInstalled;
            Ok(())
        }
        fn exchange(&mut self, request: Request) -> Result<Reply, AppError> {
            if self.unauthorized_on_exchange {
                return Err(AppError::new("E_FAN_UNAUTHORIZED", "audit_token"));
            }
            if self.boot_failures > 0 {
                self.boot_failures -= 1;
                return Err(AppError::new("E_FAN_HELPER_UNAVAILABLE", "xpc"));
            }
            self.control.request(request, 0, true)
        }
        fn startup_wait(&self) -> (usize, std::time::Duration) {
            (4, std::time::Duration::ZERO)
        }
    }

    let mut client = Client::new(
        ReinstallTransport {
            control: control(),
            state: FanHelperState::Enabled,
            unauthorized_on_exchange: true,
            boot_failures: 0,
            unregistered: 0,
        },
        FanControlSupport::Unverified,
        Arc::new(|_| {}),
    );
    // A stale helper rejecting our signature reads as Error and can still be unregistered.
    assert_eq!(client.status().unwrap().status, FanHelperState::Error);
    client.uninstall().unwrap();
    assert_eq!(client.transport.unregistered, 1);
    assert_eq!(client.transport.state, FanHelperState::NotInstalled);

    // Reinstalling an already-approved helper waits briefly while the newly launched daemon comes up.
    client.transport.unauthorized_on_exchange = false;
    client.transport.boot_failures = 2;
    assert_eq!(client.install().unwrap().status, FanHelperState::Enabled);
    assert_eq!(client.transport.boot_failures, 0);
}
#[test]
fn helper_notices_an_update_swapping_its_bundle_but_not_a_missing_or_restored_file() {
    use std::{ffi::CString, os::unix::ffi::OsStrExt, path::Path};
    let helper = |app: &Path| app.join("Contents/Library/Helpers/opennavo-fan-helper");
    let bundle = |app: &Path, version: &str| {
        std::fs::create_dir_all(helper(app).parent().unwrap()).unwrap();
        std::fs::write(helper(app), version).unwrap();
    };
    let root = tempfile::tempdir().unwrap();
    let app = root.path().join("OpenNavo.app");
    let aside = root.path().join("current_app");
    let update = root.path().join("update");
    bundle(&app, "0.1.10");
    let running = Executable::at(helper(&app)).unwrap();
    assert!(!running.replaced());
    // Moved away (the updater's fallback, or by hand): there is nothing for launchd to start yet.
    std::fs::rename(&app, &aside).unwrap();
    assert!(!running.replaced());
    // Put back unchanged (the updater's rollback): still the same file.
    std::fs::rename(&aside, &app).unwrap();
    assert!(!running.replaced());
    // The updater swaps both bundles in one step, then deletes the old one.
    bundle(&update, "0.1.11");
    let from = CString::new(update.as_os_str().as_bytes()).unwrap();
    let to = CString::new(app.as_os_str().as_bytes()).unwrap();
    // SAFETY: both are valid NUL-terminated paths that outlive the call.
    let swapped =
        unsafe { nix::libc::renamex_np(from.as_ptr(), to.as_ptr(), nix::libc::RENAME_SWAP) };
    assert_eq!(swapped, 0);
    assert!(running.replaced());
    std::fs::remove_dir_all(&update).unwrap();
    assert!(running.replaced());
}
#[test]
fn reconnect_replays_each_safety_reason_once_and_helper_epoch_resets_cursor() {
    let events = Arc::new(Mutex::new(vec![]));
    let sink = events.clone();
    let mut client = Client::new(
        FakeTransport {
            control: control(),
            state: FanHelperState::Enabled,
            now: 0,
            down: false,
            exchanges: 0,
            reads: Cell::new(0),
        },
        FanControlSupport::Unverified,
        Arc::new(move |c| sink.lock().unwrap().push(c.reason)),
    );
    client.status().unwrap();
    client.poll().unwrap();
    client.speed(None, 2000).unwrap();
    client.transport.control.watchdog(15000);
    client.transport.now = 15000;
    client.poll().unwrap();
    client.poll().unwrap();
    assert_eq!(
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|r| **r == FanReason::HeartbeatLost)
            .count(),
        1
    );
    client.transport.control = Controller::new(
        FakeHardware::new(),
        FanControlSupport::Unverified,
        15000,
        456,
    );
    client.poll().unwrap();
    assert_eq!(
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|r| **r == FanReason::HelperStarted)
            .count(),
        2
    );
}
#[test]
fn request_schema_has_only_five_commands_and_rejects_arbitrary_io() {
    for request in [
        r#"{"command":"write","key":"Ftst","value":1}"#,
        r#"{"command":"status","after":0,"epoch":null,"path":"/etc"}"#,
    ] {
        assert!(serde_json::from_str::<Request>(request).is_err());
    }
}
#[derive(Default)]
struct FakeSmc {
    values: BTreeMap<String, Value>,
    /// Every write attempt, refused or not.
    writes: Vec<(String, Vec<u8>)>,
    /// Older Apple firmware: fan mode writes are refused until Ftst is 1.
    needs_ftst: bool,
}
impl Smc for FakeSmc {
    fn read(&mut self, key: &str) -> Option<Value> {
        self.values.get(key).cloned()
    }
    fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
        self.writes.push((key.into(), bytes.to_vec()));
        let unlocked = self.read("Ftst").and_then(|v| v.number()) == Some(1.0);
        if self.needs_ftst && key.ends_with("Md") && !unlocked {
            return Err(AppError::new("E_FAN_WRITE_FAILED", "fake_locked"));
        }
        self.values.get_mut(key).unwrap().bytes = bytes.to_vec();
        Ok(())
    }
}
fn fake_smc() -> FakeSmc {
    let mut smc = FakeSmc::default();
    for (key, n) in [
        ("FNum", 1),
        ("F0Ac", 2000),
        ("F0Mn", 1200),
        ("F0Mx", 6000),
        ("F0Tg", 2000),
        ("F0Md", 0),
        ("FS! ", 0),
        ("Ftst", 0),
    ] {
        smc.values.insert(
            key.into(),
            Value {
                kind: *b"ui16",
                bytes: (n as u16).to_be_bytes().to_vec(),
            },
        );
    }
    smc.values.insert(
        "F0ID".into(),
        Value {
            kind: *b"{fds",
            bytes: [vec![0, 0, 0, 0], b"Left fan\0".to_vec()].concat(),
        },
    );
    smc
}
#[derive(Default)]
struct FakeDelay {
    waits: Vec<u64>,
}
impl Delay for FakeDelay {
    fn wait(&mut self, millis: u64) {
        self.waits.push(millis);
    }
}
#[test]
fn fan_ids_location_count_and_codecs_are_stable() {
    let mut smc = fake_smc();
    let fans = read_fans(&mut smc).unwrap();
    assert_eq!(fans[0].id, 0);
    assert_eq!(fans[0].name, "Left fan");
    smc.values.remove("F0ID");
    assert_eq!(read_fans(&mut smc).unwrap()[0].name, "Fan 1");
    smc.values.get_mut("FNum").unwrap().bytes = 0u16.to_be_bytes().to_vec();
    assert!(read_fans(&mut smc).is_none());
    for (kind, size) in [(*b"fpe2", 2), (*b"flt ", 4)] {
        let bytes = encoded(kind, size, 5000).unwrap();
        assert_eq!(Value { kind, bytes }.number(), Some(5000.0));
    }
    assert!(encoded(*b"fpe2", 2, 20000).is_err());
    assert!(
        Value {
            kind: *b"flt ",
            bytes: f32::NAN.to_le_bytes().to_vec()
        }
        .number()
        .is_none()
    );
}
#[test]
fn chip_strategies_only_write_their_allowed_keys_with_fake_delay() {
    let keys = |h: &SmcHardware<FakeSmc, FakeDelay>| {
        h.smc
            .writes
            .iter()
            .map(|(k, _)| k.clone())
            .collect::<Vec<_>>()
    };
    let run = |smc: FakeSmc, family: Family| {
        let mut h = SmcHardware::new(smc, family, FakeDelay::default());
        h.set_mode(0, FanMode::Manual).unwrap();
        h.set_speed(0, 3000).unwrap();
        assert_eq!(h.fans().unwrap()[0].mode, FanMode::Manual);
        h.reset().unwrap();
        assert_eq!(h.fans().unwrap()[0].mode, FanMode::Auto);
        h
    };
    // Intel: per-fan mode plus the FS! bitmask; no retries or waits.
    let mut smc = fake_smc();
    smc.values.remove("Ftst");
    let h = run(smc, Family::Intel);
    assert_eq!(keys(&h), ["F0Md", "FS! ", "F0Tg", "F0Md", "FS! "]);
    assert!(h.delay.waits.is_empty());
    // Apple firmware without Ftst (M5, M1 Max on macOS 27) takes the mode key directly; automatic also clears the
    // manual target.
    let mut smc = fake_smc();
    smc.values.remove("Ftst");
    smc.values.remove("FS! ");
    let h = run(smc, Family::Apple);
    assert_eq!(keys(&h), ["F0Md", "F0Tg", "F0Md", "F0Tg"]);
    assert_eq!(
        h.smc.values["F0Tg"].number(),
        Some(0.0),
        "automatic clears the manual target"
    );
    assert!(h.delay.waits.is_empty());
    // Older Apple firmware refuses the mode until Ftst unlocks it, then needs three seconds; reset locks it again.
    let mut smc = fake_smc();
    smc.values.remove("FS! ");
    smc.needs_ftst = true;
    let h = run(smc, Family::Apple);
    assert_eq!(
        keys(&h),
        ["F0Md", "Ftst", "F0Md", "F0Tg", "F0Md", "F0Tg", "Ftst"]
    );
    assert_eq!(h.delay.waits, [3000]);
    assert_eq!(h.smc.values["Ftst"].number(), Some(0.0));
}
#[test]
fn apple_without_ftst_or_mode_keys_fails_without_touching_other_keys() {
    let mut smc = fake_smc();
    smc.values.remove("Ftst");
    smc.values.remove("FS! ");
    smc.needs_ftst = true;
    let mut h = SmcHardware::new(smc, Family::Apple, FakeDelay::default());
    assert_eq!(
        h.set_mode(0, FanMode::Manual).unwrap_err().code,
        "E_FAN_WRITE_FAILED"
    );
    assert_eq!(h.smc.writes.len(), 1, "one direct attempt, no Ftst write");
    let mut smc = fake_smc();
    smc.values.remove("F0Md");
    let mut h = SmcHardware::new(smc, Family::Apple, FakeDelay::default());
    assert!(h.set_mode(0, FanMode::Manual).is_err());
    assert!(h.reset().is_err());
    assert!(h.smc.writes.is_empty());
}
#[test]
fn ftst_stays_unlocked_while_another_fan_is_manual() {
    let mut smc = fake_smc();
    smc.values.remove("FS! ");
    smc.needs_ftst = true;
    for (key, n) in [
        ("FNum", 2),
        ("F1Ac", 2000),
        ("F1Mn", 1200),
        ("F1Mx", 6000),
        ("F1Tg", 2000),
        ("F1Md", 0),
    ] {
        smc.values.insert(
            key.into(),
            Value {
                kind: *b"ui16",
                bytes: (n as u16).to_be_bytes().to_vec(),
            },
        );
    }
    let mut h = SmcHardware::new(smc, Family::Apple, FakeDelay::default());
    h.set_mode(0, FanMode::Manual).unwrap();
    h.set_mode(1, FanMode::Manual).unwrap();
    assert_eq!(h.delay.waits, [3000], "one unlock covers every fan");
    h.set_mode(0, FanMode::Auto).unwrap();
    assert_eq!(h.smc.values["Ftst"].number(), Some(1.0));
    assert_eq!(h.fans().unwrap()[1].mode, FanMode::Manual);
    h.set_mode(1, FanMode::Auto).unwrap();
    assert_eq!(h.smc.values["Ftst"].number(), Some(0.0));
}
#[test]
fn startup_reset_does_not_write_when_every_fan_is_already_automatic() {
    let mut smc = fake_smc();
    smc.values.remove("Ftst");
    smc.values.remove("FS! ");
    let mut h = SmcHardware::new(smc, Family::Apple, FakeDelay::default());
    h.reset().unwrap();
    assert!(h.smc.writes.is_empty());
}
#[test]
fn apple_system_mode_three_is_already_automatic_and_unlocks_via_ftst() {
    // Modern Apple Silicon (M3/M4+) keeps F0Md=3 under thermalmonitord and rejects writes until Ftst=1.
    let mut smc = fake_smc();
    smc.values.remove("FS! ");
    smc.needs_ftst = true;
    smc.values.insert(
        "F0Md".into(),
        Value {
            kind: *b"ui8 ",
            bytes: vec![3],
        },
    );
    smc.values.insert(
        "Ftst".into(),
        Value {
            kind: *b"ui8 ",
            bytes: vec![0],
        },
    );
    let mut h = SmcHardware::new(smc, Family::Apple, FakeDelay::default());
    assert_eq!(h.fans().unwrap()[0].mode, FanMode::Auto);
    // Reset and Auto mode must not touch locked F0Md=3 or Ftst=0.
    h.reset().unwrap();
    h.set_mode(0, FanMode::Auto).unwrap();
    assert!(h.smc.writes.is_empty());
    // Manual unlocks via Ftst, then reset returns to auto and releases Ftst.
    h.set_mode(0, FanMode::Manual).unwrap();
    assert_eq!(h.fans().unwrap()[0].mode, FanMode::Manual);
    assert_eq!(h.delay.waits, [3000]);
    h.reset().unwrap();
    assert_eq!(h.smc.values["Ftst"].number(), Some(0.0));
    // Once thermalmonitord reclaims mode 3, another reset is again a no-op.
    h.smc.values.get_mut("F0Md").unwrap().bytes = vec![3];
    let writes = h.smc.writes.len();
    h.reset().unwrap();
    assert_eq!(h.smc.writes.len(), writes);

    // Firmware that silently ignores F0Md=1 while Ftst=0 (leaving F0Md=3) still falls back to Ftst unlock.
    struct SilentLockSmc {
        inner: FakeSmc,
    }
    impl Smc for SilentLockSmc {
        fn read(&mut self, key: &str) -> Option<Value> {
            self.inner.read(key)
        }
        fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
            self.inner.writes.push((key.into(), bytes.to_vec()));
            let unlocked = self.inner.read("Ftst").and_then(|v| v.number()) == Some(1.0);
            if key == "F0Md" && !unlocked {
                // Returns Ok without changing mode 3.
                return Ok(());
            }
            self.inner.values.get_mut(key).unwrap().bytes = bytes.to_vec();
            Ok(())
        }
    }
    let mut inner = fake_smc();
    inner.values.remove("FS! ");
    inner.values.insert(
        "F0Md".into(),
        Value {
            kind: *b"ui8 ",
            bytes: vec![3],
        },
    );
    inner.values.insert(
        "Ftst".into(),
        Value {
            kind: *b"ui8 ",
            bytes: vec![0],
        },
    );
    let mut h = SmcHardware::new(SilentLockSmc { inner }, Family::Apple, FakeDelay::default());
    h.set_mode(0, FanMode::Manual).unwrap();
    assert_eq!(h.fans().unwrap()[0].mode, FanMode::Manual);
    assert_eq!(h.delay.waits, [3000]);
    assert_eq!(h.smc.inner.values["Ftst"].number(), Some(1.0));
}
#[test]
fn smc_flag_codec_and_unreadable_ftst_do_not_break_reset() {
    let bytes = encoded(*b"flag", 1, 1).unwrap();
    assert_eq!(
        Value {
            kind: *b"flag",
            bytes
        }
        .number(),
        Some(1.0)
    );
    assert!(encoded(*b"flag", 1, 2).is_err());

    // A flag-typed Ftst key reads, unlocks, and releases cleanly.
    let mut smc = fake_smc();
    smc.values.remove("FS! ");
    smc.needs_ftst = true;
    smc.values.insert(
        "Ftst".into(),
        Value {
            kind: *b"flag",
            bytes: vec![0],
        },
    );
    let mut h = SmcHardware::new(smc, Family::Apple, FakeDelay::default());
    h.reset().unwrap();
    assert!(h.smc.writes.is_empty());
    h.set_mode(0, FanMode::Manual).unwrap();
    assert_eq!(h.smc.values["Ftst"].number(), Some(1.0));
    h.reset().unwrap();
    assert_eq!(h.smc.values["Ftst"].number(), Some(0.0));

    // An unsupported SMC type on Ftst does not poison templates and break reset().
    let mut smc = fake_smc();
    smc.values.remove("FS! ");
    smc.values.insert(
        "Ftst".into(),
        Value {
            kind: *b"hex_",
            bytes: vec![0],
        },
    );
    let mut h = SmcHardware::new(smc, Family::Apple, FakeDelay::default());
    h.reset().unwrap();
    assert!(h.smc.writes.is_empty());
}
#[test]
fn failed_reset_does_not_spam_write_failed_or_misreport_helper_unreachable() {
    let mut hw = FakeHardware::new();
    hw.fail_reset = true;
    let ctrl = Controller::new(hw, FanControlSupport::Unverified, 0, 123);
    let events = Arc::new(Mutex::new(vec![]));
    let sink = events.clone();
    let mut client = Client::new(
        FakeTransport {
            control: ctrl,
            state: FanHelperState::Enabled,
            now: 0,
            down: false,
            exchanges: 0,
            reads: Cell::new(0),
        },
        FanControlSupport::Unverified,
        Arc::new(move |c| sink.lock().unwrap().push(c.reason)),
    );

    // The helper answered; an SMC reset failure must not misreport it as unreachable Error.
    assert_eq!(client.status().unwrap().status, FanHelperState::Enabled);
    let resets_after_first = client.transport.control.hardware.resets;

    // Repeated heartbeats and status probes must neither re-send Reset nor emit more WriteFailed events.
    for tick in 1..=10 {
        client.transport.now = tick * 5000;
        client.heartbeat();
        assert_eq!(client.status().unwrap().status, FanHelperState::Enabled);
    }
    assert_eq!(client.transport.control.hardware.resets, resets_after_first);
    assert_eq!(
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|r| **r == FanReason::WriteFailed)
            .count(),
        1
    );

    // Even a rejected user command (which calls hand_back) must not restart a heartbeat Reset/WriteFailed loop.
    assert_eq!(
        client.mode(None, FanMode::Manual).unwrap_err().code,
        "E_FAN_WRITE_FAILED"
    );
    let resets_after_failed_mode = client.transport.control.hardware.resets;
    for tick in 11..=15 {
        client.transport.now = tick * 5000;
        client.heartbeat();
    }
    assert_eq!(
        client.transport.control.hardware.resets,
        resets_after_failed_mode
    );
    assert_eq!(
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|r| **r == FanReason::WriteFailed)
            .count(),
        1
    );

    // Once the helper's watchdog clears restore_pending, manual control recovers cleanly.
    client.transport.control.hardware.fail_reset = false;
    client.transport.control.watchdog(80000);
    let fans = client.mode(None, FanMode::Manual).unwrap();
    assert!(fans.iter().all(|f| f.mode == FanMode::Manual));
}
#[test]
fn hand_back_status_write_failed_still_retries_reset_on_next_heartbeat() {
    struct StatusReadFailTransport {
        inner: LaggingTransport,
        fail_next_status: bool,
    }
    impl Transport for StatusReadFailTransport {
        fn state(&self) -> FanHelperState {
            self.inner.state()
        }
        fn install(&mut self) -> Result<(), AppError> {
            self.inner.install()
        }
        fn uninstall(&mut self) -> Result<(), AppError> {
            self.inner.uninstall()
        }
        fn exchange(&mut self, request: Request) -> Result<Reply, AppError> {
            if self.fail_next_status && matches!(request, Request::Status { .. }) {
                self.fail_next_status = false;
                return Err(AppError::new("E_FAN_WRITE_FAILED", "smc"));
            }
            self.inner.exchange(request)
        }
    }

    let mut client = Client::new(
        StatusReadFailTransport {
            inner: LaggingTransport::new(),
            fail_next_status: false,
        },
        FanControlSupport::Unverified,
        Arc::new(|_| {}),
    );
    client.mode(None, FanMode::Manual).unwrap();
    assert_eq!(client.transport.inner.resets, 1);

    // The speed write lands in the helper while its reply is lost, then hand_back's pre-reset Status poll
    // fails with E_FAN_WRITE_FAILED before Reset is ever sent.
    client.transport.inner.fail_next = true;
    client.transport.fail_next_status = true;
    assert_eq!(
        client.speed(None, 3000).unwrap_err().code,
        "E_FAN_HELPER_UNAVAILABLE"
    );
    // Reset was never sent during hand_back, so the fan is still manual.
    assert_eq!(client.transport.inner.resets, 1);
    assert_eq!(client.transport.inner.mode, FanMode::Manual);

    // Because Reset never ran, the next heartbeat must retry the session reset and restore Auto.
    client.heartbeat();
    assert_eq!(client.transport.inner.resets, 2);
    assert_eq!(client.transport.inner.mode, FanMode::Auto);
}
#[test]
fn lagging_manual_mode_without_ftst_is_still_reset_after_speed_write_failure() {
    struct LaggingModeSmc {
        inner: FakeSmc,
        pending_mode: Option<(u8, usize)>,
        fail_speed_write: bool,
    }
    impl Smc for LaggingModeSmc {
        fn read(&mut self, key: &str) -> Option<Value> {
            if key == "F0Md"
                && let Some((value, reads_left)) = self.pending_mode
            {
                if reads_left == 0 {
                    self.inner.values.get_mut("F0Md").unwrap().bytes = vec![value];
                    self.pending_mode = None;
                } else {
                    self.pending_mode = Some((value, reads_left - 1));
                }
            }
            self.inner.read(key)
        }
        fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
            self.inner.writes.push((key.into(), bytes.to_vec()));
            if key == "F0Tg" && self.fail_speed_write {
                return Err(AppError::new("E_FAN_WRITE_FAILED", "fake_speed_fail"));
            }
            if key == "F0Md" {
                // Accept the write, but delay its visibility across several reads.
                self.pending_mode = Some((bytes[0], 4));
                return Ok(());
            }
            self.inner.values.get_mut(key).unwrap().bytes = bytes.to_vec();
            Ok(())
        }
    }

    let mut inner = fake_smc();
    inner.values.remove("Ftst");
    inner.values.remove("FS! ");
    inner.values.insert(
        "F0Md".into(),
        Value {
            kind: *b"ui8 ",
            bytes: vec![3],
        },
    );
    let mut h = SmcHardware::new(
        LaggingModeSmc {
            inner,
            pending_mode: None,
            fail_speed_write: true,
        },
        Family::Apple,
        FakeDelay::default(),
    );
    // Normal startup reset with F0Md=3 still skips writing.
    h.reset().unwrap();
    assert!(h.smc.inner.writes.is_empty());

    // Manual write F0Md=1 succeeds with lagging readback (still returns 3), then F0Tg fails -> reset().
    // reset() must still write F0Md=0 instead of skipping on the stale mode-3 readback.
    h.set_mode(0, FanMode::Manual).unwrap();
    assert!(h.set_speed(0, 3000).is_err());
    h.reset().unwrap();
    let mode_writes = |h: &SmcHardware<LaggingModeSmc, FakeDelay>| -> Vec<u8> {
        h.smc
            .inner
            .writes
            .iter()
            .filter(|(k, _)| k == "F0Md")
            .map(|(_, b)| b[0])
            .collect()
    };
    assert_eq!(mode_writes(&h), [1, 0]);

    // Once the delayed writes settle, the fan ends up automatic, never stranded in manual.
    for _ in 0..6 {
        let fans = h.fans().unwrap();
        assert_eq!(fans[0].mode, FanMode::Auto);
    }

    // Same for set_mode(Auto) while a prior manual write is still lagging behind mode 3.
    h.smc.inner.values.get_mut("F0Md").unwrap().bytes = vec![3];
    h.set_mode(0, FanMode::Manual).unwrap();
    h.set_mode(0, FanMode::Auto).unwrap();
    assert_eq!(mode_writes(&h), [1, 0, 1, 0]);
    for _ in 0..6 {
        assert_eq!(h.fans().unwrap()[0].mode, FanMode::Auto);
    }
}
#[test]
fn system_takeover_after_confirmed_manual_does_not_force_locked_reset_or_block_ftst_release() {
    // Part A: single fan enters manual, then macOS reclaims F0Md=0 and Ftst=0 (locking F0Md).
    // A subsequent sleep reset must not force writes to the locked mode key or get stuck in restore_pending.
    let mut smc = fake_smc();
    smc.values.remove("FS! ");
    smc.needs_ftst = true;
    let mut h = SmcHardware::new(smc, Family::Apple, FakeDelay::default());
    h.set_mode(0, FanMode::Manual).unwrap();
    assert_eq!(h.fans().unwrap()[0].mode, FanMode::Manual);
    // System reclaims fan control.
    h.smc.values.get_mut("F0Md").unwrap().bytes = 0u16.to_be_bytes().to_vec();
    h.smc.values.get_mut("Ftst").unwrap().bytes = 0u16.to_be_bytes().to_vec();
    let writes_before = h.smc.writes.len();
    for _ in 0..10 {
        h.reset().unwrap();
    }
    assert_eq!(h.smc.writes.len(), writes_before);
    // Subsequent manual control still works cleanly.
    h.set_mode(0, FanMode::Manual).unwrap();
    assert_eq!(h.fans().unwrap()[0].mode, FanMode::Manual);

    // Part B: dual fan — both fans enter manual, system reclaims fan 0, then user returns fan 1 to Auto.
    // A stale pending flag for fan 0 must not block releasing Ftst.
    let mut smc = fake_smc();
    smc.values.remove("FS! ");
    smc.needs_ftst = true;
    for (key, n) in [
        ("FNum", 2),
        ("F1Ac", 2000),
        ("F1Mn", 1200),
        ("F1Mx", 6000),
        ("F1Tg", 2000),
        ("F1Md", 0),
    ] {
        smc.values.insert(
            key.into(),
            Value {
                kind: *b"ui16",
                bytes: (n as u16).to_be_bytes().to_vec(),
            },
        );
    }
    let mut h = SmcHardware::new(smc, Family::Apple, FakeDelay::default());
    h.set_mode(0, FanMode::Manual).unwrap();
    h.set_mode(1, FanMode::Manual).unwrap();
    assert!(h.fans().unwrap().iter().all(|f| f.mode == FanMode::Manual));
    // System reclaims fan 0 while fan 1 is still manual.
    h.smc.values.get_mut("F0Md").unwrap().bytes = 0u16.to_be_bytes().to_vec();
    h.set_mode(1, FanMode::Auto).unwrap();
    assert_eq!(h.smc.values["Ftst"].number(), Some(0.0));
}
#[test]
fn silent_ignored_reset_with_failed_readback_still_recovers_on_later_heartbeats() {
    struct SilentResetHardware {
        fans: Vec<FanState>,
        silent_resets_remaining: usize,
        fail_read_once: bool,
        resets: usize,
    }
    impl Hardware for SilentResetHardware {
        fn fans(&mut self) -> Result<Vec<FanState>, AppError> {
            if self.fail_read_once {
                self.fail_read_once = false;
                return Err(AppError::new("E_FAN_WRITE_FAILED", "smc"));
            }
            Ok(self.fans.clone())
        }
        fn set_mode(&mut self, id: u32, mode: FanMode) -> Result<(), AppError> {
            self.fans[id as usize].mode = mode;
            Ok(())
        }
        fn set_speed(&mut self, id: u32, rpm: u32) -> Result<(), AppError> {
            self.fans[id as usize].target_rpm = Some(rpm);
            Ok(())
        }
        fn reset(&mut self) -> Result<(), AppError> {
            self.resets += 1;
            if self.silent_resets_remaining > 0 {
                // Firmware accepts the write with Ok(()) while leaving the fan Manual.
                self.silent_resets_remaining -= 1;
                return Ok(());
            }
            for f in &mut self.fans {
                f.mode = FanMode::Auto;
            }
            Ok(())
        }
        fn temperature(&mut self) -> Option<f64> {
            Some(50.0)
        }
        fn serious_pressure(&self) -> bool {
            false
        }
    }
    struct SimTransport {
        control: Controller<SilentResetHardware>,
        now: u64,
        drop_next_speed_reply: bool,
        fail_read_on_next_reset: bool,
    }
    impl Transport for SimTransport {
        fn state(&self) -> FanHelperState {
            FanHelperState::Enabled
        }
        fn install(&mut self) -> Result<(), AppError> {
            Ok(())
        }
        fn uninstall(&mut self) -> Result<(), AppError> {
            Ok(())
        }
        fn exchange(&mut self, request: Request) -> Result<Reply, AppError> {
            if self.drop_next_speed_reply && matches!(request, Request::SetSpeed { .. }) {
                self.drop_next_speed_reply = false;
                let _ = self.control.request(request, self.now, true);
                return Err(AppError::new("E_FAN_HELPER_UNAVAILABLE", "xpc"));
            }
            if self.fail_read_on_next_reset && matches!(request, Request::Reset { .. }) {
                self.fail_read_on_next_reset = false;
                self.control.hardware.fail_read_once = true;
            }
            self.control.request(request, self.now, true)
        }
    }

    let hw = SilentResetHardware {
        fans: vec![fan(0)],
        silent_resets_remaining: 0,
        fail_read_once: false,
        resets: 0,
    };
    let mut client = Client::new(
        SimTransport {
            control: Controller::new(hw, FanControlSupport::Unverified, 0, 123),
            now: 0,
            drop_next_speed_reply: false,
            fail_read_on_next_reset: false,
        },
        FanControlSupport::Unverified,
        Arc::new(|_| {}),
    );
    client.mode(None, FanMode::Manual).unwrap();
    assert_eq!(
        client.transport.control.hardware.fans[0].mode,
        FanMode::Manual
    );

    // Firmware silently ignores the next 3 reset attempts (hand_back's Reset, the watchdog retry,
    // and one more heartbeat retry), and the post-reset readback in hand_back fails with E_FAN_WRITE_FAILED.
    client.transport.control.hardware.silent_resets_remaining = 3;
    client.transport.drop_next_speed_reply = true;
    client.transport.fail_read_on_next_reset = true;
    assert_eq!(
        client.speed(None, 3000).unwrap_err().code,
        "E_FAN_HELPER_UNAVAILABLE"
    );
    assert_eq!(
        client.transport.control.hardware.fans[0].mode,
        FanMode::Manual
    );

    // Simulate 30 seconds of 1s watchdogs + 5s heartbeats.
    for sec in 1..=30u64 {
        client.transport.now = sec * 1000;
        client.transport.control.watchdog(client.transport.now);
        if sec.is_multiple_of(5) {
            client.heartbeat();
        }
    }
    assert_eq!(
        client.transport.control.hardware.fans[0].mode,
        FanMode::Auto
    );
}
#[test]
fn first_manual_mode_and_speed_after_stale_reset_are_not_reverted_by_heartbeat() {
    // Previous session left an older helper manual, so the initial Reset reply carries stale Manual.
    // Starting with either mode(Manual) or speed(3000) must confirm the reset before proceeding so
    // the next heartbeat does not undo the user's manual setting.
    let mut transport = LaggingTransport::new();
    transport.mode = FanMode::Manual;
    let mut client = Client::new(transport, FanControlSupport::Unverified, Arc::new(|_| {}));
    let fans = client.mode(None, FanMode::Manual).unwrap();
    assert!(fans.iter().all(|f| f.mode == FanMode::Manual));
    assert_eq!(client.transport.resets, 1);
    client.heartbeat();
    assert_eq!(client.transport.mode, FanMode::Manual);
    assert_eq!(client.transport.resets, 1);

    let mut transport = LaggingTransport::new();
    transport.mode = FanMode::Manual;
    let mut client = Client::new(transport, FanControlSupport::Unverified, Arc::new(|_| {}));
    let fans = client.speed(None, 3000).unwrap();
    assert!(
        fans.iter()
            .all(|f| f.mode == FanMode::Manual && f.target_rpm == Some(3000))
    );
    assert_eq!(client.transport.resets, 1);
    client.heartbeat();
    assert_eq!(client.transport.mode, FanMode::Manual);
    assert_eq!(client.transport.target, 3000);
    assert_eq!(client.transport.resets, 1);
}
#[test]
fn unreadable_mode_key_during_recovery_does_not_mark_manual_fan_automatic() {
    struct GlitchModeSmc {
        inner: FakeSmc,
        fail_mode_read: bool,
        fail_mode_read_after_next_auto_write: bool,
        mode_read_failures: usize,
        silent_auto_writes: usize,
    }
    impl Smc for GlitchModeSmc {
        fn read(&mut self, key: &str) -> Option<Value> {
            if key == "F0Md" && self.fail_mode_read {
                self.mode_read_failures += 1;
                return None;
            }
            self.inner.read(key)
        }
        fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
            self.inner.writes.push((key.into(), bytes.to_vec()));
            if key == "F0Md" && bytes == 0u16.to_be_bytes() {
                if self.fail_mode_read_after_next_auto_write {
                    // Fail only the post-reset fans() readback, never the reads before the write.
                    self.fail_mode_read_after_next_auto_write = false;
                    self.fail_mode_read = true;
                }
                if self.silent_auto_writes > 0 {
                    self.silent_auto_writes -= 1;
                    return Ok(());
                }
            }
            self.inner.values.get_mut(key).unwrap().bytes = bytes.to_vec();
            Ok(())
        }
    }
    struct FixedTemp<H>(H);
    impl<H: Hardware> Hardware for FixedTemp<H> {
        fn fans(&mut self) -> Result<Vec<FanState>, AppError> {
            self.0.fans()
        }
        fn set_mode(&mut self, id: u32, mode: FanMode) -> Result<(), AppError> {
            self.0.set_mode(id, mode)
        }
        fn set_speed(&mut self, id: u32, rpm: u32) -> Result<(), AppError> {
            self.0.set_speed(id, rpm)
        }
        fn reset(&mut self) -> Result<(), AppError> {
            self.0.reset()
        }
        fn release_idle(&mut self) -> Result<(), AppError> {
            self.0.release_idle()
        }
        fn temperature(&mut self) -> Option<f64> {
            Some(50.0)
        }
        fn serious_pressure(&self) -> bool {
            false
        }
    }
    struct GlitchTransport {
        control: Controller<FixedTemp<SmcHardware<GlitchModeSmc, FakeDelay>>>,
        now: u64,
        drop_next_speed_reply: bool,
        fail_post_reset_readback: bool,
        fail_next_confirm_status: bool,
        post_reset_readback_failed: bool,
        confirm_status_readback_failed: bool,
    }
    impl Transport for GlitchTransport {
        fn state(&self) -> FanHelperState {
            FanHelperState::Enabled
        }
        fn install(&mut self) -> Result<(), AppError> {
            Ok(())
        }
        fn uninstall(&mut self) -> Result<(), AppError> {
            Ok(())
        }
        fn exchange(&mut self, request: Request) -> Result<Reply, AppError> {
            if self.drop_next_speed_reply && matches!(request, Request::SetSpeed { .. }) {
                self.drop_next_speed_reply = false;
                let _ = self.control.request(request, self.now, true);
                return Err(AppError::new("E_FAN_HELPER_UNAVAILABLE", "xpc"));
            }
            if self.fail_post_reset_readback && matches!(request, Request::Reset { .. }) {
                self.fail_post_reset_readback = false;
                self.control
                    .hardware
                    .0
                    .smc
                    .fail_mode_read_after_next_auto_write = true;
                let before = self.control.hardware.0.smc.mode_read_failures;
                let result = self.control.request(request, self.now, true);
                self.control.hardware.0.smc.fail_mode_read = false;
                assert_eq!(result.as_ref().unwrap_err().code, "E_FAN_WRITE_FAILED");
                assert!(self.control.hardware.0.smc.mode_read_failures > before);
                self.post_reset_readback_failed = true;
                self.fail_next_confirm_status = true;
                return result;
            }
            if self.fail_next_confirm_status && matches!(request, Request::Status { .. }) {
                self.fail_next_confirm_status = false;
                self.control.hardware.0.smc.fail_mode_read = true;
                let before = self.control.hardware.0.smc.mode_read_failures;
                let result = self.control.request(request, self.now, true);
                self.control.hardware.0.smc.fail_mode_read = false;
                assert_eq!(result.as_ref().unwrap_err().code, "E_FAN_WRITE_FAILED");
                assert!(self.control.hardware.0.smc.mode_read_failures > before);
                self.confirm_status_readback_failed = true;
                return result;
            }
            self.control.request(request, self.now, true)
        }
    }

    let mut inner = fake_smc();
    inner.values.remove("Ftst");
    inner.values.remove("FS! ");
    let smc = GlitchModeSmc {
        inner,
        fail_mode_read: false,
        fail_mode_read_after_next_auto_write: false,
        mode_read_failures: 0,
        silent_auto_writes: 0,
    };
    let mut hw = SmcHardware::new(smc, Family::Apple, FakeDelay::default());
    // Directly verify SmcHardware::fans() rejects a missing F0Md read instead of defaulting to Auto.
    hw.set_mode(0, FanMode::Manual).unwrap();
    assert_eq!(hw.fans().unwrap()[0].mode, FanMode::Manual);
    hw.smc.fail_mode_read = true;
    assert_eq!(hw.fans().unwrap_err().code, "E_FAN_WRITE_FAILED");
    hw.smc.fail_mode_read = false;
    hw.reset().unwrap();

    // End-to-end 30s simulation: firmware ignores the first 3 auto writes, post-reset readback in
    // hand_back fails to read F0Md, AND the first confirmation Status poll also fails to read F0Md.
    // Client must stay PendingConfirm across the unreadable mode reads and recover to Auto.
    let mut client = Client::new(
        GlitchTransport {
            control: Controller::new(FixedTemp(hw), FanControlSupport::Unverified, 0, 123),
            now: 0,
            drop_next_speed_reply: false,
            fail_post_reset_readback: false,
            fail_next_confirm_status: false,
            post_reset_readback_failed: false,
            confirm_status_readback_failed: false,
        },
        FanControlSupport::Unverified,
        Arc::new(|_| {}),
    );
    client.mode(None, FanMode::Manual).unwrap();
    client.transport.control.hardware.0.smc.silent_auto_writes = 3;
    client.transport.drop_next_speed_reply = true;
    client.transport.fail_post_reset_readback = true;
    assert_eq!(
        client.speed(None, 3000).unwrap_err().code,
        "E_FAN_HELPER_UNAVAILABLE"
    );
    assert!(client.transport.post_reset_readback_failed);

    for sec in 1..=30u64 {
        client.transport.now = sec * 1000;
        client.transport.control.watchdog(client.transport.now);
        if sec.is_multiple_of(5) {
            client.heartbeat();
        }
    }
    assert!(client.transport.confirm_status_readback_failed);
    assert_eq!(
        client.transport.control.hardware.fans().unwrap()[0].mode,
        FanMode::Auto
    );
}
#[test]
fn startup_discovery_recovers_controllable_fan_and_ftst_when_one_mode_key_is_unreadable() {
    let mut smc = fake_smc();
    smc.values.remove("FS! ");
    for (key, n) in [
        ("FNum", 2),
        ("F0Md", 1),
        ("Ftst", 1),
        ("F1Ac", 2000),
        ("F1Mn", 1200),
        ("F1Mx", 6000),
        ("F1Tg", 2000),
    ] {
        smc.values.insert(
            key.into(),
            Value {
                kind: *b"ui16",
                bytes: (n as u16).to_be_bytes().to_vec(),
            },
        );
    }
    // Fan 1 has no readable mode key; daemon startup discovery must still find both fans so
    // Controller::new() runs startup recovery for fan 0 and releases Ftst.
    let mut hardware = SmcHardware::new(smc, Family::Apple, FakeDelay::default());
    let count = hardware.discover_fan_count().unwrap();
    assert_eq!(count, 2);
    let support = Family::Apple.support(count);
    assert_eq!(support, FanControlSupport::Unverified);
    let mut control = Controller::new(hardware, support, 0, 123);
    assert_eq!(control.hardware.smc.values["F0Md"].number(), Some(0.0));
    assert_eq!(control.hardware.smc.values["Ftst"].number(), Some(0.0));
    let keys: Vec<&str> = control
        .hardware
        .smc
        .writes
        .iter()
        .map(|(k, _)| k.as_str())
        .collect();
    assert_eq!(keys, ["F0Md", "F0Tg", "Ftst"]);
    // Control-time strict fan read still refuses the missing F1Md instead of faking Auto.
    assert_eq!(
        control.hardware.fans().unwrap_err().code,
        "E_FAN_WRITE_FAILED"
    );
}
#[test]
fn intel_dual_fan_lagging_mask_writes_do_not_overwrite_each_other() {
    struct LaggingMaskSmc {
        inner: FakeSmc,
        pending_mask: Option<(Vec<u8>, usize)>,
    }
    impl Smc for LaggingMaskSmc {
        fn read(&mut self, key: &str) -> Option<Value> {
            if key == "FS! "
                && let Some((ref bytes, reads_left)) = self.pending_mask
            {
                if reads_left == 0 {
                    self.inner.values.get_mut("FS! ").unwrap().bytes = bytes.clone();
                    self.pending_mask = None;
                } else {
                    self.pending_mask = Some((bytes.clone(), reads_left - 1));
                }
            }
            self.inner.read(key)
        }
        fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
            self.inner.writes.push((key.into(), bytes.to_vec()));
            if key == "FS! " {
                self.pending_mask = Some((bytes.to_vec(), 4));
                return Ok(());
            }
            self.inner.values.get_mut(key).unwrap().bytes = bytes.to_vec();
            Ok(())
        }
    }

    let mut inner = fake_smc();
    inner.values.remove("Ftst");
    inner.values.remove("F0Md");
    for (key, n) in [
        ("FNum", 2),
        ("F1Ac", 2000),
        ("F1Mn", 1200),
        ("F1Mx", 6000),
        ("F1Tg", 2000),
    ] {
        inner.values.insert(
            key.into(),
            Value {
                kind: *b"ui16",
                bytes: (n as u16).to_be_bytes().to_vec(),
            },
        );
    }
    let mut h = SmcHardware::new(
        LaggingMaskSmc {
            inner,
            pending_mask: None,
        },
        Family::Intel,
        FakeDelay::default(),
    );
    let mask_writes = |h: &SmcHardware<LaggingMaskSmc, FakeDelay>| -> Vec<u16> {
        h.smc
            .inner
            .writes
            .iter()
            .filter(|(k, _)| k == "FS! ")
            .map(|(_, b)| u16::from_be_bytes([b[0], b[1]]))
            .collect()
    };

    // Entering manual on fan 0 then fan 1 while FS! lags must write 0x01 then 0x03 (never 0x02).
    h.set_mode(0, FanMode::Manual).unwrap();
    h.set_mode(1, FanMode::Manual).unwrap();
    assert_eq!(mask_writes(&h), [0x01, 0x03]);
    for _ in 0..5 {
        let _ = h.fans();
    }
    assert!(h.fans().unwrap().iter().all(|f| f.mode == FanMode::Manual));

    // Returning to Auto on fan 0 then fan 1 while FS! lags at 0x03 must write 0x02 then 0x00.
    h.set_mode(0, FanMode::Auto).unwrap();
    h.set_mode(1, FanMode::Auto).unwrap();
    assert_eq!(mask_writes(&h), [0x01, 0x03, 0x02, 0x00]);
    for _ in 0..5 {
        let _ = h.fans();
    }
    assert!(h.fans().unwrap().iter().all(|f| f.mode == FanMode::Auto));

    // After a global reset from 0x03 -> 0x00 while FS! still lags at 0x03, setting only fan 0 manual
    // must write 0x01 (not 0x03), keeping fan 1 automatic.
    h.set_mode(0, FanMode::Manual).unwrap();
    h.set_mode(1, FanMode::Manual).unwrap();
    for _ in 0..5 {
        let _ = h.fans();
    }
    assert_eq!(h.smc.inner.values["FS! "].number(), Some(3.0));
    let before = mask_writes(&h).len();
    h.reset().unwrap();
    h.set_mode(0, FanMode::Manual).unwrap();
    assert_eq!(&mask_writes(&h)[before..], [0x00, 0x01]);
    for _ in 0..5 {
        let _ = h.fans();
    }
    let fans = h.fans().unwrap();
    assert_eq!(fans[0].mode, FanMode::Manual);
    assert_eq!(fans[1].mode, FanMode::Auto);
}
#[test]
fn apple_auto_switch_with_lagging_mode_readback_still_releases_ftst() {
    struct LagAutoSmc {
        inner: FakeSmc,
        pending_auto: BTreeMap<String, usize>,
    }
    impl Smc for LagAutoSmc {
        fn read(&mut self, key: &str) -> Option<Value> {
            if let Some(left) = self.pending_auto.get_mut(key) {
                if *left == 0 {
                    self.pending_auto.remove(key);
                    self.inner.values.get_mut(key).unwrap().bytes = 0u16.to_be_bytes().to_vec();
                } else {
                    *left -= 1;
                }
            }
            self.inner.read(key)
        }
        fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
            self.inner.writes.push((key.into(), bytes.to_vec()));
            let unlocked = self.inner.read("Ftst").and_then(|v| v.number()) == Some(1.0);
            if key.ends_with("Md") && !unlocked {
                return Err(AppError::new("E_FAN_WRITE_FAILED", "fake_locked"));
            }
            if key.ends_with("Md") && bytes == 0u16.to_be_bytes() {
                // Delay the auto readback by 1 read so set_mode(..., Auto) still sees Manual,
                // while Controller::confirm_mode() sees Auto on the next read.
                self.pending_auto.insert(key.into(), 1);
                return Ok(());
            }
            self.inner.values.get_mut(key).unwrap().bytes = bytes.to_vec();
            Ok(())
        }
    }
    struct FixedTemp<H>(H);
    impl<H: Hardware> Hardware for FixedTemp<H> {
        fn fans(&mut self) -> Result<Vec<FanState>, AppError> {
            self.0.fans()
        }
        fn set_mode(&mut self, id: u32, mode: FanMode) -> Result<(), AppError> {
            self.0.set_mode(id, mode)
        }
        fn set_speed(&mut self, id: u32, rpm: u32) -> Result<(), AppError> {
            self.0.set_speed(id, rpm)
        }
        fn reset(&mut self) -> Result<(), AppError> {
            self.0.reset()
        }
        fn release_idle(&mut self) -> Result<(), AppError> {
            self.0.release_idle()
        }
        fn temperature(&mut self) -> Option<f64> {
            Some(50.0)
        }
        fn serious_pressure(&self) -> bool {
            false
        }
    }

    // Single fan: enter manual (Ftst=1), then return to Auto with 1-read lag on F0Md.
    let mut inner = fake_smc();
    inner.values.remove("FS! ");
    let mut c = Controller::new(
        FixedTemp(SmcHardware::new(
            LagAutoSmc {
                inner,
                pending_auto: BTreeMap::new(),
            },
            Family::Apple,
            FakeDelay::default(),
        )),
        FanControlSupport::Unverified,
        0,
        123,
    );
    c.request(
        Request::SetMode {
            fan_id: None,
            mode: FanMode::Manual,
        },
        10,
        true,
    )
    .unwrap();
    assert_eq!(c.hardware.0.smc.inner.values["Ftst"].number(), Some(1.0));
    let reply = c
        .request(
            Request::SetMode {
                fan_id: None,
                mode: FanMode::Auto,
            },
            20,
            true,
        )
        .unwrap();
    assert!(reply.fans.iter().all(|f| f.mode == FanMode::Auto));
    assert_eq!(c.hardware.0.smc.inner.values["Ftst"].number(), Some(0.0));

    // Dual fan: returning fan 0 to Auto keeps Ftst=1 while fan 1 is manual; returning fan 1
    // (with 1-read lag) releases Ftst to 0 once confirm_mode confirms both fans are Auto.
    let mut inner = fake_smc();
    inner.values.remove("FS! ");
    for (key, n) in [
        ("FNum", 2),
        ("F1Ac", 2000),
        ("F1Mn", 1200),
        ("F1Mx", 6000),
        ("F1Tg", 2000),
        ("F1Md", 0),
    ] {
        inner.values.insert(
            key.into(),
            Value {
                kind: *b"ui16",
                bytes: (n as u16).to_be_bytes().to_vec(),
            },
        );
    }
    let mut c = Controller::new(
        FixedTemp(SmcHardware::new(
            LagAutoSmc {
                inner,
                pending_auto: BTreeMap::new(),
            },
            Family::Apple,
            FakeDelay::default(),
        )),
        FanControlSupport::Unverified,
        0,
        123,
    );
    c.request(
        Request::SetMode {
            fan_id: None,
            mode: FanMode::Manual,
        },
        10,
        true,
    )
    .unwrap();
    assert_eq!(c.hardware.0.smc.inner.values["Ftst"].number(), Some(1.0));
    c.request(
        Request::SetMode {
            fan_id: Some(0),
            mode: FanMode::Auto,
        },
        20,
        true,
    )
    .unwrap();
    assert_eq!(c.hardware.0.smc.inner.values["Ftst"].number(), Some(1.0));
    let reply = c
        .request(
            Request::SetMode {
                fan_id: Some(1),
                mode: FanMode::Auto,
            },
            30,
            true,
        )
        .unwrap();
    assert!(reply.fans.iter().all(|f| f.mode == FanMode::Auto));
    assert_eq!(c.hardware.0.smc.inner.values["Ftst"].number(), Some(0.0));
}
#[test]
fn watchdog_retries_releasing_ftst_after_transient_read_or_write_failure() {
    struct FlakyReleaseSmc {
        inner: FakeSmc,
        fail_mode_read_on_second_call: usize,
        fail_ftst_zero_writes: usize,
    }
    impl Smc for FlakyReleaseSmc {
        fn read(&mut self, key: &str) -> Option<Value> {
            if key == "F0Md" && self.fail_mode_read_on_second_call > 0 {
                self.fail_mode_read_on_second_call -= 1;
                if self.fail_mode_read_on_second_call == 0 {
                    return None;
                }
            }
            self.inner.read(key)
        }
        fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
            self.inner.writes.push((key.into(), bytes.to_vec()));
            let unlocked = self.inner.read("Ftst").and_then(|v| v.number()) == Some(1.0);
            if key.ends_with("Md") && !unlocked {
                return Err(AppError::new("E_FAN_WRITE_FAILED", "fake_locked"));
            }
            if key == "Ftst" && bytes == 0u16.to_be_bytes() && self.fail_ftst_zero_writes > 0 {
                self.fail_ftst_zero_writes -= 1;
                return Err(AppError::new("E_FAN_WRITE_FAILED", "busy"));
            }
            self.inner.values.get_mut(key).unwrap().bytes = bytes.to_vec();
            Ok(())
        }
    }
    struct FixedTemp<H>(H);
    impl<H: Hardware> Hardware for FixedTemp<H> {
        fn fans(&mut self) -> Result<Vec<FanState>, AppError> {
            self.0.fans()
        }
        fn set_mode(&mut self, id: u32, mode: FanMode) -> Result<(), AppError> {
            self.0.set_mode(id, mode)
        }
        fn set_speed(&mut self, id: u32, rpm: u32) -> Result<(), AppError> {
            self.0.set_speed(id, rpm)
        }
        fn reset(&mut self) -> Result<(), AppError> {
            self.0.reset()
        }
        fn release_idle(&mut self) -> Result<(), AppError> {
            self.0.release_idle()
        }
        fn temperature(&mut self) -> Option<f64> {
            Some(50.0)
        }
        fn serious_pressure(&self) -> bool {
            false
        }
    }

    let make = || {
        let mut inner = fake_smc();
        inner.values.remove("FS! ");
        let mut c = Controller::new(
            FixedTemp(SmcHardware::new(
                FlakyReleaseSmc {
                    inner,
                    fail_mode_read_on_second_call: 0,
                    fail_ftst_zero_writes: 0,
                },
                Family::Apple,
                FakeDelay::default(),
            )),
            FanControlSupport::Unverified,
            0,
            123,
        );
        c.request(
            Request::SetMode {
                fan_id: None,
                mode: FanMode::Manual,
            },
            10,
            true,
        )
        .unwrap();
        // System reclaims F0Md=0 while Ftst stays 1.
        c.hardware.0.smc.inner.values.get_mut("F0Md").unwrap().bytes = 0u16.to_be_bytes().to_vec();
        c
    };

    // Case 1: second F0Md read (inside release_idle()) fails once; next watchdog tick retries and clears Ftst.
    let mut c = make();
    c.hardware.0.smc.fail_mode_read_on_second_call = 2;
    c.watchdog(1000);
    assert_eq!(c.hardware.0.smc.inner.values["Ftst"].number(), Some(1.0));
    c.watchdog(2000);
    assert_eq!(c.hardware.0.smc.inner.values["Ftst"].number(), Some(0.0));

    // Case 2: entire first round of Ftst=0 retries (10 attempts) fails; next watchdog tick retries and clears Ftst.
    let mut c = make();
    c.hardware.0.smc.fail_ftst_zero_writes = 10;
    c.watchdog(1000);
    assert_eq!(c.hardware.0.smc.inner.values["Ftst"].number(), Some(1.0));
    c.watchdog(2000);
    assert_eq!(c.hardware.0.smc.inner.values["Ftst"].number(), Some(0.0));
}
#[test]
fn sleep_silently_ignored_reset_keeps_retrying_until_fans_return_to_auto() {
    struct SilentSleepHw {
        fans: Vec<FanState>,
        silent_resets: usize,
    }
    impl Hardware for SilentSleepHw {
        fn fans(&mut self) -> Result<Vec<FanState>, AppError> {
            Ok(self.fans.clone())
        }
        fn set_mode(&mut self, id: u32, mode: FanMode) -> Result<(), AppError> {
            self.fans[id as usize].mode = mode;
            Ok(())
        }
        fn set_speed(&mut self, id: u32, rpm: u32) -> Result<(), AppError> {
            self.fans[id as usize].target_rpm = Some(rpm);
            Ok(())
        }
        fn reset(&mut self) -> Result<(), AppError> {
            if self.silent_resets > 0 {
                // Firmware accepts reset with Ok(()) while leaving the fan Manual.
                self.silent_resets -= 1;
                return Ok(());
            }
            for f in &mut self.fans {
                f.mode = FanMode::Auto;
            }
            Ok(())
        }
        fn temperature(&mut self) -> Option<f64> {
            Some(50.0)
        }
        fn serious_pressure(&self) -> bool {
            false
        }
    }
    struct SleepTransport {
        control: Controller<SilentSleepHw>,
        now: u64,
    }
    impl Transport for SleepTransport {
        fn state(&self) -> FanHelperState {
            FanHelperState::Enabled
        }
        fn install(&mut self) -> Result<(), AppError> {
            Ok(())
        }
        fn uninstall(&mut self) -> Result<(), AppError> {
            Ok(())
        }
        fn exchange(&mut self, request: Request) -> Result<Reply, AppError> {
            self.control.request(request, self.now, true)
        }
    }

    // Path A: App sleep() + wake() followed by 30s of normal heartbeats and watchdogs.
    let mut client = Client::new(
        SleepTransport {
            control: Controller::new(
                SilentSleepHw {
                    fans: vec![fan(0)],
                    silent_resets: 0,
                },
                FanControlSupport::Unverified,
                0,
                123,
            ),
            now: 0,
        },
        FanControlSupport::Unverified,
        Arc::new(|_| {}),
    );
    client.mode(None, FanMode::Manual).unwrap();
    client.transport.control.hardware.silent_resets = 3;
    client.sleep();
    client.wake();
    for sec in 1..=30u64 {
        client.transport.now = sec * 1000;
        client.transport.control.watchdog(client.transport.now);
        if sec.is_multiple_of(5) {
            client.heartbeat();
        }
    }
    assert_eq!(
        client.transport.control.hardware.fans[0].mode,
        FanMode::Auto
    );

    // Path B: Kernel sleep callback calling Controller::recover(Sleep) directly.
    let mut c = Controller::new(
        SilentSleepHw {
            fans: vec![fan(0)],
            silent_resets: 0,
        },
        FanControlSupport::Unverified,
        0,
        456,
    );
    c.request(
        Request::SetMode {
            fan_id: None,
            mode: FanMode::Manual,
        },
        10,
        true,
    )
    .unwrap();
    c.hardware.silent_resets = 3;
    c.recover(FanReason::Sleep);
    for sec in 1..=10u64 {
        c.watchdog(sec * 1000);
    }
    assert_eq!(c.hardware.fans[0].mode, FanMode::Auto);
}
#[test]
fn intel_silently_ignored_mask_does_not_reenable_reclaimed_fan_when_adjusting_other_fan() {
    struct SilentMaskSmc {
        inner: FakeSmc,
        ignore_next_mask_writes: usize,
    }
    impl Smc for SilentMaskSmc {
        fn read(&mut self, key: &str) -> Option<Value> {
            self.inner.read(key)
        }
        fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
            self.inner.writes.push((key.into(), bytes.to_vec()));
            if key == "FS! " && self.ignore_next_mask_writes > 0 {
                self.ignore_next_mask_writes -= 1;
                return Ok(());
            }
            self.inner.values.get_mut(key).unwrap().bytes = bytes.to_vec();
            Ok(())
        }
    }

    let make = || {
        let mut inner = fake_smc();
        inner.values.remove("Ftst");
        for (key, n) in [
            ("FNum", 2),
            ("F1Ac", 2000),
            ("F1Mn", 1200),
            ("F1Mx", 6000),
            ("F1Tg", 2000),
            ("F1Md", 0),
        ] {
            inner.values.insert(
                key.into(),
                Value {
                    kind: *b"ui16",
                    bytes: (n as u16).to_be_bytes().to_vec(),
                },
            );
        }
        SmcHardware::new(
            SilentMaskSmc {
                inner,
                ignore_next_mask_writes: 1,
            },
            Family::Intel,
            FakeDelay::default(),
        )
    };

    // Case 1: system reclaims fan 0 (F0Md=0), observed via fans(), then user adjusts only fan 1.
    let mut h = make();
    h.set_mode(0, FanMode::Manual).unwrap();
    assert_eq!(h.smc.inner.values["F0Md"].number(), Some(1.0));
    assert_eq!(h.smc.inner.values["FS! "].number(), Some(0.0));
    h.smc.inner.values.get_mut("F0Md").unwrap().bytes = 0u16.to_be_bytes().to_vec();
    assert_eq!(h.fans().unwrap()[0].mode, FanMode::Auto);
    h.set_mode(1, FanMode::Manual).unwrap();
    assert_eq!(h.smc.inner.values["FS! "].number(), Some(2.0));
    let fans = h.fans().unwrap();
    assert_eq!(fans[0].mode, FanMode::Auto);
    assert_eq!(fans[1].mode, FanMode::Manual);

    // Case 2: system reclaims fan 0 (F0Md=0) and user immediately adjusts fan 1 without an intermediate fans() call.
    let mut h = make();
    h.set_mode(0, FanMode::Manual).unwrap();
    h.smc.inner.values.get_mut("F0Md").unwrap().bytes = 0u16.to_be_bytes().to_vec();
    h.set_mode(1, FanMode::Manual).unwrap();
    assert_eq!(h.smc.inner.values["FS! "].number(), Some(2.0));
    let fans = h.fans().unwrap();
    assert_eq!(fans[0].mode, FanMode::Auto);
    assert_eq!(fans[1].mode, FanMode::Manual);
}
#[test]
fn apple_silently_ignored_ftst_release_keeps_retrying_until_ftst_is_zero() {
    struct SilentFtstSmc {
        inner: FakeSmc,
        silent_ftst_releases: usize,
    }
    impl Smc for SilentFtstSmc {
        fn read(&mut self, key: &str) -> Option<Value> {
            self.inner.read(key)
        }
        fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
            self.inner.writes.push((key.into(), bytes.to_vec()));
            let unlocked = self.inner.read("Ftst").and_then(|v| v.number()) == Some(1.0);
            if key.ends_with("Md") && !unlocked {
                return Err(AppError::new("E_FAN_WRITE_FAILED", "fake_locked"));
            }
            if key == "Ftst" && bytes == 0u16.to_be_bytes() && self.silent_ftst_releases > 0 {
                // Firmware accepts Ftst=0 with Ok(()) while leaving Ftst=1.
                self.silent_ftst_releases -= 1;
                return Ok(());
            }
            self.inner.values.get_mut(key).unwrap().bytes = bytes.to_vec();
            Ok(())
        }
    }
    struct FixedTemp<H>(H);
    impl<H: Hardware> Hardware for FixedTemp<H> {
        fn fans(&mut self) -> Result<Vec<FanState>, AppError> {
            self.0.fans()
        }
        fn set_mode(&mut self, id: u32, mode: FanMode) -> Result<(), AppError> {
            self.0.set_mode(id, mode)
        }
        fn set_speed(&mut self, id: u32, rpm: u32) -> Result<(), AppError> {
            self.0.set_speed(id, rpm)
        }
        fn reset(&mut self) -> Result<(), AppError> {
            self.0.reset()
        }
        fn release_idle(&mut self) -> Result<(), AppError> {
            self.0.release_idle()
        }
        fn temperature(&mut self) -> Option<f64> {
            Some(50.0)
        }
        fn serious_pressure(&self) -> bool {
            false
        }
    }

    let mut inner = fake_smc();
    inner.values.remove("FS! ");
    let mut c = Controller::new(
        FixedTemp(SmcHardware::new(
            SilentFtstSmc {
                inner,
                silent_ftst_releases: 0,
            },
            Family::Apple,
            FakeDelay::default(),
        )),
        FanControlSupport::Unverified,
        0,
        123,
    );
    c.request(
        Request::SetMode {
            fan_id: None,
            mode: FanMode::Manual,
        },
        10,
        true,
    )
    .unwrap();
    assert_eq!(c.hardware.0.smc.inner.values["Ftst"].number(), Some(1.0));

    // System reclaims F0Md=0 while Ftst remains 1; firmware silently ignores the first 3 Ftst=0 writes.
    c.hardware.0.smc.inner.values.get_mut("F0Md").unwrap().bytes = 0u16.to_be_bytes().to_vec();
    c.hardware.0.smc.silent_ftst_releases = 3;
    for sec in 1..=30u64 {
        c.watchdog(sec * 1000);
    }
    assert_eq!(c.hardware.0.smc.inner.values["Ftst"].number(), Some(0.0));
}
#[test]
fn apple_silently_ignored_mode_reset_keeps_ftst_unlocked_and_recovers_even_if_relocked() {
    struct SilentModeAutoSmc {
        inner: FakeSmc,
        silent_mode_zeros: usize,
    }
    impl Smc for SilentModeAutoSmc {
        fn read(&mut self, key: &str) -> Option<Value> {
            self.inner.read(key)
        }
        fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
            self.inner.writes.push((key.into(), bytes.to_vec()));
            let unlocked = self.inner.read("Ftst").and_then(|v| v.number()) == Some(1.0);
            if key.ends_with("Md") && !unlocked {
                return Err(AppError::new("E_FAN_WRITE_FAILED", "fake_locked"));
            }
            if key == "F0Md" && bytes == 0u16.to_be_bytes() && self.silent_mode_zeros > 0 {
                // Firmware accepts F0Md=0 with Ok(()) while leaving F0Md=1.
                self.silent_mode_zeros -= 1;
                return Ok(());
            }
            self.inner.values.get_mut(key).unwrap().bytes = bytes.to_vec();
            Ok(())
        }
    }
    struct FixedTemp<H>(H);
    impl<H: Hardware> Hardware for FixedTemp<H> {
        fn fans(&mut self) -> Result<Vec<FanState>, AppError> {
            self.0.fans()
        }
        fn set_mode(&mut self, id: u32, mode: FanMode) -> Result<(), AppError> {
            self.0.set_mode(id, mode)
        }
        fn set_speed(&mut self, id: u32, rpm: u32) -> Result<(), AppError> {
            self.0.set_speed(id, rpm)
        }
        fn reset(&mut self) -> Result<(), AppError> {
            self.0.reset()
        }
        fn release_idle(&mut self) -> Result<(), AppError> {
            self.0.release_idle()
        }
        fn temperature(&mut self) -> Option<f64> {
            Some(50.0)
        }
        fn serious_pressure(&self) -> bool {
            false
        }
    }

    // Part A: manual fan with Ftst=1; sleep reset has F0Md=0 silently ignored once.
    // Must neither zero F0Tg nor re-lock Ftst=0 while F0Md is still 1, then recover on next watchdog.
    let mut inner = fake_smc();
    inner.values.remove("FS! ");
    let mut c = Controller::new(
        FixedTemp(SmcHardware::new(
            SilentModeAutoSmc {
                inner,
                silent_mode_zeros: 0,
            },
            Family::Apple,
            FakeDelay::default(),
        )),
        FanControlSupport::Unverified,
        0,
        123,
    );
    c.request(speed(3000), 10, true).unwrap();
    c.hardware.0.smc.silent_mode_zeros = 1;
    c.recover(FanReason::Sleep);
    assert_eq!(c.hardware.0.smc.inner.values["F0Md"].number(), Some(1.0));
    assert_eq!(c.hardware.0.smc.inner.values["Ftst"].number(), Some(1.0));
    assert_eq!(c.hardware.0.smc.inner.values["F0Tg"].number(), Some(3000.0));
    for sec in 1..=30u64 {
        c.watchdog(sec * 1000);
    }
    assert_eq!(c.hardware.0.smc.inner.values["F0Md"].number(), Some(0.0));
    assert_eq!(c.hardware.0.smc.inner.values["Ftst"].number(), Some(0.0));
    assert_eq!(c.hardware.0.smc.inner.values["F0Tg"].number(), Some(0.0));

    // Part B: fan is already stuck manual (F0Md=1) while Ftst=0 locks F0Md; reset() must unlock
    // Ftst first, clear F0Md=0 and F0Tg=0, then release Ftst=0.
    let mut inner = fake_smc();
    inner.values.remove("FS! ");
    inner.values.get_mut("F0Md").unwrap().bytes = 1u16.to_be_bytes().to_vec();
    inner.values.get_mut("Ftst").unwrap().bytes = 0u16.to_be_bytes().to_vec();
    let mut h = SmcHardware::new(
        SilentModeAutoSmc {
            inner,
            silent_mode_zeros: 0,
        },
        Family::Apple,
        FakeDelay::default(),
    );
    h.reset().unwrap();
    assert_eq!(h.smc.inner.values["F0Md"].number(), Some(0.0));
    assert_eq!(h.smc.inner.values["Ftst"].number(), Some(0.0));
    assert_eq!(h.smc.inner.values["F0Tg"].number(), Some(0.0));

    // Part C: firmware silently ignores F0Md=0 (returns Ok while leaving F0Md=1) whenever Ftst=0;
    // reset() must still unlock Ftst=1, clear F0Md=0 and F0Tg=0, then release Ftst=0.
    struct SilentLockResetSmc {
        inner: FakeSmc,
    }
    impl Smc for SilentLockResetSmc {
        fn read(&mut self, key: &str) -> Option<Value> {
            self.inner.read(key)
        }
        fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
            self.inner.writes.push((key.into(), bytes.to_vec()));
            let unlocked = self.inner.read("Ftst").and_then(|v| v.number()) == Some(1.0);
            if key == "F0Md" && !unlocked {
                // Silently ignore F0Md writes while Ftst is 0.
                return Ok(());
            }
            self.inner.values.get_mut(key).unwrap().bytes = bytes.to_vec();
            Ok(())
        }
    }
    let mut inner = fake_smc();
    inner.values.remove("FS! ");
    inner.values.get_mut("F0Md").unwrap().bytes = 1u16.to_be_bytes().to_vec();
    inner.values.get_mut("Ftst").unwrap().bytes = 0u16.to_be_bytes().to_vec();
    let mut h = SmcHardware::new(
        SilentLockResetSmc { inner },
        Family::Apple,
        FakeDelay::default(),
    );
    h.reset().unwrap();
    assert_eq!(h.smc.inner.values["F0Md"].number(), Some(0.0));
    assert_eq!(h.smc.inner.values["Ftst"].number(), Some(0.0));
    assert_eq!(h.smc.inner.values["F0Tg"].number(), Some(0.0));
    assert!(h.delay.waits.contains(&3000));
}
#[test]
fn overheat_protection_still_boosts_manual_fan_while_restore_pending() {
    let mut c = control();
    c.request(speed(2000), 0, true).unwrap();
    c.hardware.fail_reset = true;
    c.recover(FanReason::Sleep);
    assert_eq!(c.hardware.fans[0].mode, FanMode::Manual);
    assert_eq!(c.hardware.fans[0].target_rpm, Some(2000));

    // Sustained 98°C heat while restore_pending keeps retrying reset() must still raise fans to max_rpm.
    c.hardware.temperature = Some(98.0);
    for sec in 1..=30u64 {
        c.watchdog(sec * 1000);
    }
    assert_eq!(c.hardware.fans[0].target_rpm, Some(6000));
    assert_eq!(c.hardware.fans[1].target_rpm, Some(6000));
    let reply = status(&mut c, 31000);
    assert!(
        reply
            .changes
            .iter()
            .any(|e| e.reason == FanReason::Overheat)
    );

    // Part B: 5-second client heartbeats re-sending Reset during PendingConfirm must NOT wipe
    // hot_since before the 10-second overheat threshold is reached.
    let mut client = client(FanHelperState::Enabled);
    client.speed(None, 2000).unwrap();
    client.transport.control.hardware.fail_reset = true;
    client.sleep();
    client.transport.control.hardware.temperature = Some(98.0);
    for sec in 1..=30u64 {
        client.transport.now = sec * 1000;
        client.transport.control.watchdog(client.transport.now);
        if sec.is_multiple_of(5) {
            client.heartbeat();
        }
    }
    assert_eq!(
        client.transport.control.hardware.fans[0].target_rpm,
        Some(6000)
    );
    assert_eq!(
        client.transport.control.hardware.fans[1].target_rpm,
        Some(6000)
    );

    // Part C: dual-fan with fan 0 failing speed writes must still boost fan 1 to full speed.
    struct OneFanBrokenHw {
        fans: Vec<FanState>,
        fail_reset: bool,
        fail_fan0_speed: bool,
        temperature: Option<f64>,
    }
    impl Hardware for OneFanBrokenHw {
        fn fans(&mut self) -> Result<Vec<FanState>, AppError> {
            Ok(self.fans.clone())
        }
        fn set_mode(&mut self, id: u32, mode: FanMode) -> Result<(), AppError> {
            self.fans[id as usize].mode = mode;
            Ok(())
        }
        fn set_speed(&mut self, id: u32, rpm: u32) -> Result<(), AppError> {
            if id == 0 && self.fail_fan0_speed {
                return Err(AppError::new("E_FAN_WRITE_FAILED", "fan0_broken"));
            }
            self.fans[id as usize].target_rpm = Some(rpm);
            Ok(())
        }
        fn reset(&mut self) -> Result<(), AppError> {
            if self.fail_reset {
                return Err(AppError::new("E_FAN_WRITE_FAILED", "reset_broken"));
            }
            for f in &mut self.fans {
                f.mode = FanMode::Auto;
            }
            Ok(())
        }
        fn temperature(&mut self) -> Option<f64> {
            self.temperature
        }
        fn serious_pressure(&self) -> bool {
            false
        }
    }
    let mut c = Controller::new(
        OneFanBrokenHw {
            fans: vec![fan(0), fan(1)],
            fail_reset: false,
            fail_fan0_speed: false,
            temperature: Some(50.0),
        },
        FanControlSupport::Unverified,
        0,
        123,
    );
    c.request(speed(2000), 0, true).unwrap();
    c.hardware.fail_reset = true;
    c.hardware.fail_fan0_speed = true;
    c.recover(FanReason::Sleep);
    c.hardware.temperature = Some(98.0);
    for sec in 1..=30u64 {
        c.watchdog(sec * 1000);
    }
    assert_eq!(c.hardware.fans[0].target_rpm, Some(2000));
    assert_eq!(c.hardware.fans[1].target_rpm, Some(6000));
    // Partial boost (fan 0 still at 2000 RPM) must NOT emit Overheat ("all fans full speed").
    let reply = c
        .request(
            Request::Status {
                after: 0,
                epoch: None,
            },
            31000,
            true,
        )
        .unwrap();
    assert!(
        !reply
            .changes
            .iter()
            .any(|e| e.reason == FanReason::Overheat)
    );
    assert!(
        reply
            .changes
            .iter()
            .any(|e| e.reason == FanReason::WriteFailed)
    );
    // Once fan 0 also succeeds and reaches full speed, Overheat is recorded.
    c.hardware.fail_fan0_speed = false;
    c.watchdog(32000);
    assert_eq!(c.hardware.fans[0].target_rpm, Some(6000));
    let reply = c
        .request(
            Request::Status {
                after: reply.sequence,
                epoch: None,
            },
            33000,
            true,
        )
        .unwrap();
    assert!(
        reply
            .changes
            .iter()
            .any(|e| e.reason == FanReason::Overheat)
    );
}
#[test]
fn lagging_manual_mode_plus_ignored_auto_write_never_leaves_zero_rpm_manual_fan() {
    struct LagAndIgnoreSmc {
        inner: FakeSmc,
        lag_manual_reads: Option<usize>,
        fail_speed_write: bool,
        silent_auto_writes: usize,
        saw_zero_target_while_manual: bool,
    }
    impl Smc for LagAndIgnoreSmc {
        fn read(&mut self, key: &str) -> Option<Value> {
            if key == "F0Md"
                && let Some(left) = self.lag_manual_reads
            {
                if left == 0 {
                    self.lag_manual_reads = None;
                    self.inner.values.get_mut("F0Md").unwrap().bytes = 1u16.to_be_bytes().to_vec();
                } else {
                    self.lag_manual_reads = Some(left - 1);
                }
            }
            let val = self.inner.read(key);
            if self.inner.values["F0Md"].number() == Some(1.0)
                && self.inner.values["F0Tg"].number() == Some(0.0)
            {
                self.saw_zero_target_while_manual = true;
            }
            val
        }
        fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
            self.inner.writes.push((key.into(), bytes.to_vec()));
            let unlocked = !self.inner.needs_ftst
                || self.inner.read("Ftst").and_then(|v| v.number()) == Some(1.0);
            if key == "F0Md" && !unlocked {
                return Err(AppError::new("E_FAN_WRITE_FAILED", "fake_locked"));
            }
            if key == "F0Tg" && self.fail_speed_write {
                return Err(AppError::new("E_FAN_WRITE_FAILED", "speed_failed"));
            }
            if key == "F0Md" && bytes == 1u16.to_be_bytes() {
                // Succeeds, but next 8 reads of F0Md still show 0 (auto).
                self.lag_manual_reads = Some(8);
                return Ok(());
            }
            if key == "F0Md" && bytes == 0u16.to_be_bytes() {
                if self.silent_auto_writes > 0 {
                    self.silent_auto_writes -= 1;
                    return Ok(());
                }
                self.lag_manual_reads = None;
            }
            self.inner.values.get_mut(key).unwrap().bytes = bytes.to_vec();
            Ok(())
        }
    }
    struct FixedTemp<H>(H);
    impl<H: Hardware> Hardware for FixedTemp<H> {
        fn fans(&mut self) -> Result<Vec<FanState>, AppError> {
            self.0.fans()
        }
        fn set_mode(&mut self, id: u32, mode: FanMode) -> Result<(), AppError> {
            self.0.set_mode(id, mode)
        }
        fn set_speed(&mut self, id: u32, rpm: u32) -> Result<(), AppError> {
            self.0.set_speed(id, rpm)
        }
        fn reset(&mut self) -> Result<(), AppError> {
            self.0.reset()
        }
        fn release_idle(&mut self) -> Result<(), AppError> {
            self.0.release_idle()
        }
        fn temperature(&mut self) -> Option<f64> {
            Some(50.0)
        }
        fn serious_pressure(&self) -> bool {
            false
        }
    }
    struct SimTransport {
        control: Controller<FixedTemp<SmcHardware<LagAndIgnoreSmc, FakeDelay>>>,
        now: u64,
    }
    impl Transport for SimTransport {
        fn state(&self) -> FanHelperState {
            FanHelperState::Enabled
        }
        fn install(&mut self) -> Result<(), AppError> {
            Ok(())
        }
        fn uninstall(&mut self) -> Result<(), AppError> {
            Ok(())
        }
        fn exchange(&mut self, request: Request) -> Result<Reply, AppError> {
            self.control.request(request, self.now, true)
        }
    }

    for needs_ftst in [false, true] {
        let mut inner = fake_smc();
        inner.values.remove("FS! ");
        inner.needs_ftst = needs_ftst;
        if !needs_ftst {
            inner.values.remove("Ftst");
        }
        let hw = SmcHardware::new(
            LagAndIgnoreSmc {
                inner,
                lag_manual_reads: None,
                fail_speed_write: true,
                silent_auto_writes: 1,
                saw_zero_target_while_manual: false,
            },
            Family::Apple,
            FakeDelay::default(),
        );
        let mut client = Client::new(
            SimTransport {
                control: Controller::new(FixedTemp(hw), FanControlSupport::Unverified, 0, 123),
                now: 0,
            },
            FanControlSupport::Unverified,
            Arc::new(|_| {}),
        );
        client.status().unwrap();
        assert_eq!(
            client.speed(None, 3000).unwrap_err().code,
            "E_FAN_WRITE_FAILED"
        );
        // Never zero F0Tg on a stale auto readback after rolling back an unconfirmed manual write.
        assert_ne!(
            client.transport.control.hardware.0.smc.inner.values["F0Tg"].number(),
            Some(0.0)
        );

        // Simulate 30 seconds of 1s watchdogs + 5s heartbeats.
        for sec in 1..=30u64 {
            client.transport.now = sec * 1000;
            client.transport.control.watchdog(client.transport.now);
            if sec.is_multiple_of(5) {
                client.heartbeat();
            }
        }
        let smc = &client.transport.control.hardware.0.smc;
        assert!(
            !smc.saw_zero_target_while_manual,
            "must never hold target_rpm=0 while manual (needs_ftst={needs_ftst})"
        );
        assert_eq!(
            smc.inner.values["F0Md"].number(),
            Some(0.0),
            "fan must return to auto (needs_ftst={needs_ftst})"
        );
        if needs_ftst {
            assert_eq!(smc.inner.values["Ftst"].number(), Some(0.0));
        }
    }
}
#[test]
fn persistently_unreadable_mode_key_does_not_repeatedly_unlock_ftst() {
    struct UnreadableModeSmc {
        inner: FakeSmc,
        hide_mode_read: bool,
        fail_mode_write: bool,
    }
    impl Smc for UnreadableModeSmc {
        fn read(&mut self, key: &str) -> Option<Value> {
            if key == "F0Md" && self.hide_mode_read {
                return None;
            }
            self.inner.read(key)
        }
        fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
            self.inner.writes.push((key.into(), bytes.to_vec()));
            if key == "F0Md" && self.fail_mode_write {
                return Err(AppError::new("E_FAN_WRITE_FAILED", "unreadable"));
            }
            self.inner.values.get_mut(key).unwrap().bytes = bytes.to_vec();
            Ok(())
        }
    }

    for fail_mode_write in [false, true] {
        let mut inner = fake_smc();
        inner.values.remove("FS! ");
        let mut h = SmcHardware::new(
            UnreadableModeSmc {
                inner,
                hide_mode_read: false,
                fail_mode_write,
            },
            Family::Apple,
            FakeDelay::default(),
        );
        // Prime mode_keys/templates while readable (fan is already auto, Ftst=0).
        h.reset().unwrap();
        h.smc.hide_mode_read = true;
        h.smc.inner.writes.clear();
        h.delay.waits.clear();

        // 6 recovery attempts with persistently unreadable F0Md must trigger 0 Ftst unlocks
        // and 0 three-second settle waits.
        for _ in 0..6 {
            assert!(h.reset().is_err());
        }
        let ftst_unlocks = h
            .smc
            .inner
            .writes
            .iter()
            .filter(|(k, b)| k == "Ftst" && b == &1u16.to_be_bytes())
            .count();
        assert_eq!(ftst_unlocks, 0, "fail_mode_write={fail_mode_write}");
        assert!(
            !h.delay.waits.contains(&3000),
            "fail_mode_write={fail_mode_write}"
        );
        assert_eq!(h.smc.inner.values["Ftst"].number(), Some(0.0));
    }
}
#[test]
fn operating_other_fan_does_not_cancel_pending_rollback_guard() {
    struct DualFanLagSmc {
        inner: FakeSmc,
        lag_fan0_manual_reads: Option<usize>,
        enable_fan0_fault: bool,
        silent_fan0_auto_writes: usize,
    }
    impl Smc for DualFanLagSmc {
        fn read(&mut self, key: &str) -> Option<Value> {
            if key == "F0Md"
                && let Some(left) = self.lag_fan0_manual_reads
            {
                if left == 0 {
                    self.lag_fan0_manual_reads = None;
                    self.inner.values.get_mut("F0Md").unwrap().bytes = 1u16.to_be_bytes().to_vec();
                } else {
                    self.lag_fan0_manual_reads = Some(left - 1);
                }
            }
            self.inner.read(key)
        }
        fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
            self.inner.writes.push((key.into(), bytes.to_vec()));
            if self.enable_fan0_fault {
                if key == "F0Tg" && bytes != 0u16.to_be_bytes() {
                    return Err(AppError::new("E_FAN_WRITE_FAILED", "fan0_speed_failed"));
                }
                if key == "F0Md" && bytes == 1u16.to_be_bytes() {
                    self.lag_fan0_manual_reads = Some(8);
                    return Ok(());
                }
                if key == "F0Md" && bytes == 0u16.to_be_bytes() {
                    if self.silent_fan0_auto_writes > 0 {
                        self.silent_fan0_auto_writes -= 1;
                        return Ok(());
                    }
                    self.lag_fan0_manual_reads = None;
                }
            }
            self.inner.values.get_mut(key).unwrap().bytes = bytes.to_vec();
            Ok(())
        }
    }
    struct FixedTemp<H>(H);
    impl<H: Hardware> Hardware for FixedTemp<H> {
        fn fans(&mut self) -> Result<Vec<FanState>, AppError> {
            self.0.fans()
        }
        fn set_mode(&mut self, id: u32, mode: FanMode) -> Result<(), AppError> {
            self.0.set_mode(id, mode)
        }
        fn set_speed(&mut self, id: u32, rpm: u32) -> Result<(), AppError> {
            self.0.set_speed(id, rpm)
        }
        fn reset(&mut self) -> Result<(), AppError> {
            self.0.reset()
        }
        fn release_idle(&mut self) -> Result<(), AppError> {
            self.0.release_idle()
        }
        fn temperature(&mut self) -> Option<f64> {
            Some(50.0)
        }
        fn serious_pressure(&self) -> bool {
            false
        }
    }
    struct SimTransport {
        control: Controller<FixedTemp<SmcHardware<DualFanLagSmc, FakeDelay>>>,
        now: u64,
    }
    impl Transport for SimTransport {
        fn state(&self) -> FanHelperState {
            FanHelperState::Enabled
        }
        fn install(&mut self) -> Result<(), AppError> {
            Ok(())
        }
        fn uninstall(&mut self) -> Result<(), AppError> {
            Ok(())
        }
        fn exchange(&mut self, request: Request) -> Result<Reply, AppError> {
            self.control.request(request, self.now, true)
        }
    }

    for use_set_mode_for_fan1 in [false, true] {
        let mut inner = fake_smc();
        inner.values.remove("FS! ");
        for (key, n) in [
            ("FNum", 2),
            ("F1Ac", 2000),
            ("F1Mn", 1200),
            ("F1Mx", 6000),
            ("F1Tg", 2000),
            ("F1Md", 0),
        ] {
            inner.values.insert(
                key.into(),
                Value {
                    kind: *b"ui16",
                    bytes: (n as u16).to_be_bytes().to_vec(),
                },
            );
        }
        let hw = SmcHardware::new(
            DualFanLagSmc {
                inner,
                lag_fan0_manual_reads: None,
                enable_fan0_fault: false,
                silent_fan0_auto_writes: 1,
            },
            Family::Apple,
            FakeDelay::default(),
        );
        let mut client = Client::new(
            SimTransport {
                control: Controller::new(FixedTemp(hw), FanControlSupport::Unverified, 0, 123),
                now: 0,
            },
            FanControlSupport::Unverified,
            Arc::new(|_| {}),
        );

        // 1. Fan 0 enters manual then returns to auto (so F0Tg is cleared to 0).
        client.mode(Some(0), FanMode::Manual).unwrap();
        client.mode(Some(0), FanMode::Auto).unwrap();
        assert_eq!(
            client.transport.control.hardware.0.smc.inner.values["F0Tg"].number(),
            Some(0.0)
        );

        // 2. Fan 0 speed write fails with lagging F0Md=1 and ignored first F0Md=0.
        client.transport.control.hardware.0.smc.enable_fan0_fault = true;
        assert_eq!(
            client.speed(Some(0), 3000).unwrap_err().code,
            "E_FAN_WRITE_FAILED"
        );

        // 3. Before fan 0's delayed manual readback appears, user successfully adjusts fan 1.
        if use_set_mode_for_fan1 {
            client.mode(Some(1), FanMode::Manual).unwrap();
        } else {
            client.speed(Some(1), 4000).unwrap();
        }

        // 4. Run 30s of 1s watchdog + 5s heartbeats.
        for sec in 1..=30u64 {
            client.transport.now = sec * 1000;
            client.transport.control.watchdog(client.transport.now);
            if sec.is_multiple_of(5) {
                client.heartbeat();
            }
        }
        let fans = client.transport.control.hardware.fans().unwrap();
        assert_eq!(
            fans[0].mode,
            FanMode::Auto,
            "fan 0 must recover to Auto (use_set_mode_for_fan1={use_set_mode_for_fan1})"
        );
        assert_eq!(
            fans[1].mode,
            FanMode::Manual,
            "fan 1 must remain Manual (use_set_mode_for_fan1={use_set_mode_for_fan1})"
        );
        if !use_set_mode_for_fan1 {
            assert_eq!(fans[1].target_rpm, Some(4000));
        }
    }
}
#[test]
fn rollback_guard_window_has_fixed_deadline_and_does_not_renew_indefinitely() {
    let mut client = client(FanHelperState::Enabled);
    client.mode(None, FanMode::Manual).unwrap();
    client.mode(None, FanMode::Auto).unwrap();

    // Simulate a third-party fan tool re-applying Manual every 20 seconds for 180 seconds
    // while OpenNavo runs normal 1s watchdogs and 5s heartbeats.
    for sec in 1..=180u64 {
        let now = sec * 1000;
        client.transport.now = now;
        if sec.is_multiple_of(20) {
            for f in &mut client.transport.control.hardware.fans {
                f.mode = FanMode::Manual;
                f.target_rpm = Some(3500);
            }
        }
        client.transport.control.watchdog(now);
        if sec.is_multiple_of(5) {
            client.heartbeat();
        }
        // Inside the original 60s guard window, unexpected Manual is still caught and reset.
        if sec == 25 || sec == 45 {
            assert!(
                client
                    .transport
                    .control
                    .hardware
                    .fans
                    .iter()
                    .all(|f| f.mode == FanMode::Auto),
                "expected Auto inside guard window at sec={sec}"
            );
        }
    }
    // Past the fixed 60s deadline, the guard must have expired instead of renewing forever.
    assert!(
        client
            .transport
            .control
            .hardware
            .fans
            .iter()
            .all(|f| f.mode == FanMode::Manual && f.target_rpm == Some(3500))
    );
}
#[test]
fn guarded_fan_reclaimed_by_system_clears_failed_and_expires_on_deadline() {
    let mut c = control();
    c.request(
        Request::SetMode {
            fan_id: Some(0),
            mode: FanMode::Manual,
        },
        0,
        true,
    )
    .unwrap();
    c.request(
        Request::SetMode {
            fan_id: Some(0),
            mode: FanMode::Auto,
        },
        1000,
        true,
    )
    .unwrap();
    c.request(
        Request::SetSpeed {
            fan_id: Some(1),
            rpm: 4000,
        },
        2000,
        true,
    )
    .unwrap();

    // Fan 0 appears Manual while Fan 1 is legitimately Manual; per-fan set_mode(0, Auto) fails once,
    // marking fan 0's guard as failed.
    c.hardware.fans[0].mode = FanMode::Manual;
    c.hardware.fail_write = true;
    c.watchdog(5000);
    assert_eq!(c.hardware.fans[0].mode, FanMode::Manual);
    assert_eq!(c.hardware.fans[1].mode, FanMode::Manual);

    // System reclaims fan 0 back to Auto on its own before the next retry.
    c.hardware.fail_write = false;
    c.hardware.fans[0].mode = FanMode::Auto;
    c.watchdog(6000);

    // Past fan 0's original 61s deadline, the guard must have cleared `failed` and expired so
    // a later third-party Manual mode on fan 0 is not forcibly overridden.
    c.request(
        Request::Status {
            after: 0,
            epoch: None,
        },
        62000,
        true,
    )
    .unwrap();
    c.hardware.fans[0].mode = FanMode::Manual;
    c.watchdog(63000);
    assert_eq!(c.hardware.fans[0].mode, FanMode::Manual);
}
#[test]
fn intel_transient_mask_read_failure_does_not_silently_skip_mask_update() {
    struct FlakyMaskSmc {
        inner: FakeSmc,
        hide_mask: bool,
    }
    impl Smc for FlakyMaskSmc {
        fn read(&mut self, key: &str) -> Option<Value> {
            if key == "FS! " && self.hide_mask {
                return None;
            }
            self.inner.read(key)
        }
        fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
            self.inner.write(key, bytes)
        }
    }

    let mut inner = fake_smc();
    inner.values.remove("Ftst");
    let mut h = SmcHardware::new(
        FlakyMaskSmc {
            inner,
            hide_mask: false,
        },
        Family::Intel,
        FakeDelay::default(),
    );
    h.set_mode(0, FanMode::Manual).unwrap();
    assert_eq!(h.smc.inner.values["FS! "].number(), Some(1.0));

    // Once FS! has been observed, a transient FS! read failure during set_mode(Auto) must fail
    // rather than silently returning Ok while leaving FS!=1.
    h.smc.hide_mask = true;
    assert_eq!(
        h.set_mode(0, FanMode::Auto).unwrap_err().code,
        "E_FAN_WRITE_FAILED"
    );
    assert_eq!(h.smc.inner.values["FS! "].number(), Some(1.0));
}
#[test]
fn sleep_still_sends_reset_when_pre_sleep_status_poll_fails() {
    struct FailNextStatusTransport {
        control: Controller<FakeHardware>,
        fail_next_status: bool,
    }
    impl Transport for FailNextStatusTransport {
        fn state(&self) -> FanHelperState {
            FanHelperState::Enabled
        }
        fn install(&mut self) -> Result<(), AppError> {
            Ok(())
        }
        fn uninstall(&mut self) -> Result<(), AppError> {
            Ok(())
        }
        fn exchange(&mut self, request: Request) -> Result<Reply, AppError> {
            if self.fail_next_status && matches!(request, Request::Status { .. }) {
                self.fail_next_status = false;
                return Err(AppError::new("E_FAN_WRITE_FAILED", "smc"));
            }
            self.control.request(request, 0, true)
        }
    }

    let mut client = Client::new(
        FailNextStatusTransport {
            control: control(),
            fail_next_status: false,
        },
        FanControlSupport::Unverified,
        Arc::new(|_| {}),
    );
    client.mode(None, FanMode::Manual).unwrap();
    client.transport.fail_next_status = true;
    client.sleep();
    assert!(
        client
            .transport
            .control
            .hardware
            .fans
            .iter()
            .all(|f| f.mode == FanMode::Auto)
    );
}
#[test]
fn restore_pending_recovery_after_overheat_emits_handback_event() {
    let mut c = control();
    c.request(speed(2000), 0, true).unwrap();
    c.hardware.fail_reset = true;
    c.recover(FanReason::Sleep);
    c.hardware.temperature = Some(98.0);
    for sec in 1..=15u64 {
        c.watchdog(sec * 1000);
    }
    let hot_reply = status(&mut c, 16000);
    assert_eq!(
        hot_reply.changes.last().unwrap().reason,
        FanReason::Overheat
    );

    // Once reset recovers, Controller must emit a handback event so HealthTracker clears
    // its overheat protection state.
    c.hardware.fail_reset = false;
    c.watchdog(17000);
    let recovered = c
        .request(
            Request::Status {
                after: hot_reply.sequence,
                epoch: None,
            },
            18000,
            true,
        )
        .unwrap();
    assert!(recovered.fans.iter().all(|f| f.mode == FanMode::Auto));
    assert_eq!(
        recovered.changes.last().unwrap().reason,
        FanReason::WriteFailed
    );
}
#[test]
fn unconfirmed_sleep_reset_records_write_failed_reason() {
    struct SilentResetOnly {
        fans: Vec<FanState>,
    }
    impl Hardware for SilentResetOnly {
        fn fans(&mut self) -> Result<Vec<FanState>, AppError> {
            Ok(self.fans.clone())
        }
        fn set_mode(&mut self, id: u32, mode: FanMode) -> Result<(), AppError> {
            self.fans[id as usize].mode = mode;
            Ok(())
        }
        fn set_speed(&mut self, id: u32, rpm: u32) -> Result<(), AppError> {
            self.fans[id as usize].target_rpm = Some(rpm);
            Ok(())
        }
        fn reset(&mut self) -> Result<(), AppError> {
            // Silently ignore reset while returning Ok(()).
            Ok(())
        }
        fn temperature(&mut self) -> Option<f64> {
            Some(50.0)
        }
        fn serious_pressure(&self) -> bool {
            false
        }
    }

    let mut c = Controller::new(
        SilentResetOnly { fans: vec![fan(0)] },
        FanControlSupport::Unverified,
        0,
        123,
    );
    c.request(
        Request::SetMode {
            fan_id: None,
            mode: FanMode::Manual,
        },
        10,
        true,
    )
    .unwrap();
    c.recover(FanReason::Sleep);
    let reply = c
        .request(
            Request::Status {
                after: 0,
                epoch: None,
            },
            20,
            true,
        )
        .unwrap();
    assert_eq!(reply.fans[0].mode, FanMode::Manual);
    assert!(
        reply
            .changes
            .iter()
            .any(|e| e.reason == FanReason::WriteFailed)
    );
}
#[test]
fn settle_accepts_the_final_confirming_read() {
    // 19 stale polls followed by the 20th poll returning Auto must be confirmed, not timed out.
    let mut transport = LaggingTransport::new();
    transport.mode = FanMode::Manual;
    transport.lag_after_reset = 19;
    let mut client = Client::new(transport, FanControlSupport::Unverified, Arc::new(|_| {}));
    let fans = client.mode(None, FanMode::Manual).unwrap();
    assert!(fans.iter().all(|f| f.mode == FanMode::Manual));
    assert_eq!(client.transport.resets, 1);

    // Same for hand_back(): 19 stale polls after Reset, 20th poll confirms Auto -> no heartbeat retry.
    client.transport.lag_after_reset = 19;
    client.transport.fail_next = true;
    assert_eq!(
        client.speed(None, 3000).unwrap_err().code,
        "E_FAN_HELPER_UNAVAILABLE"
    );
    assert_eq!(client.transport.resets, 2);
    client.heartbeat();
    assert_eq!(client.transport.resets, 2);
    assert_eq!(client.transport.mode, FanMode::Auto);
}
#[test]
fn intel_independent_mode_key_and_mask_lag_both_reset_cleanly() {
    struct IntelLagSmc {
        inner: FakeSmc,
        lag_key: &'static str,
        pending: Option<(String, Vec<u8>, usize)>,
    }
    impl Smc for IntelLagSmc {
        fn read(&mut self, key: &str) -> Option<Value> {
            if let Some((ref pending_key, ref bytes, reads_left)) = self.pending
                && pending_key == key
            {
                if reads_left == 0 {
                    let bytes = bytes.clone();
                    self.inner.values.get_mut(key).unwrap().bytes = bytes;
                    self.pending = None;
                } else {
                    self.pending = Some((pending_key.clone(), bytes.clone(), reads_left - 1));
                }
            }
            self.inner.read(key)
        }
        fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
            self.inner.writes.push((key.into(), bytes.to_vec()));
            if key == self.lag_key {
                self.pending = Some((key.into(), bytes.to_vec(), 4));
                return Ok(());
            }
            self.inner.values.get_mut(key).unwrap().bytes = bytes.to_vec();
            Ok(())
        }
    }

    // Case A: FS! updates immediately while F0Md lags. fans() sees Manual from FS!,
    // yet reset() must still write both F0Md=0 and FS!=0 so delayed F0Md=1 never re-enters Manual.
    let mut inner = fake_smc();
    inner.values.remove("Ftst");
    let mut h = SmcHardware::new(
        IntelLagSmc {
            inner,
            lag_key: "F0Md",
            pending: None,
        },
        Family::Intel,
        FakeDelay::default(),
    );
    h.set_mode(0, FanMode::Manual).unwrap();
    assert_eq!(h.fans().unwrap()[0].mode, FanMode::Manual);
    h.reset().unwrap();
    assert!(
        h.smc
            .inner
            .writes
            .iter()
            .any(|(k, b)| k == "F0Md" && b == &0u16.to_be_bytes())
    );
    assert!(
        h.smc
            .inner
            .writes
            .iter()
            .any(|(k, b)| k == "FS! " && b == &0u16.to_be_bytes())
    );
    for _ in 0..6 {
        assert_eq!(h.fans().unwrap()[0].mode, FanMode::Auto);
    }

    // Case B: F0Md updates immediately while FS! lags. fans() sees Manual from F0Md,
    // yet reset() must still write both F0Md=0 and FS!=0 so delayed FS!=1 never re-enters Manual.
    let mut inner = fake_smc();
    inner.values.remove("Ftst");
    let mut h = SmcHardware::new(
        IntelLagSmc {
            inner,
            lag_key: "FS! ",
            pending: None,
        },
        Family::Intel,
        FakeDelay::default(),
    );
    h.set_mode(0, FanMode::Manual).unwrap();
    assert_eq!(h.fans().unwrap()[0].mode, FanMode::Manual);
    h.reset().unwrap();
    assert!(
        h.smc
            .inner
            .writes
            .iter()
            .any(|(k, b)| k == "F0Md" && b == &0u16.to_be_bytes())
    );
    assert!(
        h.smc
            .inner
            .writes
            .iter()
            .any(|(k, b)| k == "FS! " && b == &0u16.to_be_bytes())
    );
    for _ in 0..6 {
        assert_eq!(h.fans().unwrap()[0].mode, FanMode::Auto);
    }
}
#[test]
fn repeated_recover_while_restore_pending_records_write_failed_only_once() {
    let mut c = control();
    c.hardware.fail_reset = true;
    assert_eq!(
        c.request(
            Request::Reset {
                reason: FanReason::User
            },
            10,
            true
        )
        .unwrap_err()
        .code,
        "E_FAN_WRITE_FAILED"
    );
    let seq_after_first = status(&mut c, 15).sequence;
    assert_eq!(
        c.request(
            Request::Reset {
                reason: FanReason::User
            },
            20,
            true
        )
        .unwrap_err()
        .code,
        "E_FAN_WRITE_FAILED"
    );
    c.recover(FanReason::Sleep);
    let reply = status(&mut c, 30);
    assert_eq!(reply.sequence, seq_after_first);
    assert_eq!(
        reply
            .changes
            .iter()
            .filter(|e| e.reason == FanReason::WriteFailed)
            .count(),
        1
    );
}
#[test]
fn known_chips_are_allowed_and_unknown_never_unlocks() {
    for chip in ["Intel Core i7", "Apple M1 Max", "Apple M4", "Apple M5 Pro"] {
        let support = Family::from_chip(chip).support(1);
        assert_eq!(support, FanControlSupport::Unverified);
        assert!(opennavo_desktop_lib::monitor::manual_allowed(support));
    }
    for (chip, fans) in [("Apple Fixture", 1), ("Apple M1", 0)] {
        let support = Family::from_chip(chip).support(fans);
        assert_eq!(support, FanControlSupport::Unsupported);
        assert!(!opennavo_desktop_lib::monitor::manual_allowed(support));
    }
}
#[test]
fn sensors_aggregate_max_stable_keys_localization_vocabulary_and_invalid_values() {
    let rows = aggregate([
        (String::from("pACC 0"), 50.0),
        ("pACC 1".into(), 70.0),
        ("eACC".into(), 40.0),
        ("GPU".into(), 60.0),
        ("SoC die".into(), 55.0),
        ("SSD".into(), 45.0),
        ("Battery".into(), 35.0),
        ("CPU".into(), 65.0),
        ("CPU broken".into(), f64::NAN),
        ("SSD broken".into(), 999.0),
    ])
    .unwrap();
    assert_eq!(rows.len(), 7);
    assert_eq!(
        f64::from(
            rows.iter()
                .find(|s| s.name == "CPU performance cores")
                .unwrap()
                .celsius
        ),
        70.0
    );
    assert_eq!(
        rows.iter()
            .find(|s| s.group == SensorGroup::Battery)
            .unwrap()
            .key,
        "battery"
    );
    assert!(aggregate([("CPU".into(), f64::NAN)]).is_none());
}
#[test]
fn sleep_hands_fans_back_and_wake_only_collects_safety_events() {
    let events = Arc::new(Mutex::new(vec![]));
    let sink = events.clone();
    let mut client = Client::new(
        FakeTransport {
            control: control(),
            state: FanHelperState::Enabled,
            now: 0,
            down: false,
            exchanges: 0,
            reads: Cell::new(0),
        },
        FanControlSupport::Unverified,
        Arc::new(move |c| sink.lock().unwrap().push(c.reason)),
    );
    client.speed(Some(0), 3000).unwrap();
    client.sleep();
    assert!(
        client
            .transport
            .control
            .hardware
            .fans
            .iter()
            .all(|f| f.mode == FanMode::Auto)
    );
    // A safety event while asleep still reaches the App on wake, but the manual speed does not.
    client.transport.control.recover(FanReason::Overheat);
    client.wake();
    assert!(
        client
            .transport
            .control
            .hardware
            .fans
            .iter()
            .all(|f| f.mode == FanMode::Auto)
    );
    let events = events.lock().unwrap();
    assert!(events.contains(&FanReason::Overheat));
    assert!(!events.contains(&FanReason::WakeReapplied));
}
#[test]
fn helper_sleep_before_app_callback_stays_automatic_and_is_not_duplicated() {
    let events = Arc::new(Mutex::new(vec![]));
    let sink = events.clone();
    let mut client = Client::new(
        FakeTransport {
            control: control(),
            state: FanHelperState::Enabled,
            now: 0,
            down: false,
            exchanges: 0,
            reads: Cell::new(0),
        },
        FanControlSupport::Unverified,
        Arc::new(move |c| sink.lock().unwrap().push(c.reason)),
    );
    client.speed(Some(0), 3000).unwrap();
    // The helper's own sleep observer can win the race and hand the fans back before the App
    // receives its sleep callback.
    client.transport.control.recover(FanReason::Sleep);
    assert!(
        client
            .transport
            .control
            .hardware
            .fans
            .iter()
            .all(|f| f.mode == FanMode::Auto)
    );
    // The App's later callback drains that handback, and its reset must not record it again.
    client.sleep();
    assert_eq!(
        events
            .lock()
            .unwrap()
            .iter()
            .filter(|reason| **reason == FanReason::Sleep)
            .count(),
        1
    );
    assert!(
        client
            .transport
            .control
            .hardware
            .fans
            .iter()
            .all(|f| f.mode == FanMode::Auto)
    );
    let writes = client.transport.control.hardware.writes.len();
    let resets = client.transport.control.hardware.resets;
    let exchanges = client.transport.exchanges;
    client.wake();
    // Waking only asks for the events recorded while asleep: one Status, no reset or write, and
    // the manual speed stays off.
    assert_eq!(client.transport.exchanges, exchanges + 1);
    assert_eq!(client.transport.control.hardware.writes.len(), writes);
    assert_eq!(client.transport.control.hardware.resets, resets);
    assert!(
        client
            .transport
            .control
            .hardware
            .fans
            .iter()
            .all(|f| f.mode == FanMode::Auto)
    );
    let events = events.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|reason| **reason == FanReason::Sleep)
            .count(),
        1
    );
    assert!(!events.contains(&FanReason::WakeReapplied));
}
#[tokio::test]
async fn manual_speed_settings_merge_preserves_unrelated_choices_and_failed_save() {
    use opennavo_desktop_lib::core::DesktopCore;
    let root = tempfile::tempdir().unwrap();
    let core = DesktopCore::open(
        root.path().join("data"),
        root.path().join("cache"),
        root.path().join("askpass"),
        Arc::new(|_| {}),
    )
    .unwrap();
    let before = core.current_settings().unwrap();
    core.save_fan_manual([(0, 2000)].into()).await.unwrap();
    core.save_fan_manual([(1, 3000)].into()).await.unwrap();
    let mut after = core.current_settings().unwrap();
    assert_eq!(after.fan_last_manual, Some([(0, 2000), (1, 3000)].into()));
    after.fan_last_manual = before.fan_last_manual.clone();
    assert_eq!(after, before);
    core.install_settings_save(Arc::new(|_| {
        Err(AppError::new("E_UNKNOWN", "fake_save_failure"))
    }))
    .unwrap();
    assert!(core.save_fan_manual([(0, 4000)].into()).await.is_err());
    assert_eq!(
        core.current_settings().unwrap().fan_last_manual,
        Some([(0, 2000), (1, 3000)].into())
    );
}
#[test]
fn automatic_restore_uses_cached_encoding_even_when_smc_reads_fail() {
    struct Toggle {
        inner: FakeSmc,
        fail: bool,
    }
    impl Smc for Toggle {
        fn read(&mut self, key: &str) -> Option<Value> {
            if self.fail {
                None
            } else {
                self.inner.read(key)
            }
        }
        fn write(&mut self, key: &str, bytes: &[u8]) -> Result<(), AppError> {
            self.inner.write(key, bytes)
        }
    }
    let mut h = SmcHardware::new(
        Toggle {
            inner: fake_smc(),
            fail: false,
        },
        Family::Intel,
        FakeDelay::default(),
    );
    h.set_mode(0, FanMode::Manual).unwrap();
    h.smc.fail = true;
    h.reset().unwrap();
    assert_eq!(
        h.smc.inner.writes.last().unwrap(),
        &("FS! ".into(), 0u16.to_be_bytes().to_vec())
    );
}
#[test]
fn bounded_journal_preserves_safety_categories_across_many_user_changes() {
    let mut c = control();
    c.request(speed(2000), 0, true).unwrap();
    c.watchdog(15000);
    for now in 15001..15100 {
        c.request(speed(2000), now, true).unwrap();
    }
    let reply = status(&mut c, 15100);
    assert!(reply.changes.len() <= 64);
    assert!(
        reply
            .changes
            .iter()
            .any(|e| e.reason == FanReason::HelperStarted)
    );
    assert!(
        reply
            .changes
            .iter()
            .any(|e| e.reason == FanReason::HeartbeatLost)
    );
    c.recover(FanReason::Sleep);
    let sequence = status(&mut c, 15101).sequence;
    c.recover(FanReason::Sleep);
    assert_eq!(status(&mut c, 15102).sequence, sequence);
}

#[test]
fn shared_cpu_zones_drive_helper_overheat_and_soc_only_never_authorizes_manual() {
    use opennavo_desktop_lib::monitor::sensors::safety_temperature;
    let zones = aggregate([
        ("pACC MTR Temp Sensor0".into(), 98.0),
        ("PMU tdie0".into(), 57.6),
    ])
    .unwrap();
    let mut c = control();
    c.request(speed(2000), 0, true).unwrap();
    c.hardware.temperature = safety_temperature(&zones);
    c.watchdog(5000);
    status(&mut c, 5000);
    c.watchdog(10000);
    status(&mut c, 10000);
    c.watchdog(15000);
    assert!(
        status(&mut c, 15000)
            .changes
            .iter()
            .any(|event| event.reason == FanReason::Overheat)
    );
    assert!(c.hardware.fans.iter().all(|f| f.target_rpm == Some(6000)));
    let mut c = control();
    let zones = aggregate([("PMU tdie0".into(), 57.6)]).unwrap();
    c.hardware.temperature = safety_temperature(&zones);
    assert_eq!(
        c.request(speed(2000), 0, true).unwrap_err().code,
        "E_FAN_SENSOR_UNAVAILABLE"
    );
    assert!(c.hardware.writes.is_empty());
}
