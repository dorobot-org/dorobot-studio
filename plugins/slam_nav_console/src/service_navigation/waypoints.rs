use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::nav_service::{segment, Api, Task};

pub(super) const MAX_WAYPOINTS: usize = 200;

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Serialize)]
pub(super) struct Waypoint {
    pub x: f64,
    pub y: f64,
    pub yaw: f64,
}

impl Waypoint {
    pub fn position(self) -> [f32; 3] {
        [self.x as f32, self.y as f32, 0.0]
    }
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub(super) struct Mission {
    pub state: String,
    pub index: usize,
    pub total: usize,
}

impl Mission {
    pub fn running(&self) -> bool {
        self.state == "running"
    }
}

#[derive(Deserialize)]
struct SavedGoals {
    goals: Vec<Waypoint>,
    saved: Option<String>,
}

#[derive(Default)]
struct Draft {
    goals: Vec<Waypoint>,
    selected: usize,
    saved: Option<String>,
    dirty: bool,
}

#[derive(Default)]
pub(super) struct Editor {
    drafts: BTreeMap<String, Draft>,
    map: String,
    request: Task<(String, SavedGoals)>,
    pub revision: u64,
}

impl Editor {
    pub fn set_map(&mut self, map: &str) {
        if self.map != map {
            self.map = map.to_owned();
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub fn goals(&self) -> &[Waypoint] {
        self.drafts
            .get(&self.map)
            .map_or(&[], |draft| draft.goals.as_slice())
    }

    pub fn selected(&self) -> usize {
        self.drafts.get(&self.map).map_or(0, |draft| draft.selected)
    }

    pub fn select(&mut self, index: usize) {
        if let Some(draft) = self.drafts.get_mut(&self.map) {
            if index < draft.goals.len() && draft.selected != index {
                draft.selected = index;
                self.revision = self.revision.wrapping_add(1);
            }
        }
    }

    pub fn add(&mut self, goal: Waypoint) {
        let draft = self.drafts.entry(self.map.clone()).or_default();
        if draft.goals.len() >= MAX_WAYPOINTS {
            return;
        }
        draft.selected = draft.goals.len();
        draft.goals.push(goal);
        draft.dirty = true;
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn remove_selected(&mut self) {
        self.edit(|draft| {
            draft.goals.remove(draft.selected);
        });
    }

    pub fn clear(&mut self) {
        self.edit(|draft| draft.goals.clear());
    }

    fn edit(&mut self, edit: impl FnOnce(&mut Draft)) {
        if let Some(draft) = self
            .drafts
            .get_mut(&self.map)
            .filter(|draft| !draft.goals.is_empty())
        {
            edit(draft);
            draft.selected = draft.selected.min(draft.goals.len().saturating_sub(1));
            draft.dirty = true;
            self.revision = self.revision.wrapping_add(1);
        }
    }

    pub fn offline_summary(&self, zh: bool) -> String {
        let tr = |en, cn| if zh { cn } else { en };
        match self.drafts.get(&self.map) {
            Some(draft) if draft.dirty && !draft.goals.is_empty() => tr(
                "Unsaved changes · loading replaces this draft",
                "未保存，载入将替换选点。",
            ),
            Some(draft) if draft.saved.is_some() && !draft.dirty => tr("Saved route", "已保存路线"),
            Some(draft) if !draft.goals.is_empty() => {
                tr("Suggested route · editable", "仿真示例路线，可编辑后保存。")
            }
            _ => tr(
                "Load a saved route or try a suggested route if available.",
                "无已存路线时尝试三点示例。",
            ),
        }
        .to_owned()
    }

    pub fn summary(&self) -> String {
        let draft = self.drafts.get(&self.map);
        if let Some(draft) = draft {
            if draft.dirty {
                return if draft.goals.is_empty() {
                    "Draft cleared".into()
                } else {
                    "Unsaved changes".into()
                };
            }
            if let Some(saved) = &draft.saved {
                return format!("Saved {saved}");
            }
        }
        "No saved waypoints loaded".to_owned()
    }

    pub fn busy(&self) -> bool {
        self.request.busy()
    }

    pub fn load(&mut self, api: &Api) -> bool {
        self.request(api, None)
    }

    pub fn save(&mut self, api: &Api) -> bool {
        self.request(api, Some(self.goals().to_vec()))
    }

    fn request(&mut self, api: &Api, goals: Option<Vec<Waypoint>>) -> bool {
        let api = api.clone();
        let map = self.map.clone();
        self.request.spawn(move || {
            let path = format!("/api/navigation/maps/{}/goals", segment(&map));
            let saved = match goals {
                Some(goals) => api.put(&path, &[], Some(&json!({ "goals": goals })))?,
                None => api.get(&path)?,
            };
            Ok((map, saved))
        })
    }

    pub fn poll(&mut self) -> Option<Result<(), String>> {
        self.request.poll().map(|result| {
            result.map(|(map, saved)| {
                self.drafts.insert(
                    map,
                    Draft {
                        goals: saved.goals,
                        saved: saved.saved,
                        ..Draft::default()
                    },
                );
                self.revision = self.revision.wrapping_add(1);
            })
        })
    }
}

pub(super) fn run(api: &Api, goals: &[Waypoint]) -> Result<(), String> {
    let _: Value = api.post(
        "/api/navigation/mission",
        &[],
        Some(&json!({ "goals": goals })),
    )?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::TcpListener;
    use std::time::{Duration, Instant};

    #[test]
    fn saves_and_loads_map_waypoints_and_runs_them_in_order() {
        let first = Waypoint {
            x: 1.0,
            y: 2.0,
            yaw: 0.0,
        };
        let second = Waypoint {
            x: 3.0,
            y: 2.0,
            yaw: 1.0,
        };
        let expected = json!({ "goals": [first, second] });
        let saved = json!({ "goals": [first, second], "saved": "2026-11-29 15:20:00" }).to_string();
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let api = Api::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = std::thread::spawn(move || {
            for (request, body) in [
                (
                    "PUT /api/navigation/maps/office%20east/goals HTTP/1.1",
                    Some(&expected),
                ),
                (
                    "GET /api/navigation/maps/office%20east/goals HTTP/1.1",
                    None,
                ),
                ("POST /api/navigation/mission HTTP/1.1", Some(&expected)),
            ] {
                let deadline = Instant::now() + Duration::from_secs(3);
                let mut stream = loop {
                    match listener.accept() {
                        Ok((stream, _)) => break stream,
                        Err(error)
                            if error.kind() == std::io::ErrorKind::WouldBlock
                                && Instant::now() < deadline =>
                        {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("Expected waypoint request {request}: {error}"),
                    }
                };
                stream
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line.trim(), request);
                let mut length = 0;
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((key, value)) = line.split_once(':') {
                        if key.eq_ignore_ascii_case("content-length") {
                            length = value.trim().parse().unwrap();
                        }
                    }
                }
                let mut received = vec![0; length];
                reader.read_exact(&mut received).unwrap();
                if let Some(body) = body {
                    assert_eq!(&serde_json::from_slice::<Value>(&received).unwrap(), body);
                } else {
                    assert!(received.is_empty());
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{saved}", saved.len()).unwrap();
            }
        });
        let mut editor = Editor::default();
        editor.set_map("office east");
        editor.add(first);
        editor.add(second);
        editor.set_map("office west");
        assert!(editor.goals().is_empty());
        editor.set_map("office east");
        assert_eq!(editor.goals(), &[first, second]);
        assert!(editor.save(&api));
        wait_for_editor(&mut editor);
        assert!(editor.summary().starts_with("Saved "));
        editor.clear();
        assert!(editor.goals().is_empty());
        assert!(editor.load(&api));
        wait_for_editor(&mut editor);
        assert_eq!(editor.goals(), &[first, second]);
        run(&api, editor.goals()).unwrap();
        server.join().unwrap();
    }

    fn wait_for_editor(editor: &mut Editor) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            if let Some(result) = editor.poll() {
                return result.unwrap();
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("Waypoint request timed out");
    }
}
