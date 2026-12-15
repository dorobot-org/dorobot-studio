//! The latest navigation layers of a session, kept apart from the sink so the
//! panels can draw the map without the 3D viewer.

use dviz_protocol::{
    binary_formats, nav_entities, parse_grid2d, parse_points_xyz_f32, Arrows3DData, Grid2DHeader,
    LineStrips3DData, MvizMessage, NavStatus, Points3DData, Transform3DData,
};
use serde_json::Value;
use std::{collections::BTreeMap, sync::Arc, time::Instant};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NavLayer {
    Grid,
    Costmap,
    MapCloud,
    Pose,
    Footprint,
    Plan,
    Trail,
    Goal,
    Scan,
    Cloud,
    Status,
}

impl NavLayer {
    fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            nav_entities::MAP_GRID => Self::Grid,
            nav_entities::COSTMAP_GLOBAL => Self::Costmap,
            nav_entities::MAP_CLOUD => Self::MapCloud,
            nav_entities::ROBOT_POSE => Self::Pose,
            nav_entities::ROBOT_FOOTPRINT => Self::Footprint,
            nav_entities::NAV_PLAN => Self::Plan,
            nav_entities::NAV_TRAIL => Self::Trail,
            nav_entities::NAV_GOAL => Self::Goal,
            nav_entities::SENSORS_SCAN => Self::Scan,
            nav_entities::SENSORS_CLOUD => Self::Cloud,
            nav_entities::NAV_STATUS => Self::Status,
            _ => return None,
        })
    }

    fn name(self) -> &'static str {
        match self {
            Self::Grid => nav_entities::MAP_GRID,
            Self::Costmap => nav_entities::COSTMAP_GLOBAL,
            Self::MapCloud => nav_entities::MAP_CLOUD,
            Self::Pose => nav_entities::ROBOT_POSE,
            Self::Footprint => nav_entities::ROBOT_FOOTPRINT,
            Self::Plan => nav_entities::NAV_PLAN,
            Self::Trail => nav_entities::NAV_TRAIL,
            Self::Goal => nav_entities::NAV_GOAL,
            Self::Scan => nav_entities::SENSORS_SCAN,
            Self::Cloud => nav_entities::SENSORS_CLOUD,
            Self::Status => nav_entities::NAV_STATUS,
        }
    }

    /// The message type this layer carries.
    fn msg_type(self) -> &'static str {
        match self {
            Self::Grid | Self::Costmap => "grid2d",
            Self::MapCloud | Self::Scan | Self::Cloud => "points3d",
            Self::Pose => "transform3d",
            Self::Footprint | Self::Plan | Self::Trail => "linestrips3d",
            Self::Goal => "arrows3d",
            Self::Status => "status",
        }
    }
}

/// The layer `entity` is: exactly a navigation entity name, or one after
/// dropping the first segment (the robot id).
pub fn nav_layer(entity: &str) -> Option<NavLayer> {
    nav_layer_source(entity).map(|(_, layer)| layer)
}

pub(crate) fn nav_layer_source(entity: &str) -> Option<(Option<&str>, NavLayer)> {
    if let Some(layer) = NavLayer::from_name(entity) {
        return Some((None, layer));
    }
    let (robot, name) = entity.split_once('/')?;
    Some((Some(robot), NavLayer::from_name(name)?))
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pose2D {
    pub x: f64,
    pub y: f64,
    pub yaw: f64,
}

#[derive(Debug, Clone)]
pub struct GridLayer {
    pub header: Grid2DHeader,
    pub cells: Arc<Vec<u8>>,
    pub generation: u64,
}

#[derive(Debug, Clone, Default)]
pub struct NavScene {
    pub grid: Option<GridLayer>,
    pub costmap: Option<GridLayer>,
    pub pose: Option<Pose2D>,
    pub footprint: Vec<[f32; 2]>,
    pub plan: Vec<[f32; 2]>,
    pub trail: Vec<[f32; 2]>,
    pub goal: Option<([f32; 2], [f32; 2])>,
    pub scan: Vec<[f32; 2]>,
    pub map_cloud: Arc<[[f32; 3]]>,
    pub cloud: Arc<[[f32; 3]]>,
    pub scan_xyz: Arc<[[f32; 3]]>,
    pub status: Option<NavStatus>,
    pub status_at: Option<Instant>,
    pub colors: BTreeMap<&'static str, [u8; 4]>,
    pub updated: u64,
}

impl NavScene {
    /// Updates the scene when the message is valid, and returns whether the
    /// layer is visual. The router uses `try_apply` to drop invalid messages.
    pub fn apply(&mut self, layer: NavLayer, msg: &MvizMessage, binary: Option<&[u8]>) -> bool {
        self.try_apply(layer, msg, binary)
            .unwrap_or(layer != NavLayer::Status)
    }

    /// `apply` that reports an unusable message (wrong type, non-finite or
    /// wrongly sized data) as `Err`, with the scene unchanged. Work is
    /// linear in the payload, which the session already bounds.
    pub(crate) fn try_apply(
        &mut self,
        layer: NavLayer,
        msg: &MvizMessage,
        binary: Option<&[u8]>,
    ) -> Result<bool, ()> {
        if msg.msg_type != layer.msg_type() {
            return Err(());
        }
        match layer {
            NavLayer::MapCloud => self.map_cloud = points_xyz(msg, binary)?,
            NavLayer::Cloud => self.cloud = points_xyz(msg, binary)?,
            NavLayer::Grid | NavLayer::Costmap => self.set_grid(layer, &msg.data, binary)?,
            NavLayer::Pose => self.pose = Some(pose_of(&msg.data)?),
            NavLayer::Footprint => self.footprint = first_strip(&msg.data)?,
            NavLayer::Plan => self.plan = first_strip(&msg.data)?,
            NavLayer::Trail => self.trail = first_strip(&msg.data)?,
            NavLayer::Goal => self.goal = first_arrow(&msg.data)?,
            NavLayer::Scan => {
                let points = points_xyz(msg, binary)?;
                self.scan = points.iter().map(|&[x, y, _]| [x, y]).collect();
                self.scan_xyz = points;
            }
            NavLayer::Status => {
                let status: NavStatus = serde_json::from_value(msg.data.clone()).map_err(|_| ())?;
                self.status = Some(status);
                self.status_at = Some(Instant::now());
            }
        }
        self.copy_layer_color(layer, msg);
        self.updated += 1;
        Ok(layer != NavLayer::Status)
    }

    /// Copies the freshly validated layer into its source scene. Grid and
    /// point buffers are shared with the legacy aggregate scene.
    pub(crate) fn copy_layer_from(&mut self, layer: NavLayer, scene: &Self) {
        match layer {
            NavLayer::Grid => self.grid.clone_from(&scene.grid),
            NavLayer::Costmap => self.costmap.clone_from(&scene.costmap),
            NavLayer::MapCloud => self.map_cloud.clone_from(&scene.map_cloud),
            NavLayer::Cloud => self.cloud.clone_from(&scene.cloud),
            NavLayer::Pose => self.pose.clone_from(&scene.pose),
            NavLayer::Footprint => self.footprint.clone_from(&scene.footprint),
            NavLayer::Plan => self.plan.clone_from(&scene.plan),
            NavLayer::Trail => self.trail.clone_from(&scene.trail),
            NavLayer::Goal => self.goal = scene.goal,
            NavLayer::Scan => {
                self.scan.clone_from(&scene.scan);
                self.scan_xyz.clone_from(&scene.scan_xyz);
            }
            NavLayer::Status => {
                self.status.clone_from(&scene.status);
                self.status_at = scene.status_at;
            }
        }
        self.updated = scene.updated;
    }

    pub(crate) fn copy_layer_color(&mut self, layer: NavLayer, msg: &MvizMessage) {
        let color = msg
            .data
            .get("color")
            .and_then(|value| serde_json::from_value::<[u8; 4]>(value.clone()).ok());
        if let Some(color) = color {
            self.colors.insert(layer.name(), color);
        }
    }

    fn set_grid(&mut self, layer: NavLayer, data: &Value, binary: Option<&[u8]>) -> Result<(), ()> {
        let header: Grid2DHeader = serde_json::from_value(data.clone()).map_err(|_| ())?;
        if !header.origin.iter().all(|v| v.is_finite()) {
            return Err(());
        }
        let cells = parse_grid2d(&header, binary.ok_or(())?).ok_or(())?;
        let slot = if layer == NavLayer::Costmap {
            &mut self.costmap
        } else {
            &mut self.grid
        };
        let generation = slot.as_ref().map_or(0, |g| g.generation) + 1;
        *slot = Some(GridLayer {
            header,
            cells: Arc::new(cells.to_vec()),
            generation,
        });
        Ok(())
    }
}

fn finite(values: &[f32]) -> Result<(), ()> {
    values.iter().all(|v| v.is_finite()).then_some(()).ok_or(())
}

/// Position and yaw from a `transform3d`; a missing part counts as identity.
fn pose_of(data: &Value) -> Result<Pose2D, ()> {
    let t: Transform3DData = serde_json::from_value(data.clone()).map_err(|_| ())?;
    let [x, y, z] = t.translation.unwrap_or([0.0; 3]);
    finite(&[x, y, z])?;
    let yaw = if let Some(q) = t.rotation {
        finite(&q)?;
        let [qx, qy, qz, qw] = q.map(f64::from);
        (2.0 * (qw * qz + qx * qy)).atan2(1.0 - 2.0 * (qy * qy + qz * qz))
    } else if let Some(m) = t.rotation_matrix {
        finite(&m.concat())?;
        f64::from(m[1][0]).atan2(f64::from(m[0][0]))
    } else {
        0.0
    };
    Ok(Pose2D {
        x: f64::from(x),
        y: f64::from(y),
        yaw,
    })
}

/// The x, y of the first strip of a `linestrips3d` (empty if it has none).
fn first_strip(data: &Value) -> Result<Vec<[f32; 2]>, ()> {
    let lines: LineStrips3DData = serde_json::from_value(data.clone()).map_err(|_| ())?;
    let Some(strip) = lines.strips.first() else {
        return Ok(Vec::new());
    };
    strip
        .iter()
        .map(|p| finite(p).map(|()| [p[0], p[1]]))
        .collect()
}

/// Origin and vector (x, y) of the first arrow of an `arrows3d`.
fn first_arrow(data: &Value) -> Result<Option<([f32; 2], [f32; 2])>, ()> {
    let arrows: Arrows3DData = serde_json::from_value(data.clone()).map_err(|_| ())?;
    let Some(origin) = arrows.origins.first() else {
        return Ok(None);
    };
    let vector = arrows.vectors.first().ok_or(())?;
    finite(origin)?;
    finite(vector)?;
    Ok(Some(([origin[0], origin[1]], [vector[0], vector[1]])))
}

/// Points from binary `xyz_f32` or inline JSON `positions`.
fn points_xyz(msg: &MvizMessage, binary: Option<&[u8]>) -> Result<Arc<[[f32; 3]]>, ()> {
    let points = if let Some(bytes) = binary {
        let count = msg.count.ok_or(())?;
        if msg.format.as_deref() != Some(binary_formats::POINTS_XYZ_F32)
            || usize::try_from(count).ok().and_then(|n| n.checked_mul(12)) != Some(bytes.len())
        {
            return Err(());
        }
        parse_points_xyz_f32(bytes, count).ok_or(())?
    } else if msg.format.is_none() {
        let data: Points3DData = serde_json::from_value(msg.data.clone()).map_err(|_| ())?;
        data.positions.ok_or(())?
    } else {
        return Err(());
    };
    if points
        .iter()
        .flatten()
        .any(|coordinate| !coordinate.is_finite())
    {
        return Err(());
    }
    Ok(points.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::route::{accept, SessionState};
    use dviz_protocol::{binary_formats, serialize_message};
    use serde_json::{json, Value};

    fn msg(msg_type: &str, data: Value) -> MvizMessage {
        MvizMessage {
            msg_type: msg_type.to_string(),
            timestamp: Some(1.0),
            data,
            format: None,
            count: None,
        }
    }

    fn wire(msg_type: &str, data: Value, binary: Option<&[u8]>) -> Vec<u8> {
        let mut m = msg(msg_type, data);
        if let Some(b) = binary {
            m.format = Some(binary_formats::POINTS_XYZ_F32.to_string());
            m.count = Some((b.len() / 12) as u32);
        }
        serialize_message(&m, binary)
    }

    fn grid_header(width: u32, height: u32, origin: [f64; 3]) -> Value {
        json!({"width": width, "height": height, "resolution": 0.05,
               "origin": origin, "kind": "occupancy"})
    }

    #[test]
    fn nav_layer_matches_with_or_without_robot_id() {
        assert_eq!(nav_layer("tracer/nav/plan"), Some(NavLayer::Plan));
        assert_eq!(nav_layer("nav/plan"), Some(NavLayer::Plan));
        assert_eq!(nav_layer("a/b/nav/plan"), None);
        assert_eq!(nav_layer("tracer/map/grid"), Some(NavLayer::Grid));
        assert_eq!(nav_layer("plan"), None);
        assert_eq!(nav_layer("world/lidar"), None);
        for (name, layer) in [
            ("map/cloud", NavLayer::MapCloud),
            ("robot/pose", NavLayer::Pose),
            ("robot/footprint", NavLayer::Footprint),
            ("nav/trail", NavLayer::Trail),
            ("nav/goal", NavLayer::Goal),
            ("sensors/scan", NavLayer::Scan),
            ("sensors/cloud", NavLayer::Cloud),
            ("nav/status", NavLayer::Status),
        ] {
            assert_eq!(nav_layer(name), Some(layer), "{name}");
        }
    }

    #[test]
    fn costmap_layer_parsed() {
        let mut scene = NavScene::default();
        assert_eq!(nav_layer("tracer/costmap/global"), Some(NavLayer::Costmap));
        let header = json!({"width": 3, "height": 2, "resolution": 0.05,
                            "origin": [0.0, 0.0, 0.0], "kind": "costmap"});
        let cells = [0u8, 1, 252, 253, 254, 255];
        assert!(scene.apply(NavLayer::Costmap, &msg("grid2d", header), Some(&cells)));
        let costmap = scene.costmap.as_ref().unwrap();
        assert_eq!(costmap.generation, 1);
        assert_eq!(costmap.cells.len(), 6);
        assert!(scene.grid.is_none());
    }

    #[test]
    fn pose_yaw_from_quaternion() {
        let mut scene = NavScene::default();
        let data =
            json!({"translation": [1.0, 2.0, 0.0], "rotation": [0.0, 0.0, 0.7071068, 0.7071068]});
        assert!(scene.apply(NavLayer::Pose, &msg("transform3d", data), None));
        let pose = scene.pose.clone().unwrap();
        assert!(
            (pose.yaw - std::f64::consts::FRAC_PI_2).abs() < 1e-6,
            "{pose:?}"
        );
        assert_eq!((pose.x, pose.y), (1.0, 2.0));
        assert_eq!(scene.updated, 1);
    }

    #[test]
    fn grid_updates_generation() {
        let mut scene = NavScene::default();
        let cells = vec![255u8; 6];
        let first = msg("grid2d", grid_header(3, 2, [0.0; 3]));
        assert!(scene.apply(NavLayer::Grid, &first, Some(&cells)));
        let grid = scene.grid.as_ref().unwrap();
        assert_eq!((grid.generation, grid.cells.len()), (1, 6));
        let second = msg("grid2d", grid_header(2, 2, [1.0, 1.0, 0.0]));
        assert!(scene.apply(NavLayer::Grid, &second, Some(&[0u8; 4])));
        let grid = scene.grid.as_ref().unwrap();
        assert_eq!((grid.generation, grid.cells.len()), (2, 4));
        assert_eq!(grid.header.width, 2);
    }

    #[test]
    fn status_not_forwarded() {
        let mut scene = NavScene::default();
        let status = json!({"loc_ok": true, "loc_reason": "", "armed": false, "estop": false,
                            "gate_reason": ""});
        assert!(!scene.apply(NavLayer::Status, &msg("status", status), None));
        assert!(scene.status.as_ref().unwrap().loc_ok);
        assert!(scene.status_at.is_some());
        let plan = json!({"strips": [[[0.0, 0.0, 0.0], [1.0, 2.0, 0.5]], [[9.0, 9.0, 9.0]]],
                          "color": [0, 255, 0, 255]});
        assert!(scene.apply(NavLayer::Plan, &msg("linestrips3d", plan), None));
        assert_eq!(scene.plan, vec![[0.0, 0.0], [1.0, 2.0]]);
        assert_eq!(scene.colors["nav/plan"], [0, 255, 0, 255]);
    }

    #[test]
    fn goal_and_scan_values() {
        let mut scene = NavScene::default();
        let goal = json!({"origins": [[1.0, 2.0, 0.0], [5.0, 5.0, 0.0]],
                          "vectors": [[0.5, 0.0, 0.0], [1.0, 1.0, 1.0]]});
        assert!(scene.apply(NavLayer::Goal, &msg("arrows3d", goal), None));
        assert_eq!(scene.goal, Some(([1.0, 2.0], [0.5, 0.0])));
        let xyz: Vec<u8> = [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let mut scan = msg("points3d", Value::Null);
        scan.count = Some(2);
        scan.format = Some(binary_formats::POINTS_XYZ_F32.to_string());
        assert!(scene.apply(NavLayer::Scan, &scan, Some(&xyz)));
        assert_eq!(scene.scan, vec![[1.0, 2.0], [4.0, 5.0]]);
        assert_eq!(&*scene.scan_xyz, &[[1.0, 2.0, 3.0], [4.0, 5.0, 6.0]]);
        let json_scan = msg("points3d", json!({"positions": [[7.0, 8.0, 9.0]]}));
        assert!(scene.apply(NavLayer::Scan, &json_scan, None));
        assert_eq!(scene.scan, vec![[7.0, 8.0]]);
    }

    #[test]
    fn clouds_keep_height_and_share_buffers_with_snapshots() {
        let mut state = SessionState::default();
        let xyz: Vec<u8> = [2.0f32, 4.0, -7.0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let map = wire("points3d", json!({"color": [1, 2, 3, 255]}), Some(&xyz));
        let cloud = wire("points3d", json!({"positions": [[1.0, 3.0, 12.0]]}), None);
        assert!(accept(
            &mut state,
            "dviz",
            "dviz/tracer/map/cloud",
            &map,
            Some(Instant::now())
        )
        .is_none());
        assert!(accept(
            &mut state,
            "dviz",
            "dviz/tracer/sensors/cloud",
            &cloud,
            Some(Instant::now())
        )
        .is_some());

        let scene = state.nav.clone();
        assert_eq!(&*scene.map_cloud, &[[2.0, 4.0, -7.0]]);
        assert_eq!(&*scene.cloud, &[[1.0, 3.0, 12.0]]);
        assert!(Arc::ptr_eq(&scene.cloud, &state.nav.cloud));
        assert!(Arc::ptr_eq(&scene.map_cloud, &state.nav.map_cloud));
    }

    #[test]
    fn malformed_cloud_keeps_the_last_valid_buffer_and_color() {
        for (topic, cloud) in [
            ("dviz/tracer/map/cloud", NavLayer::MapCloud),
            ("dviz/tracer/sensors/cloud", NavLayer::Cloud),
        ] {
            let mut state = SessionState::default();
            let first = wire(
                "points3d",
                json!({"positions": [[1.0, 3.0, 12.0]], "color": [1, 2, 3, 255]}),
                None,
            );
            accept(&mut state, "dviz", topic, &first, Some(Instant::now()));
            let before = state.nav.clone();
            assert_eq!(before.updated, 1);
            let nan: Vec<_> = [1.0f32, 2.0, f32::NAN]
                .into_iter()
                .flat_map(f32::to_le_bytes)
                .collect();
            let long = [0; 13];
            let short = [0; 11];
            for (payload, count) in [(&nan[..], 1), (&long[..], 1), (&short[..], 1), (&[][..], 0)] {
                let mut header = msg("points3d", json!({"color": [10, 20, 30, 255]}));
                header.count = Some(count);
                header.format = Some(binary_formats::POINTS_XYZ_F32.to_string());
                let invalid = serialize_message(&header, Some(payload));
                assert!(
                    accept(&mut state, "dviz", topic, &invalid, Some(Instant::now())).is_none()
                );
                assert!(Arc::ptr_eq(&state.nav.map_cloud, &before.map_cloud));
                assert!(Arc::ptr_eq(&state.nav.cloud, &before.cloud));
                assert_eq!(state.nav.colors[cloud.name()], [1, 2, 3, 255]);
                assert_eq!(state.nav.updated, before.updated);
            }
            assert_eq!(state.malformed, 4);
        }
    }

    #[test]
    fn bad_points_are_malformed() {
        let mut state = SessionState::default();
        let good = wire("points3d", json!({"positions": [[1.0, 2.0, 0.0]]}), None);
        assert!(accept(
            &mut state,
            "dviz",
            "dviz/tracer/sensors/scan",
            &good,
            Some(Instant::now())
        )
        .is_some());
        assert_eq!(state.nav.scan, vec![[1.0, 2.0]]);
        let updated = state.nav.updated;

        // JSON cannot carry NaN, so use the binary form.
        let nan: Vec<u8> = [f32::NAN, 0.0, 0.0]
            .iter()
            .flat_map(|v| v.to_le_bytes())
            .collect();
        let bad = wire("points3d", Value::Null, Some(&nan));
        assert!(accept(
            &mut state,
            "dviz",
            "dviz/tracer/sensors/scan",
            &bad,
            Some(Instant::now())
        )
        .is_none());
        assert_eq!(state.malformed, 1);
        assert_eq!(state.nav.scan, vec![[1.0, 2.0]]);
        assert_eq!(state.nav.updated, updated);

        // A wrong length is malformed too.
        let mut short = msg("points3d", Value::Null);
        short.count = Some(5);
        let bytes = serialize_message(&short, Some(&nan));
        assert!(accept(
            &mut state,
            "dviz",
            "dviz/tracer/sensors/scan",
            &bytes,
            Some(Instant::now())
        )
        .is_none());
        assert_eq!(state.malformed, 2);
        assert_eq!(state.nav.scan, vec![[1.0, 2.0]]);
    }

    #[test]
    fn non_finite_grid_origin_is_malformed() {
        let mut state = SessionState::default();
        let cells = [0u8; 4];
        let ok = wire("grid2d", grid_header(2, 2, [0.0; 3]), Some(&cells));
        assert!(accept(
            &mut state,
            "dviz",
            "dviz/map/grid",
            &ok,
            Some(Instant::now())
        )
        .is_some());
        // 1e39 overflows f32 to infinity when parsed.
        let text = r#"{"type":"grid2d","data":{"width":2,"height":2,"resolution":0.05,"origin":[1e39,0,0],"kind":"occupancy"}}"#;
        let mut bad = text.as_bytes().to_vec();
        bad.push(b'\n');
        bad.extend_from_slice(&cells);
        let before = state.nav.updated;
        let result = accept(
            &mut state,
            "dviz",
            "dviz/map/grid",
            &bad,
            Some(Instant::now()),
        );
        let grid = state.nav.grid.as_ref().unwrap();
        assert_eq!(grid.generation, 1, "the scene must not change");
        assert_eq!(state.nav.updated, before);
        assert_eq!(state.malformed, 1, "{:?}", result.is_some());
        assert!(result.is_none());
        // Without serde_json's `float_roundtrip` the overflow parses as
        // infinity and the origin check refuses it; with it (the workspace
        // enables it through dorobot-studio-core) the parse itself fails.
        // Either way the frame is malformed, as asserted above.
        let header = serde_json::from_str::<Grid2DHeader>(
            &text[text.find("\"data\":").unwrap() + 7..text.len() - 1],
        );
        assert!(header.map_or(true, |h| h.origin[0].is_infinite()));
    }
}
