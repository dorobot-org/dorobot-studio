use std::{
    fs,
    path::{Path, PathBuf},
};

use dorobot_studio_plugin::*;
use serde::Deserialize;
use serde_json::Value;

use crate::{
    nav_service::{Api, Task, segment},
    mapping_panel::{set_button, set_options, update_label},
};

#[derive(Default)]
pub(super) struct BagFiles {
    open: bool,
    entries: Vec<TrashEntry>,
    reload: bool,
    list: Task<Trash>,
    command: Task<Change>,
    feedback: String,
}

#[derive(Deserialize)]
struct Trash {
    entries: Vec<TrashEntry>,
}

#[derive(Deserialize)]
struct TrashEntry {
    id: String,
    name: String,
    restorable: bool,
}

pub(super) struct Change {
    pub selected: Option<String>,
    feedback: String,
}

impl BagFiles {
    pub fn sync(
        &mut self,
        cx: &mut Cx,
        root: &WidgetRef,
        api: &Api,
        ready: bool,
        bag: Option<&str>,
    ) -> Option<Change> {
        let change = self.command.poll().and_then(|result| match result {
            Ok(change) => {
                self.feedback = change.feedback.clone();
                self.reload = true;
                Some(change)
            }
            Err(error) => {
                self.feedback = error;
                None
            }
        });
        if let Some(result) = self.list.poll() {
            match result {
                Ok(trash) => {
                    let picker = root.drop_down(cx, ids!(trashed_bags));
                    let selected = self
                        .entries
                        .get(picker.selected_item())
                        .map(|entry| &entry.id);
                    let index = selected
                        .and_then(|id| trash.entries.iter().position(|entry| &entry.id == id))
                        .unwrap_or(0);
                    set_options(
                        cx,
                        &picker,
                        trash.entries.iter().map(|entry| entry.name.clone()),
                        "Recycle bin is empty",
                    );
                    picker.set_disabled_items(
                        cx,
                        trash
                            .entries
                            .iter()
                            .map(|entry| !entry.restorable)
                            .collect(),
                    );
                    picker.set_selected_item(cx, index);
                    self.entries = trash.entries;
                }
                Err(error) => self.feedback = error,
            }
        }
        if self.reload && !self.list.busy() {
            let api = api.clone();
            self.list.spawn(move || api.get("/api/playback/trash"));
            self.reload = false;
        }
        root.widget(cx, ids!(bag_storage))
            .set_visible(cx, self.open);
        set_button(
            cx,
            root,
            ids!(manage_bags),
            if self.open {
                "Hide bag management"
            } else {
                "Manage bags"
            },
            true,
        );
        let ready = ready && !self.command.busy();
        set_button(cx, root, ids!(bag_upload), "Upload ROS bag", ready);
        set_button(
            cx,
            root,
            ids!(recycle_bag),
            "Move selected bag to recycle bin",
            ready && bag.is_some(),
        );
        set_button(
            cx,
            root,
            ids!(restore_bag),
            "Restore selected bag",
            ready && self.entry(cx, root).is_some(),
        );
        update_label(cx, root, ids!(bag_file_status), &self.feedback);
        change
    }

    pub fn actions(
        &mut self,
        cx: &mut Cx,
        root: &WidgetRef,
        actions: &Actions,
        api: &Api,
        ready: bool,
        bag: Option<&str>,
    ) -> bool {
        if root.button(cx, ids!(manage_bags)).clicked(actions) {
            self.open = !self.open;
            self.reload |= self.open;
            return true;
        }
        if !self.open || !ready || self.command.busy() {
            return false;
        }
        if root.button(cx, ids!(bag_upload)).clicked(actions) {
            let folder = root.text_input(cx, ids!(bag_folder)).text();
            let name = root.text_input(cx, ids!(upload_name)).text();
            let api = api.clone();
            self.feedback = "Uploading ROS bag…".to_owned();
            return self
                .command
                .spawn(move || upload(&api, Path::new(folder.trim()), name.trim()));
        }
        if root.button(cx, ids!(recycle_bag)).clicked(actions) {
            if let Some(path) = bag.map(str::to_owned) {
                let api = api.clone();
                self.feedback = "Moving bag to the recycle bin…".to_owned();
                return self.command.spawn(move || recycle(&api, &path));
            }
        }
        if root.button(cx, ids!(restore_bag)).clicked(actions) {
            if let Some(id) = self.entry(cx, root).map(|entry| entry.id.clone()) {
                let api = api.clone();
                self.feedback = "Restoring ROS bag…".to_owned();
                return self.command.spawn(move || restore(&api, &id));
            }
        }
        root.drop_down(cx, ids!(trashed_bags))
            .changed(actions)
            .is_some()
    }

    fn entry(&self, cx: &Cx, root: &WidgetRef) -> Option<&TrashEntry> {
        self.entries
            .get(root.drop_down(cx, ids!(trashed_bags)).selected_item())
            .filter(|entry| entry.restorable)
    }
}

fn recycle(api: &Api, path: &str) -> Result<Change, String> {
    #[derive(Deserialize)]
    struct Recycled {
        name: String,
    }

    let result: Recycled = api.delete("/api/playback/bags", &[("path", path)])?;
    Ok(Change {
        selected: None,
        feedback: format!("Moved {} to the recycle bin", result.name),
    })
}

fn restore(api: &Api, id: &str) -> Result<Change, String> {
    #[derive(Deserialize)]
    struct Restored {
        restored: String,
        name: String,
    }

    let result: Restored = api.post("/api/playback/trash/restore", &[("id", id)], None)?;
    Ok(Change {
        selected: Some(result.restored),
        feedback: format!("Restored {}", result.name),
    })
}

struct Upload {
    name: String,
    files: Vec<(String, PathBuf)>,
    size: u64,
}

fn upload(api: &Api, folder: &Path, name: &str) -> Result<Change, String> {
    #[derive(Deserialize)]
    struct Started {
        token: String,
    }

    #[derive(Deserialize)]
    struct Uploaded {
        path: String,
        name: String,
    }

    let upload = inspect(folder, name)?;
    let size = upload.size.to_string();
    let count = upload.files.len().to_string();
    let started: Started = api.post(
        "/api/playback/uploads",
        &[
            ("name", &upload.name),
            ("size", &size),
            ("files_count", &count),
        ],
        None,
    )?;
    let url = format!("/api/playback/uploads/{}", segment(&started.token));
    let result = (|| {
        for (name, path) in &upload.files {
            api.put_file(&url, &[("path", name)], path)?;
        }
        api.post::<Uploaded>(&format!("{url}/finish"), &[], None)
    })();
    if result.is_err() {
        let _ = api.delete::<Value>(&url, &[]);
    }
    let result = result?;
    Ok(Change {
        selected: Some(result.path),
        feedback: format!("Uploaded {}", result.name),
    })
}

fn inspect(folder: &Path, name: &str) -> Result<Upload, String> {
    fn valid_name(name: &str, limit: usize) -> bool {
        !name.is_empty()
            && name.len() <= limit
            && !name.starts_with('.')
            && name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-' | b'.'))
    }

    if !folder.is_absolute() {
        return Err("Enter the absolute path to a local ROS bag folder.".into());
    }
    let name = if name.is_empty() {
        folder
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default()
    } else {
        name
    };
    if !valid_name(name, 64) {
        return Err(
            "Enter a bag name with up to 64 letters, digits, underscores, dashes or periods."
                .into(),
        );
    }
    let mut files = Vec::new();
    let mut size = 0u64;
    let mut metadata = false;
    let mut storage = false;
    let entries =
        fs::read_dir(folder).map_err(|error| format!("Cannot open the ROS bag folder: {error}"))?;
    for entry in entries {
        let entry = entry.map_err(|error| error.to_string())?;
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let is_metadata = name == "metadata.yaml";
        let is_storage = path
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                matches!(extension.to_ascii_lowercase().as_str(), "db3" | "mcap")
            });
        if !is_metadata && !is_storage {
            continue;
        }
        let info = fs::symlink_metadata(&path).map_err(|error| error.to_string())?;
        if !info.is_file() || info.len() == 0 || !valid_name(name, 128) {
            return Err(format!("Invalid ROS bag file {name}."));
        }
        metadata |= is_metadata;
        storage |= is_storage;
        size = size
            .checked_add(info.len())
            .ok_or("ROS bag exceeds the supported file size.")?;
        files.push((name.to_owned(), path));
    }
    if !metadata || !storage {
        return Err(
            "A ROS bag folder must contain metadata.yaml and at least one .db3 or .mcap file."
                .into(),
        );
    }
    if files.len() > 64 {
        return Err("The ROS bag exceeds the 64-file upload limit.".into());
    }
    files.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    Ok(Upload {
        name: name.to_owned(),
        files,
        size,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        sync::atomic::{AtomicUsize, Ordering},
        thread,
        time::Duration,
    };

    struct TestBag(PathBuf);

    impl TestBag {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let folder = std::env::temp_dir().join(format!(
                "studio-bag-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&folder).unwrap();
            Self(folder)
        }
    }

    impl Drop for TestBag {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn upload_requires_metadata_and_a_supported_file() {
        let bag = TestBag::new();
        fs::write(
            bag.0.join("metadata.yaml"),
            b"rosbag2_bagfile_information: {}",
        )
        .unwrap();
        fs::write(bag.0.join("unrelated.txt"), b"ignored").unwrap();
        assert!(inspect(&bag.0, "example").is_err());
        fs::write(bag.0.join("scan.db3"), b"data").unwrap();
        let upload = inspect(&bag.0, "example").unwrap();
        assert_eq!(
            upload
                .files
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            &["metadata.yaml", "scan.db3"]
        );
        assert!(inspect(&bag.0, "../escape").is_err());
    }

    #[test]
    fn bag_management_uses_the_service_upload_and_recycle_protocol() {
        let bag = TestBag::new();
        fs::write(
            bag.0.join("metadata.yaml"),
            b"rosbag2_bagfile_information: {}",
        )
        .unwrap();
        fs::write(bag.0.join("scan.mcap"), b"mcap data").unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let api = Api::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let server = thread::spawn(move || {
            let replies = [
                r#"{"token":"example-token"}"#,
                "{}",
                "{}",
                r#"{"name":"studio_bag","path":"/bags/studio_bag"}"#,
                r#"{"name":"studio_bag"}"#,
                r#"{"name":"studio_bag","restored":"/bags/studio_bag"}"#,
            ];
            let mut requests = Vec::new();
            for reply in replies {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                let mut parts = line.split_ascii_whitespace();
                let method = parts.next().unwrap().to_owned();
                let url =
                    url::Url::parse(&format!("http://localhost{}", parts.next().unwrap())).unwrap();
                let mut length = 0;
                loop {
                    line.clear();
                    if reader.read_line(&mut line).unwrap() == 0 || line == "\r\n" {
                        break;
                    }
                    if let Some((header, value)) = line.split_once(':') {
                        if header.eq_ignore_ascii_case("Content-Length") {
                            length = value.trim().parse().unwrap();
                        }
                    }
                }
                let mut body = vec![0; length];
                reader.read_exact(&mut body).unwrap();
                requests.push((method, url, body));
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len(),
                )
                .unwrap();
            }
            requests
        });

        let path = "/bags/studio_bag";
        let id = "/bags/.trash/studio bag";
        assert_eq!(
            upload(&api, &bag.0, "studio_bag")
                .unwrap()
                .selected
                .as_deref(),
            Some(path)
        );
        assert!(recycle(&api, path).unwrap().selected.is_none());
        assert_eq!(restore(&api, id).unwrap().selected.as_deref(), Some(path));
        let requests = server.join().unwrap();
        let seen: Vec<_> = requests
            .iter()
            .map(|(method, url, _)| (method.as_str(), url.path()))
            .collect();
        assert_eq!(
            seen,
            [
                ("POST", "/api/playback/uploads"),
                ("PUT", "/api/playback/uploads/example-token"),
                ("PUT", "/api/playback/uploads/example-token"),
                ("POST", "/api/playback/uploads/example-token/finish"),
                ("DELETE", "/api/playback/bags"),
                ("POST", "/api/playback/trash/restore"),
            ]
        );
        assert_eq!(
            requests[0]
                .1
                .query_pairs()
                .find(|(key, _)| key == "files_count")
                .unwrap()
                .1,
            "2"
        );
        assert_eq!(requests[1].2, b"rosbag2_bagfile_information: {}");
        assert_eq!(requests[2].2, b"mcap data");
        assert_eq!(requests[4].1.query_pairs().next().unwrap().1, path);
        assert_eq!(requests[5].1.query_pairs().next().unwrap().1, id);
    }
}
