use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use dorobot_plugin_dviz::{DvizMap2DWidgetRefExt, DvizPlugin, SessionSnapshot};
use serde_json::{json, Value};

use super::*;
use crate::{autonav::Api, maps_page::MapsPage};

const GRID_PNG: &[u8] = &[
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 2, 8, 0, 0,
    0, 0, 87, 221, 82, 248, 0, 0, 0, 14, 73, 68, 65, 84, 120, 156, 99, 96, 56, 203, 240, 239, 63,
    0, 6, 53, 2, 203, 80, 131, 149, 204, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96, 130,
];

#[derive(Default)]
struct FixtureData {
    trashed: bool,
    imported: bool,
    evaluated: bool,
    exported: bool,
    projected: bool,
    interrupted_projection_poll: bool,
    interrupted_evaluation_poll: bool,
    batch: bool,
    batch_canceled: bool,
    nav_batch: bool,
    nav_batch_canceled: bool,
}

impl FixtureData {
    fn interrupt_poll(&mut self, request: &str) -> bool {
        let interrupted = match request {
            "GET /api/tasks/projection" if self.projected => &mut self.interrupted_projection_poll,
            "GET /api/tasks/evaluate" if self.evaluated => &mut self.interrupted_evaluation_poll,
            _ => return false,
        };
        !std::mem::replace(interrupted, true)
    }

    fn run(&self) -> Value {
        json!({
            "id": "map_fixture",
            "type": "mapping",
            "preset": "office",
            "algorithm": "FAST-LIO2",
            "started": "2026-09-15 10:00:00",
            "duration": 12.5,
            "length": 15.0,
            "maps": ["floor-a"],
            "recording": false,
            "evaluable": true,
            "ape_rmse": self.evaluated.then_some(0.045),
            "rpe_rmse": self.evaluated.then_some(0.003),
            "eval": self.evaluated.then(|| json!({"series": {
                "traj_est": [[0.0, 1.0], [2.0, 3.0]],
                "traj_gt": [[0.0, 1.1], [2.0, 3.2]],
                "ape": [[0.0, 12.5], [0.03, 0.06]],
            }})),
        })
    }

    fn reply(&mut self, request: &str, body: &[u8]) -> (&'static str, Vec<u8>) {
        let grid = json!({"width": 2, "height": 2, "resolution": 0.25, "origin": [1.0, 2.0, 0.0]});
        let map = json!({
            "name": "floor-a", "kind": "folder", "created": "2026-09-15 10:00:00",
            "has_grid": true, "has_cloud": true, "navigable": true, "grid": grid, "points": 3,
            "files": [{"name": "map.pcd", "dir": false}],
        });
        let imported = json!({
            "name": "floor-cloud", "kind": "folder", "source": "upload", "has_cloud": true,
            "navigable": false, "points": 1, "files": [{"name": "map.pcd", "dir": false}],
        });
        let json = match request {
            "GET /api/maps" if self.trashed => json!([]),
            "GET /api/maps" if self.imported => json!([imported, map]),
            "GET /api/maps" => json!([map]),
            "GET /api/maps/floor-a" => map,
            "GET /api/maps/floor-cloud" if self.imported => imported,
            "GET /api/maps/floor-cloud/cloud" if self.imported => {
                let points = [1.0_f32, 2.0, 0.0];
                return (
                    "application/octet-stream",
                    points.into_iter().flat_map(f32::to_le_bytes).collect(),
                );
            }
            "GET /api/navigation/maps/floor-a/grid.png" => return ("image/png", GRID_PNG.to_vec()),
            "GET /api/maps/floor-a/cloud" => {
                let points = [1.0_f32, 2.0, 0.0, 2.0, 3.0, 0.0, 2.0, 3.5, 0.1];
                return (
                    "application/octet-stream",
                    points.into_iter().flat_map(f32::to_le_bytes).collect(),
                );
            }
            "DELETE /api/maps/floor-a" => {
                self.trashed = true;
                json!({"ok": true})
            }
            "GET /api/map-trash" if self.trashed => {
                json!([{"id": "trashed-floor-a", "name": "floor-a", "deleted": "2026-09-15T10:00:00"}])
            }
            "POST /api/map-trash/trashed-floor-a/restore" => {
                self.trashed = false;
                json!({"ok": true})
            }
            "POST /api/navigation/import" => {
                let body = std::str::from_utf8(body).unwrap();
                assert!(body.contains("name=\"name\"\r\n\r\nfloor-cloud\r\n"));
                assert!(body.contains("name=\"auto_grid\"\r\n\r\n1\r\n"));
                assert!(body.contains("name=\"cloud_file\"; filename=\"dorobot-autonav-"));
                assert!(body.contains("FIELDS x y z"));
                self.imported = true;
                json!({"name": "floor-cloud", "has_cloud": true, "grid": null})
            }
            "POST /api/maps/floor-a/regrid?background=true" => {
                assert!(!self.projected);
                assert_eq!(
                    serde_json::from_slice::<Value>(body).unwrap()["method"],
                    "cloud"
                );
                self.projected = true;
                json!({"id": "projection", "state": "queued", "phase": "queued"})
            }
            "GET /api/tasks/projection" if self.projected => json!({
                "id": "projection", "state": "succeeded", "phase": "done",
                "result": {"token": "projected-floor", "grid": grid, "warnings": []}
            }),
            "GET /api/maps/regrid/projected-floor/grid.png" => {
                return ("image/png", GRID_PNG.to_vec())
            }
            "DELETE /api/maps/regrid/projected-floor" => {
                self.projected = false;
                json!({"ok": true})
            }
            "GET /api/evaluation/runs" => {
                let mut runs = vec![self.run()];
                if self.nav_batch_canceled {
                    runs.push(nav_run());
                }
                json!({"runs": runs, "params": {"max_diff": 0.01}})
            }
            "GET /api/evaluation/runs/map_fixture" => self.run(),
            "GET /api/evaluation/runs/nav_fixture" => nav_run(),
            "GET /api/evaluation/runs/map_fixture/trajectory" => json!({
                "t": [0.0, 12.5], "x": [0.0, 2.0], "y": [1.0, 3.0], "z": [0.0, 0.05],
                "lag": {"t": [0.0, 1.0], "lag": [0.15, 0.06]}
            }),
            "POST /api/evaluation/runs/map_fixture/evaluate?background=true&force=false" => {
                assert!(!self.evaluated);
                self.evaluated = true;
                json!({"id": "evaluate", "state": "queued", "phase": "queued"})
            }
            "GET /api/tasks/evaluate" if self.evaluated => json!({
                "id": "evaluate", "state": "succeeded", "phase": "done", "result": self.run()
            }),
            "POST /api/evaluation/export?background=true" => {
                assert_eq!(
                    serde_json::from_slice::<Value>(body).unwrap()["ids"],
                    json!(["map_fixture"])
                );
                self.exported = true;
                json!({"id": "export", "state": "queued", "phase": "queued"})
            }
            "GET /api/tasks/export" if self.exported => json!({
                "id": "export", "state": "succeeded", "phase": "done",
                "result": {"dir": "/tmp/results/fixture", "files": ["summary.csv", "ape.png"]}
            }),
            "GET /api/batch/options" => json!({
                "presets": [{"name": "office", "label": {"en": "Office"}}],
                "slam": [{"name": "mapping_fastlio", "label": {"en": "FAST-LIO2"}}],
                "max_runs": 5, "speeds": [1.0, 2.0],
            }),
            "GET /api/batch/status" if self.batch => {
                json!({"id": "batch_fixture", "state": "running", "index": 1, "n": 3})
            }
            "GET /api/batch/status" if self.batch_canceled => {
                json!({"id": "batch_fixture", "state": "canceled"})
            }
            "GET /api/batch/status" => json!({"state": "idle"}),
            "GET /api/batch/history" => json!([]),
            "POST /api/batch/start" => {
                assert_eq!(
                    serde_json::from_slice::<Value>(body).unwrap(),
                    json!({
                        "preset": "office", "slam": "mapping_fastlio", "n": 3, "speed": 1.0, "save_maps": false
                    })
                );
                self.batch = true;
                json!({"id": "batch_fixture", "state": "running", "index": 1, "n": 3})
            }
            "POST /api/batch/cancel" => {
                self.batch = false;
                self.batch_canceled = true;
                json!({"id": "batch_fixture", "state": "canceled"})
            }
            "GET /api/nav-batch/options" => json!({
                "variants": ["navfn_dwb", "sim"], "default_variant": "sim",
                "localizers": ["amcl", "gt"], "max_runs": 5, "speed_scale_range": [0.5, 2.0],
            }),
            "GET /api/navigation/maps" => json!([
                {"name": "outside", "preset": null}, {"name": "floor a", "preset": "office"},
            ]),
            "GET /api/navigation/maps/floor%20a/goals" => json!({
                "goals": [{"x": 1.0, "y": 2.5, "yaw": 0.0}, {"x": 3.0, "y": 2.5, "yaw": 1.0}],
            }),
            "GET /api/nav-batch/status" if self.nav_batch => {
                json!({"id": "nav_batch_fixture", "state": "running", "n": 4, "index": 1, "phase": "drive"})
            }
            "GET /api/nav-batch/status" if self.nav_batch_canceled => {
                json!({"id": "nav_batch_fixture", "state": "canceled"})
            }
            "GET /api/nav-batch/status" => json!({"state": "idle"}),
            "GET /api/nav-batch/history" => json!([
                {"id": "nav_batch_archive", "state": "finished", "map": "floor a", "created": "2026-11-29"}
            ]),
            "GET /api/nav-batch/nav_batch_archive" => json!({
                "id": "nav_batch_archive", "state": "finished", "map": "floor a", "variant": "sim", "localizer": "amcl",
                "summary": {"completed": 1, "runs": 1, "total_goals": 2, "total_succeeded": 2},
                "runs": [{"index": 1, "run_id": "nav_fixture", "all_succeeded": true}],
            }),
            "POST /api/nav-batch/start" => {
                assert!(!self.nav_batch);
                assert_eq!(
                    serde_json::from_slice::<Value>(body).unwrap(),
                    json!({
                        "map": "floor a", "variant": "sim", "localizer": "gt", "n": 4, "speed_scale": 1.5,
                        "goals": [{"x": 1.0, "y": 2.5, "yaw": 0.0}, {"x": 3.0, "y": 2.5, "yaw": 1.0}],
                    })
                );
                self.nav_batch = true;
                json!({"id": "nav_batch_fixture", "state": "running", "n": 4, "index": 1, "phase": "drive"})
            }
            "POST /api/nav-batch/cancel" => {
                assert!(self.nav_batch);
                self.nav_batch = false;
                self.nav_batch_canceled = true;
                json!({"id": "nav_batch_fixture", "state": "running", "reason": "canceled", "phase": "drive"})
            }
            other => panic!("Unexpected fixture request {other}"),
        };
        ("application/json", serde_json::to_vec(&json).unwrap())
    }
}

fn nav_run() -> Value {
    json!({"id": "nav_fixture", "type": "navigation", "preset": "office", "variant": "sim",
        "nav": {"goals": 2, "finished": 2, "succeeded": 2}})
}

#[test]
fn navigation_batch_validates_saved_route_starts_cancels_and_opens_history() {
    let backend = BackendFixture::start();
    let api = Some(&backend.api);
    let mut cx = Cx::new(Box::new(|_, _| {}));
    cx.init_cx_os();
    let root = cx.with_vm(|vm| {
        dorobot_studio_core::register_ui(vm);
        DvizPlugin.register(vm);
        crate::viewport::script_mod(vm);
        crate::cloud_panel::script_mod(vm);
        super::script_mod(vm);
        let value = script_eval!(vm, { mod.widgets.SlamEvaluationPage{} });
        WidgetRef::script_from_value(vm, value)
    });
    let mut evaluation = EvaluationPage::new(&cx, root.clone());
    evaluation.sync_autonav(&mut cx, api);
    let actions = click(&mut cx, &root, ids!(run_nav_batch));
    assert!(evaluation.autonav_actions(&mut cx, &actions, api));
    poll_until(|| {
        evaluation.sync_autonav(&mut cx, api);
        root.button(&cx, ids!(start_nav_batch))
            .borrow()
            .unwrap()
            .enabled()
    });
    assert!(root.widget(&cx, ids!(nav_batch_panel)).visible());
    assert!(!root.widget(&cx, ids!(batch_panel)).visible());
    assert_eq!(
        root.drop_down(&cx, ids!(nav_batch_map)).selected_label(),
        "floor a"
    );
    assert_eq!(
        root.drop_down(&cx, ids!(nav_batch_variant))
            .selected_label(),
        "sim"
    );
    assert_eq!(
        root.label(&cx, ids!(nav_batch_goals)).text(),
        "2 saved waypoints"
    );
    root.text_input(&cx, ids!(nav_batch_count))
        .set_text(&mut cx, "0");
    let start = click(&mut cx, &root, ids!(start_nav_batch));
    assert!(evaluation.autonav_actions(&mut cx, &start, api));
    assert!(root
        .label(&cx, ids!(nav_batch_status))
        .text()
        .contains("between 1 and 5"));
    root.text_input(&cx, ids!(nav_batch_count))
        .set_text(&mut cx, "4");
    root.text_input(&cx, ids!(nav_batch_speed))
        .set_text(&mut cx, "NaN");
    assert!(evaluation.autonav_actions(&mut cx, &start, api));
    assert!(root
        .label(&cx, ids!(nav_batch_status))
        .text()
        .contains("between 0.5 and 2"));
    root.text_input(&cx, ids!(nav_batch_speed))
        .set_text(&mut cx, "1.5");
    root.drop_down(&cx, ids!(nav_batch_localizer))
        .set_selected_item(&mut cx, 1);
    assert!(evaluation.autonav_actions(&mut cx, &start, api));
    assert!(!evaluation.autonav_actions(&mut cx, &start, api));
    poll_until(|| {
        evaluation.sync_autonav(&mut cx, api);
        root.label(&cx, ids!(nav_batch_status))
            .text()
            .contains("Run 1/4 · drive")
    });
    let cancel = click(&mut cx, &root, ids!(cancel_nav_batch));
    assert!(evaluation.autonav_actions(&mut cx, &cancel, api));
    poll_until(|| {
        evaluation.sync_autonav(&mut cx, api);
        root.label(&cx, ids!(nav_batch_status))
            .text()
            .contains("canceled")
    });
    let history = root.drop_down(&cx, ids!(nav_batch_history));
    let select_archive =
        cx.capture_actions(|cx| cx.widget_action(history.widget_uid(), DropDownAction::Select(1)));
    assert!(evaluation.autonav_actions(&mut cx, &select_archive, api));
    poll_until(|| {
        evaluation.sync_autonav(&mut cx, api);
        root.label(&cx, ids!(nav_batch_result))
            .text()
            .contains("2/2 goals reached")
    });
    let open = click(&mut cx, &root, ids!(open_nav_batch_run));
    assert!(evaluation.autonav_actions(&mut cx, &open, api));
    poll_until(|| {
        evaluation.sync_autonav(&mut cx, api);
        root.widget(&cx, ids!(run_details)).visible()
            && root.label(&cx, ids!(run_name)).text() == "nav_fixture"
    });
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}

struct BackendFixture {
    api: Api,
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
}

impl BackendFixture {
    fn start() -> Self {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let api = Api::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let worker = thread::spawn(move || {
            let mut state = FixtureData::default();
            while !stopped.load(Ordering::Relaxed) {
                let (mut connection, _) = match listener.accept() {
                    Ok(connection) => connection,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(4));
                        continue;
                    }
                    Err(error) => panic!("{error}"),
                };
                connection
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut connection);
                let mut request = String::new();
                reader.read_line(&mut request).unwrap();
                let request = request.trim_end().strip_suffix(" HTTP/1.1").unwrap();
                let mut length = 0;
                loop {
                    let mut header = String::new();
                    reader.read_line(&mut header).unwrap();
                    if header == "\r\n" || header.is_empty() {
                        break;
                    }
                    if let Some((name, value)) = header.split_once(':') {
                        if name.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap();
                        }
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                if state.interrupt_poll(request) {
                    connection.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 40\r\nConnection: close\r\n\r\n{").unwrap();
                    continue;
                }
                let (mime, reply) = state.reply(request, &body);
                write!(connection, "HTTP/1.1 200 OK\r\nContent-Type: {mime}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", reply.len()).unwrap();
                connection.write_all(&reply).unwrap();
            }
        });
        Self {
            api,
            stop,
            worker: Some(worker),
        }
    }
}

impl Drop for BackendFixture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        let result = self.worker.take().unwrap().join();
        if !thread::panicking() {
            result.unwrap();
        }
    }
}

fn poll_until(mut ready: impl FnMut() -> bool) {
    let until = Instant::now() + Duration::from_secs(5);
    while !ready() {
        assert!(
            Instant::now() < until,
            "Widget did not reach its expected state"
        );
        thread::sleep(Duration::from_millis(10));
    }
}

fn click(cx: &mut Cx, root: &WidgetRef, path: &[LiveId]) -> ActionsBuf {
    let button = root.button(cx, path);
    assert!(
        button.borrow().unwrap().enabled(),
        "Disabled button at {path:?}"
    );
    cx.capture_actions(|cx| {
        cx.widget_action(
            button.widget_uid(),
            ButtonAction::Clicked(KeyModifiers::default()),
        )
    })
}

struct TemporaryCloud(PathBuf);

impl TemporaryCloud {
    fn create(api: &Api) -> Self {
        let port = api.origin().rsplit(':').next().unwrap();
        let path =
            std::env::temp_dir().join(format!("dorobot-autonav-{}-{port}.pcd", std::process::id()));
        let mut file = std::fs::File::create_new(&path).unwrap();
        file.write_all(b"VERSION 0.7\nFIELDS x y z\nSIZE 4 4 4\nTYPE F F F\nCOUNT 1 1 1\nWIDTH 1\nHEIGHT 1\nPOINTS 1\nDATA ascii\n1 2 0\n").unwrap();
        Self(path)
    }
}

impl Drop for TemporaryCloud {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[test]
fn service_maps_and_evaluation_render_real_responses_and_support_actions() {
    let backend = BackendFixture::start();
    let api = Some(&backend.api);
    let mut cx = Cx::new(Box::new(|_, _| {}));
    cx.init_cx_os();
    let (maps_root, eval_root) = cx.with_vm(|vm| {
        dorobot_studio_core::register_ui(vm);
        DvizPlugin.register(vm);
        crate::viewport::script_mod(vm);
        crate::cloud_panel::script_mod(vm);
        crate::maps_page::script_mod(vm);
        super::script_mod(vm);
        let maps = script_eval!(vm, { mod.widgets.SlamMapsPage{} });
        let evaluation = script_eval!(vm, { mod.widgets.SlamEvaluationPage{} });
        (
            WidgetRef::script_from_value(vm, maps),
            WidgetRef::script_from_value(vm, evaluation),
        )
    });

    let mut maps = MapsPage::new(&cx, maps_root.clone());
    poll_until(|| {
        maps.sync_autonav(&mut cx, api);
        maps.selected_saved_map(api.unwrap()) == Some("floor-a")
    });
    assert!(maps_root.dviz_map2_d(&cx, ids!(map_preview)).has_texture());
    assert_eq!(
        maps_root.label(&cx, ids!(map_cloud_points)).text(),
        "3 cloud points"
    );

    let cloned = backend.api.clone();
    maps.sync_autonav(&mut cx, Some(&cloned));
    assert!(maps_root.dviz_map2_d(&cx, ids!(map_preview)).has_texture());
    let reattached = Api::new(backend.api.origin()).unwrap();
    let open = click(&mut cx, &maps_root, ids!(open_navigation));
    assert!(maps.open_navigation(&cx, &open, Some(&cloned)));
    assert!(!maps.open_navigation(&cx, &open, Some(&reattached)));
    assert!(!maps.open_navigation(&cx, &open, None));
    let actions = click(&mut cx, &maps_root, ids!(import_map));
    assert!(!maps.autonav_actions(&mut cx, &actions, Some(&reattached)));
    let api = Some(&reattached);
    maps.sync_autonav(&mut cx, api);
    assert!(!maps_root.dviz_map2_d(&cx, ids!(map_preview)).has_texture());
    poll_until(|| {
        maps.sync_autonav(&mut cx, api);
        maps_root.dviz_map2_d(&cx, ids!(map_preview)).has_texture()
    });

    let actions = click(&mut cx, &maps_root, ids!(regenerate_grid));
    assert!(maps.autonav_actions(&mut cx, &actions, api));
    poll_until(|| {
        maps.sync_autonav(&mut cx, api);
        maps_root.widget(&cx, ids!(projection_controls)).visible()
    });
    assert!(maps.selected_saved_map(api.unwrap()).is_none());
    let actions = click(&mut cx, &maps_root, ids!(discard_projection));
    assert!(maps.autonav_actions(&mut cx, &actions, api));
    poll_until(|| {
        maps.sync_autonav(&mut cx, api);
        maps.selected_saved_map(api.unwrap()) == Some("floor-a")
    });

    let actions = click(&mut cx, &maps_root, ids!(delete_map));
    assert!(maps.autonav_actions(&mut cx, &actions, api));
    poll_until(|| {
        maps.sync_autonav(&mut cx, api);
        maps_root.label(&cx, ids!(catalog_status)).text() == "No saved maps."
    });
    let actions = click(&mut cx, &maps_root, ids!(map_trash));
    assert!(maps.autonav_actions(&mut cx, &actions, api));
    poll_until(|| {
        maps.sync_autonav(&mut cx, api);
        maps_root
            .button(&cx, ids!(restore_map))
            .borrow()
            .unwrap()
            .enabled()
    });
    let actions = click(&mut cx, &maps_root, ids!(restore_map));
    assert!(maps.autonav_actions(&mut cx, &actions, api));
    poll_until(|| {
        maps.sync_autonav(&mut cx, api);
        maps.selected_saved_map(api.unwrap()) == Some("floor-a")
    });
    let path = TemporaryCloud::create(&backend.api);
    let actions = click(&mut cx, &maps_root, ids!(import_map));
    assert!(maps.autonav_actions(&mut cx, &actions, api));
    maps_root
        .text_input(&cx, ids!(import_name))
        .set_text(&mut cx, "floor-cloud");
    maps_root
        .text_input(&cx, ids!(import_cloud))
        .set_text(&mut cx, path.0.to_str().unwrap());
    let actions = click(&mut cx, &maps_root, ids!(submit_import_map));
    assert!(maps.autonav_actions(&mut cx, &actions, api));
    poll_until(|| {
        maps.sync_autonav(&mut cx, api);
        maps_root.label(&cx, ids!(map_cloud_points)).text() == "1 cloud point"
    });
    assert!(!maps_root.widget(&cx, ids!(import_map_form)).visible());
    assert!(maps.selected_saved_map(api.unwrap()).is_none());
    maps.sync_autonav(&mut cx, None);
    maps.sync(&mut cx, &SessionSnapshot::default());
    assert!(!maps_root.dviz_map2_d(&cx, ids!(map_preview)).has_texture());

    let mut evaluation = EvaluationPage::new(&cx, eval_root.clone());
    poll_until(|| {
        evaluation.sync_autonav(&mut cx, api);
        eval_root.widget(&cx, ids!(run_details)).visible()
    });
    assert_eq!(eval_root.label(&cx, ids!(run_name)).text(), "map_fixture");
    assert_eq!(eval_root.label(&cx, ids!(first_value)).text(), "12.5 s");
    assert!(eval_root.widget(&cx, ids!(run_plot)).visible());

    let cloned = reattached.clone();
    evaluation.sync_autonav(&mut cx, Some(&cloned));
    assert!(eval_root.widget(&cx, ids!(run_details)).visible());
    let another_attachment = Api::new(reattached.origin()).unwrap();
    let actions = click(&mut cx, &eval_root, ids!(run_batch));
    assert!(!evaluation.autonav_actions(&mut cx, &actions, Some(&another_attachment)));
    let api = Some(&another_attachment);
    evaluation.sync_autonav(&mut cx, api);
    assert!(!eval_root.widget(&cx, ids!(run_details)).visible());
    poll_until(|| {
        evaluation.sync_autonav(&mut cx, api);
        eval_root.widget(&cx, ids!(run_details)).visible()
    });

    let actions = click(&mut cx, &eval_root, ids!(run_evo));
    assert!(evaluation.autonav_actions(&mut cx, &actions, api));
    poll_until(|| {
        evaluation.sync_autonav(&mut cx, api);
        eval_root.label(&cx, ids!(third_value)).text() == "0.045 m"
    });
    assert!(eval_root
        .label(&cx, ids!(plot_caption))
        .text()
        .contains("ground truth"));

    let actions = click(&mut cx, &eval_root, ids!(export_run));
    assert!(evaluation.autonav_actions(&mut cx, &actions, api));
    poll_until(|| {
        evaluation.sync_autonav(&mut cx, api);
        eval_root.label(&cx, ids!(tools_note)).text() == "Exported 2 files to /tmp/results/fixture"
    });

    let actions = click(&mut cx, &eval_root, ids!(run_batch));
    assert!(evaluation.autonav_actions(&mut cx, &actions, api));
    poll_until(|| {
        evaluation.sync_autonav(&mut cx, api);
        eval_root
            .button(&cx, ids!(start_batch))
            .borrow()
            .unwrap()
            .enabled()
    });
    let actions = click(&mut cx, &eval_root, ids!(start_batch));
    assert!(evaluation.autonav_actions(&mut cx, &actions, api));
    poll_until(|| {
        evaluation.sync_autonav(&mut cx, api);
        eval_root
            .label(&cx, ids!(batch_status))
            .text()
            .contains("Run 1/3")
    });
    let actions = click(&mut cx, &eval_root, ids!(cancel_batch));
    assert!(evaluation.autonav_actions(&mut cx, &actions, api));
    poll_until(|| {
        evaluation.sync_autonav(&mut cx, api);
        eval_root
            .label(&cx, ids!(batch_status))
            .text()
            .contains("canceled")
    });
    evaluation.sync_autonav(&mut cx, None);
    evaluation.sync(&mut cx, &SessionSnapshot::default());
    assert_eq!(
        eval_root.label(&cx, ids!(run_name)).text(),
        "Bundled corridor preview"
    );
    cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
}
