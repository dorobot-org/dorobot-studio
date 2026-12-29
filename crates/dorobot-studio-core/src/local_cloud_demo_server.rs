//! Loopback-only (`127.0.0.1:0`) in-process test server implementing the exact
//! `dorobot-cloud` `/api/v1/*` isomorphic wire contract for offline development and demos.
//!
//! Never auto-started on Studio cold boot. Uses pure-Rust PBKDF2-HMAC-SHA256 (`sha2::Sha256`)
//! and constant-time comparison (`ct_eq`) — zero C crypto or new crate dependencies.

use crate::collection_task_client::{
    AtomicStep, CloudCollectionTask, CloudEpisodeMeta, CloudProject, CloudRecord, CloudRecordList,
    CollectionTask, CommitEditsRequest, CommitEditsResponse, CreateCollectionTaskEnvelope,
    DatasetLeaseInfo, DatasetManifest, EditConflictItem, EpisodeEditPatch,
    MAX_CREATE_TASK_BYTES,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use uuid::Uuid;

pub const MAX_EPISODE_UPLOAD_BYTES: usize = 512 * 1024 * 1024;
pub const MAX_EPISODE_MULTIPART_OVERHEAD_BYTES: usize = 64 * 1024;

fn tar_checksum_valid(hdr: &[u8]) -> bool {
    if hdr.len() < 512 {
        return false;
    }
    let cksum_str = match std::str::from_utf8(&hdr[148..156]) {
        Ok(s) => s.trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace()),
        Err(_) => return false,
    };
    let Ok(expected) = u32::from_str_radix(cksum_str, 8) else {
        return false;
    };
    let actual: u32 = hdr
        .iter()
        .enumerate()
        .map(|(i, &b)| if (148..156).contains(&i) { b' ' as u32 } else { b as u32 })
        .sum();
    actual == expected
}

fn parse_tar_octal(field: &[u8]) -> Result<usize, String> {
    let s = std::str::from_utf8(field)
        .map_err(|_| "non-UTF8 tar octal field".to_string())?
        .trim_matches(|c: char| c == '\0' || c.is_ascii_whitespace());
    if s.is_empty() {
        return Ok(0);
    }
    usize::from_str_radix(s, 8).map_err(|_| format!("malformed tar octal size: {s:?}"))
}

fn normalize_tar_entry_path(raw: &str) -> Result<String, String> {
    let mut s = raw.replace('\\', "/");
    while let Some(rest) = s.strip_prefix("./") {
        s = rest.to_string();
    }
    while let Some(rest) = s.strip_prefix('/') {
        s = rest.to_string();
    }
    if s.split('/').any(|seg| seg == "..") {
        return Err(format!("tar entry contains path traversal: {raw:?}"));
    }
    Ok(s)
}

fn parse_pax_path(data: &[u8]) -> Result<Option<String>, String> {
    let mut pos = 0usize;
    let mut found = None;
    while pos < data.len() {
        let Some(sp) = data[pos..].iter().position(|&b| b == b' ') else {
            return Err("malformed PAX extended header record".into());
        };
        let len_str = std::str::from_utf8(&data[pos..pos + sp])
            .map_err(|_| "non-UTF8 PAX length".to_string())?;
        let rec_len: usize = len_str
            .parse()
            .map_err(|_| format!("invalid PAX record length: {len_str:?}"))?;
        if rec_len <= sp + 1 || pos.checked_add(rec_len).is_none_or(|end| end > data.len()) {
            return Err("truncated PAX extended header record".into());
        }
        let rec = &data[pos + sp + 1..pos + rec_len];
        let rec_str = std::str::from_utf8(rec)
            .map_err(|_| "non-UTF8 PAX record payload".to_string())?
            .trim_end_matches('\n');
        if let Some(val) = rec_str.strip_prefix("path=") {
            found = Some(val.to_string());
        }
        pos += rec_len;
    }
    Ok(found)
}

/// Complete tar provenance scanner supporting USTAR `prefix`, GNU `././@LongLink`, and PAX `path`.
/// Returns `Ok(None)` for non-tar synthetic upload payloads or valid tars without provenance.
/// Fails closed (`Err`) on truncated tars, invalid checksums, malformed octal sizes, duplicate
/// `dorobot_episode_provenance.json` entries, or invalid provenance JSON/types.
fn scan_tar_provenance(tar_bytes: &[u8]) -> Result<Option<serde_json::Value>, String> {
    if tar_bytes.len() < 512 {
        return Ok(None);
    }
    let first = &tar_bytes[0..512];
    if first.iter().all(|&b| b == 0) {
        return Ok(None);
    }
    if &first[257..262] != b"ustar" {
        return Ok(None);
    }
    if !tar_checksum_valid(first) {
        return Err("invalid tar header checksum".into());
    }
    let mut offset = 0usize;
    let mut gnu_long_name: Option<String> = None;
    let mut pax_path: Option<String> = None;
    let mut found_prov: Option<serde_json::Value> = None;
    while offset < tar_bytes.len() {
        let end_hdr = offset
            .checked_add(512)
            .ok_or_else(|| "tar header offset overflow".to_string())?;
        if end_hdr > tar_bytes.len() {
            return Err("truncated tar header".into());
        }
        let hdr = &tar_bytes[offset..end_hdr];
        if hdr.iter().all(|&b| b == 0) {
            break;
        }
        if !tar_checksum_valid(hdr) {
            return Err("invalid tar header checksum".into());
        }
        let size = parse_tar_octal(&hdr[124..136])?;
        let typeflag = hdr[156];
        let data_start = end_hdr;
        let data_end = data_start
            .checked_add(size)
            .ok_or_else(|| "tar entry size overflow".to_string())?;
        if data_end > tar_bytes.len() {
            return Err("truncated tar entry payload".into());
        }
        let payload = &tar_bytes[data_start..data_end];
        let padded = (size.checked_add(511).ok_or_else(|| "tar pad overflow".to_string())?) & !511;
        offset = data_start
            .checked_add(padded)
            .ok_or_else(|| "tar next offset overflow".to_string())?;

        if typeflag == b'L' {
            let s = std::str::from_utf8(payload)
                .map_err(|_| "non-UTF8 GNU LongLink name".to_string())?
                .trim_end_matches('\0');
            gnu_long_name = Some(s.to_string());
            continue;
        }
        if typeflag == b'x' {
            if let Some(p) = parse_pax_path(payload)? {
                pax_path = Some(p);
            }
            continue;
        }
        let raw_name = if let Some(p) = pax_path.take() {
            let _ = gnu_long_name.take();
            p
        } else if let Some(l) = gnu_long_name.take() {
            l
        } else {
            let name_raw = &hdr[0..100];
            let name_end = name_raw.iter().position(|&b| b == 0).unwrap_or(100);
            let base = std::str::from_utf8(&name_raw[..name_end])
                .map_err(|_| "non-UTF8 tar entry name".to_string())?;
            let pref_raw = &hdr[345..500];
            let pref_end = pref_raw.iter().position(|&b| b == 0).unwrap_or(155);
            let pref = std::str::from_utf8(&pref_raw[..pref_end])
                .map_err(|_| "non-UTF8 tar entry prefix".to_string())?;
            if pref.is_empty() {
                base.to_string()
            } else {
                format!("{pref}/{base}")
            }
        };
        let norm = normalize_tar_entry_path(&raw_name)?;
        if norm == "dorobot_episode_provenance.json" {
            if found_prov.is_some() {
                return Err("duplicate dorobot_episode_provenance.json entry in tar".into());
            }
            found_prov = Some(validate_episode_provenance_json(payload)?);
        }
    }
    Ok(found_prov)
}

fn validate_episode_provenance_json(raw: &[u8]) -> Result<serde_json::Value, String> {
    let prov: serde_json::Value =
        serde_json::from_slice(raw).map_err(|e| format!("invalid provenance JSON: {e}"))?;
    if !prov.is_object() {
        return Err("provenance must be a JSON object".into());
    }
    if prov.get("episode_index").and_then(|v| v.as_u64()).is_none() {
        return Err("provenance missing u64 episode_index".into());
    }
    for bool_key in ["shared_data_bucket", "data_cropped_to_episode"] {
        if let Some(v) = prov.get(bool_key) {
            if !v.is_boolean() {
                return Err(format!("provenance {bool_key} must be a boolean"));
            }
        }
    }
    if let Some(slices_val) = prov.get("video_slices") {
        if !slices_val.is_null() {
            let Some(slices) = slices_val.as_object() else {
                return Err("provenance video_slices must be a JSON object".into());
            };
            for (cam, entry) in slices {
                let Some(obj) = entry.as_object() else {
                    return Err(format!("video_slices.{cam} must be a JSON object"));
                };
                if !obj
                    .get("path")
                    .and_then(|v| v.as_str())
                    .is_some_and(|p| !p.trim().is_empty())
                {
                    return Err(format!("video_slices.{cam} missing non-empty path"));
                }
                let from_ts = obj
                    .get("from_timestamp_s")
                    .and_then(|v| v.as_f64())
                    .ok_or_else(|| format!("video_slices.{cam} missing from_timestamp_s"))?;
                let to_ts = obj
                    .get("to_timestamp_s")
                    .and_then(|v| v.as_f64())
                    .ok_or_else(|| format!("video_slices.{cam} missing to_timestamp_s"))?;
                if !from_ts.is_finite() || !to_ts.is_finite() || from_ts < 0.0 || to_ts < from_ts {
                    return Err(format!(
                        "video_slices.{cam} has invalid range [{from_ts}, {to_ts}]"
                    ));
                }
            }
        }
    }
    Ok(prov)
}
const PBKDF2_ITERS: u32 = 100_000;
const SESSION_TTL_MS: f64 = 43_200_000.0; // 12h
const DEFAULT_LEASE_TTL_MS: u64 = 60_000;

#[derive(Clone)]
struct DemoUser {
    username: String,
    salt: [u8; 16],
    pw_hash: [u8; 32],
    role: String,
    projects: Vec<String>,
}

#[derive(Clone)]
struct SessionPrincipal {
    subject: String,
    role: String,
    projects: Vec<String>,
    expires_at_ms: f64,
}

#[derive(Clone)]
struct DemoDatasetState {
    revision: u64,
    episodes: Vec<CloudEpisodeMeta>,
    lease: Option<DatasetLeaseInfo>,
}

impl Default for DemoDatasetState {
    fn default() -> Self {
        Self {
            revision: 1,
            episodes: Vec::new(),
            lease: None,
        }
    }
}

struct DemoState {
    users: HashMap<String, DemoUser>,
    sessions: HashMap<String, SessionPrincipal>,
    projects: HashMap<String, CloudProject>,
    project_order: Vec<String>,
    tasks: HashMap<String, CloudCollectionTask>,
    task_order: Vec<String>,
    create_idem: HashMap<String, String>,
    records: HashMap<String, (CloudRecord, Vec<u8>)>,
    record_order: Vec<String>,
    upload_idem: HashMap<String, String>,
    datasets: HashMap<String, DemoDatasetState>,
}

impl DemoState {
    fn new_seeded(bootstrap_token: &str) -> Self {
        let mut users = HashMap::new();
        for (user, pass, role, salt_byte) in [
            ("dora", "dora123", "developer", 0x41u8),
            ("bob", "bob123", "developer", 0x42u8),
        ] {
            let salt = [salt_byte; 16];
            let pw_hash = pbkdf2_hmac_sha256(pass.as_bytes(), &salt, PBKDF2_ITERS);
            users.insert(
                user.to_string(),
                DemoUser {
                    username: user.to_string(),
                    salt,
                    pw_hash,
                    role: role.to_string(),
                    projects: vec!["g1-tabletop".into(), "pilot1".into(), "default".into()],
                },
            );
        }
        let mut sessions = HashMap::new();
        sessions.insert(
            bootstrap_token.to_string(),
            SessionPrincipal {
                subject: "local-bootstrap".into(),
                role: "admin".into(),
                projects: vec!["g1-tabletop".into(), "pilot1".into(), "default".into()],
                expires_at_ms: now_ms() + SESSION_TTL_MS * 365.0,
            },
        );
        let mut projects = HashMap::new();
        let mut project_order = Vec::new();
        for (pid, name) in [
            ("g1-tabletop", "G1 桌面抓放"),
            ("pilot1", "Pilot-1 协同采训"),
            ("default", "默认项目"),
        ] {
            project_order.push(pid.to_string());
            projects.insert(
                pid.to_string(),
                CloudProject {
                    project_id: pid.to_string(),
                    name: name.to_string(),
                    description: String::new(),
                    archived: false,
                    created_by: Some("dora".into()),
                    task_count: 0,
                },
            );
        }
        let mut tasks = HashMap::new();
        let mut task_order = Vec::new();
        let mut datasets = HashMap::new();
        let sample_tasks = [
            CloudCollectionTask {
                task: CollectionTask {
                    task_id: "cloud-sample-g1-sorting-01".into(),
                    dataset_id: "cloud-sample-g1-sorting-01".into(),
                    project: "g1-tabletop".into(),
                    scene: "g1-dex1-tabletop-sim-scene@1".into(),
                    robot_type: "unitree_g1_23dof_dex1".into(),
                    device_id: Some("g1-dex1-sim-device@1".into()),
                    dataflow_template: "g1_sim_vr_collect.yml".into(),
                    target_episodes: 5,
                    completed_episodes: 0,
                    abnormal_ratio: 0.0,
                    initial_state_desc: "[内置示例] 将桌面红方块分拣至收纳篮（bob 发布，可由 dora 领取）".into(),
                    reset_countdown_sec: 3,
                    camera_names: vec![
                        "head_rgb".into(),
                        "left_wrist_rgb".into(),
                        "right_wrist_rgb".into(),
                    ],
                    atomic_steps: vec![
                        AtomicStep { step_index: 0, label: "approach".into(), display: "接近目标".into(), expected_sec: 4.0 },
                        AtomicStep { step_index: 1, label: "grasp".into(), display: "夹取红方块".into(), expected_sec: 5.0 },
                        AtomicStep { step_index: 2, label: "place".into(), display: "放入收纳篮".into(), expected_sec: 4.0 },
                    ],
                    assignee: None,
                    status: "PENDING".into(),
                },
                created_by: Some("bob".into()),
                environment_mode: Some("sim".into()),
                revision: Some(1),
            },
            CloudCollectionTask {
                task: CollectionTask {
                    task_id: "cloud-sample-g1-handover-02".into(),
                    dataset_id: "cloud-sample-g1-handover-02".into(),
                    project: "pilot1".into(),
                    scene: "g1-warehouse-nav-pick@1".into(),
                    robot_type: "unitree_g1_23dof_dex1".into(),
                    device_id: Some("g1-dex1-sim-device@1".into()),
                    dataflow_template: "g1_sim_vr_collect.yml".into(),
                    target_episodes: 5,
                    completed_episodes: 2,
                    abnormal_ratio: 0.0,
                    initial_state_desc: "[内置示例] 仓储走位与双臂交接（dora 发布，bob 已领取）".into(),
                    reset_countdown_sec: 3,
                    camera_names: vec![
                        "head_rgb".into(),
                        "left_wrist_rgb".into(),
                        "right_wrist_rgb".into(),
                    ],
                    atomic_steps: vec![
                        AtomicStep { step_index: 0, label: "navigate".into(), display: "导航到位".into(), expected_sec: 6.0 },
                        AtomicStep { step_index: 1, label: "stillness".into(), display: "确认静止".into(), expected_sec: 1.0 },
                        AtomicStep { step_index: 2, label: "handover".into(), display: "双臂交接".into(), expected_sec: 5.0 },
                    ],
                    assignee: Some("bob".into()),
                    status: "IN_PROGRESS".into(),
                },
                created_by: Some("dora".into()),
                environment_mode: Some("sim".into()),
                revision: Some(2),
            },
        ];
        for ct in sample_tasks {
            let tid = ct.task.task_id.clone();
            if let Some(proj) = projects.get_mut(&ct.task.project) {
                proj.task_count += 1;
            }
            datasets.entry(tid.clone()).or_default();
            task_order.push(tid.clone());
            tasks.insert(tid, ct);
        }
        Self {
            users,
            sessions,
            projects,
            project_order,
            tasks,
            task_order,
            create_idem: HashMap::new(),
            records: HashMap::new(),
            record_order: Vec::new(),
            upload_idem: HashMap::new(),
            datasets,
        }
    }
}

#[derive(Deserialize)]
struct LoginBody {
    username: String,
    password: String,
}

#[derive(Deserialize)]
struct CreateProjectBody {
    project_id: String,
    name: String,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize)]
struct PatchProjectBody {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    archived: Option<bool>,
}

#[derive(Deserialize)]
struct ClaimBody {
    device_id: String,
    #[serde(default)]
    assignee: Option<String>,
}

#[derive(Deserialize)]
struct UnclaimBody {
    #[serde(default)]
    base_revision: Option<u64>,
}

#[derive(Deserialize)]
struct PatchTaskBody {
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    scene: Option<String>,
    #[serde(default)]
    target_episodes: Option<u32>,
    #[serde(default)]
    initial_state_desc: Option<String>,
    #[serde(default)]
    abnormal_ratio: Option<f64>,
    #[serde(default)]
    reset_countdown_sec: Option<u32>,
    #[serde(default)]
    base_revision: Option<u64>,
}

#[derive(Deserialize)]
struct LeaseBody {
    #[serde(default)]
    lease_id: Option<String>,
    #[serde(default)]
    ttl_ms: Option<u64>,
}

pub struct LocalCloudDemoServer {
    base_url: String,
    token: String,
    port: u16,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for LocalCloudDemoServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalCloudDemoServer")
            .field("base_url", &self.base_url)
            .field("token", &"[REDACTED]")
            .finish()
    }
}

pub fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    let mut diff = a.len() ^ b.len();
    for i in 0..a.len().min(b.len()) {
        diff |= (a[i] ^ b[i]) as usize;
    }
    diff == 0
}

fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK: usize = 64;
    let mut k_pad = [0u8; BLOCK];
    if key.len() > BLOCK {
        let digest = Sha256::digest(key);
        k_pad[..32].copy_from_slice(&digest);
    } else {
        k_pad[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= k_pad[i];
        opad[i] ^= k_pad[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let out = outer.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

fn pbkdf2_hmac_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut msg = Vec::with_capacity(salt.len() + 4);
    msg.extend_from_slice(salt);
    msg.extend_from_slice(&1u32.to_be_bytes());
    let mut u = hmac_sha256(password, &msg);
    let mut t = u;
    for _ in 1..iterations {
        u = hmac_sha256(password, &u);
        for i in 0..32 {
            t[i] ^= u[i];
        }
    }
    t
}

fn now_ms() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

fn parse_query(raw: &str) -> HashMap<String, String> {
    url::form_urlencoded::parse(raw.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect()
}

fn parse_cookie_token(cookie_header: Option<&str>) -> Option<String> {
    let raw = cookie_header?;
    for part in raw.split(';') {
        if let Some((k, v)) = part.trim().split_once('=') {
            if k.trim() == "dorobot_session" && !v.trim().is_empty() {
                return Some(v.trim().to_string());
            }
        }
    }
    None
}

fn parse_if_match_rev(header: Option<&str>) -> Option<u64> {
    let raw = header?.trim().trim_matches('"');
    let stripped = raw.strip_prefix("rev-").unwrap_or(raw);
    stripped.parse::<u64>().ok()
}

fn extract_multipart_archive(content_type: &str, body: &[u8]) -> Result<Vec<u8>, String> {
    let Some(b_pos) = content_type.to_ascii_lowercase().find("boundary=") else {
        return Ok(body.to_vec());
    };
    let boundary_raw = &content_type[b_pos + 9..];
    let boundary = boundary_raw
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .trim_matches('"');
    if boundary.is_empty() {
        return Err("missing multipart boundary".into());
    }
    let delim = format!("--{boundary}").into_bytes();
    // O(1) fast path for single-part multipart uploads (avoids scanning 100+ MiB bodies byte-by-byte).
    if body.starts_with(&delim) {
        let mut cursor0 = delim.len();
        if body[cursor0..].starts_with(b"\r\n") {
            cursor0 += 2;
        } else if body[cursor0..].starts_with(b"\n") {
            cursor0 += 1;
        }
        let hdr_scan_end = body.len().min(cursor0 + 4096);
        if let Some(hdr_end_rel) = find_bytes(&body[cursor0..hdr_scan_end], b"\r\n\r\n") {
            let hdrs = String::from_utf8_lossy(&body[cursor0..cursor0 + hdr_end_rel]).to_ascii_lowercase();
            let data_start = cursor0 + hdr_end_rel + 4;
            if hdrs.contains("name=\"archive\"") {
                let closing_variants = [
                    format!("\r\n--{boundary}--\r\n"),
                    format!("\r\n--{boundary}--"),
                    format!("\n--{boundary}--\n"),
                    format!("\n--{boundary}--"),
                ];
                for suffix in &closing_variants {
                    if let Some(stripped) = body.strip_suffix(suffix.as_bytes()) {
                        if stripped.len() >= data_start {
                            let tail_start = stripped.len().saturating_sub(256 + delim.len());
                            if find_bytes(&stripped[tail_start..], b"Content-Disposition:").is_none() {
                                return Ok(stripped[data_start..].to_vec());
                            }
                        }
                    }
                }
            }
        }
    }
    let mut cursor = 0usize;
    while let Some(rel) = find_bytes(&body[cursor..], &delim) {
        let start = cursor + rel + delim.len();
        if body[start..].starts_with(b"--") {
            break;
        }
        let part_start = if body[start..].starts_with(b"\r\n") {
            start + 2
        } else if body[start..].starts_with(b"\n") {
            start + 1
        } else {
            start
        };
        let next_rel = find_bytes(&body[part_start..], &delim).unwrap_or(body.len() - part_start);
        let part = &body[part_start..part_start + next_rel];
        if let Some(hdr_end) = find_bytes(part, b"\r\n\r\n") {
            let hdrs = String::from_utf8_lossy(&part[..hdr_end]).to_ascii_lowercase();
            let data = &part[hdr_end + 4..];
            let trimmed = data
                .strip_suffix(b"\r\n")
                .or_else(|| data.strip_suffix(b"\n"))
                .unwrap_or(data);
            if hdrs.contains("name=\"archive\"") {
                return Ok(trimmed.to_vec());
            }
        }
        cursor = part_start + next_rel;
    }
    Err("missing multipart field name=\"archive\"".into())
}

fn find_bytes(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    let first = *needle.first()?;
    if haystack.len() < needle.len() {
        return None;
    }
    let mut offset = 0usize;
    let limit = haystack.len() - needle.len() + 1;
    while offset < limit {
        let rel = haystack[offset..limit].iter().position(|&b| b == first)?;
        let pos = offset + rel;
        if &haystack[pos..pos + needle.len()] == needle {
            return Some(pos);
        }
        offset = pos + 1;
    }
    None
}

fn html_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn write_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) {
    let mut head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}

fn write_json(stream: &mut TcpStream, status: &str, value: &serde_json::Value) {
    let bytes = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    write_response(stream, status, "application/json", &[], &bytes);
}

fn write_json_headers(
    stream: &mut TcpStream,
    status: &str,
    extra_headers: &[(&str, &str)],
    value: &serde_json::Value,
) {
    let bytes = serde_json::to_vec(value).unwrap_or_else(|_| b"{}".to_vec());
    write_response(stream, status, "application/json", extra_headers, &bytes);
}

fn resolve_principal(
    state: &DemoState,
    auth_header: Option<&str>,
    cookie_header: Option<&str>,
) -> Option<(String, SessionPrincipal)> {
    let provided = auth_header
        .and_then(|h| h.strip_prefix("Bearer "))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .or_else(|| parse_cookie_token(cookie_header))?;
    let now = now_ms();
    for (tok, principal) in &state.sessions {
        if ct_eq(provided.as_bytes(), tok.as_bytes()) && principal.expires_at_ms > now {
            return Some((tok.clone(), principal.clone()));
        }
    }
    None
}

fn handle_client(mut stream: TcpStream, state: &Arc<Mutex<DemoState>>) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(s) => s,
        Err(_) => return,
    });
    let mut req_line = String::new();
    if reader.read_line(&mut req_line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = req_line.trim_end().split_whitespace();
    let (Some(method), Some(target)) = (parts.next(), parts.next()) else {
        write_json(
            &mut stream,
            "400 Bad Request",
            &serde_json::json!({"error_code": "E_CLOUD_INVALID_URL"}),
        );
        return;
    };
    let (path, query_str) = match target.split_once('?') {
        Some((p, q)) => (p, q),
        None => (target, ""),
    };
    let query = parse_query(query_str);

    let mut content_len = 0usize;
    let mut auth_header: Option<String> = None;
    let mut cookie_header: Option<String> = None;
    let mut idem_key: Option<String> = None;
    let mut if_match: Option<String> = None;
    let mut content_type = String::new();
    loop {
        let mut h = String::new();
        if reader.read_line(&mut h).unwrap_or(0) == 0 || h == "\r\n" || h == "\n" {
            break;
        }
        if let Some((k, v)) = h.split_once(':') {
            let val = v.trim();
            if k.eq_ignore_ascii_case("content-length") {
                content_len = val.parse().unwrap_or(0);
            } else if k.eq_ignore_ascii_case("authorization") {
                auth_header = Some(val.to_string());
            } else if k.eq_ignore_ascii_case("cookie") {
                cookie_header = Some(val.to_string());
            } else if k.eq_ignore_ascii_case("x-idempotency-key") && !val.is_empty() {
                idem_key = Some(val.to_string());
            } else if k.eq_ignore_ascii_case("if-match") && !val.is_empty() {
                if_match = Some(val.to_string());
            } else if k.eq_ignore_ascii_case("content-type") {
                content_type = val.to_string();
            }
        }
    }

    // Browser-readable local HTML reviewer tab.
    if method == "GET" && path == "/" {
        let ds_filter = query.get("dataset_id").map(String::as_str).unwrap_or("");
        let g = state.lock().unwrap_or_else(|e| e.into_inner());
        let mut rows = String::new();
        for rid in &g.record_order {
            if let Some((rec, _)) = g.records.get(rid) {
                if !ds_filter.is_empty()
                    && rec.task_id != ds_filter
                    && g.tasks
                        .get(&rec.task_id)
                        .is_none_or(|t| t.task.dataset_id != ds_filter)
                {
                    continue;
                }
                rows.push_str(&format!(
                    "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td><td><code>{}</code></td></tr>",
                    html_escape(&rec.record_id),
                    html_escape(&rec.task_id),
                    html_escape(&rec.device_id),
                    rec.num_frames,
                    html_escape(&rec.closure_sha256),
                ));
            }
        }
        let html = format!(
            "<!doctype html><html><head><meta charset='utf-8'><title>Local Cloud Reviewer</title></head>\
             <body><div style='background:#fff3d6;color:#7a4b00;padding:12px;font-weight:bold'>\
             LOCAL TEST SERVER — NOT FORMAL CLOUD EVIDENCE</div>\
             <h2>Dataset: {}</h2>\
             <table border='1' cellpadding='6'><tr><th>Record</th><th>Task</th><th>Device</th><th>Frames</th><th>SHA-256</th></tr>{rows}</table>\
             </body></html>",
            html_escape(ds_filter)
        );
        write_response(&mut stream, "200 OK", "text/html; charset=utf-8", &[], html.as_bytes());
        return;
    }

    // Unauthenticated health probe (capability discovery).
    if path == "/health" && method == "GET" {
        write_json(
            &mut stream,
            "200 OK",
            &serde_json::json!({
                "ok": true,
                "local_test_server": true,
                "version": "0.1.0",
                "capabilities": ["auth_login", "projects", "edit_leases", "optimistic_commit"],
                "max_episode_upload_bytes": MAX_EPISODE_UPLOAD_BYTES
            }),
        );
        return;
    }

    let max_body = if path.ends_with("/episodes") && method == "POST" {
        MAX_EPISODE_UPLOAD_BYTES.saturating_add(MAX_EPISODE_MULTIPART_OVERHEAD_BYTES)
    } else {
        MAX_CREATE_TASK_BYTES
    };
    if content_len > max_body {
        write_json(
            &mut stream,
            "413 Payload Too Large",
            &serde_json::json!({"error_code": "E_CLOUD_PAYLOAD_TOO_LARGE"}),
        );
        return;
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 && reader.read_exact(&mut body).is_err() {
        write_json(
            &mut stream,
            "400 Bad Request",
            &serde_json::json!({"error_code": "E_CLOUD_INVALID_RESPONSE"}),
        );
        return;
    }

    // POST /api/v1/auth/login (unauthenticated username/password login)
    if method == "POST" && path == "/api/v1/auth/login" {
        let Ok(req) = serde_json::from_slice::<LoginBody>(&body) else {
            write_json(
                &mut stream,
                "422 Unprocessable Entity",
                &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED"}),
            );
            return;
        };
        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(user) = g.users.get(req.username.trim()).cloned() else {
            write_json(
                &mut stream,
                "401 Unauthorized",
                &serde_json::json!({"error_code": "E_AUTH_INVALID_CREDENTIALS", "detail": "Invalid username or password"}),
            );
            return;
        };
        let got_hash = pbkdf2_hmac_sha256(req.password.as_bytes(), &user.salt, PBKDF2_ITERS);
        if !ct_eq(&got_hash, &user.pw_hash) {
            write_json(
                &mut stream,
                "401 Unauthorized",
                &serde_json::json!({"error_code": "E_AUTH_INVALID_CREDENTIALS", "detail": "Invalid username or password"}),
            );
            return;
        }
        let token = format!("drc_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let expires_at_ms = now_ms() + SESSION_TTL_MS;
        g.sessions.insert(
            token.clone(),
            SessionPrincipal {
                subject: user.username.clone(),
                role: user.role.clone(),
                projects: user.projects.clone(),
                expires_at_ms,
            },
        );
        let cookie = format!(
            "dorobot_session={token}; HttpOnly; SameSite=Lax; Path=/; Max-Age=43200"
        );
        write_json_headers(
            &mut stream,
            "200 OK",
            &[("Set-Cookie", cookie.as_str())],
            &serde_json::json!({
                "token": token,
                "subject": user.username,
                "role": user.role,
                "projects": user.projects,
                "expires_at_ms": expires_at_ms,
            }),
        );
        return;
    }

    // All remaining /api/v1/* endpoints require valid Bearer token or session cookie.
    let (active_token, principal) = {
        let g = state.lock().unwrap_or_else(|e| e.into_inner());
        match resolve_principal(&g, auth_header.as_deref(), cookie_header.as_deref()) {
            Some(pair) => pair,
            None => {
                write_json(
                    &mut stream,
                    "401 Unauthorized",
                    &serde_json::json!({"error_code": "E_CLOUD_UNAUTHORIZED"}),
                );
                return;
            }
        }
    };

    // GET /api/v1/auth/me
    if method == "GET" && path == "/api/v1/auth/me" {
        write_json(
            &mut stream,
            "200 OK",
            &serde_json::json!({
                "subject": principal.subject,
                "role": principal.role,
                "projects": principal.projects,
                "local_test_server": true,
            }),
        );
        return;
    }

    // DELETE /api/v1/auth/session
    if method == "DELETE" && path == "/api/v1/auth/session" {
        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
        g.sessions.remove(&active_token);
        write_json_headers(
            &mut stream,
            "200 OK",
            &[("Set-Cookie", "dorobot_session=; HttpOnly; SameSite=Lax; Path=/; Max-Age=0")],
            &serde_json::json!({"revoked": true}),
        );
        return;
    }

    // GET /api/v1/projects
    if method == "GET" && path == "/api/v1/projects" {
        let g = state.lock().unwrap_or_else(|e| e.into_inner());
        let items: Vec<CloudProject> = g
            .project_order
            .iter()
            .filter_map(|id| g.projects.get(id).cloned())
            .map(|mut p| {
                p.task_count = g
                    .tasks
                    .values()
                    .filter(|t| t.task.project == p.project_id)
                    .count();
                p
            })
            .collect();
        let total = items.len();
        write_json(
            &mut stream,
            "200 OK",
            &serde_json::json!({"items": items, "total": total}),
        );
        return;
    }

    // POST /api/v1/projects
    if method == "POST" && path == "/api/v1/projects" {
        let Ok(req) = serde_json::from_slice::<CreateProjectBody>(&body) else {
            write_json(
                &mut stream,
                "422 Unprocessable Entity",
                &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED"}),
            );
            return;
        };
        let pid = req.project_id.trim();
        if pid.is_empty() || pid.eq_ignore_ascii_case("local") || req.name.trim().is_empty() {
            write_json(
                &mut stream,
                "422 Unprocessable Entity",
                &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED", "detail": "Invalid project_id (cannot be empty or 'local')"}),
            );
            return;
        }
        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
        let proj = CloudProject {
            project_id: pid.to_string(),
            name: req.name.trim().to_string(),
            description: req.description.trim().to_string(),
            archived: false,
            created_by: Some(principal.subject.clone()),
            task_count: 0,
        };
        if !g.projects.contains_key(pid) {
            g.project_order.push(pid.to_string());
        }
        g.projects.insert(pid.to_string(), proj.clone());
        write_json(&mut stream, "201 Created", &serde_json::to_value(&proj).unwrap());
        return;
    }

    // PATCH /api/v1/projects/{id}
    if method == "PATCH" && path.starts_with("/api/v1/projects/") {
        let pid = path.trim_start_matches("/api/v1/projects/");
        if pid.is_empty() || pid.eq_ignore_ascii_case("local") {
            write_json(
                &mut stream,
                "422 Unprocessable Entity",
                &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED"}),
            );
            return;
        }
        let Ok(patch) = serde_json::from_slice::<PatchProjectBody>(&body) else {
            write_json(
                &mut stream,
                "422 Unprocessable Entity",
                &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED"}),
            );
            return;
        };
        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
        let task_count = g
            .tasks
            .values()
            .filter(|t| t.task.project == pid)
            .count();
        let Some(proj) = g.projects.get_mut(pid) else {
            write_json(
                &mut stream,
                "404 Not Found",
                &serde_json::json!({"error_code": "E_CLOUD_NOT_FOUND"}),
            );
            return;
        };
        if proj.created_by.as_deref() != Some(principal.subject.as_str())
            && principal.role != "admin"
        {
            write_json(
                &mut stream,
                "403 Forbidden",
                &serde_json::json!({"error_code": "E_CLOUD_FORBIDDEN"}),
            );
            return;
        }
        if let Some(name) = patch.name {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                write_json(
                    &mut stream,
                    "422 Unprocessable Entity",
                    &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED", "detail": "Project name cannot be empty"}),
                );
                return;
            }
            proj.name = trimmed.to_string();
        }
        if let Some(desc) = patch.description {
            proj.description = desc.trim().to_string();
        }
        if let Some(arch) = patch.archived {
            proj.archived = arch;
        }
        let mut resp = proj.clone();
        resp.task_count = task_count;
        write_json(&mut stream, "200 OK", &serde_json::to_value(&resp).unwrap());
        return;
    }

    // DELETE /api/v1/projects/{id}
    if method == "DELETE" && path.starts_with("/api/v1/projects/") {
        let pid = path.trim_start_matches("/api/v1/projects/");
        if pid.is_empty() || pid.eq_ignore_ascii_case("local") {
            write_json(
                &mut stream,
                "422 Unprocessable Entity",
                &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED"}),
            );
            return;
        }
        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(proj) = g.projects.get(pid) else {
            write_json(
                &mut stream,
                "404 Not Found",
                &serde_json::json!({"error_code": "E_CLOUD_NOT_FOUND"}),
            );
            return;
        };
        if proj.created_by.as_deref() != Some(principal.subject.as_str())
            && principal.role != "admin"
        {
            write_json(
                &mut stream,
                "403 Forbidden",
                &serde_json::json!({"error_code": "E_CLOUD_FORBIDDEN"}),
            );
            return;
        }
        if g.tasks.values().any(|t| t.task.project == pid) {
            write_json(
                &mut stream,
                "409 Conflict",
                &serde_json::json!({"error_code": "E_PROJECT_HAS_TASKS", "detail": "Cannot delete project with existing tasks"}),
            );
            return;
        }
        g.projects.remove(pid);
        g.project_order.retain(|id| id != pid);
        write_json(
            &mut stream,
            "200 OK",
            &serde_json::json!({"deleted": true, "project_id": pid}),
        );
        return;
    }

    // POST /api/v1/collection-tasks
    if method == "POST" && path == "/api/v1/collection-tasks" {
        let env: CreateCollectionTaskEnvelope = match serde_json::from_slice(&body) {
            Ok(r) => r,
            Err(e) => {
                write_json(
                    &mut stream,
                    "422 Unprocessable Entity",
                    &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED", "detail": e.to_string()}),
                );
                return;
            }
        };
        if let Err(err) = env.base.validate() {
            write_json(
                &mut stream,
                "422 Unprocessable Entity",
                &serde_json::json!({"error_code": err.contract().error_code, "detail": err.to_string()}),
            );
            return;
        }
        if env.base.project.trim().eq_ignore_ascii_case("local") {
            write_json(
                &mut stream,
                "422 Unprocessable Entity",
                &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED", "detail": "Cannot publish to 'local' project"}),
            );
            return;
        }
        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(key) = &idem_key {
            if let Some(existing_id) = g.create_idem.get(key) {
                if let Some(existing) = g.tasks.get(existing_id) {
                    write_json(&mut stream, "200 OK", &serde_json::to_value(existing).unwrap());
                    return;
                }
            }
        }
        let short = &Uuid::new_v4().simple().to_string()[..12];
        let task_id = format!("ctask_{short}");
        let status = if env.base.assignee.as_deref().is_some_and(|s| !s.trim().is_empty()) {
            "ASSIGNED"
        } else {
            "PENDING"
        };
        let env_mode = env.environment_mode.or_else(|| {
            Some(if env.base.robot_type.contains("_real") { "real".into() } else { "sim".into() })
        });
        let task = CloudCollectionTask {
            task: CollectionTask {
                task_id: task_id.clone(),
                dataset_id: task_id.clone(),
                project: env.base.project,
                scene: env.base.scene,
                robot_type: env.base.robot_type,
                device_id: env.base.device_id,
                dataflow_template: env.base.dataflow_template,
                target_episodes: env.base.target_episodes,
                completed_episodes: 0,
                abnormal_ratio: env.base.abnormal_ratio,
                initial_state_desc: env.base.initial_state_desc,
                reset_countdown_sec: env.base.reset_countdown_sec,
                camera_names: env.base.camera_names,
                atomic_steps: env.base.atomic_steps,
                assignee: env.base.assignee,
                status: status.into(),
            },
            created_by: Some(principal.subject.clone()),
            environment_mode: env_mode,
            revision: Some(1),
        };
        if let Some(key) = idem_key {
            g.create_idem.insert(key, task_id.clone());
        }
        g.datasets.entry(task_id.clone()).or_default();
        g.task_order.push(task_id.clone());
        g.tasks.insert(task_id, task.clone());
        write_json(&mut stream, "201 Created", &serde_json::to_value(&task).unwrap());
        return;
    }

    // GET /api/v1/collection-tasks
    if method == "GET" && path == "/api/v1/collection-tasks" {
        let g = state.lock().unwrap_or_else(|e| e.into_inner());
        let items: Vec<CloudCollectionTask> = g
            .task_order
            .iter()
            .filter_map(|id| g.tasks.get(id))
            .filter(|t| {
                query.get("project").is_none_or(|v| t.task.project == *v)
                    && query.get("status").is_none_or(|v| t.task.status == *v)
                    && query
                        .get("assignee")
                        .is_none_or(|v| t.task.assignee.as_deref() == Some(v.as_str()))
                    && query
                        .get("device_id")
                        .is_none_or(|v| t.task.device_id.as_deref() == Some(v.as_str()))
            })
            .cloned()
            .collect();
        let total = items.len();
        write_json(
            &mut stream,
            "200 OK",
            &serde_json::json!({"items": items, "total": total}),
        );
        return;
    }

    // POST /api/v1/collection-tasks/{id}/claim (strict self-claim guard for ALL principals)
    if method == "POST"
        && path.starts_with("/api/v1/collection-tasks/")
        && path.ends_with("/claim")
    {
        let id = path
            .trim_start_matches("/api/v1/collection-tasks/")
            .trim_end_matches("/claim");
        let claim: ClaimBody = match serde_json::from_slice::<ClaimBody>(&body) {
            Ok(c) if !c.device_id.trim().is_empty() => c,
            _ => {
                write_json(
                    &mut stream,
                    "422 Unprocessable Entity",
                    &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED"}),
                );
                return;
            }
        };
        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(task) = g.tasks.get_mut(id) else {
            write_json(
                &mut stream,
                "404 Not Found",
                &serde_json::json!({"error_code": "E_CLOUD_NOT_FOUND"}),
            );
            return;
        };
        if task.created_by.as_deref() == Some(principal.subject.as_str()) {
            write_json(
                &mut stream,
                "403 Forbidden",
                &serde_json::json!({
                    "error_code": "E_SELF_CLAIM_FORBIDDEN",
                    "detail": "无法领取自己发布的任务，请在本地列表中直接采集和训练"
                }),
            );
            return;
        }
        if matches!(task.task.status.as_str(), "CANCELLED" | "COMPLETED") {
            write_json(
                &mut stream,
                "409 Conflict",
                &serde_json::json!({"error_code": "E_TASK_CLOSED"}),
            );
            return;
        }
        if task.task.status == "IN_PROGRESS"
            && task.task.device_id.as_deref().is_some_and(|d| d != claim.device_id.trim())
        {
            write_json(
                &mut stream,
                "409 Conflict",
                &serde_json::json!({"error_code": "E_CLOUD_CONFLICT"}),
            );
            return;
        }
        task.task.device_id = Some(claim.device_id.trim().to_string());
        task.task.assignee = claim
            .assignee
            .filter(|s| !s.trim().is_empty())
            .or_else(|| Some(principal.subject.clone()));
        task.task.status = "IN_PROGRESS".into();
        task.revision = Some(task.revision.unwrap_or(1) + 1);
        write_json(&mut stream, "200 OK", &serde_json::to_value(&*task).unwrap());
        return;
    }

    // POST /api/v1/collection-tasks/{id}/unclaim (IN_PROGRESS -> PENDING, If-Match)
    if method == "POST"
        && path.starts_with("/api/v1/collection-tasks/")
        && path.ends_with("/unclaim")
    {
        let id = path
            .trim_start_matches("/api/v1/collection-tasks/")
            .trim_end_matches("/unclaim");
        let parsed: UnclaimBody = if body.is_empty() {
            UnclaimBody { base_revision: None }
        } else {
            serde_json::from_slice(&body).unwrap_or(UnclaimBody { base_revision: None })
        };
        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(task) = g.tasks.get_mut(id) else {
            write_json(
                &mut stream,
                "404 Not Found",
                &serde_json::json!({"error_code": "E_CLOUD_NOT_FOUND"}),
            );
            return;
        };
        let is_creator = task.created_by.as_deref() == Some(principal.subject.as_str());
        let is_assignee = task.task.assignee.as_deref() == Some(principal.subject.as_str());
        if !is_creator && !is_assignee && principal.role != "admin" {
            write_json(
                &mut stream,
                "403 Forbidden",
                &serde_json::json!({"error_code": "E_CLOUD_FORBIDDEN"}),
            );
            return;
        }
        if matches!(task.task.status.as_str(), "CANCELLED" | "COMPLETED") {
            write_json(
                &mut stream,
                "409 Conflict",
                &serde_json::json!({"error_code": "E_TASK_CLOSED"}),
            );
            return;
        }
        if task.task.status != "IN_PROGRESS" {
            write_json(
                &mut stream,
                "409 Conflict",
                &serde_json::json!({"error_code": "E_CLOUD_CONFLICT", "detail": "Task is not IN_PROGRESS"}),
            );
            return;
        }
        let current_rev = task.revision.unwrap_or(1);
        let expected_rev = parse_if_match_rev(if_match.as_deref()).or(parsed.base_revision);
        if let Some(exp) = expected_rev {
            if exp != current_rev {
                write_json(
                    &mut stream,
                    "409 Conflict",
                    &serde_json::json!({"error_code": "E_REVISION_MISMATCH", "server_revision": current_rev}),
                );
                return;
            }
        }
        task.task.status = "PENDING".into();
        task.task.assignee = None;
        task.task.device_id = None;
        task.revision = Some(current_rev + 1);
        write_json(&mut stream, "200 OK", &serde_json::to_value(&*task).unwrap());
        return;
    }

    // PATCH /api/v1/collection-tasks/{id} (metadata + status incl. CANCELLED -> PENDING relist + If-Match)
    if method == "PATCH" && path.starts_with("/api/v1/collection-tasks/") {
        let id = path.trim_start_matches("/api/v1/collection-tasks/");
        let Ok(patch) = serde_json::from_slice::<PatchTaskBody>(&body) else {
            write_json(
                &mut stream,
                "422 Unprocessable Entity",
                &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED"}),
            );
            return;
        };
        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(task) = g.tasks.get_mut(id) else {
            write_json(
                &mut stream,
                "404 Not Found",
                &serde_json::json!({"error_code": "E_CLOUD_NOT_FOUND"}),
            );
            return;
        };
        if task.created_by.as_deref() != Some(principal.subject.as_str())
            && principal.role != "admin"
        {
            write_json(
                &mut stream,
                "403 Forbidden",
                &serde_json::json!({"error_code": "E_CLOUD_FORBIDDEN"}),
            );
            return;
        }
        let current_rev = task.revision.unwrap_or(1);
        let expected_rev = parse_if_match_rev(if_match.as_deref()).or(patch.base_revision);
        if let Some(exp) = expected_rev {
            if exp != current_rev {
                write_json(
                    &mut stream,
                    "409 Conflict",
                    &serde_json::json!({"error_code": "E_REVISION_MISMATCH", "server_revision": current_rev}),
                );
                return;
            }
        }
        if let Some(ref next_status) = patch.status {
            let valid = match next_status.as_str() {
                "COMPLETED" | "CANCELLED" => true,
                "PENDING" => matches!(task.task.status.as_str(), "CANCELLED" | "ASSIGNED"),
                _ => false,
            };
            if !valid {
                write_json(
                    &mut stream,
                    "422 Unprocessable Entity",
                    &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED", "detail": "Invalid status transition"}),
                );
                return;
            }
        }
        if let Some(ref scene) = patch.scene {
            let trimmed = scene.trim();
            if trimmed.is_empty() || trimmed.len() > 128 {
                write_json(
                    &mut stream,
                    "422 Unprocessable Entity",
                    &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED", "detail": "Invalid scene"}),
                );
                return;
            }
            task.task.scene = trimmed.to_string();
        }
        if let Some(ep) = patch.target_episodes {
            if !(1..=100_000).contains(&ep) {
                write_json(
                    &mut stream,
                    "422 Unprocessable Entity",
                    &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED", "detail": "target_episodes out of range"}),
                );
                return;
            }
            task.task.target_episodes = ep;
        }
        if let Some(desc) = patch.initial_state_desc {
            task.task.initial_state_desc = desc.trim().to_string();
        }
        if let Some(ratio) = patch.abnormal_ratio {
            if !ratio.is_finite() || !(0.0..=1.0).contains(&ratio) {
                write_json(
                    &mut stream,
                    "422 Unprocessable Entity",
                    &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED", "detail": "abnormal_ratio out of range"}),
                );
                return;
            }
            task.task.abnormal_ratio = ratio;
        }
        if let Some(cd) = patch.reset_countdown_sec {
            if cd > 120 {
                write_json(
                    &mut stream,
                    "422 Unprocessable Entity",
                    &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED", "detail": "reset_countdown_sec out of range"}),
                );
                return;
            }
            task.task.reset_countdown_sec = cd;
        }
        if let Some(next_status) = patch.status {
            if next_status == "PENDING" {
                task.task.assignee = None;
                task.task.device_id = None;
            }
            task.task.status = next_status;
        }
        task.revision = Some(current_rev + 1);
        write_json(&mut stream, "200 OK", &serde_json::to_value(&*task).unwrap());
        return;
    }

    // DELETE /api/v1/collection-tasks/{id} (creator/admin only, PENDING/ASSIGNED/CANCELLED only)
    if method == "DELETE" && path.starts_with("/api/v1/collection-tasks/") {
        let id = path.trim_start_matches("/api/v1/collection-tasks/");
        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(task) = g.tasks.get(id) else {
            write_json(
                &mut stream,
                "404 Not Found",
                &serde_json::json!({"error_code": "E_CLOUD_NOT_FOUND"}),
            );
            return;
        };
        if task.created_by.as_deref() != Some(principal.subject.as_str())
            && principal.role != "admin"
        {
            write_json(
                &mut stream,
                "403 Forbidden",
                &serde_json::json!({"error_code": "E_CLOUD_FORBIDDEN"}),
            );
            return;
        }
        if !matches!(task.task.status.as_str(), "PENDING" | "ASSIGNED" | "CANCELLED") {
            write_json(
                &mut stream,
                "409 Conflict",
                &serde_json::json!({"error_code": "E_TASK_NOT_DELETABLE", "detail": "Only PENDING/ASSIGNED/CANCELLED tasks can be deleted"}),
            );
            return;
        }
        g.tasks.remove(id);
        g.task_order.retain(|tid| tid != id);
        g.datasets.remove(id);
        write_json(
            &mut stream,
            "200 OK",
            &serde_json::json!({"deleted": true, "task_id": id}),
        );
        return;
    }

    // GET /api/v1/collection-tasks/{id}
    if method == "GET" && path.starts_with("/api/v1/collection-tasks/") {
        let id = path.trim_start_matches("/api/v1/collection-tasks/");
        let g = state.lock().unwrap_or_else(|e| e.into_inner());
        match g.tasks.get(id) {
            Some(t) => write_json(&mut stream, "200 OK", &serde_json::to_value(t).unwrap()),
            None => write_json(
                &mut stream,
                "404 Not Found",
                &serde_json::json!({"error_code": "E_CLOUD_NOT_FOUND"}),
            ),
        }
        return;
    }

    // POST /api/v1/datasets/{id}/lease
    if method == "POST" && path.starts_with("/api/v1/datasets/") && path.ends_with("/lease") {
        let dataset_id = path
            .trim_start_matches("/api/v1/datasets/")
            .trim_end_matches("/lease");
        let req = serde_json::from_slice::<LeaseBody>(&body).unwrap_or(LeaseBody {
            lease_id: None,
            ttl_ms: None,
        });
        let ttl_ms = req.ttl_ms.unwrap_or(DEFAULT_LEASE_TTL_MS).clamp(15_000, 300_000);
        let now = now_ms();
        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
        let ds = g.datasets.entry(dataset_id.to_string()).or_default();
        if let Some(existing) = &ds.lease {
            if now < existing.expires_at_ms && existing.holder_subject != principal.subject {
                write_json(
                    &mut stream,
                    "423 Locked",
                    &serde_json::json!({
                        "error_code": "E_EDIT_LOCKED",
                        "holder_subject": existing.holder_subject,
                        "expires_at_ms": existing.expires_at_ms,
                    }),
                );
                return;
            }
        }
        let lease_id = req
            .lease_id
            .filter(|s| !s.trim().is_empty())
            .unwrap_or_else(|| format!("lease_{}", &Uuid::new_v4().simple().to_string()[..12]));
        let lease = DatasetLeaseInfo {
            dataset_id: dataset_id.to_string(),
            lease_id,
            holder_subject: principal.subject.clone(),
            expires_at_ms: now + ttl_ms as f64,
            dataset_revision: ds.revision,
        };
        ds.lease = Some(lease.clone());
        write_json(&mut stream, "200 OK", &serde_json::to_value(&lease).unwrap());
        return;
    }

    // DELETE /api/v1/datasets/{id}/lease
    if method == "DELETE" && path.starts_with("/api/v1/datasets/") && path.ends_with("/lease") {
        let dataset_id = path
            .trim_start_matches("/api/v1/datasets/")
            .trim_end_matches("/lease");
        let want_id = query.get("lease_id").map(String::as_str);
        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(ds) = g.datasets.get_mut(dataset_id) {
            let allow = ds.lease.as_ref().is_some_and(|l| {
                l.holder_subject == principal.subject
                    && want_id.is_none_or(|id| l.lease_id == id)
            });
            if allow {
                ds.lease = None;
            }
        }
        write_json(&mut stream, "200 OK", &serde_json::json!({"released": true}));
        return;
    }

    // GET /api/v1/datasets/{id}/lerobot-manifest
    if method == "GET" && path.starts_with("/api/v1/datasets/") && path.ends_with("/lerobot-manifest") {
        let dataset_id = path
            .trim_start_matches("/api/v1/datasets/")
            .trim_end_matches("/lerobot-manifest");
        let now = now_ms();
        let g = state.lock().unwrap_or_else(|e| e.into_inner());
        let ds = g.datasets.get(dataset_id);
        let rev = ds.map(|d| d.revision).unwrap_or(1);
        let active_lease = ds
            .and_then(|d| d.lease.clone())
            .filter(|l| l.expires_at_ms > now);
        let manifest = DatasetManifest {
            dataset_id: dataset_id.to_string(),
            revision: rev,
            active_lease,
            info: serde_json::json!({"codebase_version": "v3.0", "fps": 30}),
            files: Vec::new(),
        };
        let etag = format!("\"rev-{rev}\"");
        write_json_headers(
            &mut stream,
            "200 OK",
            &[("ETag", etag.as_str())],
            &serde_json::to_value(&manifest).unwrap(),
        );
        return;
    }

    // GET /api/v1/datasets/{id}/episodes
    if method == "GET" && path.starts_with("/api/v1/datasets/") && path.ends_with("/episodes") {
        let dataset_id = path
            .trim_start_matches("/api/v1/datasets/")
            .trim_end_matches("/episodes");
        let g = state.lock().unwrap_or_else(|e| e.into_inner());
        let (rev, episodes) = match g.datasets.get(dataset_id) {
            Some(ds) => (ds.revision, ds.episodes.clone()),
            None => (1, Vec::new()),
        };
        write_json(
            &mut stream,
            "200 OK",
            &serde_json::json!({"dataset_id": dataset_id, "revision": rev, "episodes": episodes}),
        );
        return;
    }

    // POST /api/v1/datasets/{id}/commit-edits
    if method == "POST" && path.starts_with("/api/v1/datasets/") && path.ends_with("/commit-edits") {
        let dataset_id = path
            .trim_start_matches("/api/v1/datasets/")
            .trim_end_matches("/commit-edits");
        let Ok(req) = serde_json::from_slice::<CommitEditsRequest>(&body) else {
            write_json(
                &mut stream,
                "422 Unprocessable Entity",
                &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED"}),
            );
            return;
        };
        let base_rev = parse_if_match_rev(if_match.as_deref()).unwrap_or(req.base_revision);
        let now = now_ms();
        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
        let ds = g.datasets.entry(dataset_id.to_string()).or_default();
        if let Some(existing) = &ds.lease {
            if now < existing.expires_at_ms && existing.holder_subject != principal.subject {
                write_json(
                    &mut stream,
                    "423 Locked",
                    &serde_json::json!({
                        "error_code": "E_EDIT_LOCKED",
                        "holder_subject": existing.holder_subject,
                        "expires_at_ms": existing.expires_at_ms,
                    }),
                );
                return;
            }
        }
        let mut conflicts = Vec::new();
        let mut non_conflicts = Vec::new();
        if base_rev < ds.revision {
            for edit in &req.episode_edits {
                if let Some(srv_ep) = ds.episodes.iter().find(|e| e.episode_index == edit.episode_index) {
                    if srv_ep.episode_revision > base_rev && ep_differs(srv_ep, edit) {
                        conflicts.push(EditConflictItem {
                            episode_index: edit.episode_index,
                            client_edit: edit.clone(),
                            server_state: srv_ep.clone(),
                        });
                        continue;
                    }
                }
                non_conflicts.push(edit.episode_index);
            }
        }
        if !conflicts.is_empty() {
            write_json(
                &mut stream,
                "409 Conflict",
                &serde_json::json!({
                    "error_code": "E_EDIT_CONFLICT",
                    "server_revision": ds.revision,
                    "base_revision": base_rev,
                    "conflicting_episodes": conflicts,
                    "non_conflicting_episodes": non_conflicts,
                }),
            );
            return;
        }
        let auto_merged = base_rev < ds.revision;
        let new_rev = ds.revision + 1;
        let mut applied = Vec::new();
        for edit in req.episode_edits {
            if let Some(ep) = ds.episodes.iter_mut().find(|e| e.episode_index == edit.episode_index) {
                apply_edit(ep, &edit, &principal.subject, new_rev);
            } else {
                let mut ep = CloudEpisodeMeta {
                    episode_index: edit.episode_index,
                    length: 0,
                    task: String::new(),
                    deleted: false,
                    trim_start_frame: 0,
                    trim_end_frame: 0,
                    quality_tags: Vec::new(),
                    note: String::new(),
                    updated_by: principal.subject.clone(),
                    episode_revision: new_rev,
                };
                apply_edit(&mut ep, &edit, &principal.subject, new_rev);
                ds.episodes.push(ep);
            }
            applied.push(edit.episode_index);
        }
        ds.revision = new_rev;
        let resp = CommitEditsResponse {
            revision: new_rev,
            auto_merged,
            applied_episodes: applied,
        };
        write_json(&mut stream, "200 OK", &serde_json::to_value(&resp).unwrap());
        return;
    }

    // POST /api/v1/datasets/{dataset_id}/episodes (multipart `name="archive"` OR raw bytes)
    if method == "POST" && path.starts_with("/api/v1/datasets/") && path.ends_with("/episodes") {
        let dataset_id = path
            .trim_start_matches("/api/v1/datasets/")
            .trim_end_matches("/episodes");
        let archive_bytes = if content_type.to_ascii_lowercase().starts_with("multipart/form-data") {
            match extract_multipart_archive(&content_type, &body) {
                Ok(b) => b,
                Err(msg) => {
                    write_json(
                        &mut stream,
                        "422 Unprocessable Entity",
                        &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED", "detail": msg}),
                    );
                    return;
                }
            }
        } else {
            body
        };
        if archive_bytes.len() > MAX_EPISODE_UPLOAD_BYTES {
            write_json(
                &mut stream,
                "413 Payload Too Large",
                &serde_json::json!({"error_code": "E_CLOUD_PAYLOAD_TOO_LARGE"}),
            );
            return;
        }
        let validated_provenance = match scan_tar_provenance(&archive_bytes) {
            Ok(p) => p,
            Err(msg) => {
                write_json(
                    &mut stream,
                    "422 Unprocessable Entity",
                    &serde_json::json!({"error_code": "E_CLOUD_VALIDATION_FAILED", "detail": msg}),
                );
                return;
            }
        };
        let mut g = state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(task) = g.tasks.values().find(|t| t.task.dataset_id == dataset_id) {
            if task.task.status == "CANCELLED" {
                write_json(
                    &mut stream,
                    "409 Conflict",
                    &serde_json::json!({"error_code": "E_TASK_CLOSED", "detail": "Task has been taken down (CANCELLED)"}),
                );
                return;
            }
        }
        if let Some(key) = &idem_key {
            if let Some(rid) = g.upload_idem.get(key) {
                if let Some((rec, _)) = g.records.get(rid) {
                    let ds_rev = g.datasets.get(dataset_id).map(|d| d.revision).unwrap_or(1);
                    write_json(
                        &mut stream,
                        "200 OK",
                        &serde_json::json!({
                            "record_id": rec.record_id,
                            "dataset_id": dataset_id,
                            "episode_index": rec.episode_index.unwrap_or(0),
                            "sha256": rec.closure_sha256,
                            "dataset_revision": ds_rev,
                        }),
                    );
                    return;
                }
            }
        }
        let sha = format!("{:x}", Sha256::digest(&archive_bytes));
        let rid = format!("rec_{}", &Uuid::new_v4().simple().to_string()[..12]);
        let (project, scene, device_id, task_id, ep_idx) = if let Some(task) =
            g.tasks.values_mut().find(|t| t.task.dataset_id == dataset_id)
        {
            let idx = task.task.completed_episodes as i64;
            task.task.completed_episodes = task.task.completed_episodes.saturating_add(1);
            task.revision = Some(task.revision.unwrap_or(1) + 1);
            (
                task.task.project.clone(),
                task.task.scene.clone(),
                task.task.device_id.clone().unwrap_or_else(|| "local-dev".into()),
                task.task.task_id.clone(),
                idx,
            )
        } else {
            ("local".into(), "local".into(), "local-dev".into(), dataset_id.into(), 0)
        };
        let num_frames = query
            .get("num_frames")
            .and_then(|s| s.parse().ok())
            .unwrap_or(1);
        let ds_rev = {
            let ds = g.datasets.entry(dataset_id.to_string()).or_default();
            ds.revision += 1;
            ds.episodes.push(CloudEpisodeMeta {
                episode_index: ep_idx as u64,
                length: num_frames,
                task: task_id.clone(),
                deleted: false,
                trim_start_frame: 0,
                trim_end_frame: num_frames,
                quality_tags: Vec::new(),
                note: String::new(),
                updated_by: principal.subject.clone(),
                episode_revision: ds.revision,
            });
            ds.revision
        };
        let rec = CloudRecord {
            record_id: rid.clone(),
            status: "REGISTERED".into(),
            manifest_schema: "dorobot.upload-manifest/v1".into(),
            project,
            scene,
            device_id,
            task_id,
            repo_id: Some(format!("local/{dataset_id}")),
            episode_index: Some(ep_idx),
            num_frames,
            captured_at_ms: now_ms(),
            uploaded_at_ms: now_ms(),
            uploaded_by: principal.subject.clone(),
            closure_sha256: sha.clone(),
            total_bytes: archive_bytes.len() as u64,
            files: Vec::new(),
        };
        if let Some(key) = idem_key {
            g.upload_idem.insert(key, rid.clone());
        }
        g.record_order.push(rid.clone());
        g.records.insert(rid.clone(), (rec, archive_bytes));
        let mut resp_json = serde_json::json!({
            "record_id": rid,
            "dataset_id": dataset_id,
            "episode_index": ep_idx,
            "sha256": sha,
            "dataset_revision": ds_rev,
        });
        if let Some(prov) = validated_provenance {
            if let Some(obj) = resp_json.as_object_mut() {
                obj.insert("provenance_validated".into(), serde_json::Value::Bool(true));
                if let Some(v) = prov.get("shared_data_bucket") {
                    obj.insert("shared_data_bucket".into(), v.clone());
                }
                if let Some(v) = prov.get("data_cropped_to_episode") {
                    obj.insert("data_cropped_to_episode".into(), v.clone());
                }
                if let Some(v) = prov.get("video_slices") {
                    obj.insert("video_slices".into(), v.clone());
                }
            }
        }
        write_json(&mut stream, "201 Created", &resp_json);
        return;
    }

    // GET /api/v1/records
    if method == "GET" && path == "/api/v1/records" {
        let g = state.lock().unwrap_or_else(|e| e.into_inner());
        let mut items: Vec<CloudRecord> = g
            .record_order
            .iter()
            .filter_map(|id| g.records.get(id).map(|(r, _)| r))
            .filter(|r| {
                query.get("project").is_none_or(|v| r.project == *v)
                    && query.get("scene").is_none_or(|v| r.scene == *v)
                    && query.get("device_id").is_none_or(|v| r.device_id == *v)
                    && query.get("task_id").is_none_or(|v| r.task_id == *v)
            })
            .cloned()
            .collect();
        let total = items.len();
        let offset = query.get("offset").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
        let limit = query.get("limit").and_then(|v| v.parse::<usize>().ok()).unwrap_or(items.len());
        if offset >= items.len() {
            items.clear();
        } else {
            items = items.into_iter().skip(offset).take(limit).collect();
        }
        let body = CloudRecordList { items, total };
        write_json(
            &mut stream,
            "200 OK",
            &serde_json::json!({"items": body.items, "total": body.total}),
        );
        return;
    }

    // GET /api/v1/records/{id}/download
    if method == "GET" && path.starts_with("/api/v1/records/") && path.ends_with("/download") {
        let id = path
            .trim_start_matches("/api/v1/records/")
            .trim_end_matches("/download");
        let g = state.lock().unwrap_or_else(|e| e.into_inner());
        match g.records.get(id) {
            Some((rec, bytes)) => write_response(
                &mut stream,
                "200 OK",
                "application/x-tar",
                &[("X-Closure-SHA256", rec.closure_sha256.as_str())],
                bytes,
            ),
            None => write_json(
                &mut stream,
                "404 Not Found",
                &serde_json::json!({"error_code": "E_CLOUD_NOT_FOUND"}),
            ),
        }
        return;
    }

    // GET /api/v1/records/{id}
    if method == "GET" && path.starts_with("/api/v1/records/") {
        let id = path.trim_start_matches("/api/v1/records/");
        let g = state.lock().unwrap_or_else(|e| e.into_inner());
        match g.records.get(id) {
            Some((rec, _)) => write_json(&mut stream, "200 OK", &serde_json::to_value(rec).unwrap()),
            None => write_json(
                &mut stream,
                "404 Not Found",
                &serde_json::json!({"error_code": "E_CLOUD_NOT_FOUND"}),
            ),
        }
        return;
    }

    write_json(
        &mut stream,
        "404 Not Found",
        &serde_json::json!({"error_code": "E_CLOUD_NOT_FOUND"}),
    );
}

fn ep_differs(srv: &CloudEpisodeMeta, edit: &EpisodeEditPatch) -> bool {
    edit.deleted.is_some_and(|d| d != srv.deleted)
        || edit.task.as_deref().is_some_and(|t| t != srv.task)
        || edit.trim_start_frame.is_some_and(|v| v != srv.trim_start_frame)
        || edit.trim_end_frame.is_some_and(|v| v != srv.trim_end_frame)
        || edit.note.as_deref().is_some_and(|n| n != srv.note)
}

fn apply_edit(ep: &mut CloudEpisodeMeta, edit: &EpisodeEditPatch, by: &str, rev: u64) {
    if let Some(d) = edit.deleted { ep.deleted = d; }
    if let Some(t) = &edit.task { ep.task = t.clone(); }
    if let Some(v) = edit.trim_start_frame { ep.trim_start_frame = v; }
    if let Some(v) = edit.trim_end_frame { ep.trim_end_frame = v; }
    if let Some(tags) = &edit.quality_tags { ep.quality_tags = tags.clone(); }
    if let Some(n) = &edit.note { ep.note = n.clone(); }
    ep.updated_by = by.to_string();
    ep.episode_revision = rev;
}

impl LocalCloudDemoServer {
    pub fn start() -> Result<Self, String> {
        let listener = TcpListener::bind(("127.0.0.1", 0))
            .map_err(|e| format!("Failed to bind local cloud demo server: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("Failed to read local cloud demo addr: {e}"))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|e| format!("Failed to set nonblocking listener: {e}"))?;
        let base_url = format!("http://127.0.0.1:{port}");
        let token = format!(
            "local_demo_{}{}",
            Uuid::new_v4().simple(),
            Uuid::new_v4().simple()
        );
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let state = Arc::new(Mutex::new(DemoState::new_seeded(&token)));
        let handle = thread::Builder::new()
            .name("local-cloud-demo".into())
            .spawn(move || {
                while !stop_bg.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((stream, _)) => {
                            if stop_bg.load(Ordering::Acquire) {
                                break;
                            }
                            let _ = stream.set_nonblocking(false);
                            handle_client(stream, &state);
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(15));
                        }
                        Err(_) => break,
                    }
                }
            })
            .map_err(|e| format!("Failed to spawn local cloud demo thread: {e}"))?;
        Ok(Self {
            base_url,
            token,
            port,
            stop,
            handle: Some(handle),
        })
    }

    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn port(&self) -> u16 {
        self.port
    }

    pub fn matches_url(&self, raw: &str) -> bool {
        url::Url::parse(raw.trim()).ok().is_some_and(|u| {
            u.scheme() == "http"
                && matches!(u.host_str(), Some("127.0.0.1") | Some("localhost"))
                && u.port_or_known_default() == Some(self.port)
        })
    }

    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

impl Drop for LocalCloudDemoServer {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::collection_task_client::{
        build_reviewer_url, CloudEndpointPolicy, CloudTaskClient, CloudTaskError,
        CreateCollectionTaskRequest, RecordFilters, TaskFilters,
    };

    #[test]
    fn test_local_cloud_demo_server_full_publish_claim_upload_reconcile_e2e() {
        let mut srv = LocalCloudDemoServer::start().unwrap();
        let url = srv.base_url().to_string();
        assert!(url.starts_with("http://127.0.0.1:"));
        assert!(srv.matches_url(&url));

        // Login as dora / dora123 (and verify wrong password fails with InvalidCredentials)
        assert!(matches!(
            CloudTaskClient::login_password(&url, "dora", "wrong", CloudEndpointPolicy::default()),
            Err(CloudTaskError::InvalidCredentials)
        ));
        let (dora, dora_login) =
            CloudTaskClient::login_password(&url, "dora", "dora123", CloudEndpointPolicy::default())
                .unwrap();
        assert_eq!(dora_login.subject, "dora");
        assert_eq!(dora.health().unwrap().ok, true);
        assert_eq!(dora.auth_me().unwrap().subject, "dora");

        // Projects CRUD rejects "local"
        assert!(matches!(
            dora.create_project("local", "Invalid"),
            Err(CloudTaskError::ValidationFailed(_))
        ));
        let (projs, crud_supported) = dora.list_projects().unwrap();
        assert!(crud_supported && !projs.is_empty());

        // Publish + idempotency dedup
        let req = CreateCollectionTaskRequest {
            project: "g1-tabletop".into(),
            scene: "g1-dex1-tabletop-sim-scene@1".into(),
            robot_type: "unitree_g1_23dof_dex1".into(),
            device_id: Some("g1-01".into()),
            dataflow_template: "g1_sim_vr_collect.yml".into(),
            target_episodes: 5,
            abnormal_ratio: 0.0,
            initial_state_desc: "Demo".into(),
            reset_countdown_sec: 3,
            camera_names: vec!["head_rgb".into(), "left_wrist_rgb".into(), "right_wrist_rgb".into()],
            atomic_steps: Vec::new(),
            assignee: None,
        };
        let t1 = dora.create_task_meta(&req, Some("sim"), "idem-pub-1").unwrap();
        let t2 = dora.create_task_meta(&req, Some("sim"), "idem-pub-1").unwrap();
        assert_eq!(t1.task.task_id, t2.task.task_id);
        assert_eq!(t1.created_by.as_deref(), Some("dora"));
        assert_eq!(t1.environment_mode.as_deref(), Some("sim"));

        // Self-claim MUST be blocked with 403 E_SELF_CLAIM_FORBIDDEN
        let self_err = dora.claim_task_meta(&t1.task.task_id, "g1-01", None).unwrap_err();
        assert!(matches!(self_err, CloudTaskError::SelfClaimForbidden));

        // Second user bob claims + conflict on another device
        let (bob, _) =
            CloudTaskClient::login_password(&url, "bob", "bob123", CloudEndpointPolicy::default())
                .unwrap();
        let claimed = bob.claim_task_meta(&t1.task.task_id, "g1-01", Some("bob")).unwrap();
        assert_eq!(claimed.task.status, "IN_PROGRESS");
        let conflict = bob.claim(&t1.task.task_id, "g1-99", None).unwrap_err();
        assert!(matches!(conflict, CloudTaskError::Conflict));

        // Multipart episode upload (`name="archive"`) + reconcile
        let payload = b"fake-tar-episode-bytes";
        let up1 = bob.upload_episode(&claimed.task.dataset_id, payload, "ep0.tar", "ep-1").unwrap();
        let up2 = bob.upload_episode(&claimed.task.dataset_id, payload, "ep1.tar", "ep-2").unwrap();
        assert_eq!(up1.episode_index, 0);
        assert_eq!(up2.episode_index, 1);

        let records = bob
            .list_records(&RecordFilters {
                project: Some("g1-tabletop"),
                scene: Some("g1-dex1-tabletop-sim-scene@1"),
                device_id: Some("g1-01"),
                task_id: Some(&t1.task.task_id),
                limit: Some(10),
                offset: Some(0),
            })
            .unwrap();
        assert_eq!(records.total, 2);
        let dl = bob.download_record(&records.items[0].record_id).unwrap();
        assert_eq!(dl.bytes, payload);

        // TTL edit lease blocks bob while dora holds it
        let lease = dora.acquire_dataset_lease(&claimed.task.dataset_id, None, 60_000).unwrap();
        assert!(matches!(
            bob.acquire_dataset_lease(&claimed.task.dataset_id, None, 60_000),
            Err(CloudTaskError::EditLocked { .. })
        ));
        dora.release_dataset_lease(&claimed.task.dataset_id, &lease.lease_id).unwrap();

        // Disjoint episode auto-merge vs overlapping 409 E_EDIT_CONFLICT
        let base_rev = dora.get_dataset_manifest(&claimed.task.dataset_id).unwrap().revision;
        let r_ep0 = dora
            .commit_dataset_edits(
                &claimed.task.dataset_id,
                &CommitEditsRequest {
                    base_revision: base_rev,
                    lease_id: None,
                    episode_edits: vec![EpisodeEditPatch {
                        episode_index: 0,
                        deleted: Some(false),
                        note: Some("dora edit".into()),
                        ..Default::default()
                    }],
                },
            )
            .unwrap();
        assert!(!r_ep0.auto_merged);
        // Bob edits ep 1 from stale base_rev -> disjoint auto-merge succeeds!
        let r_ep1 = bob
            .commit_dataset_edits(
                &claimed.task.dataset_id,
                &CommitEditsRequest {
                    base_revision: base_rev,
                    lease_id: None,
                    episode_edits: vec![EpisodeEditPatch {
                        episode_index: 1,
                        deleted: Some(true),
                        note: Some("bob disjoint".into()),
                        ..Default::default()
                    }],
                },
            )
            .unwrap();
        assert!(r_ep1.auto_merged);
        // Bob edits ep 0 from stale base_rev -> overlapping 409 E_EDIT_CONFLICT!
        let edit_err = bob
            .commit_dataset_edits(
                &claimed.task.dataset_id,
                &CommitEditsRequest {
                    base_revision: base_rev,
                    lease_id: None,
                    episode_edits: vec![EpisodeEditPatch {
                        episode_index: 0,
                        note: Some("bob conflict".into()),
                        ..Default::default()
                    }],
                },
            )
            .unwrap_err();
        assert!(matches!(edit_err, CloudTaskError::EditConflict(_)));

        // Takedown (`CANCELLED`) blocks new uploads with 409 E_TASK_CLOSED
        let cur_rev = dora.get_task_meta(&t1.task.task_id).unwrap().revision.unwrap();
        let closed = dora
            .update_task_status(&t1.task.task_id, "CANCELLED", Some(cur_rev))
            .unwrap();
        assert_eq!(closed.task.status, "CANCELLED");
        assert!(matches!(
            bob.upload_episode(&claimed.task.dataset_id, b"late", "ep2.tar", "ep-3"),
            Err(CloudTaskError::TaskClosed)
        ));

        // G18: Relist CANCELLED -> PENDING + G16 metadata PATCH + stale If-Match rejection
        let relisted = dora
            .patch_task_full(
                &t1.task.task_id,
                &crate::collection_task_client::UpdateCollectionTaskRequest {
                    status: Some("PENDING".into()),
                    target_episodes: Some(12),
                    initial_state_desc: Some("Updated desc".into()),
                    base_revision: closed.revision,
                    ..Default::default()
                },
            )
            .unwrap();
        assert_eq!(relisted.task.status, "PENDING");
        assert_eq!(relisted.task.target_episodes, 12);
        assert_eq!(relisted.task.initial_state_desc, "Updated desc");
        assert!(matches!(
            dora.patch_task_full(
                &t1.task.task_id,
                &crate::collection_task_client::UpdateCollectionTaskRequest {
                    target_episodes: Some(99),
                    base_revision: closed.revision,
                    ..Default::default()
                },
            ),
            Err(CloudTaskError::RevisionMismatch { .. })
        ));

        // G17: bob re-claims -> unclaim -> IN_PROGRESS -> PENDING
        let reclaimed = bob.claim_task_meta(&t1.task.task_id, "g1-01", Some("bob")).unwrap();
        assert_eq!(reclaimed.task.status, "IN_PROGRESS");
        // Cannot delete while IN_PROGRESS
        assert!(matches!(dora.delete_task(&t1.task.task_id), Err(CloudTaskError::TaskNotDeletable)));
        let unclaimed = bob.unclaim_task(&t1.task.task_id, reclaimed.revision).unwrap();
        assert_eq!(unclaimed.task.status, "PENDING");
        assert!(unclaimed.task.assignee.is_none());

        // G14: Project CRUD + non-empty delete blocked
        let proj = dora.create_project("demo-temp", "Temp Project").unwrap();
        let edited_proj = dora
            .update_project(
                &proj.project_id,
                &crate::collection_task_client::UpdateProjectRequest {
                    name: Some("Temp Renamed".into()),
                    description: Some("Updated".into()),
                    archived: Some(true),
                },
            )
            .unwrap();
        assert_eq!(edited_proj.name, "Temp Renamed");
        assert!(edited_proj.archived);
        // Deleting g1-tabletop fails because t1 lives there
        assert!(matches!(dora.delete_project("g1-tabletop"), Err(CloudTaskError::ProjectHasTasks)));
        // Deleting empty temp project succeeds
        dora.delete_project("demo-temp").unwrap();

        // G16: Create & delete a draft task cleanly
        let temp_task = dora.create_task_meta(&req, Some("sim"), "idem-del-1").unwrap();
        dora.delete_task(&temp_task.task.task_id).unwrap();
        assert!(matches!(dora.get_task_meta(&temp_task.task.task_id), Err(CloudTaskError::NotFound)));

        // Legacy list works (2 builtin sample cloud tasks + 1 created task) and reviewer URL renders banner
        let listed = dora.list(&TaskFilters::default()).unwrap();
        assert_eq!(listed.total, 3);
        assert!(listed.items.iter().any(|t| t.task_id == "cloud-sample-g1-sorting-01"));
        assert!(listed.items.iter().any(|t| t.task_id == "cloud-sample-g1-handover-02"));
        let rev_url = build_reviewer_url(&url, &claimed.task.dataset_id);
        let html = ureq::get(&rev_url).call().unwrap().into_string().unwrap();
        assert!(html.contains("LOCAL TEST SERVER — NOT FORMAL CLOUD EVIDENCE"));

        dora.logout().unwrap();
        assert!(matches!(dora.auth_me(), Err(CloudTaskError::Unauthorized)));

        let t0 = std::time::Instant::now();
        srv.stop();
        assert!(t0.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn red_green_g35_local_demo_server_accepts_large_multipart_upload_fast() {
        assert!(MAX_EPISODE_UPLOAD_BYTES >= 256 * 1024 * 1024);
        let mut srv = LocalCloudDemoServer::start().unwrap();
        let url = srv.base_url().to_string();
        let (dora, _) =
            CloudTaskClient::login_password(&url, "dora", "dora123", CloudEndpointPolicy::default())
                .unwrap();
        let payload = vec![0x5Au8; 4 * 1024 * 1024];
        let t0 = std::time::Instant::now();
        let receipt = dora
            .upload_episode("ds-large-g35", &payload, "ep-000000.tar", "idem-large-g35")
            .expect("4 MiB multipart upload must succeed");
        assert!(t0.elapsed() < Duration::from_secs(5), "upload took {:?}", t0.elapsed());
        let dl = dora.download_record(&receipt.record_id).unwrap();
        assert_eq!(dl.bytes.len(), payload.len());
        assert_eq!(dl.bytes, payload);
        srv.stop();
    }

    #[test]
    fn red_green_issue150_demo_server_advertises_upload_limit_and_validates_provenance() {
        let mut srv = LocalCloudDemoServer::start().unwrap();
        let url = srv.base_url().to_string();
        let health = CloudTaskClient::probe_health(&url, CloudEndpointPolicy::default()).unwrap();
        assert_eq!(
            health.max_episode_upload_bytes,
            Some(MAX_EPISODE_UPLOAD_BYTES as u64)
        );

        let (dora, _) =
            CloudTaskClient::login_password(&url, "dora", "dora123", CloudEndpointPolicy::default())
                .unwrap();

        let make_tar_with_prov = |prov: &[u8]| -> Vec<u8> {
            let mut buf = vec![0u8; 512];
            let name = b"dorobot_episode_provenance.json";
            buf[..name.len()].copy_from_slice(name);
            buf[100..108].copy_from_slice(b"0000644\0");
            let size_oct = format!("{:011o}\0", prov.len());
            buf[124..136].copy_from_slice(size_oct.as_bytes());
            buf[148..156].fill(b' ');
            buf[156] = b'0';
            buf[257..263].copy_from_slice(b"ustar\0");
            buf[263..265].copy_from_slice(b"00");
            let sum: u32 = buf.iter().map(|&b| b as u32).sum();
            let sum_str = format!("{sum:06o}\0 ");
            buf[148..156].copy_from_slice(sum_str.as_bytes());
            buf.extend_from_slice(prov);
            let pad = (512 - (prov.len() % 512)) % 512;
            buf.extend(std::iter::repeat(0u8).take(pad + 1024));
            buf
        };

        let bad_tar = make_tar_with_prov(
            br#"{"episode_index":0,"video_slices":{"head":{"path":"videos/head/file-000.mp4","from_timestamp_s":1.0,"to_timestamp_s":0.5}}}"#,
        );
        let err = dora
            .upload_episode("ds-prov-bad", &bad_tar, "ep-000000.tar", "idem-prov-bad")
            .unwrap_err();
        let c = err.contract();
        assert_eq!(c.status_code, 422);
        assert_eq!(c.error_code, "E_CLOUD_VALIDATION_FAILED");
        assert!(!c.recoverable);

        // Helper for exact USTAR checksummed tar entries.
        let append_entry = |buf: &mut Vec<u8>, name: &[u8], typeflag: u8, payload: &[u8]| {
            let mut hdr = [0u8; 512];
            hdr[..name.len()].copy_from_slice(name);
            hdr[100..108].copy_from_slice(b"0000644\0");
            let size_oct = format!("{:011o}\0", payload.len());
            hdr[124..136].copy_from_slice(size_oct.as_bytes());
            hdr[148..156].fill(b' ');
            hdr[156] = typeflag;
            hdr[257..263].copy_from_slice(b"ustar\0");
            hdr[263..265].copy_from_slice(b"00");
            let sum: u32 = hdr.iter().map(|&b| b as u32).sum();
            let sum_str = format!("{sum:06o}\0 ");
            hdr[148..156].copy_from_slice(sum_str.as_bytes());
            buf.extend_from_slice(&hdr);
            buf.extend_from_slice(payload);
            let pad = (512 - (payload.len() % 512)) % 512;
            buf.extend(std::iter::repeat(0u8).take(pad));
        };
        let finish_tar = |mut buf: Vec<u8>| -> Vec<u8> {
            buf.extend(std::iter::repeat(0u8).take(1024));
            buf
        };
        let bad_prov = br#"{"episode_index":0,"video_slices":{"head":{"path":"videos/head/file-000.mp4","from_timestamp_s":2.0,"to_timestamp_s":1.0}}}"#;

        // `./dorobot_episode_provenance.json` must still be validated.
        let mut dot_slash = Vec::new();
        append_entry(&mut dot_slash, b"./dorobot_episode_provenance.json", b'0', bad_prov);
        let err_ds = dora
            .upload_episode("ds-prov-ds", &finish_tar(dot_slash), "ep.tar", "idem-ds")
            .unwrap_err();
        assert_eq!(err_ds.contract().status_code, 422);
        assert_eq!(err_ds.contract().error_code, "E_CLOUD_VALIDATION_FAILED");

        // PAX extended header overriding path to dorobot_episode_provenance.json must be validated.
        let pax_rec = "40 path=dorobot_episode_provenance.json\n".as_bytes();
        let mut pax_tar = Vec::new();
        append_entry(&mut pax_tar, b"PaxHeaders.0/x", b'x', pax_rec);
        append_entry(&mut pax_tar, b"placeholder.txt", b'0', bad_prov);
        let err_pax = dora
            .upload_episode("ds-prov-pax", &finish_tar(pax_tar), "ep.tar", "idem-pax")
            .unwrap_err();
        assert_eq!(err_pax.contract().status_code, 422);
        assert_eq!(err_pax.contract().error_code, "E_CLOUD_VALIDATION_FAILED");

        // Duplicate provenance entries must fail closed with 422.
        let good_prov = br#"{"episode_index":0,"shared_data_bucket":true,"data_cropped_to_episode":true,"video_slices":{"head":{"path":"videos/head/file-000.mp4","from_timestamp_s":0.0,"to_timestamp_s":0.5}}}"#;
        let mut dup_tar = Vec::new();
        append_entry(&mut dup_tar, b"dorobot_episode_provenance.json", b'0', good_prov);
        append_entry(&mut dup_tar, b"./dorobot_episode_provenance.json", b'0', good_prov);
        let err_dup = dora
            .upload_episode("ds-prov-dup", &finish_tar(dup_tar), "ep.tar", "idem-dup")
            .unwrap_err();
        assert_eq!(err_dup.contract().status_code, 422);
        assert_eq!(err_dup.contract().error_code, "E_CLOUD_VALIDATION_FAILED");

        // Wrong type for video_slices (`[]` instead of object) must fail closed.
        let mut arr_tar = Vec::new();
        append_entry(
            &mut arr_tar,
            b"dorobot_episode_provenance.json",
            b'0',
            br#"{"episode_index":0,"video_slices":[]}"#,
        );
        let err_arr = dora
            .upload_episode("ds-prov-arr", &finish_tar(arr_tar), "ep.tar", "idem-arr")
            .unwrap_err();
        assert_eq!(err_arr.contract().status_code, 422);
        assert_eq!(err_arr.contract().error_code, "E_CLOUD_VALIDATION_FAILED");

        // Truncated tar payload must fail closed.
        let mut trunc_tar = Vec::new();
        append_entry(&mut trunc_tar, b"dorobot_episode_provenance.json", b'0', good_prov);
        trunc_tar.truncate(512 + 10);
        let err_trunc = dora
            .upload_episode("ds-prov-trunc", &trunc_tar, "ep.tar", "idem-trunc")
            .unwrap_err();
        assert_eq!(err_trunc.contract().status_code, 422);
        assert_eq!(err_trunc.contract().error_code, "E_CLOUD_VALIDATION_FAILED");

        // Multipart framing overhead constant is positive and separate from archive payload cap.
        assert!(MAX_EPISODE_MULTIPART_OVERHEAD_BYTES >= 4096);

        let good_tar = make_tar_with_prov(good_prov);
        let ok = dora
            .upload_episode("ds-prov-good", &good_tar, "ep-000000.tar", "idem-prov-good")
            .unwrap();
        assert_eq!(ok.dataset_id, "ds-prov-good");
        srv.stop();
    }

    #[test]
    fn red_green_pr153_malformed_pax_bounds_return_err_without_panic() {
        for bad in [b"1 x".as_slice(), b"01 path=a".as_slice(), b"2 ".as_slice()] {
            let res = parse_pax_path(bad);
            assert!(res.is_err(), "expected Err for malformed PAX {bad:?}, got {res:?}");
        }

        let mut hdr = [0u8; 512];
        let name = b"PaxHeaders.0/bad";
        hdr[..name.len()].copy_from_slice(name);
        hdr[100..108].copy_from_slice(b"0000644\0");
        let pax = b"1 x";
        hdr[124..136].copy_from_slice(format!("{:011o}\0", pax.len()).as_bytes());
        hdr[148..156].fill(b' ');
        hdr[156] = b'x';
        hdr[257..263].copy_from_slice(b"ustar\0");
        hdr[263..265].copy_from_slice(b"00");
        let sum: u32 = hdr.iter().map(|&b| b as u32).sum();
        hdr[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
        let mut tar = Vec::from(hdr);
        tar.extend_from_slice(pax);
        tar.resize(512 + 512 + 1024, 0);
        let err = scan_tar_provenance(&tar).unwrap_err();
        assert!(err.contains("PAX"), "unexpected error: {err}");
    }
}
