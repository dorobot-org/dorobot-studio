use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use dorobot_plugin_dviz::GridLayer;
use dorobot_studio_plugin::{makepad_platform::event::finger::DigitId, *};
use dviz_protocol::{
    Grid2DHeader, GridKind, GRID_FREE, GRID_MAX_CELLS, GRID_OCCUPIED, GRID_UNKNOWN,
};

use super::service::valid_name;
use crate::{
    autonav::{segment, Api},
    autonav_navigation::assets::SavedGrid,
};

const PREVIEW_INTERVAL: Duration = Duration::from_millis(100);
const GRID_HEADERS: [&str; 3] = ["X-Grid-Width", "X-Grid-Height", "X-Grid-Resolution"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub(super) enum Brush {
    Occupied = 0,
    Unknown = 205,
    Free = 254,
}

pub(super) struct EditDraft {
    pub source: String,
    header: Grid2DHeader,
    original: Vec<u8>,
    cells: Vec<u8>,
    changed: usize,
    generation: u64,
    last_preview: Option<(u64, Instant)>,
    pub brush: Option<Brush>,
    pub previous: Option<[i32; 2]>,
}

impl EditDraft {
    fn new(source: String, header: Grid2DHeader, cells: Vec<u8>) -> Result<Self, String> {
        let size = (header.width as usize).checked_mul(header.height as usize);
        if cells.is_empty()
            || cells.len() > GRID_MAX_CELLS
            || size != Some(cells.len())
            || !header.resolution.is_finite()
            || header.resolution <= 0.0
            || !header.origin.iter().all(|value| value.is_finite())
            || !cells.iter().all(|value| matches!(value, 0 | 205 | 254))
        {
            return Err("Invalid occupancy grid for editing.".into());
        }
        Ok(Self {
            source,
            header,
            original: cells.clone(),
            cells,
            changed: 0,
            generation: 0,
            last_preview: None,
            brush: Some(Brush::Occupied),
            previous: None,
        })
    }

    pub fn load(api: &Api, source: String, grid: &SavedGrid) -> Result<Self, String> {
        let path = format!("/api/maps/{}/edit/grid", segment(&source));
        let (cells, headers) = api.bytes_with_headers(&path, GRID_MAX_CELLS, &GRID_HEADERS)?;
        let header = |index: usize| headers.get(index).and_then(Option::as_deref);
        let width = header(0).and_then(|text| text.parse::<u32>().ok());
        let height = header(1).and_then(|text| text.parse::<u32>().ok());
        let resolution = header(2).and_then(|text| text.parse::<f32>().ok());
        if width != Some(grid.width)
            || height != Some(grid.height)
            || resolution != Some(grid.resolution)
        {
            return Err(
                "Map geometry changed. Refresh the saved map and open the editor again.".into(),
            );
        }
        Self::new(
            source,
            Grid2DHeader {
                width: grid.width,
                height: grid.height,
                resolution: grid.resolution,
                origin: grid.origin,
                kind: GridKind::Occupancy,
            },
            cells,
        )
    }

    pub fn save_request(&self, name: &str) -> Result<EditSave, String> {
        if !valid_name(name, 64) {
            return Err(
                "Enter 1–64 letters, digits, underscores or hyphens for the new map.".into(),
            );
        }
        if name == self.source {
            return Err("Choose a name different from the source map.".into());
        }
        if self.changed == 0 {
            return Err("Paint at least one changed cell before saving.".into());
        }
        Ok(EditSave {
            source: self.source.clone(),
            name: name.to_owned(),
            cells: self.cells.clone(),
        })
    }

    pub fn cell_at(&self, world: [f64; 2]) -> Option<[i32; 2]> {
        let [ox, oy, yaw] = self.header.origin.map(f64::from);
        let (sin, cos) = yaw.sin_cos();
        let (x, y) = (world[0] - ox, world[1] - oy);
        let resolution = f64::from(self.header.resolution);
        let col = (x * cos + y * sin) / resolution;
        let bottom = (-x * sin + y * cos) / resolution;
        let (width, height) = (f64::from(self.header.width), f64::from(self.header.height));
        if !(0.0..width).contains(&col) || !(0.0..height).contains(&bottom) {
            return None;
        }
        Some([
            col.floor() as i32,
            self.header.height as i32 - 1 - bottom.floor() as i32,
        ])
    }

    pub fn changed(&self) -> usize {
        self.changed
    }

    #[cfg(test)]
    fn raw(&self) -> &[u8] {
        &self.cells
    }

    pub fn paint(
        &mut self,
        [mut x, mut y]: [i32; 2],
        [end_x, end_y]: [i32; 2],
        brush: Brush,
        radius: i32,
    ) {
        let radius = radius.clamp(0, 4);
        let dx = (end_x - x).abs();
        let dy = -(end_y - y).abs();
        let (step_x, step_y) = ((end_x - x).signum(), (end_y - y).signum());
        let mut error = dx + dy;
        let mut updated = false;
        loop {
            for row in (y - radius).max(0)..=(y + radius).min(self.header.height as i32 - 1) {
                for col in (x - radius).max(0)..=(x + radius).min(self.header.width as i32 - 1) {
                    if (col - x).pow(2) + (row - y).pow(2) <= radius * radius {
                        let index = row as usize * self.header.width as usize + col as usize;
                        let (before, after, original) =
                            (self.cells[index], brush as u8, self.original[index]);
                        if before != after {
                            self.changed = self.changed + usize::from(after != original)
                                - usize::from(before != original);
                            self.cells[index] = after;
                            updated = true;
                        }
                    }
                }
            }
            if (x, y) == (end_x, end_y) {
                break;
            }
            let error2 = error * 2;
            if error2 >= dy {
                error += dy;
                x += step_x;
            }
            if error2 <= dx {
                error += dx;
                y += step_y;
            }
        }
        self.generation += u64::from(updated);
    }

    fn preview(&self) -> GridLayer {
        let cells = self
            .cells
            .chunks_exact(self.header.width as usize)
            .rev()
            .flat_map(|row| {
                row.iter().map(|value| match value {
                    0 => GRID_OCCUPIED,
                    254 => GRID_FREE,
                    _ => GRID_UNKNOWN,
                })
            })
            .collect();
        GridLayer {
            header: self.header.clone(),
            cells: Arc::new(cells),
            generation: self.generation,
        }
    }

    pub fn preview_if_changed(&mut self, force: bool) -> Option<GridLayer> {
        let now = Instant::now();
        if self.last_preview.is_some_and(|(generation, last)| {
            generation == self.generation || (!force && now.duration_since(last) < PREVIEW_INTERVAL)
        }) {
            return None;
        }
        self.last_preview = Some((self.generation, now));
        Some(self.preview())
    }
}

pub(super) struct EditSave {
    source: String,
    name: String,
    cells: Vec<u8>,
}

impl EditSave {
    pub fn publish(self, api: &Api) -> Result<String, String> {
        let path = format!("/api/maps/{}/edit/save", segment(&self.source));
        let result = api.post_bytes(&path, &[("new_name", &self.name)], &self.cells)?;
        let saved = result["name"].as_str().filter(|saved| *saved == self.name);
        saved
            .map(str::to_owned)
            .ok_or_else(|| "The server did not report the requested new map name.".into())
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub(super) enum BrushAction {
    #[default]
    None,
    Start(DVec2),
    Move(DVec2),
    End(Option<DVec2>),
}

/// Captures strokes over the existing DViz map. When hidden, DViz handles drag panning.
#[derive(Script, ScriptHook, Widget)]
pub struct GridBrushSurface {
    #[uid]
    uid: WidgetUid,
    #[source]
    source: ScriptObjectRef,
    #[walk]
    walk: Walk,
    #[redraw]
    #[area]
    area: Area,
    #[live]
    #[visible]
    visible: bool,
    #[rust]
    digit: Option<DigitId>,
}

impl GridBrushSurface {
    pub(super) fn reset_stroke(&mut self) {
        self.digit = None;
    }
}

impl Widget for GridBrushSurface {
    fn handle_event(&mut self, cx: &mut Cx, event: &Event, _scope: &mut Scope) {
        if !self.visible || matches!(event, Event::Scroll(_)) {
            return;
        }
        let action = match event.hits(cx, self.area) {
            Hit::FingerHoverIn(_) => {
                cx.set_cursor(MouseCursor::Crosshair);
                BrushAction::None
            }
            Hit::FingerDown(hit) if hit.is_primary_hit() && self.digit.is_none() => {
                self.digit = Some(hit.digit_id);
                BrushAction::Start(hit.abs)
            }
            Hit::FingerMove(hit) if self.digit == Some(hit.digit_id) => BrushAction::Move(hit.abs),
            Hit::FingerUp(hit) if self.digit == Some(hit.digit_id) => {
                self.digit = None;
                BrushAction::End((!hit.cancelled && !hit.is_sweep).then_some(hit.abs))
            }
            _ => BrushAction::None,
        };
        if !matches!(action, BrushAction::None) {
            cx.widget_action(self.uid, action);
        }
    }

    fn draw_walk(&mut self, cx: &mut Cx2d, _scope: &mut Scope, walk: Walk) -> DrawStep {
        if self.visible {
            let rect = cx.walk_turtle(walk);
            cx.add_rect_area(&mut self.area, rect);
        }
        DrawStep::done()
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::maps_page::MapsPage;
    use dorobot_plugin_dviz::{DvizMap2DWidgetRefExt, DvizPlugin};
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        thread,
        time::Duration,
    };

    #[test]
    fn classifies_rotated_world_hits_and_paints_contiguous_raw_rows() {
        let header = Grid2DHeader {
            width: 3,
            height: 2,
            resolution: 1.0,
            origin: [10.0, 20.0, std::f32::consts::FRAC_PI_2],
            kind: GridKind::Occupancy,
        };
        let mut draft = EditDraft::new("source".into(), header, vec![254; 6]).unwrap();
        let start = draft.cell_at([9.5, 20.5]).unwrap();
        let end = draft.cell_at([9.5, 22.5]).unwrap();
        assert_eq!(start, [0, 1]);
        assert_eq!(end, [2, 1]);
        assert_eq!(draft.cell_at([8.5, 20.5]), Some([0, 0]));
        assert!(draft.cell_at([10.5, 20.5]).is_none());

        draft.paint(start, end, Brush::Occupied, 0);
        assert_eq!(draft.raw(), &[254, 254, 254, 0, 0, 0]);
        assert_eq!(draft.changed(), 3);
        draft.paint(end, end, Brush::Unknown, 0);
        draft.paint(start, start, Brush::Free, 0);
        assert_eq!(draft.raw(), &[254, 254, 254, 254, 0, 205]);
        assert_eq!(draft.changed(), 2);
        assert_eq!(&*draft.preview().cells, &[0, 100, 255, 0, 0, 0]);
        assert!(draft.save_request("source").is_err());
        draft.paint([0, 0], [0, 0], Brush::Unknown, 1);
        assert_eq!(draft.raw(), &[205, 205, 254, 205, 0, 205]);
        assert_eq!(draft.changed(), 5);
    }

    #[test]
    fn maps_editor_paints_local_draft_and_publishes_only_under_new_name() {
        let mut cx = Cx::new(Box::new(|_, _| {}));
        cx.init_cx_os();
        let root = cx.with_vm(|vm| {
            dorobot_studio_core::register_ui(vm);
            DvizPlugin.register(vm);
            crate::viewport::script_mod(vm);
            crate::maps_page::script_mod(vm);
            let value = script_eval!(vm, {mod.widgets.SlamMapsPage{}});
            WidgetRef::script_from_value(vm, value)
        });
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let api = Api::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = thread::spawn(move || {
            let mut saved = false;
            let deadline = Instant::now() + Duration::from_secs(8);
            for _ in 0..8 {
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                            assert!(Instant::now() < deadline, "Expected editor request");
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("{error}"),
                    }
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(1)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut request = String::new();
                reader.read_line(&mut request).unwrap();
                let mut length = 0;
                let mut octets = false;
                loop {
                    let mut line = String::new();
                    reader.read_line(&mut line).unwrap();
                    if line == "\r\n" || line.is_empty() {
                        break;
                    }
                    if let Some((key, value)) = line.trim_end().split_once(':') {
                        if key.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap();
                        }
                        if key.eq_ignore_ascii_case("content-type") {
                            octets = value.trim() == "application/octet-stream";
                        }
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                let map = |name| {
                    json!({
                        "name": name, "kind": "folder", "navigable": true,
                        "grid": {"width": 3, "height": 2, "resolution": 1.0, "origin": [10.0, 20.0, 0.0]}
                    })
                };
                let (status, extra, response) = match request.trim_end() {
                    "GET /api/maps HTTP/1.1" => (
                        "200 OK",
                        "",
                        if saved {
                            json!([map("source"), map("version")])
                        } else {
                            json!([map("source")])
                        }
                        .to_string()
                        .into_bytes(),
                    ),
                    "GET /api/maps/source HTTP/1.1" => {
                        ("200 OK", "", map("source").to_string().into_bytes())
                    }
                    "GET /api/maps/version HTTP/1.1" if saved => {
                        ("200 OK", "", map("version").to_string().into_bytes())
                    }
                    "GET /api/navigation/maps/source/grid.png HTTP/1.1"
                    | "GET /api/navigation/maps/version/grid.png HTTP/1.1" => {
                        ("404 Not Found", "", b"{}".to_vec())
                    }
                    "GET /api/maps/source/edit/grid HTTP/1.1" => (
                        "200 OK",
                        "X-Grid-Width: 3\r\nX-Grid-Height: 2\r\nX-Grid-Resolution: 1.0\r\n",
                        vec![254; 6],
                    ),
                    "POST /api/maps/source/edit/save?new_name=version HTTP/1.1" => {
                        assert!(!saved);
                        assert!(octets);
                        assert_eq!(body, [254, 254, 254, 0, 0, 0]);
                        saved = true;
                        (
                            "200 OK",
                            "",
                            br#"{"name":"version","parent":"source"}"#.to_vec(),
                        )
                    }
                    other => panic!("Unexpected map editor request {other}"),
                };
                write!(
                    stream,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n{extra}\r\n",
                    response.len()
                )
                .unwrap();
                stream.write_all(&response).unwrap();
            }
            assert!(saved);
        });

        let click = |cx: &mut Cx, path| {
            let button = root.button(cx, path);
            assert!(button.borrow().unwrap().enabled());
            cx.capture_actions(|cx| {
                cx.widget_action(
                    button.widget_uid(),
                    ButtonAction::Clicked(KeyModifiers::default()),
                )
            })
        };
        let mut page = MapsPage::new(&cx, root.clone());
        poll_until(|| {
            page.sync_autonav(&mut cx, Some(&api));
            page.selected_saved_map(&api) == Some("source")
        });
        let actions = click(&mut cx, ids!(edit_grid));
        assert!(page.autonav_actions(&mut cx, &actions, Some(&api)));
        poll_until(|| {
            page.sync_autonav(&mut cx, Some(&api));
            root.widget(&cx, ids!(grid_brush_surface)).visible()
        });
        assert!(page.selected_saved_map(&api).is_none());
        assert!(!root
            .button(&cx, ids!(save_grid_edit))
            .borrow()
            .unwrap()
            .enabled());
        let map = root.dviz_map2_d(&cx, ids!(map_preview));
        let area = map.area().rect(&cx).pos;
        let view = map.view();
        let at = |x| {
            let [px, py] = view.world_to_screen([x, 20.5]);
            area + dvec2(px, py)
        };
        let surface = root.widget(&cx, ids!(grid_brush_surface)).widget_uid();
        for stroke in [
            BrushAction::Start(at(10.5)),
            BrushAction::End(Some(at(12.5))),
        ] {
            let actions = cx.capture_actions(|cx| cx.widget_action(surface, stroke));
            assert!(page.autonav_actions(&mut cx, &actions, Some(&api)));
        }
        assert_eq!(
            root.label(&cx, ids!(edit_cell_count)).text(),
            "3 changed cells"
        );
        root.text_input(&cx, ids!(edited_map_name))
            .set_text(&mut cx, "source");
        let actions = click(&mut cx, ids!(save_grid_edit));
        assert!(page.autonav_actions(&mut cx, &actions, Some(&api)));
        assert_eq!(
            root.label(&cx, ids!(catalog_status)).text(),
            "Choose a name different from the source map."
        );
        root.text_input(&cx, ids!(edited_map_name))
            .set_text(&mut cx, "version");
        let actions = click(&mut cx, ids!(save_grid_edit));
        assert!(page.autonav_actions(&mut cx, &actions, Some(&api)));
        poll_until(|| {
            page.sync_autonav(&mut cx, Some(&api));
            page.selected_saved_map(&api) == Some("version")
        });
        assert!(!root.widget(&cx, ids!(edit_controls)).visible());
        server.join().unwrap();
        cx.with_vm(|vm| assert!(vm.take_errors().is_empty()));
    }

    fn poll_until(mut ready: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while !ready() {
            assert!(
                Instant::now() < deadline,
                "Editor did not reach the expected state"
            );
            thread::sleep(Duration::from_millis(5));
        }
    }
}
