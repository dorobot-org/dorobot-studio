//! `config/tracer.json`: every field has a default.

use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use std::collections::BTreeMap;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};

/// Wire format of a Dora input.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InputFormat {
    Odometry,
    Path,
    Goal,
    GoalStatus,
    LaserScan,
    CloudXyzi,
    Trust,
    RefineState,
    GateState,
    ChassisState,
    /// Nav2 u8 costs with a 32-byte header (the planner's `costmap`)
    #[serde(rename = "costmap")]
    CostmapU8,
}

/// Publish rate caps in Hz.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct Rates {
    pub pose: f32,
    pub cloud: f32,
    pub scan: f32,
    pub trail: f32,
    pub status: f32,
    pub costmap: f32,
}

impl Default for Rates {
    fn default() -> Self {
        Rates { pose: 20.0, cloud: 5.0, scan: 10.0, trail: 2.0, status: 5.0, costmap: 1.0 }
    }
}

/// Default layer colours (RGBA).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct Colors {
    pub map_cloud: [u8; 4],
    pub footprint: [u8; 4],
    pub plan: [u8; 4],
    pub trail: [u8; 4],
    pub goal: [u8; 4],
    pub scan: [u8; 4],
}

impl Default for Colors {
    fn default() -> Self {
        Colors {
            map_cloud: [180, 180, 180, 255],
            footprint: [220, 220, 220, 255],
            plan: [0, 180, 255, 255],
            trail: [0, 220, 0, 255],
            goal: [255, 170, 0, 255],
            scan: [255, 0, 0, 255],
        }
    }
}

/// Line and arrow radii in metres, for Rerun (the 2D canvas has its own pixel widths).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct Radii {
    pub plan: f32,
    pub trail: f32,
    pub goal: f32,
    pub footprint: f32,
}

impl Default for Radii {
    fn default() -> Self {
        Radii { plan: 0.025, trail: 0.02, goal: 0.04, footprint: 0.01 }
    }
}

/// Command channel (Studio to robot). Goals and initial poses stay off unless `goal_enabled`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct CmdConfig {
    pub goal_enabled: bool,
    /// Robot-side token file; a leading `~/` is expanded.
    pub token_file: String,
    /// UDP address of the robot's nav_command.
    pub forward: String,
    pub reply_timeout_ms: u64,
    /// Token bucket refill rate (burst 2).
    pub max_goal_per_s: f32,
}

impl Default for CmdConfig {
    fn default() -> Self {
        CmdConfig {
            goal_enabled: false,
            token_file: "~/.config/dviz/cmd_token".into(),
            forward: "127.0.0.1:9998".into(),
            reply_timeout_ms: 1000,
            max_goal_per_s: 2.0,
        }
    }
}

impl CmdConfig {
    /// `forward` as an address. nav_command listens on 127.0.0.1 only, so any other
    /// address, a host name or port 0 is refused; the error names the value.
    pub fn forward_addr(&self) -> Result<SocketAddr, String> {
        let bad = |why: &str| format!("cmd.forward {:?}: {why}", self.forward);
        let addr: SocketAddr = self.forward.parse().map_err(|_| bad("not an <ip>:<port> address"))?;
        if addr.ip() != IpAddr::V4(Ipv4Addr::LOCALHOST) {
            return Err(bad("must be 127.0.0.1:<port> (nav_command listens on 127.0.0.1 only)"));
        }
        if addr.port() == 0 {
            return Err(bad("port 0"));
        }
        Ok(addr)
    }

    /// One `nav-bridge: WARNING: ...` line when `reply_timeout_ms` is outside
    /// [`REPLY_TIMEOUT_SANE_MS`] (Studio's command query gives up after 3 s, and nav_command
    /// answers on its 100 ms tick) or `max_goal_per_s` is not above 0 (only the bucket's
    /// burst ever passes); `None` otherwise. The values are used as they are either way.
    pub fn warning(&self) -> Option<String> {
        let mut parts = Vec::new();
        if !REPLY_TIMEOUT_SANE_MS.contains(&self.reply_timeout_ms) {
            parts.push(format!(
                "cmd.reply_timeout_ms {} is outside {}-{} (nav_command answers within about 100 ms; \
                 Studio stops waiting after 3 s)",
                self.reply_timeout_ms,
                REPLY_TIMEOUT_SANE_MS.start(),
                REPLY_TIMEOUT_SANE_MS.end()
            ));
        }
        if !(self.max_goal_per_s.is_finite() && self.max_goal_per_s > 0.0) {
            parts.push(format!(
                "cmd.max_goal_per_s {} is not above 0 (every goal and initialpose after the first 2 is rate_limited)",
                self.max_goal_per_s
            ));
        }
        (!parts.is_empty()).then(|| format!("nav-bridge: WARNING: {}", parts.join("; ")))
    }
}

/// Longest type error kept by [`Lenient`], in characters.
const LENIENT_ERROR_MAX: usize = 160;

/// A config value whose wrong JSON type is kept as an error instead of failing the
/// whole config: it reads any JSON value, then converts it to `T`. For the model fields,
/// whose problems must only turn the model off (see `model.rs`), never the bridge. A
/// missing field takes the config's default, `Ok`.
#[derive(Debug, Clone, PartialEq)]
pub struct Lenient<T>(pub Result<T, String>);

impl<T> Lenient<T> {
    /// The value, if it had the right type.
    pub fn value(&self) -> Option<&T> {
        self.0.as_ref().ok()
    }
}

impl<T> From<T> for Lenient<T> {
    fn from(value: T) -> Self {
        Lenient(Ok(value))
    }
}

impl<'de, T: DeserializeOwned> Deserialize<'de> for Lenient<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = serde_json::Value::deserialize(deserializer)?;
        Ok(Lenient(serde_json::from_value(value).map_err(|e| {
            let text = e.to_string();
            let cut: String = text.chars().take(LENIENT_ERROR_MAX).collect();
            if cut.len() < text.len() {
                format!("{cut}...")
            } else {
                cut
            }
        })))
    }
}

/// A pose in `base_footprint`: translation in metres; roll, pitch, yaw in radians,
/// R = Rz(yaw) * Ry(pitch) * Rx(roll). Missing parts are 0.
#[derive(Debug, Clone, Copy, Default, PartialEq, Deserialize)]
#[serde(default)]
pub struct PoseCfg {
    pub xyz: [f64; 3],
    pub rpy: [f64; 3],
}

/// `reply_timeout_ms` values that work with Studio, which waits 3 s for an ack.
pub const REPLY_TIMEOUT_SANE_MS: std::ops::RangeInclusive<u64> = 100..=2500;

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default)]
pub struct BridgeConfig {
    pub robot_id: String,
    pub listen: Vec<String>,
    pub map_yaml: Option<PathBuf>,
    pub map_pcd: Option<PathBuf>,
    /// Footprint polygon in `base_footprint`.
    pub footprint: Vec<[f32; 2]>,
    /// Dora input name to wire format.
    pub inputs: BTreeMap<String, InputFormat>,
    pub rates_hz: Rates,
    pub cloud_max_points: usize,
    pub map_cloud_max_points: usize,
    pub map_cloud_voxel_m: f32,
    pub trail_min_step_m: f32,
    pub trail_max_points: usize,
    pub colors: Colors,
    pub radii: Radii,
    /// Body model Studio draws, sent in `nav/status`
    pub robot_model: Option<String>,
    /// The body model file (STL, OBJ or GLB, at most 4 MiB) served to Studio on
    /// `dviz/<robot_id>/model`; see `model.rs`. The four model fields are [`Lenient`]:
    /// a wrong type turns the model off, not the bridge.
    pub robot_model_file: Lenient<Option<String>>,
    /// Its sha256 (64 lowercase hex digits), computed by whoever writes the config: the
    /// bridge only passes it on (in the reply and in `nav/status`)
    pub robot_model_sha256: Lenient<Option<String>>,
    /// The model's colour (RGBA)
    pub robot_model_color: Lenient<[u8; 4]>,
    /// The model's pose in `base_footprint`
    pub robot_model_pose: Lenient<PoseCfg>,
    pub log_forward_per_node_hz: f32,
    pub cmd: CmdConfig,
}

impl Default for BridgeConfig {
    fn default() -> Self {
        let inputs = [
            ("pose", InputFormat::Odometry),
            ("path", InputFormat::Path),
            ("goal", InputFormat::Goal),
            ("goal_status", InputFormat::GoalStatus),
            ("scan", InputFormat::LaserScan),
            ("cloud", InputFormat::CloudXyzi),
            ("trust", InputFormat::Trust),
            ("refine_state", InputFormat::RefineState),
            ("gate_state", InputFormat::GateState),
            ("chassis", InputFormat::ChassisState),
            ("costmap", InputFormat::CostmapU8),
        ];
        BridgeConfig {
            robot_id: "tracer".into(),
            listen: vec!["tcp/0.0.0.0:7450".into()],
            map_yaml: None,
            map_pcd: None,
            footprint: vec![[0.09, 0.20], [0.09, -0.20], [-0.31, -0.20], [-0.31, 0.20]],
            inputs: inputs.into_iter().map(|(k, v)| (k.to_string(), v)).collect(),
            rates_hz: Rates::default(),
            cloud_max_points: 5000,
            map_cloud_max_points: 50_000,
            map_cloud_voxel_m: 0.10,
            trail_min_step_m: 0.05,
            trail_max_points: 3000,
            colors: Colors::default(),
            radii: Radii::default(),
            robot_model: Some("tracer_mini".into()),
            robot_model_file: None.into(),
            robot_model_sha256: None.into(),
            robot_model_color: [64, 64, 64, 255].into(),
            robot_model_pose: PoseCfg::default().into(),
            log_forward_per_node_hz: 5.0,
            cmd: CmdConfig::default(),
        }
    }
}

/// Read and parse a config file. Errors name the path.
pub fn load_config(path: &Path) -> Result<BridgeConfig, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_shipped_config() {
        let c: BridgeConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(c.robot_id, "tracer");
        assert_eq!(c.listen, vec!["tcp/0.0.0.0:7450"]);
        assert_eq!(c.footprint.len(), 4);
        assert_eq!(c.rates_hz.pose, 20.0);
        assert_eq!(c.cloud_max_points, 5000);
        assert_eq!(c.trail_max_points, 3000);
        assert_eq!(c.colors.trail, [0, 220, 0, 255]);
        assert_eq!(c.robot_model.as_deref(), Some("tracer_mini"));
        assert_eq!(c.rates_hz.costmap, 1.0);
        assert_eq!(c.inputs.get("costmap"), Some(&InputFormat::CostmapU8));
        assert_eq!(c.inputs.get("pose"), Some(&InputFormat::Odometry));
        let shipped = load_config(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/config/tracer.json"))).unwrap();
        assert_eq!(shipped.footprint, c.footprint);
        assert_eq!(shipped.inputs, c.inputs);
        assert_eq!(shipped.rates_hz, c.rates_hz);
        assert_eq!(shipped.radii, c.radii);
        assert_eq!(shipped.robot_model, c.robot_model);
        assert!(shipped.map_yaml.is_some());
    }

    /// RViz-style defaults (the plan blue, the trail green, the goal orange, a light footprint).
    #[test]
    fn default_colors_are_rviz() {
        let want = Colors {
            map_cloud: [180, 180, 180, 255],
            footprint: [220, 220, 220, 255],
            plan: [0, 180, 255, 255],
            trail: [0, 220, 0, 255],
            goal: [255, 170, 0, 255],
            scan: [255, 0, 0, 255],
        };
        assert_eq!(BridgeConfig::default().colors, want);
        let shipped = load_config(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/config/tracer.json"))).unwrap();
        assert_eq!(shipped.colors, want);
        let r = BridgeConfig::default().radii;
        assert_eq!((r.plan, r.trail, r.goal, r.footprint), (0.025, 0.02, 0.04, 0.01));
    }

    #[test]
    fn cmd_config_defaults() {
        let d = CmdConfig::default();
        assert!(!d.goal_enabled);
        assert_eq!(d.token_file, "~/.config/dviz/cmd_token");
        assert_eq!(d.forward, "127.0.0.1:9998");
        assert_eq!(d.reply_timeout_ms, 1000);
        assert_eq!(d.max_goal_per_s, 2.0);
        let c: BridgeConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(c.cmd, d);
        let shipped = load_config(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/config/tracer.json"))).unwrap();
        assert_eq!(shipped.cmd, CmdConfig::default());
        let c: BridgeConfig = serde_json::from_str(r#"{"cmd":{"goal_enabled":true}}"#).unwrap();
        assert!(c.cmd.goal_enabled);
        assert_eq!(c.cmd.forward, "127.0.0.1:9998");
    }

    /// One warning line for values that work against Studio, none for sane ones.
    #[test]
    fn cmd_config_warning() {
        let w = |reply_timeout_ms: u64, max_goal_per_s: f32| {
            CmdConfig { reply_timeout_ms, max_goal_per_s, ..CmdConfig::default() }.warning()
        };
        assert_eq!(CmdConfig::default().warning(), None);
        for (ms, rate) in [(100, 2.0), (2500, 2.0), (1000, 0.1), (1000, 50.0)] {
            assert_eq!(w(ms, rate), None, "{ms} ms, {rate}/s");
        }
        let timeout = |ms: &str| {
            format!(
                "cmd.reply_timeout_ms {ms} is outside 100-2500 (nav_command answers within about 100 ms; \
                 Studio stops waiting after 3 s)"
            )
        };
        let rate = |r: &str| {
            format!(
                "cmd.max_goal_per_s {r} is not above 0 (every goal and initialpose after the first 2 is rate_limited)"
            )
        };
        assert_eq!(w(3000, 2.0), Some(format!("nav-bridge: WARNING: {}", timeout("3000"))));
        assert_eq!(w(1000, 0.0), Some(format!("nav-bridge: WARNING: {}", rate("0"))));
        assert_eq!(w(99, -1.0), Some(format!("nav-bridge: WARNING: {}; {}", timeout("99"), rate("-1"))));
        assert!(w(0, 2.0).is_some());
        assert!(w(1000, f32::NAN).is_some());
        assert!(w(u64::MAX, 2.0).is_some_and(|line| !line.contains('\n')));
    }

    /// Ruling R7: nav_command listens on 127.0.0.1 only, so anything else is refused.
    #[test]
    fn forward_must_be_ipv4_loopback() {
        let f = |s: &str| CmdConfig { forward: s.into(), ..CmdConfig::default() }.forward_addr();
        assert_eq!(f("127.0.0.1:9998"), Ok("127.0.0.1:9998".parse().unwrap()));
        assert_eq!(f("127.0.0.1:19998").map(|a| a.port()), Ok(19998));
        for bad in [
            "0.0.0.0:9998",
            "192.168.1.5:9998",
            "127.0.0.2:9998",
            "[::1]:9998",
            "localhost:9998",
            "127.0.0.1",
            "127.0.0.1:0",
            " 127.0.0.1:9998",
            "",
        ] {
            let err = f(bad).expect_err(bad);
            assert!(err.starts_with("cmd.forward "), "{err}");
            assert!(err.contains(&format!("{bad:?}")), "names the value: {err}");
        }
    }

    /// The model fields: their defaults, and the keys DORA_NAV's generator writes
    /// (`tools/profile`, `bridge.json`) exactly as it writes them.
    #[test]
    fn model_fields_default_and_generated_keys() {
        let c: BridgeConfig = serde_json::from_str("{}").unwrap();
        assert_eq!(c.robot_model_file, Lenient(Ok(None)));
        assert_eq!(c.robot_model_sha256, Lenient(Ok(None)));
        assert_eq!(c.robot_model_color, Lenient(Ok([64, 64, 64, 255])));
        assert_eq!(c.robot_model_pose, Lenient(Ok(PoseCfg { xyz: [0.0; 3], rpy: [0.0; 3] })));
        let shipped = load_config(Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/config/tracer.json"))).unwrap();
        assert_eq!(shipped.robot_model_file, Lenient(Ok(None)), "the shipped example names no model file");
        assert_eq!(shipped.robot_model_sha256, Lenient(Ok(None)));

        let sha = "f13235431306a6b36264f9a3a56f24191c177c85bec0a1403a64e5c6ab8e065c";
        let generated = format!(
            r#"{{"_comment": "Generated by tools/profile/render.py; do not edit.", "robot_id": "tracer",
                "robot_model": "tracer_mini", "robot_model_color": [64, 64, 64, 255],
                "robot_model_file": "/home/nvidia/DORA_NAV/robots/tracer_mini/model/tracer_mini.stl",
                "robot_model_pose": {{"rpy": [0.0, 0.0, 0.0], "xyz": [0.0, 0.0, 0.0]}},
                "robot_model_sha256": "{sha}"}}"#
        );
        let c: BridgeConfig = serde_json::from_str(&generated).unwrap();
        assert_eq!(c.robot_model.as_deref(), Some("tracer_mini"));
        assert_eq!(
            c.robot_model_file,
            Lenient(Ok(Some("/home/nvidia/DORA_NAV/robots/tracer_mini/model/tracer_mini.stl".into())))
        );
        assert_eq!(c.robot_model_sha256, Lenient(Ok(Some(sha.into()))));
        assert_eq!(c.robot_model_color, Lenient(Ok([64, 64, 64, 255])));
        assert_eq!(c.robot_model_pose, Lenient(Ok(PoseCfg::default())));

        let c: BridgeConfig = serde_json::from_str(
            r#"{"robot_model_color": [1, 2, 3, 4], "robot_model_pose": {"xyz": [0.5, -0.25, 0.125]}}"#,
        )
        .unwrap();
        assert_eq!(c.robot_model_color, Lenient(Ok([1, 2, 3, 4])));
        assert_eq!(c.robot_model_pose, Lenient(Ok(PoseCfg { xyz: [0.5, -0.25, 0.125], rpy: [0.0; 3] })));

        // A profile without a model: the generator writes only `"robot_model": null`.
        let c: BridgeConfig = serde_json::from_str(r#"{"robot_model": null}"#).unwrap();
        assert_eq!(c.robot_model, None);
        assert_eq!(c.robot_model_file, Lenient(Ok(None)));
        let c: BridgeConfig =
            serde_json::from_str(r#"{"robot_model_file": null, "robot_model_sha256": null}"#).unwrap();
        assert_eq!((c.robot_model_file, c.robot_model_sha256), (Lenient(Ok(None)), Lenient(Ok(None))));
    }

    /// Ruling R10: a model field of the wrong type is kept as that field's error and the
    /// rest of the config loads; any other field of the wrong type, a duplicate key or bad
    /// JSON still fails the config.
    #[test]
    fn model_field_type_errors_are_kept_not_fatal() {
        let c: BridgeConfig = serde_json::from_str(
            r#"{"robot_id": "x", "robot_model_color": [0, 0, 0, 256], "robot_model_pose": "x",
                "robot_model_sha256": 5, "robot_model_file": {"a": 1}, "rates_hz": {"pose": 3}}"#,
        )
        .unwrap();
        assert_eq!(c.robot_id, "x");
        assert_eq!(c.rates_hz.pose, 3.0);
        let color = c.robot_model_color.0.clone().unwrap_err();
        assert!(color.starts_with("invalid value: integer `256`, expected u8"), "{color}");
        let pose = c.robot_model_pose.0.clone().unwrap_err();
        assert!(pose.starts_with("invalid type: string \"x\""), "{pose}");
        assert!(c.robot_model_sha256.0.clone().unwrap_err().starts_with("invalid type: integer `5`"));
        assert!(c.robot_model_file.0.clone().unwrap_err().starts_with("invalid type: map"));
        assert_eq!(c.robot_model_file.value(), None);
        // A long junk value is cut: the error stays one short line.
        let junk = format!(r#"{{"robot_model_pose": "{}\n{}"}}"#, "x".repeat(1000), "y");
        let c: BridgeConfig = serde_json::from_str(&junk).unwrap();
        let pose = c.robot_model_pose.0.unwrap_err();
        assert!(pose.chars().count() <= LENIENT_ERROR_MAX + 3 && !pose.contains('\n'), "{pose}");
        // Everything else is as strict as before.
        assert!(serde_json::from_str::<BridgeConfig>(r#"{"cmd": {}, "cmd": {}}"#).is_err(), "duplicate key");
        let dup = r#"{"robot_model_color": [1, 2, 3, 4], "robot_model_color": [1, 2, 3, 4]}"#;
        assert!(serde_json::from_str::<BridgeConfig>(dup).is_err(), "duplicate model key");
        assert!(serde_json::from_str::<BridgeConfig>(r#"{"colors": {"plan": [0, 0, 0, 256]}}"#).is_err());
        assert!(serde_json::from_str::<BridgeConfig>(r#"{"robot_model_color": [1, 2,"#).is_err(), "bad JSON");
    }

    #[test]
    fn partial_and_bad_config() {
        let d = std::env::temp_dir().join(format!("navbridge-cfg-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let p = d.join("c.json");
        std::fs::write(&p, r#"{"robot_id":"x","rates_hz":{"pose":1},"inputs":{"a":"laser_scan"}}"#).unwrap();
        let c = load_config(&p).unwrap();
        assert_eq!(c.robot_id, "x");
        assert_eq!(c.rates_hz.pose, 1.0);
        assert_eq!(c.rates_hz.cloud, 5.0);
        assert_eq!(c.inputs.get("a"), Some(&InputFormat::LaserScan));
        std::fs::write(&p, "{").unwrap();
        assert!(load_config(&p).is_err());
        assert!(load_config(&d.join("missing.json")).unwrap_err().contains("missing.json"));
    }
}
