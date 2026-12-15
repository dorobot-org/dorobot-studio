//! Background runner for F-06.1 custom imported URDF Nexus physics & 3D sync verification.
use dorobot_studio_core::{api::robotics::RobotAsset, runtime};
use dorobot_studio_plugin::SignalToUI;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        mpsc::{self, Receiver},
        Arc,
    },
    thread::JoinHandle,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug)]
pub struct SyncFrame {
    pub time_s: f64,
    pub base_pos: [f32; 3],
    pub base_quat_xyzw: [f32; 4],
    pub joints: BTreeMap<String, f32>,
    pub ee_pos: [f32; 3],
    pub imu_wz: f32,
    pub lidar_min_m: Option<f32>,
}

#[derive(Clone, Debug)]
pub struct SimOutcome {
    pub asset_key: String,
    pub robot_name: String,
    pub sim_class: String,
    pub base_mode: String,
    pub engine: String,
    pub planner_backend: String,
    pub sim_seconds: f64,
    pub steps: u64,
    pub joint_count: usize,
    pub tracking_rmse_final_rad: f64,
    pub max_joint_excursion_rad: f64,
    pub base_xy_displacement_m: f64,
    pub ee_max_displacement_m: f64,
    pub lidar_enabled: bool,
    pub report_path: String,
    pub profile_path: String,
    pub passed: bool,
    pub frames: Vec<SyncFrame>,
}

#[derive(Default)]
pub struct SimRunner {
    generation: u64,
    active: Option<(Receiver<(u64, Result<SimOutcome, String>)>, JoinHandle<()>)>,
}

impl SimRunner {
    pub fn is_running(&self) -> bool {
        self.active.is_some()
    }

    pub fn start(&mut self, data_root: PathBuf, asset: Arc<RobotAsset>) -> Result<(), String> {
        if self.active.is_some() {
            return Err("A custom robot physics simulation is already running / 物理仿真验证正在运行中".into());
        }
        self.generation += 1;
        let gen = self.generation;
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let res = run_sim_subprocess(&data_root, &asset);
            let _ = tx.send((gen, res));
            SignalToUI::set_ui_signal();
        });
        self.active = Some((rx, thread));
        Ok(())
    }

    pub fn take_ready(&mut self) -> Option<Result<SimOutcome, String>> {
        let result = self.active.as_ref()?.0.try_recv();
        match result {
            Ok((gen, outcome)) => {
                if let Some((_, thread)) = self.active.take() {
                    let _ = thread.join();
                }
                if gen == self.generation {
                    Some(outcome)
                } else {
                    None
                }
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                self.active = None;
                Some(Err("Simulation worker disconnected / 仿真工作线程异常断开".into()))
            }
            Err(mpsc::TryRecvError::Empty) => None,
        }
    }
}

fn find_studio_python(project_root: &Path) -> PathBuf {
    #[cfg(windows)]
    let venv_py = project_root.join(".venv-robotics").join("Scripts").join("python.exe");
    #[cfg(not(windows))]
    let venv_py = project_root.join(".venv-robotics").join("bin").join("python");
    if venv_py.is_file() {
        return venv_py;
    }
    PathBuf::from(if cfg!(windows) { "python" } else { "python3" })
}

fn strip_win_prefix(p: &Path) -> String {
    let s = p.to_string_lossy();
    s.strip_prefix(r"\\?\").unwrap_or(&s).to_string()
}

fn vec3_f32(v: &Value) -> [f32; 3] {
    let arr = v.as_array();
    let get = |i: usize| {
        arr.and_then(|a| a.get(i))
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as f32
    };
    [get(0), get(1), get(2)]
}

fn quat_f32(v: &Value) -> [f32; 4] {
    let arr = v.as_array();
    let get = |i: usize, def: f64| {
        arr.and_then(|a| a.get(i))
            .and_then(Value::as_f64)
            .unwrap_or(def) as f32
    };
    [get(0, 0.0), get(1, 0.0), get(2, 0.0), get(3, 1.0)]
}

pub fn parse_outcome(asset_key: String, report_val: &Value, trace_val: &Value) -> Result<SimOutcome, String> {
    let metrics = &report_val["metrics"];
    let artifacts = &report_val["artifacts"];
    let mut frames = Vec::new();
    if let Some(raw_frames) = trace_val["frames"].as_array() {
        for f in raw_frames {
            let mut joints = BTreeMap::new();
            if let Some(obj) = f["joints"].as_object() {
                for (k, v) in obj {
                    if let Some(val) = v.as_f64() {
                        joints.insert(k.clone(), val as f32);
                    }
                }
            }
            frames.push(SyncFrame {
                time_s: f["time_s"].as_f64().unwrap_or(0.0),
                base_pos: vec3_f32(&f["base_pos"]),
                base_quat_xyzw: quat_f32(&f["base_quat_xyzw"]),
                joints,
                ee_pos: vec3_f32(&f["ee_pos"]),
                imu_wz: f["imu_wz"].as_f64().unwrap_or(0.0) as f32,
                lidar_min_m: f["lidar_min_m"].as_f64().map(|v| v as f32),
            });
        }
    }
    if frames.is_empty() {
        return Err("Viewport trace contains zero frames / 仿真轨迹为空".into());
    }
    Ok(SimOutcome {
        asset_key,
        robot_name: report_val["robot_name"].as_str().unwrap_or("robot").into(),
        sim_class: report_val["sim_class"].as_str().unwrap_or("robotic_arm").into(),
        base_mode: report_val["base_mode"].as_str().unwrap_or("fixed").into(),
        engine: report_val["engine"].as_str().unwrap_or("nexus").into(),
        planner_backend: report_val["planner_backend"].as_str().unwrap_or("planner").into(),
        sim_seconds: report_val["sim_seconds"].as_f64().unwrap_or(0.0),
        steps: report_val["steps"].as_u64().unwrap_or(0),
        joint_count: report_val["joint_count"].as_u64().unwrap_or(0) as usize,
        tracking_rmse_final_rad: metrics["tracking_rmse_final_rad"].as_f64().unwrap_or(0.0),
        max_joint_excursion_rad: metrics["max_joint_excursion_rad"].as_f64().unwrap_or(0.0),
        base_xy_displacement_m: metrics["base_xy_displacement_m"].as_f64().unwrap_or(0.0),
        ee_max_displacement_m: metrics["ee_max_displacement_m"].as_f64().unwrap_or(0.0),
        lidar_enabled: report_val["sensors_verified"]["lidar_2d"]["enabled"]
            .as_bool()
            .unwrap_or(false),
        report_path: artifacts["sim_report"].as_str().unwrap_or("").into(),
        profile_path: artifacts["robot_profile"].as_str().unwrap_or("").into(),
        passed: report_val["passed"].as_bool().unwrap_or(false),
        frames,
    })
}

fn run_sim_subprocess(data_root: &Path, asset: &RobotAsset) -> Result<SimOutcome, String> {
    let project_root = runtime::root();
    let script = project_root.join("tools").join("g1_workbench").join("custom_robot_sim.py");
    if !script.is_file() {
        return Err(format!("Missing F-06.1 simulator script: {}", script.display()));
    }
    let asset_root = data_root.join(&asset.archive);
    let urdf_path = asset_root.join(&asset.urdf);
    if !urdf_path.is_file() {
        return Err(format!("Archived URDF missing: {}", urdf_path.display()));
    }
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let slug: String = asset
        .robot_name
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
        .collect();
    let out_dir = data_root
        .join("robot-simulations")
        .join(format!("{slug}-{stamp}"));
    fs::create_dir_all(&out_dir).map_err(|e| e.to_string())?;

    let py = find_studio_python(&project_root);
    let output = Command::new(&py)
        .current_dir(&project_root)
        .arg(&script)
        .arg(strip_win_prefix(&urdf_path))
        .arg("--package-root")
        .arg(strip_win_prefix(&asset_root))
        .arg("--category")
        .arg(&asset.category)
        .arg("--out-dir")
        .arg(strip_win_prefix(&out_dir))
        .arg("--duration")
        .arg("1.6")
        .output()
        .map_err(|e| format!("Failed to spawn Nexus URDF simulator: {e}"))?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let tail = stderr.chars().rev().take(400).collect::<String>().chars().rev().collect::<String>();
        return Err(format!("F-06.1 Nexus sim failed (rc={:?}): {tail}", output.status.code()));
    }

    let report_val: Value = serde_json::from_slice(
        &fs::read(out_dir.join("sim_report.json")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    let trace_val: Value = serde_json::from_slice(
        &fs::read(out_dir.join("viewport_trace.json")).map_err(|e| e.to_string())?,
    )
    .map_err(|e| e.to_string())?;
    parse_outcome(asset.meta.reference.key(), &report_val, &trace_val)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parse_outcome_handles_robotic_arm_and_mobile_chassis() {
        let arm_report = json!({
            "robot_name": "so101_new_calib",
            "sim_class": "robotic_arm",
            "base_mode": "fixed",
            "engine": "nexus-webgpu",
            "planner_backend": "ArmTrajectoryPlanner(quintic_min_jerk)",
            "sim_seconds": 1.6,
            "steps": 400,
            "joint_count": 6,
            "passed": true,
            "metrics": {
                "tracking_rmse_final_rad": 0.127,
                "max_joint_excursion_rad": 1.178,
                "base_xy_displacement_m": 0.0,
                "ee_max_displacement_m": 0.167
            },
            "sensors_verified": {
                "lidar_2d": { "enabled": false }
            },
            "artifacts": {
                "sim_report": "sim_report.json",
                "robot_profile": "robot_profile.json"
            }
        });
        let arm_trace = json!({
            "frames": [{
                "time_s": 0.04,
                "base_pos": [0.0, 0.0, 0.0],
                "base_quat_xyzw": [0.0, 0.0, 0.0, 1.0],
                "joints": { "shoulder_pan": 0.25, "elbow_flex": -0.4 },
                "ee_pos": [0.18, 0.02, 0.24],
                "imu_wz": 0.05,
                "lidar_min_m": null
            }]
        });
        let arm = parse_outcome("robot.so101@1".into(), &arm_report, &arm_trace).unwrap();
        assert!(arm.passed);
        assert_eq!(arm.sim_class, "robotic_arm");
        assert_eq!(arm.base_mode, "fixed");
        assert!(!arm.lidar_enabled);
        assert_eq!(arm.frames.len(), 1);
        assert!((arm.frames[0].joints["shoulder_pan"] - 0.25).abs() < 1e-6);
        assert_eq!(arm.frames[0].lidar_min_m, None);

        let mobile_report = json!({
            "robot_name": "adora_nano",
            "sim_class": "mobile_chassis",
            "base_mode": "floating",
            "engine": "nexus-webgpu",
            "planner_backend": "ChassisNavigationPlanner(cmd_vel->wheel_ik)",
            "sim_seconds": 1.6,
            "steps": 400,
            "joint_count": 17,
            "passed": true,
            "metrics": {
                "tracking_rmse_final_rad": 0.054,
                "max_joint_excursion_rad": 2.41,
                "base_xy_displacement_m": 0.2515,
                "ee_max_displacement_m": 0.282
            },
            "sensors_verified": {
                "lidar_2d": { "enabled": true }
            },
            "artifacts": {
                "sim_report": "sim_report.json",
                "robot_profile": "robot_profile.json"
            }
        });
        let mobile_trace = json!({
            "frames": [{
                "time_s": 1.6,
                "base_pos": [0.25, 0.02, 0.01],
                "base_quat_xyzw": [0.0, 0.0, 0.1, 0.995],
                "joints": { "wheel_1": 3.14, "left_arm_j1": 0.3 },
                "ee_pos": [0.45, 0.2, 0.92],
                "imu_wz": 0.18,
                "lidar_min_m": 1.85
            }]
        });
        let mobile = parse_outcome("robot.nano@1".into(), &mobile_report, &mobile_trace).unwrap();
        assert!(mobile.passed);
        assert_eq!(mobile.sim_class, "mobile_chassis");
        assert_eq!(mobile.base_mode, "floating");
        assert!(mobile.lidar_enabled);
        assert!((mobile.base_xy_displacement_m - 0.2515).abs() < 1e-6);
        assert_eq!(mobile.frames[0].lidar_min_m, Some(1.85));
    }

    #[test]
    fn parse_outcome_rejects_empty_trace() {
        let report = json!({ "robot_name": "empty", "passed": true });
        let trace = json!({ "frames": [] });
        assert!(parse_outcome("robot.empty@1".into(), &report, &trace).is_err());
    }
}
