#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_navigation_uses_map_variant_and_explicit_localizer() {
        let command = Command::StartNavigation {
            map: "warehouse A".to_owned(),
            variant: "smac_mppi".to_owned(),
            localizer: Localizer::GroundTruth,
        };
        assert_eq!(
            command.request(),
            (
                "/api/navigation/start",
                vec![
                    ("name", "warehouse A".to_owned()),
                    ("variant", "smac_mppi".to_owned()),
                    ("localizer", "gt".to_owned())
                ]
            )
        );
    }

    #[test]
    fn commands_use_navigation_routes_and_goal_always_supplies_heading() {
        assert_eq!(
            Command::StopSimulation.request(),
            ("/api/navigation/sim/stop", vec![])
        );
        assert_eq!(
            Command::Cancel.request(),
            ("/api/navigation/cancel", vec![])
        );
        let goal = Command::Goal {
            x: -2.5,
            y: 3.0,
            yaw: 0.0,
        };
        assert_eq!(
            goal.request(),
            (
                "/api/navigation/goal",
                vec![
                    ("x", "-2.5".to_owned()),
                    ("y", "3".to_owned()),
                    ("yaw", "0".to_owned())
                ]
            )
        );
    }

    #[test]
    fn navigation_picking_requires_fresh_map_transforms_and_ready_nav2() {
        let mut status: Status = serde_json::from_value(serde_json::json!({
            "state": "running", "map": "office", "tf_ok": true, "ready": false, "localizer": "amcl",
        }))
        .unwrap();
        assert!(status.can_pose());
        assert!(!status.can_goal());
        status.ready = true;
        status.localizer = Some("gt".to_owned());
        assert!(!status.can_pose());
        assert!(status.can_goal());
        status.tf_ok = false;
        assert!(!status.can_goal());
    }

    #[test]
    fn restart_waits_for_a_stopped_sim_before_sending_a_new_start() {
        use std::{
            io::{BufRead, BufReader, Write},
            net::TcpListener,
        };
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let api = Api::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = std::thread::spawn(move || {
            for (expected, response) in [
                (
                    "POST /api/navigation/sim/stop HTTP/1.1",
                    r#"{"state":"stopping"}"#,
                ),
                (
                    "GET /api/navigation/status HTTP/1.1",
                    r#"{"state":"idle","sim_running":false,"sim":{"state":"exited","job":"idle"}}"#,
                ),
                ("POST /api/navigation/sim/start?name=office HTTP/1.1", "{}"),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line.trim(), expected);
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                }
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{response}",
                    response.len()
                )
                .unwrap();
            }
        });
        Command::RestartSimulation("office".into())
            .send(&api)
            .unwrap();
        server.join().unwrap();
    }
}
use serde::Deserialize;
use serde_json::Value;
use std::time::{Duration, Instant};

use crate::nav_service::Api;

use super::assets::SavedGrid;
use super::waypoints::{self, Mission, Waypoint};

#[derive(Clone, Debug, Deserialize, PartialEq)]
pub(super) struct SavedMap {
    pub name: String,
    pub preset: Option<String>,
    #[serde(default)]
    pub has_cloud: bool,
    pub grid: Option<SavedGrid>,
}

#[derive(Default, Deserialize)]
pub(super) struct Variants {
    pub variants: Vec<String>,
    pub default: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Status {
    pub state: String,
    pub map: Option<String>,
    pub sim_running: bool,
    pub sim_preset: Option<String>,
    pub sim: Simulation,
    pub exit_code: Option<i32>,
    pub pose: Option<Pose>,
    pub scan: Vec<[f32; 3]>,
    pub global_path: Vec<[f32; 3]>,
    pub local_path: Vec<[f32; 3]>,
    pub tf_ok: bool,
    pub age: Option<f64>,
    pub ready: bool,
    pub error: Option<String>,
    pub goal: Option<Goal>,
    pub mission: Option<Mission>,
    pub speed: Option<Speed>,
    pub costmaps: Costmaps,
    pub variant: Option<String>,
    pub localizer: Option<String>,
}

impl Status {
    pub fn running(&self) -> bool {
        self.state == "running"
    }

    pub fn active(&self) -> bool {
        matches!(self.state.as_str(), "starting" | "running" | "stopping")
    }

    pub fn can_pose(&self) -> bool {
        self.running() && self.tf_ok && self.localizer.as_deref() != Some("gt")
    }

    pub fn can_goal(&self) -> bool {
        self.running() && self.tf_ok && self.ready
    }

    pub fn mission_running(&self) -> bool {
        self.mission.as_ref().is_some_and(Mission::running)
    }

    pub fn scene_mismatch(&self, map: &SavedMap) -> bool {
        self.sim_running
            && matches!((&map.preset, &self.sim_preset), (Some(map), Some(sim)) if map != sim)
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Simulation {
    pub state: String,
    pub origin: Option<String>,
    pub job: String,
    pub error: Option<String>,
}

impl Simulation {
    pub fn switching(&self) -> bool {
        matches!(self.job.as_str(), "stopping" | "restarting")
            || matches!(self.state.as_str(), "starting" | "stopping")
    }
}

#[derive(Deserialize)]
pub(super) struct Pose {
    pub x: f64,
    pub y: f64,
    pub z: f64,
    pub yaw: f64,
}

#[derive(Deserialize)]
pub(super) struct Goal {
    pub x: f64,
    pub y: f64,
    pub yaw: f64,
    pub state: String,
}

impl Goal {
    pub fn cancelable(&self) -> bool {
        matches!(self.state.as_str(), "pending" | "active")
    }
}

#[derive(Clone, Deserialize)]
pub(super) struct Speed {
    pub scale: f64,
    pub max_v: Option<f64>,
    pub range: [f64; 2],
    pub applied: bool,
    pub error: Option<String>,
}

impl Speed {
    pub fn available(&self) -> bool {
        let [min, max] = self.range;
        self.max_v.is_some() && min.is_finite() && max.is_finite() && min < max
    }
}

#[derive(Default, Deserialize)]
pub(super) struct Costmaps {
    pub global: Option<u64>,
    pub local: Option<u64>,
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(super) enum Localizer {
    #[default]
    Amcl,
    GroundTruth,
}

impl Localizer {
    fn api_value(self) -> &'static str {
        match self {
            Self::Amcl => "amcl",
            Self::GroundTruth => "gt",
        }
    }
}

pub(super) enum Command {
    StartSimulation(String),
    StopSimulation,
    RestartSimulation(String),
    StartNavigation {
        map: String,
        variant: String,
        localizer: Localizer,
    },
    StopNavigation,
    InitialPose {
        x: f64,
        y: f64,
        yaw: f64,
    },
    Goal {
        x: f64,
        y: f64,
        yaw: f64,
    },
    Mission(Vec<Waypoint>),
    Cancel,
    Speed(f64),
}

impl Command {
    fn request(self) -> (&'static str, Vec<(&'static str, String)>) {
        let pose = |x: f64, y: f64, yaw: f64| {
            vec![
                ("x", x.to_string()),
                ("y", y.to_string()),
                ("yaw", yaw.to_string()),
            ]
        };
        match self {
            Self::StartSimulation(map) | Self::RestartSimulation(map) => {
                ("/api/navigation/sim/start", vec![("name", map)])
            }
            Self::StopSimulation => ("/api/navigation/sim/stop", vec![]),
            Self::StartNavigation {
                map,
                variant,
                localizer,
            } => {
                let mut query = vec![
                    ("name", map),
                    ("localizer", localizer.api_value().to_owned()),
                ];
                if !variant.is_empty() {
                    query.insert(1, ("variant", variant));
                }
                ("/api/navigation/start", query)
            }
            Self::StopNavigation => ("/api/navigation/stop", vec![]),
            Self::InitialPose { x, y, yaw } => ("/api/navigation/initial_pose", pose(x, y, yaw)),
            Self::Goal { x, y, yaw } => ("/api/navigation/goal", pose(x, y, yaw)),
            Self::Mission(_) => ("/api/navigation/mission", vec![]),
            Self::Cancel => ("/api/navigation/cancel", vec![]),
            Self::Speed(scale) => ("/api/navigation/speed", vec![("scale", scale.to_string())]),
        }
    }

    pub fn send(self, api: &Api) -> Result<(), String> {
        if let Self::Mission(goals) = self {
            return waypoints::run(api, &goals);
        }
        if matches!(&self, Self::RestartSimulation(_)) {
            api.post::<Value>("/api/navigation/sim/stop", &[], None)?;
            // A server-side restart keeps going after the HTTP reply. Stage the
            // start on Studio's control gate so E-STOP can invalidate it.
            let deadline = Instant::now() + Duration::from_secs(90);
            loop {
                if api.stopped() {
                    return Err("Simulation restart was interrupted.".into());
                }
                let status: Status = api.get("/api/navigation/status")?;
                if let Some(error) = status.sim.error {
                    return Err(error);
                }
                if !status.sim_running && !status.sim.switching() && !status.active() {
                    break;
                }
                if Instant::now() >= deadline {
                    return Err("Nav did not finish stopping simulation.".into());
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
        let (path, values) = self.request();
        let query: Vec<_> = values
            .iter()
            .map(|(key, value)| (*key, value.as_str()))
            .collect();
        let _: Value = api.post(path, &query, None)?;
        Ok(())
    }
}
