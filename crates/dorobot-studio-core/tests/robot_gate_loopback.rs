//! Studio's real `ArpWsClient` / `ArpRemoteBackend` against dorobot's Dora-free
//! `robot_gate` loopback process.
//!
//! Run with:
//! `DOROBOT_GATE_PYTHON=<dorobot>/.venv/bin/python cargo test -p dorobot-studio-core \
//!  --no-default-features --test robot_gate_loopback -- --ignored --test-threads=1`

use dorobot_studio_core::arp_backend::{
    send_emergency_stop, ArpError, ArpRemoteBackend, ArpRemoteControl, ArpState, ArpWsClient,
    TeleopMode, VerbSet,
};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use zenoh::Wait;

/// The loopback child; quits it on drop (kill after 3 s).
struct Process {
    child: Child,
    stdin: Option<ChildStdin>,
}

struct Gate {
    process: Process,
    ws_url: String,
    token: String,
    robot_id: String,
    session: zenoh::Session,
}

fn dorobot_root(python: &Path) -> PathBuf {
    // <root>/.venv/bin/python
    python
        .ancestors()
        .nth(3)
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
}

impl Gate {
    fn spawn(robot_id: &str) -> Self {
        let python = std::env::var("DOROBOT_GATE_PYTHON").unwrap_or_else(|_| {
            panic!(
                "set DOROBOT_GATE_PYTHON to dorobot's .venv/bin/python to run the robot_gate \
                 loopback tests (they are #[ignore]d by default)"
            )
        });
        let mut child = Command::new(&python)
            .args([
                "-m",
                "dorobot.nodes.robot_gate.loopback",
                "--robot-id",
                robot_id,
            ])
            .env_remove("PYTHONPATH")
            .current_dir(dorobot_root(Path::new(&python)))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .expect("spawn robot_gate loopback");
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().expect("loopback stdout");
        // Read the ready line on a thread so a dead loopback cannot hang the test.
        let (line_tx, line_rx) = mpsc::channel();
        thread::spawn(move || {
            let mut line = String::new();
            let _ = BufReader::new(stdout).read_line(&mut line);
            let _ = line_tx.send(line);
        });
        // Own the process before anything can panic, so Drop always reaps it.
        let process = Process { child, stdin };
        let line = line_rx
            .recv_timeout(Duration::from_secs(30))
            .expect("loopback printed no ready line within 30 s (see its stderr)");
        let ready: Value = serde_json::from_str(line.trim()).expect("ready line is JSON");
        let field = |key: &str| {
            ready[key]
                .as_str()
                .unwrap_or_else(|| panic!("missing {key}"))
                .to_owned()
        };
        assert_eq!(field("robot_id"), robot_id);
        let session = open_session(&field("zenoh_endpoint"));
        Self {
            process,
            ws_url: field("ws_url"),
            token: field("token"),
            robot_id: robot_id.into(),
            session,
        }
    }

    fn client(&self) -> ArpWsClient {
        ArpWsClient::new(
            &self.ws_url,
            &self.token,
            &self.robot_id,
            self.session.clone(),
        )
        .expect("ArpWsClient::new")
    }

    fn backend(&self) -> ArpRemoteBackend {
        ArpRemoteBackend::new(self.client())
    }

    fn send(&mut self, command: &str) {
        let stdin = self.process.stdin.as_mut().expect("loopback stdin open");
        writeln!(stdin, "{command}").expect("write loopback command");
        stdin.flush().expect("flush loopback command");
    }

    fn wait_state(&self, pred: impl Fn(&Value) -> bool, timeout: Duration) -> bool {
        let subscriber = self
            .session
            .declare_subscriber(format!("robot/{}/state", self.robot_id))
            .wait()
            .expect("subscribe robot state");
        let deadline = Instant::now() + timeout;
        while let Some(left) = deadline.checked_duration_since(Instant::now()) {
            let Ok(Some(sample)) = subscriber.recv_timeout(left) else {
                break;
            };
            let bytes = sample.payload().to_bytes();
            let Ok(envelope) = serde_json::from_slice::<Value>(&bytes) else {
                continue;
            };
            if pred(envelope.get("payload").unwrap_or(&envelope)) {
                return true;
            }
        }
        false
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        if let Some(mut stdin) = self.stdin.take() {
            let _ = writeln!(stdin, "quit");
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if matches!(self.child.try_wait(), Ok(Some(_))) {
                return;
            }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn open_session(endpoint: &str) -> zenoh::Session {
    let endpoints = serde_json::to_string(&[endpoint]).unwrap();
    let mut config = zenoh::Config::default();
    for (key, value) in [
        ("mode", r#""client""#),
        ("connect/endpoints", endpoints.as_str()),
        ("connect/timeout_ms", "1500"),
        ("scouting/multicast/enabled", "false"),
        ("scouting/gossip/enabled", "false"),
    ] {
        config.insert_json5(key, value).expect("zenoh config");
    }
    zenoh::open(config)
        .wait()
        .expect("open zenoh client session")
}

const SECOND: Duration = Duration::from_secs(1);

/// Idle the way Studio's control worker does: `maintain_lease` every 25 ms.
fn idle(arp: &mut ArpRemoteBackend, duration: Duration) {
    let started = Instant::now();
    while started.elapsed() < duration {
        if let Err(error) = arp.maintain_lease() {
            panic!("idle link reported {error:?} after {:?}", started.elapsed());
        }
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
#[ignore = "needs dorobot robot_gate: set DOROBOT_GATE_PYTHON"]
fn generic_verbs_claim_reset_enable_release() {
    let gate = Gate::spawn("g1-loop-a");
    let mut arp = gate.backend();
    arp.connect().unwrap();
    let caps = arp.capabilities().unwrap().clone();
    assert_eq!(caps.model, "unitree_g1_23dof_dex1");
    assert!(
        caps.reports_follow_phase
            && caps.teleop_modes.contains(&"sim".to_string())
            && caps.control_groups.len() == 6
    );
    assert_eq!(arp.verb_set(), VerbSet::Generic);
    arp.open_and_claim_lease().unwrap();
    arp.stand_up_reset().unwrap();
    arp.enable_teleop(TeleopMode::Named("sim".into())).unwrap();
    assert!(gate.wait_state(|p| p["gate_state"] == "TELEOP", 2 * SECOND));
    for _ in 0..20 {
        arp.maintain_lease().unwrap();
        thread::sleep(Duration::from_millis(50));
    }
    arp.release_lease().unwrap();
    assert_eq!(arp.state(), ArpState::Connected);
}

#[test]
#[ignore = "needs dorobot robot_gate: set DOROBOT_GATE_PYTHON"]
fn g1_alias_path_still_enables() {
    let gate = Gate::spawn("g1-loop-b");
    let mut arp = gate.backend();
    arp.connect().unwrap();
    arp.set_verb_set(VerbSet::G1);
    arp.open_and_claim_lease().unwrap();
    arp.stand_up_reset().unwrap();
    arp.enable_teleop(TeleopMode::LowcmdSim).unwrap();
    assert_eq!(arp.state(), ArpState::TeleopEnabled);
    assert!(gate.wait_state(|p| p["gate_state"] == "TELEOP", 2 * SECOND));
}

#[test]
#[ignore = "needs dorobot robot_gate: set DOROBOT_GATE_PYTHON"]
fn estop_then_reset_rearms_and_reclaims() {
    let gate = Gate::spawn("g1-loop-c");
    let mut arp = gate.backend();
    arp.connect().unwrap();
    arp.open_and_claim_lease().unwrap();
    arp.stand_up_reset().unwrap();
    arp.enable_teleop(TeleopMode::Named("sim".into())).unwrap();
    assert_eq!(arp.state(), ArpState::TeleopEnabled);
    arp.emergency_stop().unwrap();
    assert_eq!(arp.state(), ArpState::Estopped);
    arp.stand_up_reset().unwrap();
    assert_eq!(arp.state(), ArpState::LeaseHeld);
    arp.enable_teleop(TeleopMode::Named("sim".into())).unwrap();
    assert_eq!(arp.state(), ArpState::TeleopEnabled);
}

#[test]
#[ignore = "needs dorobot robot_gate: set DOROBOT_GATE_PYTHON"]
fn gate_deadman_trips_the_studio_heartbeat() {
    let mut gate = Gate::spawn("g1-loop-d");
    let (tx, rx) = mpsc::channel();
    let mut client = gate.client();
    client.on_heartbeat_failure(move |_, error| {
        let _ = tx.send(error);
    });
    let mut arp = ArpRemoteBackend::new(client);
    arp.connect().unwrap();
    arp.open_and_claim_lease().unwrap();
    arp.stand_up_reset().unwrap();
    arp.enable_teleop(TeleopMode::Named("sim".into())).unwrap();
    let states = gate
        .session
        .declare_subscriber(format!("robot/{}/state", gate.robot_id))
        .wait()
        .expect("subscribe robot state");
    gate.send("starve_watchdog");
    // Keep the WS lease alive: its expiry reports the same deadman_timeout, so only the
    // starved vendor watchdog may trip here.
    let deadline = Instant::now() + Duration::from_millis(1500);
    let error = loop {
        if let Ok(error) = rx.try_recv() {
            break error;
        }
        assert!(
            Instant::now() < deadline,
            "deadman notification within 1.5 s"
        );
        if let Err(error) = arp.maintain_lease() {
            // Only the vendor heartbeat failing first is expected, never the WS lease.
            assert!(matches!(error, ArpError::HeartbeatLost), "got {error:?}");
        }
        thread::sleep(Duration::from_millis(20));
    };
    assert!(matches!(error, ArpError::DeadmanTripped), "got {error:?}");
    assert_eq!(arp.state(), ArpState::Estopped);
    // A vendor deadman latches with the lease still held; a lease expiry clears it first.
    let deadline = Instant::now() + SECOND;
    let latched = loop {
        let left = deadline.saturating_duration_since(Instant::now());
        let sample = states
            .recv_timeout(left)
            .expect("robot state")
            .expect("gate_state ESTOPPED within 1 s");
        let envelope: Value = serde_json::from_slice(&sample.payload().to_bytes()).unwrap();
        if envelope["payload"]["gate_state"] == "ESTOPPED" {
            break envelope["payload"].clone();
        }
    };
    assert!(latched["lease_holder"].is_string(), "{latched}");
}

#[test]
#[ignore = "needs dorobot robot_gate: set DOROBOT_GATE_PYTHON"]
fn release_leaves_the_gate_unlatched() {
    let gate = Gate::spawn("g1-loop-f");
    let mut arp = gate.backend();
    arp.connect().unwrap();
    arp.open_and_claim_lease().unwrap();
    arp.stand_up_reset().unwrap();
    arp.enable_teleop(TeleopMode::Named("sim".into())).unwrap();
    assert!(gate.wait_state(|p| p["gate_state"] == "TELEOP", 2 * SECOND));
    arp.release_lease().unwrap();
    assert_eq!(arp.state(), ArpState::Connected);
    // A vendor heartbeat the gate accepts after the release re-arms its 500 ms watchdog.
    assert!(!gate.wait_state(|p| p["gate_state"] == "ESTOPPED", SECOND));
}

/// robot_gate's `websockets` server pings every 20 s and closes a link whose pong is 20 s
/// late. Connected without a lease, Studio sends nothing on that link.
#[test]
#[ignore = "needs dorobot robot_gate: set DOROBOT_GATE_PYTHON"]
fn an_idle_connection_survives_the_gate_keepalive() {
    let gate = Gate::spawn("g1-loop-g");
    let mut arp = gate.backend();
    arp.connect().unwrap();
    idle(&mut arp, 120 * SECOND);
    assert_eq!(arp.state(), ArpState::Connected);
    arp.open_and_claim_lease().unwrap();
    assert!(gate.wait_state(|p| p["lease_holder"].is_string(), 2 * SECOND));
}

/// The gate latches on its own (a session-less robot.estop: the latch of the VR stop gesture)
/// and drops the lease once Studio, told by tracking ESTOPPED, E-stops and stops its lease
/// heartbeats. The operator puts the headset down before Stand / Reset.
#[test]
#[ignore = "needs dorobot robot_gate: set DOROBOT_GATE_PYTHON"]
fn reset_recovers_from_a_gate_latched_stop_after_idling() {
    let gate = Gate::spawn("g1-loop-h");
    let mut arp = gate.backend();
    arp.connect().unwrap();
    arp.open_and_claim_lease().unwrap();
    arp.stand_up_reset().unwrap();
    arp.enable_teleop(TeleopMode::Named("sim".into())).unwrap();
    send_emergency_stop(&gate.session, &gate.robot_id).unwrap();
    assert!(gate.wait_state(|p| p["gate_state"] == "ESTOPPED", 2 * SECOND));
    arp.emergency_stop().unwrap();
    assert!(gate.wait_state(
        |p| p["gate_state"] == "ESTOPPED" && p["lease_holder"].is_null(),
        2 * SECOND
    ));
    idle(&mut arp, 60 * SECOND);
    arp.stand_up_reset().unwrap();
    assert_eq!(arp.state(), ArpState::LeaseHeld);
    arp.enable_teleop(TeleopMode::Named("sim".into())).unwrap();
    assert!(gate.wait_state(|p| p["gate_state"] == "TELEOP", 2 * SECOND));
}

#[test]
#[ignore = "needs dorobot robot_gate: set DOROBOT_GATE_PYTHON"]
fn second_studio_gets_lease_conflict() {
    let gate = Gate::spawn("g1-loop-e");
    let mut first = gate.backend();
    let mut second = gate.backend();
    first.connect().unwrap();
    second.connect().unwrap();
    first.open_and_claim_lease().unwrap();
    assert!(matches!(
        second.open_and_claim_lease(),
        Err(ArpError::LeaseConflict)
    ));
}
