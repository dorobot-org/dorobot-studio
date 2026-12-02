//! Right-arm teleop from an external leader (SO-101 master arm or F710) that
//! publishes JSON over Zenoh and is fed to the simulator through a local Unix
//! datagram socket.
//!
//! The wire contract is `docs/NANO_RIGHT_ARM_TELEOP.md`. This module owns the
//! PC half: packet validation, the fixed right-arm joint map, the optional
//! gain/offset trim, the socket reader and the rate-limited approach. Nothing
//! here talks to hardware and nothing here can command the base, the left arm
//! or the head.
use crate::control::{TIMEOUT_NS, SO101_JOINTS};
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io,
    os::unix::{fs::FileTypeExt, net::UnixDatagram},
    path::{Path, PathBuf},
    time::Duration,
};

/// Nano joints that the leader drives, in leader (`SO101_JOINTS`) order.
pub const NANO_RIGHT_JOINTS: [&str; 6] = [
    "right_j1_yaw",
    "right_j2_pitch",
    "right_j3_pitch",
    "right_j4_pitch",
    "right_j5_roll",
    "right_j6_gripper",
];

/// Packet `kind` for an absolute leader pose; anything else is rejected rather
/// than guessed at.
pub const KIND: &str = "leader_joints";
/// Packet `kind` for a right-arm rate command (the pad, which has no absolute
/// pose to report).
pub const KIND_RATES: &str = "right_arm_rates";
/// Zenoh entity below `dviz/<robot_id>/`.
pub const ENTITY: &str = "teleop/right_arm";
/// Largest leader angle accepted, radians. Well outside any real arm.
pub const MAX_JOINT_RAD: f64 = 10.0;
/// Fastest joint motion the follower will accept, radians per second.
pub const RATE_LIMIT: f64 = 4.0;
/// Approach stiffness, 1/s: `velocity = clamp((target - measured) * GAIN)`.
pub const GAIN: f64 = 12.0;

/// The Zenoh key expression for a robot id, validated like the nav bridge does.
pub fn key(robot_id: &str) -> Result<String> {
    ensure!(
        !robot_id.is_empty()
            && robot_id.len() <= 64
            && robot_id
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-.:".contains(c)),
        "Invalid robot id (1-64 of A-Z a-z 0-9 _ - . :): {robot_id:?}"
    );
    Ok(format!("dviz/{robot_id}/{ENTITY}"))
}

/// One validated leader sample, in leader joint order.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Sample {
    pub sequence: u64,
    /// What to do with the six right joints.
    pub command: Command,
    pub source: String,
    pub calibration: String,
    pub stamp_ns: Option<f64>,
}

/// An absolute pose, or a rate the PC integrates against the pose it holds.
///
/// The rate form exists because a gamepad has no absolute position. Sending an
/// absolute pose from a pad would mean publishing `[0.0; 6]`-relative targets,
/// which drags whatever pose the arm starts in towards zero and keeps commanding
/// absolute angles after the operator lets go. A rate plus an `enabled` flag
/// integrates against the simulation's own targets instead, so a released stick
/// means "hold here" and nothing else.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind")]
pub enum Command {
    Joints { joints: [f64; 6] },
    Rates { rates: [f64; 6], enabled: bool },
}
impl Sample {
    /// The published joints, when this sample carries an absolute pose.
    pub fn joints(&self) -> Option<[f64; 6]> {
        match self.command {
            Command::Joints { joints } => Some(joints),
            Command::Rates { .. } => None,
        }
    }
    /// The published rates, clamped to [`RATE_LIMIT`], when enabled.
    pub fn rates(&self) -> Option<[f64; 6]> {
        match self.command {
            Command::Rates { rates, enabled } => Some(if enabled {
                std::array::from_fn(|i| rates[i].clamp(-RATE_LIMIT, RATE_LIMIT))
            } else {
                [0.0; 6]
            }),
            Command::Joints { .. } => None,
        }
    }
    pub fn enabled(&self) -> bool {
        match self.command {
            Command::Rates { enabled, .. } => enabled,
            Command::Joints { .. } => true,
        }
    }
}

#[derive(Deserialize)]
struct Packet {
    version: u32,
    kind: String,
    #[serde(default)]
    sequence: Option<f64>,
    #[serde(default)]
    stamp_ns: Option<f64>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    calibration: Option<String>,
    #[serde(default)]
    joints: Option<Vec<f64>>,
    #[serde(default)]
    positions: Option<BTreeMap<String, f64>>,
    #[serde(default)]
    rates: Option<Vec<f64>>,
    #[serde(default)]
    enabled: Option<bool>,
}

fn finite(value: f64, what: &str) -> Result<f64> {
    ensure!(value.is_finite(), "Non-finite {what}");
    ensure!(
        value.abs() <= MAX_JOINT_RAD,
        "{what} out of range ({value} rad, limit ±{MAX_JOINT_RAD})"
    );
    Ok(value)
}

/// Parse and validate one published packet.
pub fn parse(bytes: &[u8]) -> Result<Sample> {
    let packet: Packet = serde_json::from_slice(bytes).context("Leader packet is not JSON")?;
    ensure!(packet.version == 1, "Unsupported teleop version {}", packet.version);
    let sequence = packet.sequence.context("Missing sequence")?;
    ensure!(
        sequence.is_finite() && sequence >= 0.0 && sequence <= 9_007_199_254_740_992.0,
        "Invalid sequence"
    );
    let command = match packet.kind.as_str() {
        KIND => Command::Joints {
            joints: parse_joints(packet.joints, packet.positions)?,
        },
        KIND_RATES => Command::Rates {
            rates: parse_rates(packet.rates)?,
            // Default `true`: a sender that omits the flag means "these rates
            // are live", which is what the absolute form means too.
            enabled: packet.enabled.unwrap_or(true),
        },
        other => anyhow::bail!("Unexpected teleop kind {other:?} (want {KIND} or {KIND_RATES})"),
    };
    Ok(Sample {
        sequence: sequence as u64,
        command,
        source: packet.source.unwrap_or_else(|| "leader".into()),
        calibration: packet.calibration.unwrap_or_else(|| "unspecified".into()),
        stamp_ns: packet.stamp_ns,
    })
}

fn parse_joints(
    joints: Option<Vec<f64>>,
    positions: Option<BTreeMap<String, f64>>,
) -> Result<[f64; 6]> {
    let values = match (joints, positions) {
        (Some(values), None) => {
            ensure!(values.len() == 6, "Expected six joints, got {}", values.len());
            std::array::from_fn(|i| values[i])
        }
        (None, Some(named)) => {
            ensure!(named.len() == 6, "Expected six named joints");
            let mut values = [0.0; 6];
            for (slot, joint) in SO101_JOINTS.iter().enumerate() {
                values[slot] = *named
                    .get(*joint)
                    .with_context(|| format!("Missing leader joint {joint}"))?;
            }
            values
        }
        (Some(_), Some(_)) => anyhow::bail!("Send either joints or positions, not both"),
        (None, None) => anyhow::bail!("Missing joints"),
    };
    // Validate element by element: `from_fn` cannot propagate an error.
    for (slot, value) in values.iter().enumerate() {
        finite(*value, SO101_JOINTS[slot])?;
    }
    Ok(values)
}

fn parse_rates(rates: Option<Vec<f64>>) -> Result<[f64; 6]> {
    let rates = rates.context(
        "Missing rates (a right_arm_rates packet carries `rates` and `enabled`, not joints)",
    )?;
    ensure!(rates.len() == 6, "Expected six rates, got {}", rates.len());
    let values: [f64; 6] = std::array::from_fn(|i| rates[i]);
    for (slot, value) in values.iter().enumerate() {
        finite(*value, SO101_JOINTS[slot])?;
    }
    Ok(values)
}

/// Leader-to-follower trim: `target = gain * q + offset`, then clamp to the
/// URDF limits. Identity by default.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Mapping {
    pub gains: [f64; 6],
    pub offsets: [f64; 6],
}
impl Default for Mapping {
    fn default() -> Self {
        Self {
            gains: [1.0; 6],
            offsets: [0.0; 6],
        }
    }
}
impl Mapping {
    /// `None` path: identity. A file must be valid; a silent identity would move
    /// an arm with the wrong trim.
    pub fn load_opt(path: Option<&Path>) -> Result<Self> {
        match path {
            Some(path) => {
                let mapping: Self = serde_json::from_slice(
                    &fs::read(path).with_context(|| format!("Read {}", path.display()))?,
                )
                .with_context(|| format!("Parse {}", path.display()))?;
                ensure!(
                    mapping.gains.iter().all(|g| g.is_finite() && *g != 0.0)
                        && mapping.offsets.iter().all(|o| o.is_finite()),
                    "Teleop mapping needs finite gains (non-zero) and offsets"
                );
                Ok(mapping)
            }
            None => Ok(Self::default()),
        }
    }
    pub fn apply(&self, joints: &[f64; 6], limits: &[[f64; 2]; 6]) -> [f64; 6] {
        std::array::from_fn(|i| {
            let raw = self.gains[i] * joints[i] + self.offsets[i];
            raw.clamp(limits[i][0], limits[i][1])
        })
    }
}

/// Where the six leader joints land in the Nano model, plus their limits.
#[derive(Clone, Debug)]
pub struct Arm {
    pub indices: [usize; 6],
    pub limits: [[f64; 2]; 6],
}
impl Arm {
    pub fn nano(names: &[String], limits: &[[f64; 2]]) -> Result<Self> {
        let mut indices = [0usize; 6];
        for (slot, joint) in NANO_RIGHT_JOINTS.iter().enumerate() {
            indices[slot] = names
                .iter()
                .position(|name| name == joint)
                .with_context(|| format!("Nano model is missing {joint}"))?;
            let [low, high] = limits[indices[slot]];
            ensure!(
                low.is_finite() && high.is_finite() && low < high,
                "Invalid limits for {joint}"
            );
        }
        Ok(Self {
            indices,
            limits: std::array::from_fn(|slot| limits[indices[slot]]),
        })
    }
    /// The full joint vector with only the right arm set.
    pub fn scatter(&self, values: &[f64; 6], size: usize) -> Vec<f64> {
        let mut out = vec![0.0; size];
        for (slot, index) in self.indices.iter().enumerate() {
            out[*index] = values[slot];
        }
        out
    }
    pub fn gather(&self, values: &[f64]) -> [f64; 6] {
        std::array::from_fn(|slot| values[self.indices[slot]])
    }
    /// Re-baseline only the right six targets onto their measured angles,
    /// leaving every other joint's target as it was. A right-arm-only take must
    /// not pull the left arm, the head or the wheels onto measured angles when
    /// the operator releases the enable button.
    pub fn hold(&self, targets: &mut [f64], measured: &[f64]) {
        for index in self.indices {
            targets[index] = measured[index];
        }
    }
}

/// Per-joint approach velocity towards `target`, bounded by [`RATE_LIMIT`].
pub fn ramp(measured: &[f64; 6], target: &[f64; 6]) -> [f64; 6] {
    std::array::from_fn(|i| ((target[i] - measured[i]) * GAIN).clamp(-RATE_LIMIT, RATE_LIMIT))
}

/// Latest packet from the local socket. Bounded memory: only the newest
/// sample is kept, exactly like the preview slot.
pub struct Source {
    socket: UnixDatagram,
    pub path: PathBuf,
    latest: Option<(Sample, u64)>,
    pub received: u64,
    pub rejected: u64,
    pub last_error: Option<String>,
}
impl Source {
    /// Bind the path. A leftover socket file from an earlier run is removed; a
    /// real file in the way is an error, never deleted.
    pub fn bind(path: &Path) -> Result<Self> {
        if let Ok(meta) = fs::symlink_metadata(path) {
            ensure!(
                meta.file_type().is_socket(),
                "Teleop socket path is occupied by a non-socket: {}",
                path.display()
            );
            // A leftover file from a crashed run is stale; a socket someone
            // still holds is not. Removing the second would silently cut a
            // running session off from its publisher.
            ensure!(
                !held(path),
                "Teleop socket is in use by a running session: {}",
                path.display()
            );
            fs::remove_file(path).with_context(|| format!("Remove {}", path.display()))?;
        }
        let socket = UnixDatagram::bind(path)
            .with_context(|| format!("Bind teleop socket {}", path.display()))?;
        socket.set_nonblocking(true)?;
        Ok(Self {
            socket,
            path: path.to_path_buf(),
            latest: None,
            received: 0,
            rejected: 0,
            last_error: None,
        })
    }
    /// Drain every queued datagram; the newest valid sample wins.
    pub fn poll(&mut self, now: u64) {
        let mut buffer = vec![0u8; 4096];
        loop {
            match self.socket.recv(&mut buffer) {
                Ok(size) => {
                    // Zero-length datagrams are the liveness probe `held()`
                    // sends before replacing a stale socket file. They carry no
                    // sample, so they are neither counted nor reported.
                    if size == 0 {
                        continue;
                    }
                    let bytes = &buffer[..size];
                    match parse(bytes) {
                        Ok(sample) => {
                            // A publisher that restarts begins its sequence
                            // again at 0. After the hold timeout the newest
                            // sample is dead anyway, so the sequence may restart
                            // then; before that, an older number is a reordered
                            // or duplicated packet and is dropped.
                            let newer = self.latest.as_ref().is_none_or(|(last, at)| {
                                sample.sequence > last.sequence
                                    || now.saturating_sub(*at) > TIMEOUT_NS
                            });
                            if newer {
                                self.received += 1;
                                self.latest = Some((sample, now));
                            } else {
                                self.rejected += 1;
                                self.last_error = Some("Stale sequence".into());
                            }
                        }
                        Err(error) => {
                            self.rejected += 1;
                            self.last_error = Some(format!("{error:#}"));
                        }
                    }
                }
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => {
                    self.last_error = Some(error.to_string());
                    break;
                }
            }
        }
    }
    pub fn latest(&self) -> Option<&Sample> {
        self.latest.as_ref().map(|(sample, _)| sample)
    }
    pub fn age_ns(&self, now: u64) -> Option<u64> {
        self.latest
            .as_ref()
            .map(|(_, received)| now.saturating_sub(*received))
    }
    /// Within [`TIMEOUT_NS`] of the newest accepted packet.
    pub fn fresh(&self, now: u64) -> bool {
        self.age_ns(now).is_some_and(|age| age <= TIMEOUT_NS)
    }
}

/// Socket path for a run directory; also what the publisher is told to use.
pub fn default_socket(output: &Path) -> PathBuf {
    output.join("teleop.sock")
}

/// Whether a process is still bound to this datagram socket path.
///
/// A file left behind by a dead process still exists but nothing reads it, and
/// Linux answers a datagram to it with `ECONNREFUSED`; a live peer accepts it.
/// The probe is a zero-length datagram, which [`parse`] rejects, so a running
/// session counts one rejected packet and keeps its own state untouched.
fn held(path: &Path) -> bool {
    let Ok(probe) = UnixDatagram::unbound() else {
        return false;
    };
    probe.connect(path).is_ok() && probe.send(&[]).is_ok()
}

/// The `controller · mode · status` middle of the phase line.
///
/// `nodes.rs` prepends `Recording`/`Preview only` and the UI keys off these
/// words, so both sides read one function instead of two strings that drifts
/// apart: a stream that stops is a **Hold** (the arm keeps its pose), a live
/// stream is **Following**. Letting go is not a stream stop, so a released pad
/// never produces a hold from this path.
pub fn phase(mode: &str, fresh: bool) -> String {
    let controller = match mode {
        "so101" => "SO-101 leader",
        "f710" => "F710",
        _ => return "Preview only".into(),
    };
    let status = if fresh { "Following" } else { "Hold" };
    format!("{controller} · Right arm · {status}")
}

/// Short pause so a test waits for a datagram rather than spinning forever.
pub fn settle() {
    std::thread::sleep(Duration::from_millis(20));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn packet(sequence: u64, joints: [f64; 6]) -> Vec<u8> {
        serde_json::to_vec(&serde_json::json!({
            "version": 1,
            "kind": "leader_joints",
            "source": "so101-leader",
            "sequence": sequence,
            "stamp_ns": 42,
            "calibration": "so101-leader-v1",
            "joints": joints,
        }))
        .unwrap()
    }

    #[test]
    fn key_expression_follows_the_nav_bridge_naming() {
        assert_eq!(key("nano-pc").unwrap(), "dviz/nano-pc/teleop/right_arm");
        assert_eq!(key("nano_board.1").unwrap(), "dviz/nano_board.1/teleop/right_arm");
        for bad in ["", "a/b", "a#b", "a b", "a**"] {
            assert!(key(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn packet_accepts_array_and_named_forms() {
        let sample = parse(&packet(7, [0.1, -0.2, 0.3, -0.4, 0.5, 0.6])).unwrap();
        assert_eq!(sample.sequence, 7);
        assert_eq!(sample.joints().unwrap()[5], 0.6);
        assert!(sample.rates().is_none());
        assert_eq!(sample.source, "so101-leader");
        let named = serde_json::to_vec(&serde_json::json!({
            "version": 1, "kind": "leader_joints", "sequence": 1,
            "positions": {"shoulder_pan": 0.1, "shoulder_lift": 0.0, "elbow_flex": 0.0,
                          "wrist_flex": 0.0, "wrist_roll": 0.0, "gripper": 0.4},
        }))
        .unwrap();
        assert_eq!(parse(&named).unwrap().joints().unwrap()[5], 0.4);
    }

    #[test]
    fn rate_packets_carry_rates_and_an_enable() {
        let moving = serde_json::to_vec(&serde_json::json!({
            "version": 1, "kind": "right_arm_rates", "source": "f710-pad", "sequence": 3,
            "enabled": true, "rates": [0.3, 0.0, -0.2, 0.0, 0.0, 0.5],
        }))
        .unwrap();
        let sample = parse(&moving).unwrap();
        assert!(sample.joints().is_none(), "a pad never states a pose");
        assert_eq!(sample.rates().unwrap(), [0.3, 0.0, -0.2, 0.0, 0.0, 0.5]);
        assert!(sample.enabled());

        // Released: the same targets hold, which is zero rate, not a pose.
        let held = serde_json::to_vec(&serde_json::json!({
            "version": 1, "kind": "right_arm_rates", "sequence": 4,
            "enabled": false, "rates": [0.3, 0.9, 0.0, 0.0, 0.0, 0.0],
        }))
        .unwrap();
        let sample = parse(&held).unwrap();
        assert!(!sample.enabled());
        assert_eq!(sample.rates().unwrap(), [0.0; 6], "a released enable holds");

        // Over-rate samples are clamped, never applied raw.
        let fast = serde_json::to_vec(&serde_json::json!({
            "version": 1, "kind": "right_arm_rates", "sequence": 5,
            "rates": [9.0, -9.0, 0.0, 0.0, 0.0, 0.0],
        }))
        .unwrap();
        let rates = parse(&fast).unwrap().rates().unwrap();
        assert_eq!(rates[0], RATE_LIMIT);
        assert_eq!(rates[1], -RATE_LIMIT);
        assert!(parse(&fast).unwrap().enabled(), "enable defaults to on");
    }

    #[test]
    fn packet_rejects_wrong_shapes() {
        let cases = [
            serde_json::json!({"version": 2, "kind": "leader_joints", "sequence": 1, "joints": [0.0,0.0,0.0,0.0,0.0,0.0]}),
            serde_json::json!({"version": 1, "kind": "other", "sequence": 1, "joints": [0.0,0.0,0.0,0.0,0.0,0.0]}),
            serde_json::json!({"version": 1, "kind": "leader_joints", "joints": [0.0,0.0,0.0,0.0,0.0,0.0]}),
            serde_json::json!({"version": 1, "kind": "leader_joints", "sequence": 1, "joints": [0.0,0.0,0.0]}),
            serde_json::json!({"version": 1, "kind": "leader_joints", "sequence": 1, "joints": [0.0,0.0,0.0,0.0,0.0,10.5]}),
            serde_json::json!({"version": 1, "kind": "leader_joints", "sequence": 1, "joints": [0.0,0.0,0.0,0.0,0.0,"x"]}),
            // A rates packet must carry rates, and never joints.
            serde_json::json!({"version": 1, "kind": "right_arm_rates", "sequence": 1}),
            serde_json::json!({"version": 1, "kind": "right_arm_rates", "sequence": 1, "rates": [0.0,0.0,0.0]}),
            serde_json::json!({"version": 1, "kind": "right_arm_rates", "sequence": 1, "enabled": true, "joints": [0.0,0.0,0.0,0.0,0.0,0.0]}),
        ];
        for case in cases {
            assert!(parse(&serde_json::to_vec(&case).unwrap()).is_err(), "{case}");
        }
        assert!(parse(b"not json").is_err());
    }

    #[test]
    fn mapping_is_identity_by_default_and_clamps() {
        let limits = [[-1.0, 1.0]; 6];
        let joints = [0.2, -0.4, 0.0, 5.0, -5.0, 0.9];
        let mapped = Mapping::default().apply(&joints, &limits);
        assert_eq!(mapped, [0.2, -0.4, 0.0, 1.0, -1.0, 0.9]);
        let trimmed = Mapping {
            gains: [1.0; 6],
            offsets: [0.5, 0.0, 0.0, 0.0, 0.0, 0.0],
        }
        .apply(&joints, &[[-2.0, 2.0]; 6]);
        assert!((trimmed[0] - 0.7).abs() < 1e-12);
        assert!(Mapping::load_opt(Some(Path::new("/definitely/missing.json"))).is_err());
        assert_eq!(Mapping::load_opt(None).unwrap(), Mapping::default());
    }

    #[test]
    fn ramp_bounds_every_joint_and_stops_at_target() {
        let v = ramp(&[0.0; 6], &[100.0; 6]);
        assert!(v.iter().all(|x| (*x - RATE_LIMIT).abs() < 1e-12));
        assert_eq!(ramp(&[1.0; 6], &[1.0; 6]), [0.0; 6]);
        let v = ramp(&[0.0; 6], &[-0.001; 6]);
        assert!(v.iter().all(|x| x.abs() <= RATE_LIMIT));
    }

    #[test]
    fn arm_maps_only_the_right_six_of_seventeen() {
        let names: Vec<String> = [
            "wheel_1_joint",
            "wheel_2_joint",
            "wheel_3_joint",
            "head_pan_joint",
            "head_tilt_joint",
            "left_j1_yaw",
            "left_j2_pitch",
            "left_j3_pitch",
            "left_j4_pitch",
            "left_j5_roll",
            "left_j6_gripper",
        ]
        .iter()
        .map(|s| s.to_string())
        .chain(NANO_RIGHT_JOINTS.iter().map(|s| s.to_string()))
        .collect();
        let limits = vec![[-2.6, 2.6]; names.len()];
        let arm = Arm::nano(&names, &limits).unwrap();
        assert_eq!(arm.indices, [11, 12, 13, 14, 15, 16]);
        let out = arm.scatter(&[0.1, 0.2, 0.3, 0.4, 0.5, 0.6], 17);
        assert_eq!(&out[..11], &[0.0; 11]);
        assert_eq!(&out[11..], &[0.1, 0.2, 0.3, 0.4, 0.5, 0.6]);
        assert_eq!(arm.gather(&out), [0.1, 0.2, 0.3, 0.4, 0.5, 0.6]);
    }

    #[test]
    fn socket_keeps_the_newest_sample_and_expires() {
        let dir = std::env::temp_dir().join(format!("teleop-src-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let path = dir.join("t.sock");
        let mut source = Source::bind(&path).unwrap();
        let sender = UnixDatagram::unbound().unwrap();
        sender
            .send_to(&packet(1, [0.0; 6]), &path)
            .unwrap();
        settle();
        source.poll(1_000);
        assert_eq!(source.latest().unwrap().sequence, 1);
        assert!(source.fresh(1_000 + TIMEOUT_NS));
        assert!(!source.fresh(1_000 + TIMEOUT_NS + 1));

        // Older then newer in one drain: the newest wins.
        sender.send_to(&packet(3, [0.3; 6]), &path).unwrap();
        sender.send_to(&packet(2, [0.2; 6]), &path).unwrap();
        settle();
        source.poll(2_000);
        assert_eq!(source.latest().unwrap().sequence, 3);
        assert_eq!(source.rejected, 1);

        // Garbage is counted, never applied.
        sender.send_to(b"{", &path).unwrap();
        settle();
        source.poll(3_000);
        assert_eq!(source.latest().unwrap().sequence, 3);
        assert_eq!(source.rejected, 2);
        assert!(source.last_error.is_some());

        // A stale socket file is replaced; a regular file is not.
        drop(source);
        let mut again = Source::bind(&path).unwrap();
        again.poll(4_000);
        assert!(again.latest().is_none());
        drop(again);
        // Use a separate plain file: overwriting the socket's own path with
        // `fs::write` returns ENXIO on Linux, which would test the filesystem
        // rather than the bind guard.
        let plain = dir.join("plain.sock");
        fs::write(&plain, b"x").unwrap();
        assert!(Source::bind(&plain).is_err());
        assert_eq!(fs::read(&plain).unwrap(), b"x", "the plain file was not removed");
        let _ = fs::remove_file(&plain);
        let _ = fs::remove_file(&path);
        let _ = fs::remove_dir(&dir);
    }

    #[test]
    fn a_live_stream_follows_and_a_stopped_one_holds() {
        for (mode, controller) in [("so101", "SO-101 leader"), ("f710", "F710")] {
            let live = phase(mode, true);
            let stopped = phase(mode, false);
            assert_eq!(live, format!("{controller} · Right arm · Following"));
            assert_eq!(stopped, format!("{controller} · Right arm · Hold"));
            // The controller name survives both states, so the UI can pick the
            // help text while the stream is holding.
            assert!(live.contains(controller) && stopped.contains(controller));
            assert!(!live.contains("Hold") && !stopped.contains("Following"));
        }
        assert_eq!(phase("off", false), "Preview only");
    }

    #[test]
    fn the_ui_substrings_exist_in_every_state() {
        // `dorobot-flex` picks its help text with `contains`, on a phase string
        // that the runtime prefixes with `Recording`/`Preview only`. Both words
        // must be findable whatever the freshness, or the pad prompts return.
        for fresh in [true, false] {
            let leader = format!("Preview only · {}", phase("so101", fresh));
            let pad = format!("Recording · {}", phase("f710", fresh));
            assert!(leader.contains("SO-101 leader · Right arm"));
            assert!(pad.contains("F710 · Right arm"));
        }
    }
}
