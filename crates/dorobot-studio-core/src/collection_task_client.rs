//! Desktop REST client for guided collection tasks.

use serde::{Deserialize, Serialize};
use std::{io::Read, time::Duration};
use url::Url;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AtomicStep {
    pub step_index: u32,
    pub label: String,
    pub display: String,
    pub expected_sec: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CollectionTask {
    pub task_id: String,
    pub dataset_id: String,
    pub project: String,
    pub scene: String,
    pub robot_type: String,
    pub device_id: Option<String>,
    pub dataflow_template: String,
    pub target_episodes: u32,
    pub completed_episodes: u32,
    pub abnormal_ratio: f64,
    pub initial_state_desc: String,
    pub reset_countdown_sec: u32,
    pub camera_names: Vec<String>,
    pub atomic_steps: Vec<AtomicStep>,
    pub assignee: Option<String>,
    pub status: String,
}

/// Mirrors the local dataset store's id rule: `^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$`.
fn valid_local_id(id: &str) -> bool {
    id.len() <= 128
        && id.chars().next().is_some_and(|c| c.is_ascii_alphanumeric())
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

impl CollectionTask {
    /// A task created on the operator's machine without Cloud; episodes go to
    /// the local dataset named `task_id`.
    pub fn local(
        task_id: &str,
        device_id: &str,
        robot_type: &str,
        camera_names: Vec<String>,
        step_labels: &[String],
    ) -> Result<CollectionTask, String> {
        if !valid_local_id(task_id) {
            return Err(
                "Task ID must start with a letter or digit and use only letters, digits, '.', '-' or '_' (max 128)"
                    .into(),
            );
        }
        if !valid_local_id(device_id) {
            return Err(
                "Device ID must start with a letter or digit and use only letters, digits, '.', '-' or '_' (max 128)"
                    .into(),
            );
        }
        if step_labels.is_empty() {
            return Err("Enter at least one step".into());
        }
        if camera_names.is_empty() {
            return Err("The robot reports no cameras".into());
        }
        Ok(CollectionTask {
            task_id: task_id.into(),
            dataset_id: task_id.into(),
            project: "local".into(),
            scene: "local".into(),
            robot_type: robot_type.into(),
            device_id: Some(device_id.into()),
            dataflow_template: String::new(),
            target_episodes: 0,
            completed_episodes: 0,
            abnormal_ratio: 0.0,
            initial_state_desc: String::new(),
            reset_countdown_sec: 5,
            camera_names,
            atomic_steps: step_labels
                .iter()
                .enumerate()
                .map(|(i, label)| AtomicStep {
                    step_index: i as u32,
                    label: label.clone(),
                    display: label.clone(),
                    expected_sec: 5.0,
                })
                .collect(),
            assignee: None,
            status: "LOCAL".into(),
        })
    }
}

#[derive(Debug, Deserialize)]
pub struct TaskList {
    pub items: Vec<CollectionTask>,
    pub total: usize,
}

#[derive(Default, Serialize)]
pub struct TaskFilters<'a> {
    pub project: Option<&'a str>,
    pub status: Option<&'a str>,
    pub assignee: Option<&'a str>,
    pub device_id: Option<&'a str>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudRecordFile {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CloudRecord {
    pub record_id: String,
    pub status: String,
    pub manifest_schema: String,
    pub project: String,
    pub scene: String,
    pub device_id: String,
    pub task_id: String,
    #[serde(default)]
    pub repo_id: Option<String>,
    #[serde(default)]
    pub episode_index: Option<i64>,
    #[serde(default)]
    pub num_frames: u64,
    #[serde(default)]
    pub captured_at_ms: f64,
    #[serde(default)]
    pub uploaded_at_ms: f64,
    #[serde(default)]
    pub uploaded_by: String,
    #[serde(default)]
    pub closure_sha256: String,
    #[serde(default)]
    pub total_bytes: u64,
    #[serde(default)]
    pub files: Vec<CloudRecordFile>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct CloudRecordList {
    pub items: Vec<CloudRecord>,
    pub total: usize,
}

#[derive(Default)]
pub struct RecordFilters<'a> {
    pub project: Option<&'a str>,
    pub scene: Option<&'a str>,
    pub device_id: Option<&'a str>,
    pub task_id: Option<&'a str>,
    pub limit: Option<u32>,
    pub offset: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CloudRecordDownload {
    pub bytes: Vec<u8>,
    pub closure_sha256: Option<String>,
    pub archive_sha256: String,
}

#[derive(Debug, thiserror::Error)]
pub enum CloudTaskError {
    #[error("Enter a valid HTTP or HTTPS Cloud URL")]
    InvalidUrl,
    #[error("Enter a Cloud Bearer token")]
    InvalidToken,
    #[error(
        "Cloud returned HTTP {0}. Check the token permissions, task assignment and Cloud address"
    )]
    Http(u16),
    #[error("Cannot reach Cloud. Check the Cloud address and network connection")]
    Unreachable,
    #[error("Cloud returned an invalid collection task response")]
    InvalidResponse,
    #[error("Cloud download exceeded the {limit_bytes}-byte client limit")]
    ResponseTooLarge { limit_bytes: u64 },
    #[error("Downloaded file SHA-256 mismatch: expected {expected}, got {actual}")]
    ChecksumMismatch { expected: String, actual: String },
}

pub struct CloudTaskClient {
    base_url: Url,
    token: String,
    agent: ureq::Agent,
}

fn cloud_origin(input: &str) -> Option<Url> {
    let mut url = Url::parse(input.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") || !url.has_host() {
        return None;
    }
    url.set_username("").ok()?;
    url.set_password(None).ok()?;
    url.set_query(None);
    url.set_fragment(None);
    url.set_path("/");
    Some(url)
}

/// Build the Cloud review tab URL using only the origin and the dataset ID.
pub fn build_reviewer_url(base_url: &str, dataset_id: &str) -> String {
    let Some(mut url) = cloud_origin(base_url) else {
        return String::new();
    };
    url.query_pairs_mut()
        .append_pair("tab", "review")
        .append_pair("dataset_id", dataset_id);
    url.into()
}

impl CloudTaskClient {
    pub fn new(base_url: &str, token: &str) -> Result<Self, CloudTaskError> {
        let base_url = cloud_origin(base_url).ok_or(CloudTaskError::InvalidUrl)?;
        let token = token.trim();
        if token.is_empty() || !token.bytes().all(|byte| byte.is_ascii_graphic()) {
            return Err(CloudTaskError::InvalidToken);
        }
        Ok(Self {
            base_url,
            token: token.into(),
            agent: ureq::AgentBuilder::new()
                .redirects(0)
                .timeout(Duration::from_secs(5))
                .build(),
        })
    }

    pub fn base_url(&self) -> &str {
        self.base_url.as_str()
    }

    pub fn list(&self, filters: &TaskFilters<'_>) -> Result<TaskList, CloudTaskError> {
        let mut url = self.task_url(None);
        for (name, value) in [
            ("project", filters.project),
            ("status", filters.status),
            ("assignee", filters.assignee),
            ("device_id", filters.device_id),
        ] {
            if let Some(value) = value {
                url.query_pairs_mut().append_pair(name, value);
            }
        }
        self.get_url(&url)
    }

    pub fn get(&self, task_id: &str) -> Result<CollectionTask, CloudTaskError> {
        self.get_url(&self.task_url(Some(task_id)))
    }

    pub fn claim(
        &self,
        task_id: &str,
        device_id: &str,
        assignee: Option<&str>,
    ) -> Result<CollectionTask, CloudTaskError> {
        let mut url = self.task_url(Some(task_id));
        url.path_segments_mut().expect("HTTP origin").push("claim");
        let mut body = serde_json::json!({ "device_id": device_id });
        if let Some(assignee) = assignee {
            body["assignee"] = serde_json::Value::String(assignee.into());
        }
        self.decode(
            self.agent
                .post(url.as_str())
                .set("Authorization", &format!("Bearer {}", self.token))
                .set("Content-Type", "application/json")
                .send_string(&body.to_string()),
        )
    }

    pub fn list_records(&self, filters: &RecordFilters<'_>) -> Result<CloudRecordList, CloudTaskError> {
        let mut url = self.record_url(None);
        for (name, value) in [
            ("project", filters.project),
            ("scene", filters.scene),
            ("device_id", filters.device_id),
            ("task_id", filters.task_id),
        ] {
            if let Some(value) = value {
                url.query_pairs_mut().append_pair(name, value);
            }
        }
        if let Some(limit) = filters.limit {
            url.query_pairs_mut()
                .append_pair("limit", &limit.to_string());
        }
        if let Some(offset) = filters.offset {
            url.query_pairs_mut()
                .append_pair("offset", &offset.to_string());
        }
        self.get_url(&url)
    }

    pub fn get_record(&self, record_id: &str) -> Result<CloudRecord, CloudTaskError> {
        self.get_url(&self.record_url(Some(record_id)))
    }

    /// Download the record's tar.gz archive, returning raw bytes, server `X-Closure-SHA256`,
    /// and the locally computed `archive_sha256`. To cryptographically verify individual files
    /// against `CloudRecord.files[].sha256`, use [`Self::download_record_file`].
    pub fn download_record(&self, record_id: &str) -> Result<CloudRecordDownload, CloudTaskError> {
        use sha2::{Digest, Sha256};

        const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
        let mut url = self.record_url(Some(record_id));
        url.path_segments_mut().expect("HTTP origin").push("download");
        let response = match self
            .agent
            .get(url.as_str())
            .set("Authorization", &format!("Bearer {}", self.token))
            .call()
        {
            Ok(response) if response.status() == 200 => response,
            Ok(response) => return Err(CloudTaskError::Http(response.status())),
            Err(ureq::Error::Status(status, _)) => return Err(CloudTaskError::Http(status)),
            Err(ureq::Error::Transport(_)) => return Err(CloudTaskError::Unreachable),
        };
        let closure_sha256 = response.header("X-Closure-SHA256").map(str::to_owned);
        let mut bytes = Vec::new();
        response
            .into_reader()
            .take(MAX_DOWNLOAD_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| CloudTaskError::InvalidResponse)?;
        if bytes.len() as u64 > MAX_DOWNLOAD_BYTES {
            return Err(CloudTaskError::ResponseTooLarge {
                limit_bytes: MAX_DOWNLOAD_BYTES,
            });
        }
        let archive_sha256 = format!("{:x}", Sha256::digest(&bytes));
        Ok(CloudRecordDownload {
            bytes,
            closure_sha256,
            archive_sha256,
        })
    }

    /// Download a single file from a record and verify its computed SHA-256 against `expected_sha256`.
    pub fn download_record_file(
        &self,
        record_id: &str,
        rel_path: &str,
        expected_sha256: &str,
    ) -> Result<Vec<u8>, CloudTaskError> {
        use sha2::{Digest, Sha256};

        const MAX_DOWNLOAD_BYTES: u64 = 256 * 1024 * 1024;
        let mut url = self.record_url(Some(record_id));
        {
            let mut segs = url.path_segments_mut().expect("HTTP origin");
            segs.push("files");
            for part in rel_path.split('/').filter(|p| !p.is_empty()) {
                segs.push(part);
            }
        }
        let response = match self
            .agent
            .get(url.as_str())
            .set("Authorization", &format!("Bearer {}", self.token))
            .call()
        {
            Ok(response) if response.status() == 200 => response,
            Ok(response) => return Err(CloudTaskError::Http(response.status())),
            Err(ureq::Error::Status(status, _)) => return Err(CloudTaskError::Http(status)),
            Err(ureq::Error::Transport(_)) => return Err(CloudTaskError::Unreachable),
        };
        let mut bytes = Vec::new();
        response
            .into_reader()
            .take(MAX_DOWNLOAD_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| CloudTaskError::InvalidResponse)?;
        if bytes.len() as u64 > MAX_DOWNLOAD_BYTES {
            return Err(CloudTaskError::ResponseTooLarge {
                limit_bytes: MAX_DOWNLOAD_BYTES,
            });
        }
        let actual = format!("{:x}", Sha256::digest(&bytes));
        if !actual.eq_ignore_ascii_case(expected_sha256) {
            return Err(CloudTaskError::ChecksumMismatch {
                expected: expected_sha256.to_ascii_lowercase(),
                actual,
            });
        }
        Ok(bytes)
    }

    fn record_url(&self, record_id: Option<&str>) -> Url {
        let mut url = self.base_url.clone();
        url.set_path("/api/v1/records");
        if let Some(record_id) = record_id {
            url.path_segments_mut().expect("HTTP origin").push(record_id);
        }
        url
    }

    fn task_url(&self, task_id: Option<&str>) -> Url {
        let mut url = self.base_url.clone();
        url.set_path("/api/v1/collection-tasks");
        if let Some(task_id) = task_id {
            url.path_segments_mut().expect("HTTP origin").push(task_id);
        }
        url
    }

    fn get_url<T: serde::de::DeserializeOwned>(&self, url: &Url) -> Result<T, CloudTaskError> {
        self.decode(
            self.agent
                .get(url.as_str())
                .set("Authorization", &format!("Bearer {}", self.token))
                .call(),
        )
    }

    fn decode<T: serde::de::DeserializeOwned>(
        &self,
        response: Result<ureq::Response, ureq::Error>,
    ) -> Result<T, CloudTaskError> {
        const MAX_RESPONSE_BYTES: u64 = 8 * 1024 * 1024;
        let response = match response {
            Ok(response) if response.status() == 200 => response,
            Ok(response) => return Err(CloudTaskError::Http(response.status())),
            Err(ureq::Error::Status(status, _)) => return Err(CloudTaskError::Http(status)),
            Err(ureq::Error::Transport(_)) => return Err(CloudTaskError::Unreachable),
        };
        let mut body = Vec::new();
        response
            .into_reader()
            .take(MAX_RESPONSE_BYTES + 1)
            .read_to_end(&mut body)
            .map_err(|_| CloudTaskError::InvalidResponse)?;
        if body.len() as u64 > MAX_RESPONSE_BYTES {
            return Err(CloudTaskError::InvalidResponse);
        }
        serde_json::from_slice(&body).map_err(|_| CloudTaskError::InvalidResponse)
    }
}

#[cfg(test)]
mod tests {

    use super::*;
    use serde_json::json;
    use std::{
        io::{BufRead, BufReader, Read, Write},
        net::TcpListener,
        thread,
    };

    const TASK: &str = r#"{"task_id":"ctask_42","dataset_id":"ctask_42","project":"robotics",
        "scene":"shelf","robot_type":"unitree_g1_23dof_dex1","device_id":"g1-lab-01",
        "dataflow_template":"g1_xr_teleop_record.yml","target_episodes":20,"completed_episodes":2,
        "abnormal_ratio":0.1,"initial_state_desc":"Stand by the table","reset_countdown_sec":5,
        "camera_names":["head_rgb","left_wrist_rgb","right_wrist_rgb"],"atomic_steps":[
        {"step_index":0,"label":"approach","display":"Approach object","expected_sec":3.0}],
        "assignee":"operator","status":"ASSIGNED"}"#;

    #[test]
    fn task_uses_frozen_fields() {
        let task: CollectionTask = serde_json::from_str(TASK).unwrap();
        assert_eq!(task.atomic_steps[0].expected_sec, 3.0);
        assert_eq!(
            serde_json::to_value(task).unwrap(),
            serde_json::from_str::<serde_json::Value>(TASK).unwrap()
        );
    }

    #[test]
    fn reviewer_uses_root_and_encodes_dataset_without_credentials() {
        assert_eq!(
            build_reviewer_url(
                "http://user:secret@cloud:8080/api?token=secret#secret",
                "a&b=?"
            ),
            "http://cloud:8080/?tab=review&dataset_id=a%26b%3D%3F"
        );
        assert_eq!(
            build_reviewer_url(
                "https://user:secret@cloud:9443/api?token=secret#secret",
                "ctask_42"
            ),
            "https://cloud:9443/?tab=review&dataset_id=ctask_42"
        );
        assert_eq!(
            build_reviewer_url("https://cloud/api", "ctask_42"),
            "https://cloud/?tab=review&dataset_id=ctask_42"
        );
        assert!(build_reviewer_url("javascript:alert(1)", "dataset").is_empty());
    }

    #[test]
    fn list_and_claim_use_frozen_paths_and_bearer_header() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            for (expected, reply) in [
                (
                    "GET /api/v1/collection-tasks?project=robotics&device_id=g1-lab-01 HTTP/1.1",
                    format!(r#"{{"items":[{TASK}],"total":1}}"#),
                ),
                (
                    "POST /api/v1/collection-tasks/ctask_42/claim HTTP/1.1",
                    TASK.to_string(),
                ),
            ] {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line.trim_end(), expected);
                let mut auth = false;
                let mut length = 0;
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                    let (name, value) = line.split_once(':').unwrap();
                    if name.eq_ignore_ascii_case("authorization") {
                        auth = value.trim() == "Bearer sample-token";
                    }
                    if name.eq_ignore_ascii_case("content-length") {
                        length = value.trim().parse().unwrap();
                    }
                }
                assert!(auth);
                if expected.starts_with("POST") {
                    let mut body = vec![0; length];
                    reader.read_exact(&mut body).unwrap();
                    assert_eq!(
                        serde_json::from_slice::<serde_json::Value>(&body).unwrap(),
                        json!({"device_id":"g1-lab-01"})
                    );
                }
                write!(stream, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}", reply.len(), reply).unwrap();
            }
        });
        let client = CloudTaskClient::new(&base, "sample-token").unwrap();
        let tasks = client
            .list(&TaskFilters {
                project: Some("robotics"),
                device_id: Some("g1-lab-01"),
                ..Default::default()
            })
            .unwrap();
        assert_eq!(tasks.total, 1);
        assert_eq!(
            client
                .claim(&tasks.items[0].task_id, "g1-lab-01", None)
                .unwrap()
                .dataset_id,
            "ctask_42"
        );
        server.join().unwrap();
    }

    #[test]
    fn local_task_validates_ids_steps_and_cameras() {
        let cams = || vec!["head_rgb".to_string()];
        let steps = vec!["reach".to_string(), "grasp".to_string()];
        let ok = CollectionTask::local("lt1.a-b_c", "dev-1", "generic", cams(), &steps).unwrap();
        assert_eq!(ok.dataset_id, "lt1.a-b_c");
        assert_eq!((ok.project.as_str(), ok.scene.as_str()), ("local", "local"));
        assert_eq!(ok.status, "LOCAL");
        assert_eq!(ok.target_episodes, 0);
        assert_eq!(ok.reset_countdown_sec, 5);
        assert_eq!(ok.assignee, None);
        assert_eq!(ok.device_id.as_deref(), Some("dev-1"));
        assert_eq!(ok.atomic_steps[1].step_index, 1);
        assert_eq!(ok.atomic_steps[1].display, "grasp");
        assert_eq!(ok.atomic_steps[1].expected_sec, 5.0);
        for bad in ["bad id!", "", ".x", "-x", "_x", &"a".repeat(129)] {
            assert!(
                CollectionTask::local(bad, "dev", "g", cams(), &steps).is_err(),
                "{bad}"
            );
            assert!(
                CollectionTask::local("t", bad, "g", cams(), &steps).is_err(),
                "{bad}"
            );
        }
        assert!(CollectionTask::local(&"a".repeat(128), "dev", "g", cams(), &steps).is_ok());
        assert!(CollectionTask::local("t", "dev", "g", cams(), &[]).is_err());
        assert!(CollectionTask::local("t", "dev", "g", Vec::new(), &steps).is_err());
    }

    #[test]
    fn list_get_and_download_records_verify_file_sha_and_reject_tamper() {
        use sha2::{Digest, Sha256};

        let file_body = b"verified-meta-info-json";
        let file_sha = format!("{:x}", Sha256::digest(file_body));
        let record_json = format!(
            r#"{{"record_id":"rec_001","status":"REGISTERED","manifest_schema":"dorobot.upload-manifest/v1","project":"pilot1","scene":"retail_shelf","device_id":"g1-lab-01","task_id":"ctask_42","repo_id":"dorobot/g1","episode_index":0,"num_frames":30,"captured_at_ms":1000.0,"uploaded_at_ms":2000.0,"uploaded_by":"robot_device","closure_sha256":"abc123","total_bytes":{},"files":[{{"path":"meta/info.json","bytes":{},"sha256":"{file_sha}"}}]}}"#,
            file_body.len(),
            file_body.len()
        );
        let archive_body = b"fake-tar-gz-bytes";
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = thread::spawn(move || {
            let cases: Vec<(&str, Vec<u8>, &str, Option<&str>)> = vec![
                (
                    "GET /api/v1/records?project=pilot1&scene=retail_shelf&device_id=g1-lab-01&task_id=ctask_42&limit=10&offset=0 HTTP/1.1",
                    format!(r#"{{"items":[{record_json}],"total":1}}"#).into_bytes(),
                    "application/json",
                    None,
                ),
                (
                    "GET /api/v1/records/rec_001 HTTP/1.1",
                    record_json.as_bytes().to_vec(),
                    "application/json",
                    None,
                ),
                (
                    "GET /api/v1/records/rec_001/download HTTP/1.1",
                    archive_body.to_vec(),
                    "application/gzip",
                    Some("abc123"),
                ),
                (
                    "GET /api/v1/records/rec_001/files/meta/info.json HTTP/1.1",
                    file_body.to_vec(),
                    "application/octet-stream",
                    None,
                ),
                (
                    "GET /api/v1/records/rec_001/files/meta/info.json HTTP/1.1",
                    b"tampered-bytes".to_vec(),
                    "application/octet-stream",
                    None,
                ),
            ];
            for (expected, body, ctype, closure) in cases {
                let (mut stream, _) = listener.accept().unwrap();
                stream
                    .set_read_timeout(Some(std::time::Duration::from_secs(3)))
                    .unwrap();
                let mut reader = BufReader::new(&mut stream);
                let mut line = String::new();
                reader.read_line(&mut line).unwrap();
                assert_eq!(line.trim_end(), expected);
                loop {
                    line.clear();
                    reader.read_line(&mut line).unwrap();
                    if line.trim().is_empty() {
                        break;
                    }
                }
                let extra = closure
                    .map(|h| format!("X-Closure-SHA256: {h}\r\n"))
                    .unwrap_or_default();
                write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {ctype}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                )
                .unwrap();
                stream.write_all(&body).unwrap();
            }
        });
        let client = CloudTaskClient::new(&base, "sample-token").unwrap();
        let listed = client
            .list_records(&RecordFilters {
                project: Some("pilot1"),
                scene: Some("retail_shelf"),
                device_id: Some("g1-lab-01"),
                task_id: Some("ctask_42"),
                limit: Some(10),
                offset: Some(0),
            })
            .unwrap();
        assert_eq!(listed.total, 1);
        assert_eq!(listed.items[0].record_id, "rec_001");
        let detail = client.get_record("rec_001").unwrap();
        assert_eq!(detail.closure_sha256, "abc123");
        let dl = client.download_record("rec_001").unwrap();
        assert_eq!(dl.bytes, archive_body);
        assert_eq!(dl.closure_sha256.as_deref(), Some("abc123"));
        assert_eq!(dl.archive_sha256.len(), 64);
        let ok_file = client
            .download_record_file("rec_001", "meta/info.json", &file_sha)
            .unwrap();
        assert_eq!(ok_file, file_body);
        let err = client
            .download_record_file("rec_001", "meta/info.json", &file_sha)
            .unwrap_err();
        assert!(matches!(err, CloudTaskError::ChecksumMismatch { .. }));
        server.join().unwrap();
    }
}
