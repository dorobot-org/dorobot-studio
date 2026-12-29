//! Pure-Rust training gateway replacing `remote_training_server.py`.
//!
//! Provides:
//! - Byte-for-byte `compute_checkpoint_sha256` matching `studio_edge_export.py`
//! - Strict duplicate-key / non-finite / depth-capped JSON parser
//! - Safe `tar::Archive` extractor (10k members, 512 MiB, no links/devices/traversal/case-fold dupes)
//! - Pure-Rust LeRobot v3 release & Parquet finiteness verification
//! - `TrainingGatewayCore`: single-GPU `E_BUSY`, `ManagedChild(TrainWorker)` monitor, P1-B crash detection
//! - `InProcessTrainingClient`: implements `TrainingTransportClient` over `Arc<TrainingGatewayCore>` (zero port 18590)
//! - `TrainingGatewayHttpServer`: Tokio + ring-only `tokio_rustls` HTTP(S) server with Fail-Closed auth/TLS

use super::{
    compute_nodes::{
        ArtifactFileEntry, JobArtifactsResponse, JobTelemetrySnapshot, LossCurvePoint,
        NodeGpuTelemetry, NodeStatusResponse,
    },
    release::{RecordingReleaseAdapter, ReleaseManifest},
    ssh_provision::parse_nvidia_smi_csv,
    training::{
        is_valid_job_id, map_gateway_status_to_training_error, pack_verified_release_tar,
        TrainingError, TrainingJobPhase, TrainingJobRequest, TrainingTransportClient,
    },
    is_valid_sha256_hex, DatasetFormat, EnvironmentMode,
};
use crate::{
    managed_services::{
        discover_python, probe_service_dependencies, resolve_studio_root, strip_win_prefix,
        ManagedChild, ManagedServiceKind,
    },
    unified_orchestration::pico4_xr::tls::build_server_config,
};
use arrow_array::{Array, FixedSizeListArray, Float32Array, Float64Array, ListArray};
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::{self, Read},
    net::{IpAddr, SocketAddr},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, Sender},
        Arc, Mutex,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use subtle::ConstantTimeEq;
use tar::{Archive, EntryType};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    net::TcpListener,
    sync::{watch, Semaphore},
};
use tokio_rustls::TlsAcceptor;
use uuid::Uuid;

pub const DAEMON_VERSION: &str = env!("CARGO_PKG_VERSION");
pub const CANONICAL_CKPT_FILES: &[&str] = &["model.safetensors", "config.json", "act-contract.json"];
pub const DEFAULT_MAX_UPLOAD_BYTES: usize = 512 * 1024 * 1024;
pub const MAX_JSON_BODY_BYTES: usize = 1024 * 1024;
pub const MAX_TAR_MEMBERS: usize = 10_000;
const MAX_LOSS_CURVE_POINTS: usize = 20_000;
const MAX_TELEMETRY_LOG_LINES: usize = 2_000;
const GPU_CACHE_TTL: Duration = Duration::from_secs(5);
const MAX_JSON_DEPTH: usize = 64;
const MAX_HEADER_BYTES: usize = 32 * 1024;
const MAX_CONCURRENT_CONNS: usize = 32;
const ALLOWED_POLICY_ARCHS: &[&str] = &["act", "diffusion", "vqbet", "hil_serl", "smolvla"];
const ALLOWED_V3_POLICY_ARCHS: &[&str] = &["act"];
const TRAIN_EVENT_PREFIX: &str = "DOROBOT_TRAIN_EVENT:";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GatewayError {
    pub status: u16,
    pub error_code: &'static str,
    pub message: String,
    pub recoverable: bool,
}

impl GatewayError {
    pub fn new(
        status: u16,
        error_code: &'static str,
        message: impl Into<String>,
        recoverable: bool,
    ) -> Self {
        Self {
            status,
            error_code,
            message: message.into(),
            recoverable,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({
            "error": self.message,
            "error_code": self.error_code,
            "recoverable": self.recoverable,
        })
    }

    pub fn to_training_error(&self) -> TrainingError {
        map_gateway_status_to_training_error(
            self.status,
            Some(self.error_code),
            format!("[{}] {}", self.error_code, self.message),
        )
    }
}

/// Exact `dorobot.training.checkpoint/v1` `<Q` length-prefixed SHA-256 matching
/// `tools/g1_workbench/studio_edge_export.py::compute_checkpoint_sha256`.
/// Requires all 3 canonical checkpoint files to exist as regular non-symlink files.
pub fn compute_checkpoint_sha256(checkpoint_dir: &Path) -> Result<String, String> {
    let dir_meta = fs::symlink_metadata(checkpoint_dir)
        .map_err(|e| format!("checkpoint_dir metadata failed: {e}"))?;
    if dir_meta.file_type().is_symlink() || !dir_meta.is_dir() {
        return Err(format!(
            "checkpoint_dir must be a regular non-symlink directory: {}",
            checkpoint_dir.display()
        ));
    }
    let root = fs::canonicalize(checkpoint_dir)
        .map_err(|e| format!("checkpoint_dir canonicalize failed: {e}"))?;
    let mut h = Sha256::new();
    let upd = |h: &mut Sha256, raw: &[u8]| {
        h.update((raw.len() as u64).to_le_bytes());
        h.update(raw);
    };
    upd(&mut h, b"dorobot.training.checkpoint/v1");
    let mut files: Vec<&str> = CANONICAL_CKPT_FILES.to_vec();
    files.sort_unstable();
    for rel in files {
        let p = root.join(rel);
        let meta = fs::symlink_metadata(&p)
            .map_err(|_| format!("Missing required canonical checkpoint file: {rel}"))?;
        if meta.file_type().is_symlink() || !meta.is_file() {
            return Err(format!(
                "Canonical checkpoint file must be a regular non-symlink file: {rel}"
            ));
        }
        let mut fh = File::open(&p)
            .map_err(|e| format!("open checkpoint file {rel} failed: {e}"))?;
        let mut fhash = Sha256::new();
        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = fh
                .read(&mut buf)
                .map_err(|e| format!("read checkpoint file {rel} failed: {e}"))?;
            if n == 0 {
                break;
            }
            fhash.update(&buf[..n]);
        }
        let hex = format!("{:x}", fhash.finalize());
        upd(&mut h, rel.as_bytes());
        upd(&mut h, hex.as_bytes());
    }
    Ok(format!("{:x}", h.finalize()))
}

fn constant_time_eq_bytes(a: &[u8], b: &[u8]) -> bool {
    let ha = Sha256::digest(a);
    let hb = Sha256::digest(b);
    bool::from(ha.ct_eq(&hb))
}

fn is_loopback_ip_str(ip: &str) -> bool {
    let low = ip.trim().to_ascii_lowercase();
    if low == "localhost" || low == "::1" || low == "::ffff:127.0.0.1" {
        return true;
    }
    if let Ok(addr) = low.parse::<IpAddr>() {
        return match addr {
            IpAddr::V4(v4) => v4.is_loopback(),
            IpAddr::V6(v6) => {
                v6.is_loopback() || v6.to_ipv4_mapped().is_some_and(|v4| v4.is_loopback())
            }
        };
    }
    low.starts_with("127.")
}

// ------------------------------------------------------------------ Strict JSON Parser

struct StrictJsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> StrictJsonParser<'a> {
    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() {
            match self.bytes[self.pos] {
                b' ' | b'\t' | b'\r' | b'\n' => self.pos += 1,
                _ => break,
            }
        }
    }

    fn parse_value(&mut self, depth: usize) -> Result<Value, String> {
        if depth > MAX_JSON_DEPTH {
            return Err(format!("JSON nesting depth exceeds {MAX_JSON_DEPTH}"));
        }
        self.skip_ws();
        let Some(&b) = self.bytes.get(self.pos) else {
            return Err("Unexpected end of JSON input".into());
        };
        match b {
            b'{' => self.parse_object(depth + 1),
            b'[' => self.parse_array(depth + 1),
            b'"' => Ok(Value::String(self.parse_string()?)),
            b't' => self.parse_literal(b"true", Value::Bool(true)),
            b'f' => self.parse_literal(b"false", Value::Bool(false)),
            b'n' => self.parse_literal(b"null", Value::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            b'N' | b'I' => Err("Non-standard JSON constant forbidden".into()),
            _ => Err(format!("Unexpected byte 0x{b:02x} in JSON")),
        }
    }

    fn parse_literal(&mut self, lit: &[u8], val: Value) -> Result<Value, String> {
        if self.bytes[self.pos..].starts_with(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err("Invalid JSON literal".into())
        }
    }

    fn parse_string(&mut self) -> Result<String, String> {
        let start = self.pos;
        if self.bytes.get(self.pos) != Some(&b'"') {
            return Err("Expected JSON string".into());
        }
        self.pos += 1;
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            if b == b'"' {
                self.pos += 1;
                let slice = std::str::from_utf8(&self.bytes[start..self.pos])
                    .map_err(|_| "Invalid UTF-8 in JSON string".to_string())?;
                return serde_json::from_str::<String>(slice)
                    .map_err(|e| format!("Invalid JSON string escape: {e}"));
            }
            if b == b'\\' {
                self.pos += 2;
                continue;
            }
            if b < 0x20 {
                return Err("Unescaped control character in JSON string".into());
            }
            self.pos += 1;
        }
        Err("Unterminated JSON string".into())
    }

    fn parse_number(&mut self) -> Result<Value, String> {
        let start = self.pos;
        if self.bytes.get(self.pos) == Some(&b'-') {
            self.pos += 1;
        }
        let int_start = self.pos;
        while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
            self.pos += 1;
        }
        if self.pos == int_start {
            return Err("Invalid JSON number".into());
        }
        if self.bytes.get(self.pos) == Some(&b'.') {
            self.pos += 1;
            let frac_start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err("Invalid JSON fraction".into());
            }
        }
        if matches!(self.bytes.get(self.pos), Some(b'e' | b'E')) {
            self.pos += 1;
            if matches!(self.bytes.get(self.pos), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while self.pos < self.bytes.len() && self.bytes[self.pos].is_ascii_digit() {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err("Invalid JSON exponent".into());
            }
        }
        let slice = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| "Invalid UTF-8 in JSON number".to_string())?;
        let val: Value = serde_json::from_str(slice)
            .map_err(|e| format!("Invalid or non-finite JSON number {slice:?}: {e}"))?;
        if let Some(f) = val.as_f64() {
            if !f.is_finite() {
                return Err("Non-finite JSON number forbidden".into());
            }
        }
        Ok(val)
    }

    fn parse_array(&mut self, depth: usize) -> Result<Value, String> {
        self.pos += 1; // '['
        let mut out = Vec::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b']') {
            self.pos += 1;
            return Ok(Value::Array(out));
        }
        loop {
            out.push(self.parse_value(depth)?);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    return Ok(Value::Array(out));
                }
                _ => return Err("Expected ',' or ']' in JSON array".into()),
            }
        }
    }

    fn parse_object(&mut self, depth: usize) -> Result<Value, String> {
        self.pos += 1; // '{'
        let mut map = Map::new();
        self.skip_ws();
        if self.bytes.get(self.pos) == Some(&b'}') {
            self.pos += 1;
            return Ok(Value::Object(map));
        }
        loop {
            self.skip_ws();
            let key = self.parse_string()?;
            if map.contains_key(&key) {
                return Err(format!("Duplicate JSON key: {key:?}"));
            }
            self.skip_ws();
            if self.bytes.get(self.pos) != Some(&b':') {
                return Err("Expected ':' in JSON object".into());
            }
            self.pos += 1;
            let val = self.parse_value(depth)?;
            map.insert(key, val);
            self.skip_ws();
            match self.bytes.get(self.pos) {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    return Ok(Value::Object(map));
                }
                _ => return Err("Expected ',' or '}' in JSON object".into()),
            }
        }
    }
}

/// Strictly parse UTF-8 JSON rejecting duplicate keys, non-standard constants (`NaN`/`Infinity`),
/// excessive nesting (`> 64`), and trailing bytes.
pub fn parse_strict_json(raw: &[u8]) -> Result<Value, String> {
    if std::str::from_utf8(raw).is_err() {
        return Err("JSON payload must be valid UTF-8".into());
    }
    let mut parser = StrictJsonParser { bytes: raw, pos: 0 };
    let val = parser.parse_value(0)?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err("Trailing content after JSON value".into());
    }
    Ok(val)
}

// ------------------------------------------------------------------ Safe tar extraction

fn is_windows_reserved_device_stem(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg).to_ascii_uppercase();
    matches!(
        stem.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

fn validate_tar_member_name(raw_name: &str) -> Result<PathBuf, String> {
    if raw_name.is_empty()
        || raw_name.starts_with('/')
        || raw_name.contains('\\')
        || raw_name.contains(':')
        || raw_name.contains('\0')
        || raw_name.chars().any(|c| (c as u32) < 32 || (c as u32) == 127)
    {
        return Err(format!("Unsafe tar entry path: {raw_name:?}"));
    }
    let stripped = raw_name.trim_end_matches('/');
    if stripped.is_empty() {
        return Err(format!("Empty tar entry path: {raw_name:?}"));
    }
    let mut rel = PathBuf::new();
    for seg in stripped.split('/') {
        if seg.is_empty()
            || seg == "."
            || seg == ".."
            || seg.starts_with('.')
            || seg.ends_with('.')
            || seg.ends_with(' ')
            || is_windows_reserved_device_stem(seg)
        {
            return Err(format!("Unsafe tar entry path segment: {raw_name:?}"));
        }
        rel.push(seg);
    }
    Ok(rel)
}

pub fn safe_extract_tar(raw_bytes: &[u8], dest: &Path, max_bytes: usize) -> Result<(), String> {
    let dest_canon = fs::canonicalize(dest)
        .map_err(|e| format!("staging dir canonicalize failed: {e}"))?;
    let mut archive = Archive::new(io::Cursor::new(raw_bytes));
    let entries = archive
        .entries()
        .map_err(|e| format!("failed to read tar entries: {e}"))?;
    let mut count = 0usize;
    let mut total_extracted = 0u64;
    let mut seen_files: HashSet<String> = HashSet::new();
    let mut seen_dirs: HashMap<String, String> = HashMap::new();

    for entry_res in entries {
        count += 1;
        if count > MAX_TAR_MEMBERS {
            return Err(format!(
                "Tar archive exceeds member limit ({count} > {MAX_TAR_MEMBERS})"
            ));
        }
        let mut entry = entry_res.map_err(|e| format!("corrupt tar entry: {e}"))?;
        let etype = entry.header().entry_type();
        if !matches!(etype, EntryType::Regular | EntryType::Directory) {
            return Err(format!("Forbidden non-regular tar entry type: {etype:?}"));
        }
        let path_bytes = entry.path_bytes();
        let raw_path = std::str::from_utf8(&path_bytes)
            .map_err(|_| "Non-UTF-8 tar entry path".to_string())?
            .to_string();
        let rel = validate_tar_member_name(&raw_path)?;
        let target = dest_canon.join(&rel);
        if !target.starts_with(&dest_canon) || target == dest_canon {
            return Err(format!("Tar entry escapes staging directory: {raw_path:?}"));
        }
        let norm = rel
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("/");
        let norm_lower = norm.to_lowercase();
        if etype == EntryType::Directory {
            if seen_files.contains(&norm_lower)
                || seen_dirs.get(&norm_lower).is_some_and(|prev| prev != &norm)
            {
                return Err(format!("Duplicate tar entry after case-folding: {raw_path:?}"));
            }
            seen_dirs.insert(norm_lower, norm);
            fs::create_dir_all(&target)
                .map_err(|e| format!("create dir failed for {raw_path:?}: {e}"))?;
            continue;
        }
        if seen_dirs.contains_key(&norm_lower) || !seen_files.insert(norm_lower) {
            return Err(format!("Duplicate tar entry after case-folding: {raw_path:?}"));
        }
        let declared_size = entry
            .header()
            .size()
            .map_err(|e| format!("invalid tar entry size for {raw_path:?}: {e}"))?;
        if total_extracted.saturating_add(declared_size) > max_bytes as u64 {
            return Err("Extracted tar payload exceeds size limit".into());
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)
                .map_err(|e| format!("create parent failed for {raw_path:?}: {e}"))?;
        }
        let mut out = File::create_new(&target)
            .map_err(|e| format!("duplicate or unwritable tar entry {raw_path:?}: {e}"))?;
        let mut written = 0u64;
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = entry
                .read(&mut buf)
                .map_err(|e| format!("read tar entry {raw_path:?} failed: {e}"))?;
            if n == 0 {
                break;
            }
            written = written.saturating_add(n as u64);
            if written > declared_size
                || total_extracted.saturating_add(written) > max_bytes as u64
            {
                return Err("Tar entry exceeded declared size limit".into());
            }
            io::Write::write_all(&mut out, &buf[..n])
                .map_err(|e| format!("write tar entry {raw_path:?} failed: {e}"))?;
        }
        total_extracted = total_extracted.saturating_add(written);
    }
    Ok(())
}

// ------------------------------------------------------------------ Pure-Rust Release & Parquet verifier

fn check_list_floats_finite(
    col: &dyn Array,
    label: &str,
    expected_dim: usize,
) -> Result<(), String> {
    if expected_dim == 0 {
        return Err(format!("Expected positive dimension for {label}"));
    }
    if col.null_count() > 0 {
        return Err(format!("Column {label} contains outer NULL list rows"));
    }
    let (values, start_idx, end_idx): (&dyn Array, usize, usize) =
        if let Some(list) = col.as_any().downcast_ref::<ListArray>() {
            let offsets = list.value_offsets();
            let base = list.offset();
            let len = list.len();
            if len == 0 {
                return Ok(());
            }
            for r in 0..len {
                let s = offsets[base + r];
                let e = offsets[base + r + 1];
                if e < s {
                    return Err(format!("Invalid negative list offset span in {label} row {r}"));
                }
                let row_len = (e - s) as usize;
                if row_len != expected_dim {
                    return Err(format!(
                        "Column {label} row {r} length ({row_len}) != expected dim ({expected_dim})"
                    ));
                }
            }
            let first = offsets[base].max(0) as usize;
            let last = offsets[base + len].max(0) as usize;
            (list.values().as_ref(), first, last)
        } else if let Some(flist) = col.as_any().downcast_ref::<FixedSizeListArray>() {
            let dim = flist.value_length();
            if dim <= 0 || dim as usize != expected_dim {
                return Err(format!(
                    "Column {label} FixedSizeList dim ({dim}) != expected dim ({expected_dim})"
                ));
            }
            let dim_u = dim as usize;
            let first = flist.offset().saturating_mul(dim_u);
            let last = first.saturating_add(flist.len().saturating_mul(dim_u));
            (flist.values().as_ref(), first, last)
        } else {
            return Err(format!(
                "Column {label} must be an Arrow List or FixedSizeList array"
            ));
        };
    if end_idx > values.len() {
        return Err(format!("Column {label} child slice out of bounds"));
    }
    if let Some(f32_arr) = values.as_any().downcast_ref::<Float32Array>() {
        for i in start_idx..end_idx {
            if f32_arr.is_null(i) || !f32_arr.value(i).is_finite() {
                return Err(format!("Non-finite or null float32 in {label} at idx {i}"));
            }
        }
        return Ok(());
    }
    if let Some(f64_arr) = values.as_any().downcast_ref::<Float64Array>() {
        for i in start_idx..end_idx {
            if f64_arr.is_null(i) || !f64_arr.value(i).is_finite() {
                return Err(format!("Non-finite or null float64 in {label} at idx {i}"));
            }
        }
        return Ok(());
    }
    Err(format!("Column {label} must contain float32/float64 elements"))
}

fn verify_lerobot_v3_release_rust(
    dataset_root: &Path,
    expected_sha: Option<&str>,
) -> Result<ReleaseManifest, GatewayError> {
    let root = fs::canonicalize(dataset_root).map_err(|e| {
        GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            format!("Dataset root inaccessible: {e}"),
            false,
        )
    })?;
    let manifest_path = root.join(RecordingReleaseAdapter::MANIFEST_FILENAME);
    let meta = fs::symlink_metadata(&manifest_path).map_err(|_| {
        GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            "Dataset missing verified dorobot_release_manifest.json",
            false,
        )
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            "Release manifest must be a regular file",
            false,
        ));
    }
    let manifest_raw = fs::read(&manifest_path).map_err(|e| {
        GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            format!("Failed to read release manifest: {e}"),
            false,
        )
    })?;
    let manifest_val = parse_strict_json(&manifest_raw).map_err(|e| {
        GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            format!("Invalid release manifest JSON: {e}"),
            false,
        )
    })?;
    let manifest: ReleaseManifest = serde_json::from_value(manifest_val).map_err(|e| {
        GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            format!("Release manifest schema mismatch: {e}"),
            false,
        )
    })?;
    if manifest.format != DatasetFormat::LeRobotV3 {
        return Err(GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            format!("Expected lerobot_v3 release format, got {:?}", manifest.format),
            false,
        ));
    }
    RecordingReleaseAdapter::verify_release_at(&manifest, &root).map_err(|e| {
        GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            format!("Release verification failed: {e}"),
            false,
        )
    })?;
    if let Some(exp) = expected_sha {
        if manifest.bundle_sha256 != exp {
            return Err(GatewayError::new(
                422,
                "E_RELEASE_SHA_MISMATCH",
                format!(
                    "Release SHA-256 mismatch: expected {exp}, got {}",
                    manifest.bundle_sha256
                ),
                false,
            ));
        }
    }

    // Verify LeRobot v3.0 info.json & Parquet finiteness.
    let info_raw = fs::read(root.join("meta/info.json")).map_err(|e| {
        GatewayError::new(422, "E_RELEASE_INVALID", format!("Missing meta/info.json: {e}"), false)
    })?;
    let info = parse_strict_json(&info_raw).map_err(|e| {
        GatewayError::new(422, "E_RELEASE_INVALID", format!("Invalid meta/info.json: {e}"), false)
    })?;
    if info.get("codebase_version").and_then(Value::as_str) != Some("v3.0") {
        return Err(GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            "meta/info.json codebase_version must be 'v3.0'",
            false,
        ));
    }
    if let Some(rtype) = info.get("robot_type").and_then(Value::as_str) {
        if !rtype.trim().is_empty() && rtype.trim() != manifest.profile_id.trim() {
            return Err(GatewayError::new(
                422,
                "E_RELEASE_INVALID",
                format!(
                    "Release manifest profile_id ({}) != info.json robot_type ({rtype})",
                    manifest.profile_id
                ),
                false,
            ));
        }
    }
    let fps = info.get("fps").and_then(Value::as_f64).unwrap_or(0.0);
    if !fps.is_finite() || fps <= 0.0 {
        return Err(GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            "meta/info.json fps must be finite and > 0",
            false,
        ));
    }
    let total_episodes = info
        .get("total_episodes")
        .and_then(Value::as_u64)
        .filter(|&v| v >= 1)
        .ok_or_else(|| {
            GatewayError::new(
                422,
                "E_RELEASE_INVALID",
                "meta/info.json total_episodes must be an integer >= 1",
                false,
            )
        })?;
    let total_frames = info
        .get("total_frames")
        .and_then(Value::as_u64)
        .filter(|&v| v >= 1)
        .ok_or_else(|| {
            GatewayError::new(
                422,
                "E_RELEASE_INVALID",
                "meta/info.json total_frames must be an integer >= 1",
                false,
            )
        })?;
    if total_frames != manifest.qa.total_frames as u64 {
        return Err(GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            format!(
                "meta/info.json total_frames ({total_frames}) != manifest qa.total_frames ({})",
                manifest.qa.total_frames
            ),
            false,
        ));
    }
    let read_feature_dim = |feat_name: &str| -> Result<usize, GatewayError> {
        let shape = info
            .get("features")
            .and_then(|f| f.get(feat_name))
            .and_then(|v| v.get("shape"))
            .and_then(Value::as_array)
            .ok_or_else(|| {
                GatewayError::new(
                    422,
                    "E_RELEASE_INVALID",
                    format!("meta/info.json missing features.{feat_name}.shape"),
                    false,
                )
            })?;
        if shape.len() != 1 {
            return Err(GatewayError::new(
                422,
                "E_RELEASE_INVALID",
                format!("meta/info.json features.{feat_name}.shape must be 1D"),
                false,
            ));
        }
        let dim = shape[0].as_u64().filter(|&d| d >= 1).ok_or_else(|| {
            GatewayError::new(
                422,
                "E_RELEASE_INVALID",
                format!("meta/info.json features.{feat_name}.shape[0] must be >= 1"),
                false,
            )
        })?;
        Ok(dim as usize)
    };
    let state_dim = read_feature_dim("observation.state")?;
    let action_dim = read_feature_dim("action")?;
    let action_names = info
        .get("features")
        .and_then(|f| f.get("action"))
        .and_then(|v| v.get("names"))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            GatewayError::new(
                422,
                "E_RELEASE_INVALID",
                "meta/info.json missing features.action.names array",
                false,
            )
        })?;
    if action_names.len() != action_dim
        || action_names
            .iter()
            .any(|v| v.as_str().is_none_or(|s| s.trim().is_empty()))
    {
        return Err(GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            format!(
                "meta/info.json features.action.names length ({}) must match action_dim ({action_dim}) with non-empty names",
                action_names.len()
            ),
            false,
        ));
    }
    let tasks_file = File::open(root.join("meta/tasks.parquet")).map_err(|e| {
        GatewayError::new(422, "E_RELEASE_INVALID", format!("Missing meta/tasks.parquet: {e}"), false)
    })?;
    let tasks_reader = ParquetRecordBatchReaderBuilder::try_new(tasks_file)
        .and_then(|b| b.build())
        .map_err(|e| {
            GatewayError::new(422, "E_RELEASE_INVALID", format!("Corrupt meta/tasks.parquet: {e}"), false)
        })?;
    let mut task_rows = 0usize;
    for batch_res in tasks_reader {
        let batch = batch_res.map_err(|e| {
            GatewayError::new(422, "E_RELEASE_INVALID", format!("Read tasks.parquet failed: {e}"), false)
        })?;
        task_rows += batch.num_rows();
    }
    if task_rows == 0 {
        return Err(GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            "meta/tasks.parquet must contain at least one task",
            false,
        ));
    }

    let ep_meta_files: Vec<PathBuf> = manifest
        .files
        .keys()
        .filter(|rel| rel.starts_with("meta/episodes/") && rel.ends_with(".parquet"))
        .map(|rel| root.join(rel))
        .collect();
    if ep_meta_files.is_empty() {
        return Err(GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            "Missing required meta/episodes/**/*.parquet metadata file",
            false,
        ));
    }
    let mut ep_meta_rows = 0usize;
    for ep_pf in ep_meta_files {
        let f = File::open(&ep_pf).map_err(|e| {
            GatewayError::new(422, "E_RELEASE_INVALID", format!("Open episodes parquet failed: {e}"), false)
        })?;
        let reader = ParquetRecordBatchReaderBuilder::try_new(f)
            .and_then(|b| b.build())
            .map_err(|e| {
                GatewayError::new(422, "E_RELEASE_INVALID", format!("Corrupt episodes parquet: {e}"), false)
            })?;
        for batch_res in reader {
            let batch = batch_res.map_err(|e| {
                GatewayError::new(422, "E_RELEASE_INVALID", format!("Read episodes parquet failed: {e}"), false)
            })?;
            ep_meta_rows += batch.num_rows();
        }
    }
    if ep_meta_rows == 0 || ep_meta_rows as u64 != total_episodes {
        return Err(GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            format!(
                "meta/episodes row count ({ep_meta_rows}) != info.json total_episodes ({total_episodes})"
            ),
            false,
        ));
    }

    let mut total_data_rows = 0usize;
    let mut parquet_files: Vec<PathBuf> = manifest
        .files
        .keys()
        .filter(|rel| rel.starts_with("data/") && rel.ends_with(".parquet"))
        .map(|rel| root.join(rel))
        .collect();
    parquet_files.sort();
    if parquet_files.is_empty() {
        return Err(GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            "Release contains no data/*.parquet files",
            false,
        ));
    }
    for pf in parquet_files {
        let f = File::open(&pf).map_err(|e| {
            GatewayError::new(422, "E_RELEASE_INVALID", format!("Open parquet failed: {e}"), false)
        })?;
        let reader = ParquetRecordBatchReaderBuilder::try_new(f)
            .and_then(|b| b.build())
            .map_err(|e| {
                GatewayError::new(422, "E_RELEASE_INVALID", format!("Corrupt data parquet: {e}"), false)
            })?;
        for batch_res in reader {
            let batch = batch_res.map_err(|e| {
                GatewayError::new(422, "E_RELEASE_INVALID", format!("Read data parquet failed: {e}"), false)
            })?;
            let schema = batch.schema();
            for (col_name, expected_dim) in [("observation.state", state_dim), ("action", action_dim)] {
                let idx = schema.index_of(col_name).map_err(|_| {
                    GatewayError::new(
                        422,
                        "E_RELEASE_INVALID",
                        format!("Missing column {col_name:?} in {}", pf.display()),
                        false,
                    )
                })?;
                check_list_floats_finite(batch.column(idx).as_ref(), col_name, expected_dim)
                    .map_err(|e| GatewayError::new(422, "E_RELEASE_INVALID", e, false))?;
            }
            total_data_rows += batch.num_rows();
        }
    }
    if total_data_rows != manifest.qa.total_frames as usize {
        return Err(GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            format!(
                "Parquet row count ({total_data_rows}) != manifest qa.total_frames ({})",
                manifest.qa.total_frames
            ),
            false,
        ));
    }
    Ok(manifest)
}

// ------------------------------------------------------------------ TrainingGatewayCore

#[derive(Clone, Debug)]
pub struct TrainingGatewayConfig {
    pub work_dir: PathBuf,
    pub node_id: Option<String>,
    pub token: Option<String>,
    pub allow_local_file_uri: bool,
    pub max_upload_bytes: usize,
    pub steps_per_epoch: u32,
    pub batch_size: u32,
    pub chunk_size: u32,
    pub n_action_steps: u32,
    pub random_backbone: bool,
    pub device: String,
    pub studio_root: Option<PathBuf>,
    pub python_path: Option<PathBuf>,
}

impl TrainingGatewayConfig {
    pub fn for_work_dir(work_dir: PathBuf) -> Self {
        Self {
            work_dir,
            node_id: None,
            token: None,
            allow_local_file_uri: false,
            max_upload_bytes: DEFAULT_MAX_UPLOAD_BYTES,
            steps_per_epoch: 1,
            batch_size: 2,
            chunk_size: 4,
            n_action_steps: 2,
            random_backbone: false,
            device: "auto".into(),
            studio_root: None,
            python_path: None,
        }
    }
}

struct JobRecord {
    phase: TrainingJobPhase,
    started_at: Instant,
    finished_at: Option<Instant>,
    dataset_release_sha256: String,
    checkpoint_dir: Option<PathBuf>,
    checkpoint_sha256: Option<String>,
    cancel_flag: Arc<AtomicBool>,
    child: Option<Arc<Mutex<ManagedChild>>>,
    monitor: Option<JoinHandle<()>>,
    log_tail: Arc<Mutex<Vec<String>>>,
    loss_curve: Arc<Mutex<Vec<LossCurvePoint>>>,
    log_lines: Arc<Mutex<Vec<String>>>,
    log_dropped_count: Arc<Mutex<usize>>,
}

struct CoreState {
    jobs: HashMap<String, JobRecord>,
    active_job_id: Option<String>,
    shutting_down: bool,
}

pub struct TrainingGatewayCore {
    config: TrainingGatewayConfig,
    releases_dir: PathBuf,
    staging_dir: PathBuf,
    jobs_dir: PathBuf,
    started_at: Instant,
    gpu_cache: Mutex<(Option<Instant>, Vec<NodeGpuTelemetry>)>,
    state: Mutex<CoreState>,
}

fn resolve_gateway_studio_root(explicit: Option<&Path>) -> Result<PathBuf, (String, String)> {
    if let Some(r) = explicit {
        return Ok(r.to_path_buf());
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(worker_dir) = exe.parent().and_then(Path::parent).map(|p| p.join("worker")) {
            if worker_dir.join("train_worker.py").is_file() {
                return Ok(worker_dir);
            }
        }
    }
    resolve_studio_root()
}

fn query_disk_space_bytes(path: &Path) -> (Option<u64>, Option<u64>) {
    #[cfg(unix)]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c_path) = CString::new(path.as_os_str().as_bytes()) {
            let mut vfs: libc::statvfs = unsafe { std::mem::zeroed() };
            let rc = unsafe { libc::statvfs(c_path.as_ptr(), &mut vfs) };
            if rc == 0 {
                let frsize = vfs.f_frsize as u64;
                let free = (vfs.f_bavail as u64).saturating_mul(frsize);
                let total = (vfs.f_blocks as u64).saturating_mul(frsize);
                return (Some(free), Some(total));
            }
        }
        (None, None)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        (None, None)
    }
}

fn query_nvidia_smi_gpus() -> Vec<NodeGpuTelemetry> {
    let Ok(out) = std::process::Command::new("nvidia-smi")
        .args([
            "--query-gpu=index,name,memory.used,memory.total,utilization.gpu,temperature.gpu",
            "--format=csv,noheader,nounits",
        ])
        .output()
    else {
        return Vec::new();
    };
    if !out.status.success() {
        return Vec::new();
    }
    parse_nvidia_smi_csv(&String::from_utf8_lossy(&out.stdout))
}

fn sha256_file_bytes(path: &Path) -> Result<(u64, String), GatewayError> {
    let meta = fs::symlink_metadata(path).map_err(|e| {
        GatewayError::new(404, "E_NOT_FOUND", format!("missing artifact {}: {e}", path.display()), false)
    })?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return Err(GatewayError::new(
            422,
            "E_RELEASE_INVALID",
            format!("artifact must be a regular non-symlink file: {}", path.display()),
            false,
        ));
    }
    let mut fh = File::open(path).map_err(|e| {
        GatewayError::new(500, "E_INTERNAL", format!("open artifact failed: {e}"), false)
    })?;
    let mut h = Sha256::new();
    let mut total = 0u64;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = fh.read(&mut buf).map_err(|e| {
            GatewayError::new(500, "E_INTERNAL", format!("read artifact failed: {e}"), false)
        })?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        h.update(&buf[..n]);
    }
    Ok((total, format!("{:x}", h.finalize())))
}

impl TrainingGatewayCore {
    pub fn new(config: TrainingGatewayConfig) -> Result<Self, GatewayError> {
        let work_dir = strip_win_prefix(&config.work_dir);
        fs::create_dir_all(&work_dir).map_err(|e| {
            GatewayError::new(500, "E_INTERNAL", format!("mkdir work_dir failed: {e}"), false)
        })?;
        let work_canon = strip_win_prefix(&fs::canonicalize(&work_dir).map_err(|e| {
            GatewayError::new(500, "E_INTERNAL", format!("canonicalize work_dir failed: {e}"), false)
        })?);
        let releases_dir = work_canon.join("releases");
        let staging_dir = work_canon.join("staging");
        let jobs_dir = work_canon.join("jobs");
        for d in [&releases_dir, &staging_dir, &jobs_dir] {
            fs::create_dir_all(d).map_err(|e| {
                GatewayError::new(500, "E_INTERNAL", format!("mkdir {} failed: {e}", d.display()), false)
            })?;
        }
        let mut cfg = config;
        cfg.work_dir = work_canon;
        cfg.token = cfg.token.and_then(|t| {
            let trimmed = t.trim().to_string();
            if trimmed.is_empty() { None } else { Some(trimmed) }
        });
        cfg.steps_per_epoch = cfg.steps_per_epoch.max(1);
        cfg.batch_size = cfg.batch_size.max(1);
        cfg.chunk_size = cfg.chunk_size.max(1);
        cfg.n_action_steps = cfg.n_action_steps.max(1).min(cfg.chunk_size);
        Ok(Self {
            config: cfg,
            releases_dir,
            staging_dir,
            jobs_dir,
            started_at: Instant::now(),
            gpu_cache: Mutex::new((None, Vec::new())),
            state: Mutex::new(CoreState {
                jobs: HashMap::new(),
                active_job_id: None,
                shutting_down: false,
            }),
        })
    }

    pub fn check_auth(&self, auth_header: Option<&str>) -> bool {
        let Some(ref expected) = self.config.token else {
            return true;
        };
        let Some(hdr) = auth_header else {
            return false;
        };
        let Some(presented) = hdr.strip_prefix("Bearer ") else {
            return false;
        };
        constant_time_eq_bytes(presented.as_bytes(), expected.as_bytes())
    }

    pub fn probe_health(&self) -> Value {
        let probed = self
            .config
            .python_path
            .clone()
            .or_else(|| {
                resolve_gateway_studio_root(self.config.studio_root.as_deref())
                    .ok()
                    .and_then(|r| discover_python(&r).ok())
            })
            .map(|py| probe_service_dependencies(&py, ManagedServiceKind::TrainWorker));
        let (cuda, device, gpu_name) = match probed {
            Some(rep) if rep.is_ready() => {
                let c = rep.cuda_available.unwrap_or(false);
                (c, if c { "cuda" } else { "cpu" }, rep.device_label)
            }
            _ => (false, "cpu", None),
        };
        json!({
            "ok": true,
            "cuda": cuda,
            "cuda_available": cuda,
            "gpu_name": gpu_name,
            "device": device,
        })
    }

    pub fn active_log_tail(&self) -> Vec<String> {
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        let Some(ref jid) = guard.active_job_id else {
            return Vec::new();
        };
        guard
            .jobs
            .get(jid)
            .map(|rec| rec.log_tail.lock().unwrap_or_else(|e| e.into_inner()).clone())
            .unwrap_or_default()
    }

    pub fn store_verified_release_tar(
        &self,
        expected_sha: &str,
        raw_bytes: &[u8],
    ) -> Result<Value, GatewayError> {
        if !is_valid_sha256_hex(expected_sha) {
            return Err(GatewayError::new(
                400,
                "E_INPUT_INVALID",
                "X-Release-Sha256 must be 64 lowercase hex characters",
                false,
            ));
        }
        if raw_bytes.is_empty() {
            return Err(GatewayError::new(
                400,
                "E_INPUT_INVALID",
                "Empty tar upload body",
                false,
            ));
        }
        if raw_bytes.len() > self.config.max_upload_bytes {
            return Err(GatewayError::new(
                413,
                "E_PAYLOAD_TOO_LARGE",
                "Upload exceeds max_upload_bytes limit",
                false,
            ));
        }
        let stage_name = format!(
            "s-{}-{}",
            &expected_sha[..12],
            &Uuid::new_v4().simple().to_string()[..8]
        );
        let stage = self.staging_dir.join(stage_name);
        fs::create_dir(&stage).map_err(|e| {
            GatewayError::new(
                500,
                "E_INTERNAL",
                format!("Failed to create upload staging dir: {e}"),
                false,
            )
        })?;
        let mut keep_stage = false;
        let res = (|| -> Result<Value, GatewayError> {
            safe_extract_tar(raw_bytes, &stage, self.config.max_upload_bytes).map_err(|e| {
                GatewayError::new(400, "E_INPUT_INVALID", format!("Invalid tar archive: {e}"), false)
            })?;
            verify_lerobot_v3_release_rust(&stage, Some(expected_sha))?;

            let target = self.releases_dir.join(expected_sha);
            let _lock = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if target.is_dir() {
                if verify_lerobot_v3_release_rust(&target, Some(expected_sha)).is_ok() {
                    return Ok(json!({
                        "dataset_uri": format!("release://{expected_sha}"),
                        "dataset_release_sha256": expected_sha,
                    }));
                }
                let _ = fs::remove_dir_all(&target);
            }
            fs::rename(&stage, &target).map_err(|e| {
                GatewayError::new(
                    500,
                    "E_INTERNAL",
                    format!("Failed to finalize uploaded release dir: {e}"),
                    false,
                )
            })?;
            keep_stage = true;
            Ok(json!({
                "dataset_uri": format!("release://{expected_sha}"),
                "dataset_release_sha256": expected_sha,
            }))
        })();
        if !keep_stage {
            let _ = fs::remove_dir_all(&stage);
        }
        res
    }

    fn resolve_dataset_uri(
        &self,
        uri: &str,
        expected_sha: &str,
        client_ip: &str,
    ) -> Result<PathBuf, GatewayError> {
        let trimmed = uri.trim();
        if trimmed.is_empty() || trimmed.contains('\\') {
            return Err(GatewayError::new(
                400,
                "E_INPUT_INVALID",
                "dataset_uri must be a non-empty URI without backslashes",
                false,
            ));
        }
        if let Some(rest) = trimmed.strip_prefix("release://") {
            let rel_sha = rest.trim_matches('/');
            if !is_valid_sha256_hex(rel_sha) {
                return Err(GatewayError::new(
                    400,
                    "E_INPUT_INVALID",
                    "release:// URI must contain a 64-hex SHA-256",
                    false,
                ));
            }
            if rel_sha != expected_sha {
                return Err(GatewayError::new(
                    400,
                    "E_INPUT_INVALID",
                    "release:// SHA-256 does not match dataset_release_sha256",
                    false,
                ));
            }
            let target = self.releases_dir.join(rel_sha);
            let canon = fs::canonicalize(&target).map_err(|_| {
                GatewayError::new(
                    400,
                    "E_INPUT_INVALID",
                    format!("Release not uploaded: {rel_sha}"),
                    false,
                )
            })?;
            let rel_canon = fs::canonicalize(&self.releases_dir).map_err(|e| {
                GatewayError::new(500, "E_INTERNAL", format!("releases_dir error: {e}"), false)
            })?;
            if !canon.starts_with(&rel_canon) || !canon.is_dir() {
                return Err(GatewayError::new(
                    400,
                    "E_INPUT_INVALID",
                    format!("Release not uploaded: {rel_sha}"),
                    false,
                ));
            }
            return Ok(strip_win_prefix(&canon));
        }
        if trimmed.to_ascii_lowercase().starts_with("file://") {
            if !self.config.allow_local_file_uri || !is_loopback_ip_str(client_ip) {
                return Err(GatewayError::new(
                    400,
                    "E_INPUT_INVALID",
                    "file:// dataset_uri is forbidden unless loopback with --allow-local-file-uri",
                    false,
                ));
            }
            let parsed = url::Url::parse(trimmed).map_err(|e| {
                GatewayError::new(400, "E_INPUT_INVALID", format!("Invalid file:// URI: {e}"), false)
            })?;
            let host = parsed.host_str().unwrap_or("");
            if !host.is_empty() && !host.eq_ignore_ascii_case("localhost") {
                return Err(GatewayError::new(
                    400,
                    "E_INPUT_INVALID",
                    "file:// URI with remote host is forbidden",
                    false,
                ));
            }
            let path = parsed.to_file_path().map_err(|_| {
                GatewayError::new(400, "E_INPUT_INVALID", "Invalid local file:// path", false)
            })?;
            let canon = fs::canonicalize(&path).map_err(|e| {
                GatewayError::new(
                    400,
                    "E_INPUT_INVALID",
                    format!("Local dataset directory does not exist: {e}"),
                    false,
                )
            })?;
            if !canon.is_dir() {
                return Err(GatewayError::new(
                    400,
                    "E_INPUT_INVALID",
                    "Local dataset path is not a directory",
                    false,
                ));
            }
            return Ok(strip_win_prefix(&canon));
        }
        Err(GatewayError::new(
            400,
            "E_INPUT_INVALID",
            format!("Unsupported dataset_uri scheme: {trimmed:?}"),
            false,
        ))
    }

    pub fn submit_job(
        self: &Arc<Self>,
        payload: &Value,
        client_ip: &str,
    ) -> Result<Value, GatewayError> {
        let Some(obj) = payload.as_object() else {
            return Err(GatewayError::new(
                400,
                "E_INPUT_INVALID",
                "Request body must be a JSON object",
                false,
            ));
        };
        let job_id = obj
            .get("job_id")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::new(400, "E_INPUT_INVALID", "Invalid job_id", false))?;
        if !is_valid_job_id(job_id) {
            return Err(GatewayError::new(400, "E_INPUT_INVALID", "Invalid job_id", false));
        }
        let release_sha = obj
            .get("dataset_release_sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                GatewayError::new(
                    400,
                    "E_INPUT_INVALID",
                    "dataset_release_sha256 must be 64 lowercase hex characters",
                    false,
                )
            })?;
        if !is_valid_sha256_hex(release_sha) {
            return Err(GatewayError::new(
                400,
                "E_INPUT_INVALID",
                "dataset_release_sha256 must be 64 lowercase hex characters",
                false,
            ));
        }
        let dataset_uri = obj
            .get("dataset_uri")
            .and_then(Value::as_str)
            .ok_or_else(|| GatewayError::new(400, "E_INPUT_INVALID", "Missing dataset_uri", false))?;
        let provenance_str = obj
            .get("provenance")
            .and_then(Value::as_str)
            .ok_or_else(|| {
                GatewayError::new(400, "E_INPUT_INVALID", "provenance must be 'sim' or 'real'", false)
            })?;
        let req_provenance = match provenance_str {
            "sim" => EnvironmentMode::Sim,
            "real" => EnvironmentMode::Real,
            _ => {
                return Err(GatewayError::new(
                    400,
                    "E_INPUT_INVALID",
                    "provenance must be 'sim' or 'real'",
                    false,
                ));
            }
        };
        let policy_arch = obj
            .get("policy_arch")
            .and_then(Value::as_str)
            .map(|s| s.trim().to_ascii_lowercase())
            .ok_or_else(|| {
                GatewayError::new(400, "E_UNSUPPORTED_ARCH", "Unsupported policy_arch", false)
            })?;
        if !ALLOWED_POLICY_ARCHS.contains(&policy_arch.as_str()) {
            return Err(GatewayError::new(
                400,
                "E_UNSUPPORTED_ARCH",
                format!("Unsupported policy_arch: {policy_arch:?}"),
                false,
            ));
        }
        if !ALLOWED_V3_POLICY_ARCHS.contains(&policy_arch.as_str()) {
            return Err(GatewayError::new(
                400,
                "E_UNSUPPORTED_ARCH",
                format!("LeRobot v3 training supports only [\"act\"], got {policy_arch:?}"),
                false,
            ));
        }
        let epochs_u64 = obj
            .get("epochs")
            .and_then(Value::as_u64)
            .filter(|&e| e >= 1)
            .ok_or_else(|| {
                GatewayError::new(400, "E_INPUT_INVALID", "epochs must be an integer >= 1", false)
            })?;
        let requested_profile_id = obj.get("profile_id").and_then(Value::as_str).map(str::trim);

        let is_immutable_release = dataset_uri.starts_with("release://");
        let dataset_path = self.resolve_dataset_uri(dataset_uri, release_sha, client_ip)?;
        let manifest = verify_lerobot_v3_release_rust(&dataset_path, Some(release_sha))?;
        if req_provenance != manifest.provenance {
            return Err(GatewayError::new(
                400,
                "E_PROVENANCE_MISMATCH",
                format!(
                    "Requested provenance {:?} does not match verified release provenance {:?}",
                    req_provenance.label(),
                    manifest.provenance.label()
                ),
                false,
            ));
        }
        if let Some(pid) = requested_profile_id {
            if pid != manifest.profile_id.trim() {
                return Err(GatewayError::new(
                    400,
                    "E_PROFILE_MISMATCH",
                    format!(
                        "Requested profile_id {pid:?} does not match verified release profile_id {:?}",
                        manifest.profile_id
                    ),
                    false,
                ));
            }
        }

        let studio_root = resolve_gateway_studio_root(self.config.studio_root.as_deref())
            .map_err(|(_zh, en)| GatewayError::new(500, "E_INTERNAL", en, false))?;
        let python = match self.config.python_path.clone() {
            Some(p) => p,
            None => discover_python(&studio_root)
                .map_err(|(_zh, en)| GatewayError::new(500, "E_INTERNAL", en, false))?,
        };

        let cancel_flag = Arc::new(AtomicBool::new(false));
        let log_tail = Arc::new(Mutex::new(Vec::<String>::new()));
        let loss_curve = Arc::new(Mutex::new(Vec::<LossCurvePoint>::new()));
        let log_lines = Arc::new(Mutex::new(Vec::<String>::new()));
        let log_dropped_count = Arc::new(Mutex::new(0usize));

        {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutting_down {
                return Err(GatewayError::new(
                    503,
                    "E_SERVICE_STOPPING",
                    "Training gateway is shutting down",
                    true,
                ));
            }
            if guard.jobs.contains_key(job_id) {
                return Err(GatewayError::new(
                    409,
                    "E_DUPLICATE_JOB",
                    format!("Duplicate job_id: {job_id}"),
                    false,
                ));
            }
            if let Some(ref active_id) = guard.active_job_id {
                if guard
                    .jobs
                    .get(active_id)
                    .is_some_and(|r| !r.phase.is_terminal())
                {
                    return Err(GatewayError::new(
                        409,
                        "E_BUSY",
                        format!("GPU worker busy with active job {active_id}"),
                        true,
                    ));
                }
            }
            guard.active_job_id = Some(job_id.to_string());
            guard.jobs.insert(
                job_id.to_string(),
                JobRecord {
                    phase: TrainingJobPhase::Queued,
                    started_at: Instant::now(),
                    finished_at: None,
                    dataset_release_sha256: release_sha.to_string(),
                    checkpoint_dir: None,
                    checkpoint_sha256: None,
                    cancel_flag: Arc::clone(&cancel_flag),
                    child: None,
                    monitor: None,
                    log_tail: Arc::clone(&log_tail),
                    loss_curve: Arc::clone(&loss_curve),
                    log_lines: Arc::clone(&log_lines),
                    log_dropped_count: Arc::clone(&log_dropped_count),
                },
            );
        }

        let job_out = self.jobs_dir.join(job_id);
        let cfg_dir = self.staging_dir.join(format!("cfg-{job_id}"));
        let _ = fs::create_dir_all(&cfg_dir);
        let cfg_path = cfg_dir.join("worker-config.json");
        let steps = epochs_u64.saturating_mul(self.config.steps_per_epoch as u64).max(1);
        let worker_cfg = json!({
            "job_id": job_id,
            "dataset_release_sha256": release_sha,
            "dataset_path": strip_win_prefix(&dataset_path),
            "output_dir": strip_win_prefix(&job_out),
            "parameters": {
                "provider": policy_arch,
                "steps": steps,
                "steps_per_epoch": self.config.steps_per_epoch,
                "batch_size": self.config.batch_size,
                "microbatch_size": 1,
                "chunk_size": self.config.chunk_size,
                "n_action_steps": self.config.n_action_steps,
                "random_backbone": self.config.random_backbone,
                "device": self.config.device,
                "preverified_by_rust": is_immutable_release,
            }
        });
        if let Err(e) = fs::write(
            &cfg_path,
            serde_json::to_vec(&worker_cfg).unwrap_or_default(),
        ) {
            self.finish_job_phase(
                job_id,
                TrainingJobPhase::Failed {
                    reason: format!("Failed to write worker config: {e}"),
                },
            );
            return Err(GatewayError::new(
                500,
                "E_INTERNAL",
                format!("Failed to write worker config: {e}"),
                false,
            ));
        }

        let (line_tx, line_rx): (Sender<String>, Receiver<String>) = mpsc::channel();
        let args = vec![
            "--job-config".to_string(),
            strip_win_prefix(&cfg_path).to_string_lossy().into_owned(),
        ];
        let child = match ManagedChild::spawn_allowlisted_sanitized_env(
            ManagedServiceKind::TrainWorker,
            &studio_root,
            &python,
            &args,
            &[],
            &[],
            Some(line_tx),
        ) {
            Ok(c) => Arc::new(Mutex::new(c)),
            Err((_zh, en)) => {
                let _ = fs::remove_dir_all(&cfg_dir);
                self.finish_job_phase(
                    job_id,
                    TrainingJobPhase::Failed {
                        reason: en.clone(),
                    },
                );
                return Err(GatewayError::new(500, "E_INTERNAL", en, false));
            }
        };

        let aborted_before_monitor = cancel_flag.load(Ordering::Acquire)
            || self
                .state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .shutting_down;
        if aborted_before_monitor {
            cancel_flag.store(true, Ordering::SeqCst);
            child
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .stop_graceful(ManagedServiceKind::TrainWorker.stop_grace());
            let _ = fs::remove_dir_all(&cfg_dir);
            self.finish_job_phase(job_id, TrainingJobPhase::Cancelled);
            return Err(GatewayError::new(
                503,
                "E_SERVICE_STOPPING",
                "Training job cancelled during startup",
                true,
            ));
        }

        let core_ref = Arc::clone(self);
        let jid = job_id.to_string();
        let rel_sha = release_sha.to_string();
        let verified_prov = manifest.provenance;
        let child_mon = Arc::clone(&child);
        let cancel_mon = Arc::clone(&cancel_flag);
        let tail_mon = Arc::clone(&log_tail);
        let curve_mon = Arc::clone(&loss_curve);
        let lines_mon = Arc::clone(&log_lines);
        let dropped_mon = Arc::clone(&log_dropped_count);
        let cfg_dir_mon = cfg_dir.clone();

        let monitor = match thread::Builder::new()
            .name(format!("train-gw-{jid}"))
            .spawn(move || {
                core_ref.monitor_worker(
                    jid,
                    rel_sha,
                    verified_prov,
                    child_mon,
                    line_rx,
                    cancel_mon,
                    tail_mon,
                    curve_mon,
                    lines_mon,
                    dropped_mon,
                    cfg_dir_mon,
                );
            }) {
            Ok(h) => h,
            Err(e) => {
                cancel_flag.store(true, Ordering::SeqCst);
                child
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .stop_graceful(ManagedServiceKind::TrainWorker.stop_grace());
                let _ = fs::remove_dir_all(&cfg_dir);
                let reason = format!("Failed to spawn training monitor thread: {e}");
                self.finish_job_phase(job_id, TrainingJobPhase::Failed { reason: reason.clone() });
                return Err(GatewayError::new(500, "E_INTERNAL", reason, false));
            }
        };

        let abort_after_spawn = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            if guard.shutting_down || cancel_flag.load(Ordering::Acquire) {
                true
            } else {
                if let Some(rec) = guard.jobs.get_mut(job_id) {
                    rec.child = Some(Arc::clone(&child));
                    rec.monitor = Some(monitor);
                    return Ok(json!({ "job_id": job_id }));
                }
                true
            }
        };
        if abort_after_spawn {
            cancel_flag.store(true, Ordering::SeqCst);
            child
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .stop_graceful(ManagedServiceKind::TrainWorker.stop_grace());
            let _ = monitor.join();
            let _ = fs::remove_dir_all(&cfg_dir);
            self.finish_job_phase(job_id, TrainingJobPhase::Cancelled);
            return Err(GatewayError::new(
                503,
                "E_SERVICE_STOPPING",
                "Training job cancelled during startup",
                true,
            ));
        }
        Ok(json!({ "job_id": job_id }))
    }

    #[allow(clippy::too_many_arguments)]
    fn monitor_worker(
        &self,
        job_id: String,
        release_sha: String,
        verified_prov: EnvironmentMode,
        child: Arc<Mutex<ManagedChild>>,
        line_rx: Receiver<String>,
        cancel_flag: Arc<AtomicBool>,
        log_tail: Arc<Mutex<Vec<String>>>,
        loss_curve: Arc<Mutex<Vec<LossCurvePoint>>>,
        log_lines: Arc<Mutex<Vec<String>>>,
        log_dropped_count: Arc<Mutex<usize>>,
        cfg_dir: PathBuf,
    ) {
        let mut terminal: Option<TrainingJobPhase> = None;
        let append_log = |line: &str| {
            let trimmed = line.trim_end();
            if trimmed.is_empty() {
                return;
            }
            let mut lines = log_lines.lock().unwrap_or_else(|e| e.into_inner());
            lines.push(trimmed.chars().take(512).collect());
            if lines.len() > MAX_TELEMETRY_LOG_LINES {
                let overflow = lines.len() - MAX_TELEMETRY_LOG_LINES;
                lines.drain(0..overflow);
                let mut dropped = log_dropped_count.lock().unwrap_or_else(|e| e.into_inner());
                *dropped = dropped.saturating_add(overflow);
            }
        };
        let record_verified = |job_id: &str, ckpt_info: Option<(PathBuf, String)>| {
            if let Some((dir, sha)) = ckpt_info {
                let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
                if let Some(rec) = guard.jobs.get_mut(job_id) {
                    rec.checkpoint_dir = Some(dir);
                    rec.checkpoint_sha256 = Some(sha);
                }
            }
        };
        loop {
            if cancel_flag.load(Ordering::SeqCst) {
                child
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .stop_graceful(ManagedServiceKind::TrainWorker.stop_grace());
                terminal = Some(TrainingJobPhase::Cancelled);
                break;
            }
            while let Ok(line) = line_rx.try_recv() {
                if let Some(json_str) = line.strip_prefix(TRAIN_EVENT_PREFIX) {
                    if let Ok(ev) = parse_strict_json(json_str.as_bytes()) {
                        match ev.get("type").and_then(Value::as_str) {
                            Some("preparing") => {
                                self.update_non_terminal(&job_id, TrainingJobPhase::Preparing);
                            }
                            Some("progress") => {
                                let epoch = ev.get("epoch").and_then(Value::as_u64).unwrap_or(0) as u32;
                                let step = ev.get("step").and_then(Value::as_u64).unwrap_or(epoch as u64);
                                let total = ev
                                    .get("total_epochs")
                                    .and_then(Value::as_u64)
                                    .unwrap_or(1)
                                    .max(1) as u32;
                                let loss = ev
                                    .get("loss")
                                    .and_then(Value::as_f64)
                                    .filter(|v| v.is_finite())
                                    .unwrap_or(0.0);
                                let lr = ev
                                    .get("lr")
                                    .and_then(Value::as_f64)
                                    .filter(|v| v.is_finite())
                                    .unwrap_or(1e-5);
                                {
                                    let mut curve = loss_curve.lock().unwrap_or_else(|e| e.into_inner());
                                    if curve.len() < MAX_LOSS_CURVE_POINTS {
                                        curve.push(LossCurvePoint { step, epoch, loss, lr });
                                    }
                                }
                                self.update_non_terminal(
                                    &job_id,
                                    TrainingJobPhase::Running {
                                        epoch,
                                        total_epochs: total,
                                        loss,
                                    },
                                );
                            }
                            Some("completed") => {
                                let (phase, ckpt_info) = self.verify_completed_event(
                                    &job_id,
                                    &ev,
                                    &release_sha,
                                    verified_prov,
                                );
                                record_verified(&job_id, ckpt_info);
                                terminal = Some(phase);
                            }
                            Some("cancelled") => {
                                terminal = Some(TrainingJobPhase::Cancelled);
                            }
                            Some("failed") => {
                                let reason = ev
                                    .get("reason")
                                    .and_then(Value::as_str)
                                    .unwrap_or("Training worker reported failure")
                                    .chars()
                                    .take(512)
                                    .collect();
                                terminal = Some(TrainingJobPhase::Failed { reason });
                            }
                            _ => {}
                        }
                    }
                } else {
                    append_log(&line);
                }
            }
            let (alive, tail) = {
                let mut g = child.lock().unwrap_or_else(|e| e.into_inner());
                (g.is_alive(), g.log_tail())
            };
            *log_tail.lock().unwrap_or_else(|e| e.into_inner()) = tail.clone();
            if terminal.is_some() || !alive {
                break;
            }
            thread::sleep(Duration::from_millis(80));
        }

        // Drain any trailing event emitted right before exit.
        if terminal.is_none() {
            while let Ok(line) = line_rx.try_recv() {
                if let Some(json_str) = line.strip_prefix(TRAIN_EVENT_PREFIX) {
                    if let Ok(ev) = parse_strict_json(json_str.as_bytes()) {
                        match ev.get("type").and_then(Value::as_str) {
                            Some("completed") => {
                                let (phase, ckpt_info) = self.verify_completed_event(
                                    &job_id,
                                    &ev,
                                    &release_sha,
                                    verified_prov,
                                );
                                record_verified(&job_id, ckpt_info);
                                terminal = Some(phase);
                            }
                            Some("cancelled") => terminal = Some(TrainingJobPhase::Cancelled),
                            Some("failed") => {
                                let reason = ev
                                    .get("reason")
                                    .and_then(Value::as_str)
                                    .unwrap_or("Training worker reported failure")
                                    .chars()
                                    .take(512)
                                    .collect();
                                terminal = Some(TrainingJobPhase::Failed { reason });
                            }
                            _ => {}
                        }
                    }
                } else {
                    append_log(&line);
                }
            }
        }
        let tail_final = {
            let mut g = child.lock().unwrap_or_else(|e| e.into_inner());
            g.stop_graceful(Duration::from_millis(200));
            g.log_tail()
        };
        *log_tail.lock().unwrap_or_else(|e| e.into_inner()) = tail_final.clone();
        let _ = fs::remove_dir_all(&cfg_dir);

        let final_phase = terminal.unwrap_or_else(|| {
            if cancel_flag.load(Ordering::SeqCst) {
                TrainingJobPhase::Cancelled
            } else {
                let last = tail_final.last().map(|s| s.as_str()).unwrap_or("");
                TrainingJobPhase::Failed {
                    reason: format!("Training worker exited unexpectedly without terminal event: {last}")
                        .chars()
                        .take(512)
                        .collect(),
                }
            }
        });
        self.finish_job_phase(&job_id, final_phase);
    }

    fn verify_completed_event(
        &self,
        job_id: &str,
        ev: &Value,
        expected_release_sha: &str,
        verified_prov: EnvironmentMode,
    ) -> (TrainingJobPhase, Option<(PathBuf, String)>) {
        let fail = |msg: String| (TrainingJobPhase::Failed { reason: msg }, None);
        if ev.get("job_id").and_then(Value::as_str) != Some(job_id) {
            return fail("Training completion job_id mismatch".into());
        }
        let ev_rel = ev.get("dataset_release_sha256").and_then(Value::as_str);
        if ev_rel != Some(expected_release_sha) {
            return fail("Training completion dataset_release_sha256 mismatch".into());
        }
        let Some(ckpt_str) = ev.get("checkpoint_dir").and_then(Value::as_str) else {
            return fail("Training completed without checkpoint_dir".into());
        };
        let ckpt_dir = Path::new(ckpt_str);
        let ckpt_meta = match fs::symlink_metadata(ckpt_dir) {
            Ok(m) => m,
            Err(_) => return fail("Training checkpoint_dir inaccessible".into()),
        };
        if ckpt_meta.file_type().is_symlink() || !ckpt_meta.is_dir() {
            return fail("Training checkpoint_dir must be a regular non-symlink directory".into());
        }
        let job_root_path = self.jobs_dir.join(job_id);
        let Ok(job_root_canon) = fs::canonicalize(&job_root_path) else {
            return fail("Training job output directory missing".into());
        };
        let Ok(ckpt_canon) = fs::canonicalize(ckpt_dir) else {
            return fail("Training checkpoint_dir canonicalize failed".into());
        };
        if !ckpt_canon.starts_with(&job_root_canon) {
            return fail("Training checkpoint_dir escapes job output directory".into());
        }
        let contract_path = ckpt_canon.join("act-contract.json");
        let contract_meta = match fs::symlink_metadata(&contract_path) {
            Ok(m) => m,
            Err(_) => return fail("Training checkpoint missing act-contract.json".into()),
        };
        if contract_meta.file_type().is_symlink() || !contract_meta.is_file() {
            return fail("Checkpoint act-contract.json must be a regular non-symlink file".into());
        }
        let contract_raw = match fs::read(&contract_path) {
            Ok(b) => b,
            Err(_) => return fail("Training checkpoint missing act-contract.json".into()),
        };
        let contract = match parse_strict_json(&contract_raw) {
            Ok(v) => v,
            Err(e) => return fail(format!("Invalid act-contract.json: {e}")),
        };
        if contract.get("dataset_release_sha256").and_then(Value::as_str)
            != Some(expected_release_sha)
        {
            return fail("Checkpoint act-contract.json dataset_release_sha256 mismatch".into());
        }
        let ckpt_sha = match compute_checkpoint_sha256(&ckpt_canon) {
            Ok(s) => s,
            Err(e) => return fail(format!("Checkpoint SHA-256 verification failed: {e}")),
        };
        let steps = ev.get("completed_steps").and_then(Value::as_u64).unwrap_or(0);
        let final_loss = ev
            .get("final_loss")
            .and_then(Value::as_f64)
            .filter(|v| v.is_finite())
            .map(|v| v.to_string())
            .unwrap_or_else(|| "None".into());
        (
            TrainingJobPhase::Succeeded {
                checkpoint_sha256: ckpt_sha.clone(),
                dataset_release_sha256: expected_release_sha.to_string(),
                provenance: verified_prov,
                eval_summary: format!("steps={steps} final_loss={final_loss}"),
            },
            Some((ckpt_canon, ckpt_sha)),
        )
    }

    fn update_non_terminal(&self, job_id: &str, phase: TrainingJobPhase) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = guard.jobs.get_mut(job_id) {
            if !rec.phase.is_terminal() {
                rec.phase = phase;
            }
        }
    }

    fn finish_job_phase(&self, job_id: &str, phase: TrainingJobPhase) {
        let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(rec) = guard.jobs.get_mut(job_id) {
            rec.phase = phase;
            rec.finished_at = Some(Instant::now());
        }
        if guard.active_job_id.as_deref() == Some(job_id) {
            guard.active_job_id = None;
        }
    }

    pub fn node_status(&self) -> NodeStatusResponse {
        let gpus = {
            let mut cache = self.gpu_cache.lock().unwrap_or_else(|e| e.into_inner());
            let fresh = cache.0.is_some_and(|ts| ts.elapsed() < GPU_CACHE_TTL);
            if !fresh {
                let probed = query_nvidia_smi_gpus();
                *cache = (Some(Instant::now()), probed);
            }
            cache.1.clone()
        };
        let cuda_available = if !gpus.is_empty() {
            true
        } else {
            self.probe_health()
                .get("cuda_available")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        };
        let (disk_free_bytes, disk_total_bytes) = query_disk_space_bytes(&self.config.work_dir);
        let active_job_id = self
            .state
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .active_job_id
            .clone();
        NodeStatusResponse {
            node_id: self
                .config
                .node_id
                .clone()
                .unwrap_or_else(|| "local-daemon".to_string()),
            daemon_version: DAEMON_VERSION.to_string(),
            cuda_available,
            gpus,
            disk_free_bytes,
            disk_total_bytes,
            active_job_id,
            uptime_s: self.started_at.elapsed().as_secs(),
        }
    }

    pub fn get_job_telemetry(
        &self,
        job_id: &str,
        since_step: u64,
        log_cursor: usize,
    ) -> Result<JobTelemetrySnapshot, GatewayError> {
        if !is_valid_job_id(job_id) {
            return Err(GatewayError::new(400, "E_INPUT_INVALID", "Invalid job_id", false));
        }
        let (phase, started_at, finished_at, curve_arc, lines_arc, dropped_arc) = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(rec) = guard.jobs.get(job_id) else {
                return Err(GatewayError::new(
                    404,
                    "E_NOT_FOUND",
                    format!("Unknown job_id: {job_id}"),
                    false,
                ));
            };
            (
                rec.phase.clone(),
                rec.started_at,
                rec.finished_at,
                Arc::clone(&rec.loss_curve),
                Arc::clone(&rec.log_lines),
                Arc::clone(&rec.log_dropped_count),
            )
        };
        let loss_curve: Vec<LossCurvePoint> = curve_arc
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|pt| pt.step > since_step)
            .cloned()
            .collect();
        let dropped = *dropped_arc.lock().unwrap_or_else(|e| e.into_inner());
        let all_lines = lines_arc.lock().unwrap_or_else(|e| e.into_inner());
        let next_log_cursor = dropped.saturating_add(all_lines.len());
        let start_idx = log_cursor.saturating_sub(dropped).min(all_lines.len());
        let log_lines = all_lines[start_idx..].to_vec();
        drop(all_lines);

        let elapsed_s = finished_at
            .unwrap_or_else(Instant::now)
            .saturating_duration_since(started_at)
            .as_secs_f64();
        let eta_s = match phase {
            TrainingJobPhase::Running {
                epoch,
                total_epochs,
                ..
            } if epoch > 0 && total_epochs > epoch => {
                let per_ep = elapsed_s / epoch as f64;
                Some(per_ep * (total_epochs - epoch) as f64)
            }
            _ => None,
        };
        Ok(JobTelemetrySnapshot {
            job_id: job_id.to_string(),
            phase,
            loss_curve,
            log_lines,
            next_log_cursor,
            elapsed_s,
            eta_s,
        })
    }

    pub fn get_job_artifacts(&self, job_id: &str) -> Result<JobArtifactsResponse, GatewayError> {
        if !is_valid_job_id(job_id) {
            return Err(GatewayError::new(400, "E_INPUT_INVALID", "Invalid job_id", false));
        }
        let (phase, rel_sha, ckpt_dir, ckpt_sha) = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(rec) = guard.jobs.get(job_id) else {
                return Err(GatewayError::new(
                    404,
                    "E_NOT_FOUND",
                    format!("Unknown job_id: {job_id}"),
                    false,
                ));
            };
            (
                rec.phase.clone(),
                rec.dataset_release_sha256.clone(),
                rec.checkpoint_dir.clone(),
                rec.checkpoint_sha256.clone(),
            )
        };
        if !matches!(phase, TrainingJobPhase::Succeeded { .. }) {
            return Err(GatewayError::new(
                404,
                "E_NOT_FOUND",
                format!("Job {job_id} has no completed artifacts yet"),
                false,
            ));
        }
        let Some(dir) = ckpt_dir else {
            return Err(GatewayError::new(404, "E_NOT_FOUND", "checkpoint_dir missing", false));
        };
        let Some(recorded_sha) = ckpt_sha else {
            return Err(GatewayError::new(404, "E_NOT_FOUND", "checkpoint_sha256 missing", false));
        };
        let mut files = Vec::with_capacity(CANONICAL_CKPT_FILES.len());
        for name in CANONICAL_CKPT_FILES {
            let (bytes, sha256) = sha256_file_bytes(&dir.join(name))?;
            files.push(ArtifactFileEntry {
                name: (*name).to_string(),
                bytes,
                sha256,
            });
        }
        Ok(JobArtifactsResponse {
            job_id: job_id.to_string(),
            dataset_release_sha256: rel_sha,
            checkpoint_sha256: recorded_sha,
            files,
        })
    }

    pub fn pack_job_checkpoint_tar(&self, job_id: &str) -> Result<(Vec<u8>, String), GatewayError> {
        if !is_valid_job_id(job_id) {
            return Err(GatewayError::new(400, "E_INPUT_INVALID", "Invalid job_id", false));
        }
        let (phase, ckpt_dir, ckpt_sha) = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(rec) = guard.jobs.get(job_id) else {
                return Err(GatewayError::new(
                    404,
                    "E_NOT_FOUND",
                    format!("Unknown job_id: {job_id}"),
                    false,
                ));
            };
            (rec.phase.clone(), rec.checkpoint_dir.clone(), rec.checkpoint_sha256.clone())
        };
        if !matches!(phase, TrainingJobPhase::Succeeded { .. }) {
            return Err(GatewayError::new(
                404,
                "E_NOT_FOUND",
                format!("Job {job_id} has no completed checkpoint yet"),
                false,
            ));
        }
        let Some(dir) = ckpt_dir else {
            return Err(GatewayError::new(404, "E_NOT_FOUND", "checkpoint_dir missing", false));
        };
        let Some(recorded_sha) = ckpt_sha else {
            return Err(GatewayError::new(404, "E_NOT_FOUND", "checkpoint_sha256 missing", false));
        };
        let live_sha = compute_checkpoint_sha256(&dir).map_err(|e| {
            GatewayError::new(422, "E_DIGEST_MISMATCH", format!("checkpoint verify failed: {e}"), false)
        })?;
        if live_sha != recorded_sha {
            return Err(GatewayError::new(
                422,
                "E_DIGEST_MISMATCH",
                "checkpoint contents drifted since completion",
                false,
            ));
        }
        let mut out = Vec::new();
        {
            let mut builder = tar::Builder::new(&mut out);
            for name in CANONICAL_CKPT_FILES {
                let p = dir.join(name);
                let meta = fs::symlink_metadata(&p).map_err(|e| {
                    GatewayError::new(404, "E_NOT_FOUND", format!("missing {name}: {e}"), false)
                })?;
                if meta.file_type().is_symlink() || !meta.is_file() {
                    return Err(GatewayError::new(
                        422,
                        "E_RELEASE_INVALID",
                        format!("checkpoint file must be regular non-symlink: {name}"),
                        false,
                    ));
                }
                builder.append_path_with_name(&p, name).map_err(|e| {
                    GatewayError::new(500, "E_INTERNAL", format!("tar append {name} failed: {e}"), false)
                })?;
            }
            builder.finish().map_err(|e| {
                GatewayError::new(500, "E_INTERNAL", format!("tar finish failed: {e}"), false)
            })?;
        }
        Ok((out, live_sha))
    }

    pub fn get_phase(&self, job_id: &str) -> Result<TrainingJobPhase, GatewayError> {
        if !is_valid_job_id(job_id) {
            return Err(GatewayError::new(400, "E_INPUT_INVALID", "Invalid job_id", false));
        }
        let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
        guard
            .jobs
            .get(job_id)
            .map(|r| r.phase.clone())
            .ok_or_else(|| GatewayError::new(404, "E_NOT_FOUND", format!("Unknown job_id: {job_id}"), false))
    }

    pub fn cancel_job(&self, job_id: &str) -> Result<(), GatewayError> {
        if !is_valid_job_id(job_id) {
            return Err(GatewayError::new(400, "E_INPUT_INVALID", "Invalid job_id", false));
        }
        let child_opt = {
            let guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let Some(rec) = guard.jobs.get(job_id) else {
                return Err(GatewayError::new(
                    404,
                    "E_NOT_FOUND",
                    format!("Unknown job_id: {job_id}"),
                    false,
                ));
            };
            rec.cancel_flag.store(true, Ordering::SeqCst);
            rec.child.clone()
        };
        if let Some(child) = child_opt {
            child
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .stop_graceful(ManagedServiceKind::TrainWorker.stop_grace());
        }
        Ok(())
    }

    pub fn shutdown_jobs(&self) {
        let (children, monitors) = {
            let mut guard = self.state.lock().unwrap_or_else(|e| e.into_inner());
            guard.shutting_down = true;
            let mut children = Vec::new();
            let mut monitors = Vec::new();
            for rec in guard.jobs.values_mut() {
                rec.cancel_flag.store(true, Ordering::SeqCst);
                if let Some(c) = rec.child.take() {
                    children.push(c);
                }
                if let Some(m) = rec.monitor.take() {
                    monitors.push(m);
                }
            }
            guard.active_job_id = None;
            (children, monitors)
        };
        for c in children {
            c.lock()
                .unwrap_or_else(|e| e.into_inner())
                .stop_graceful(ManagedServiceKind::TrainWorker.stop_grace());
        }
        for m in monitors {
            let _ = m.join();
        }
    }
}

impl Drop for TrainingGatewayCore {
    fn drop(&mut self) {
        self.shutdown_jobs();
    }
}

// ------------------------------------------------------------------ InProcessTrainingClient

pub struct InProcessTrainingClient {
    core: Arc<TrainingGatewayCore>,
}

impl InProcessTrainingClient {
    pub fn new(core: Arc<TrainingGatewayCore>) -> Self {
        Self { core }
    }
}

impl TrainingTransportClient for InProcessTrainingClient {
    fn upload_release(
        &mut self,
        expected_root: &Path,
        manifest: &ReleaseManifest,
    ) -> Result<String, TrainingError> {
        let tar_bytes = pack_verified_release_tar(expected_root, manifest)?;
        let resp = self
            .core
            .store_verified_release_tar(&manifest.bundle_sha256, &tar_bytes)
            .map_err(|e| e.to_training_error())?;
        let uri = resp
            .get("dataset_uri")
            .and_then(Value::as_str)
            .ok_or_else(|| TrainingError::Transport("Missing dataset_uri in response".into()))?;
        Ok(uri.to_string())
    }

    fn submit(&mut self, req: &TrainingJobRequest) -> Result<String, TrainingError> {
        let val = serde_json::to_value(req)
            .map_err(|e| TrainingError::Internal(format!("request encode failed: {e}")))?;
        let resp = self
            .core
            .submit_job(&val, "127.0.0.1")
            .map_err(|e| e.to_training_error())?;
        let job_id = resp
            .get("job_id")
            .and_then(Value::as_str)
            .ok_or_else(|| TrainingError::Transport("Missing job_id in response".into()))?;
        Ok(job_id.to_string())
    }

    fn poll_status(&mut self, job_id: &str) -> Result<TrainingJobPhase, TrainingError> {
        self.core
            .get_phase(job_id)
            .map_err(|e| e.to_training_error())
    }

    fn cancel(&mut self, job_id: &str) -> Result<(), TrainingError> {
        self.core
            .cancel_job(job_id)
            .map_err(|e| e.to_training_error())
    }

    fn node_status(&mut self) -> Result<NodeStatusResponse, TrainingError> {
        Ok(self.core.node_status())
    }

    fn poll_telemetry(
        &mut self,
        job_id: &str,
        since_step: u64,
        log_cursor: usize,
    ) -> Result<JobTelemetrySnapshot, TrainingError> {
        self.core
            .get_job_telemetry(job_id, since_step, log_cursor)
            .map_err(|e| e.to_training_error())
    }

    fn get_artifacts(&mut self, job_id: &str) -> Result<JobArtifactsResponse, TrainingError> {
        self.core
            .get_job_artifacts(job_id)
            .map_err(|e| e.to_training_error())
    }

    fn download_checkpoint_tar(&mut self, job_id: &str) -> Result<(Vec<u8>, String), TrainingError> {
        self.core
            .pack_job_checkpoint_tar(job_id)
            .map_err(|e| e.to_training_error())
    }
}

// ------------------------------------------------------------------ TrainingGatewayHttpServer

#[derive(Clone, Debug)]
pub struct TrainingGatewayHttpConfig {
    pub host: String,
    pub port: u16,
    pub tls_cert: Option<PathBuf>,
    pub tls_key: Option<PathBuf>,
}

pub struct TrainingGatewayHttpServer {
    local_addr: SocketAddr,
    tls_enabled: bool,
    core: Arc<TrainingGatewayCore>,
    stop_tx: watch::Sender<bool>,
    _stop_rx: watch::Receiver<bool>,
    thread: Option<JoinHandle<()>>,
}

impl TrainingGatewayHttpServer {
    pub fn start(
        core: Arc<TrainingGatewayCore>,
        http_cfg: TrainingGatewayHttpConfig,
    ) -> Result<Self, GatewayError> {
        let host = http_cfg.host.trim();
        let is_loopback = is_loopback_ip_str(host);
        if http_cfg.tls_cert.is_some() != http_cfg.tls_key.is_some() {
            return Err(GatewayError::new(
                400,
                "E_INPUT_INVALID",
                "Both tls_cert and tls_key must be provided together",
                false,
            ));
        }
        let has_tls = http_cfg.tls_cert.is_some();
        if !is_loopback {
            if core.config.token.is_none() {
                return Err(GatewayError::new(
                    400,
                    "E_INPUT_INVALID",
                    "Non-loopback binding requires a Bearer token",
                    false,
                ));
            }
            if !has_tls {
                return Err(GatewayError::new(
                    400,
                    "E_INPUT_INVALID",
                    "Non-loopback binding requires TLS (tls_cert and tls_key)",
                    false,
                ));
            }
        }

        let tls_acceptor = if let (Some(cert_p), Some(key_p)) =
            (http_cfg.tls_cert.as_ref(), http_cfg.tls_key.as_ref())
        {
            let cert_pem = fs::read(cert_p).map_err(|e| {
                GatewayError::new(400, "E_INPUT_INVALID", format!("read tls_cert failed: {e}"), false)
            })?;
            let key_pem = fs::read(key_p).map_err(|e| {
                GatewayError::new(400, "E_INPUT_INVALID", format!("read tls_key failed: {e}"), false)
            })?;
            let server_cfg = build_server_config(&cert_pem, &key_pem)
                .map_err(|e| GatewayError::new(400, "E_INPUT_INVALID", e, false))?;
            Some(TlsAcceptor::from(server_cfg))
        } else {
            None
        };

        let bind_addr: SocketAddr = format!("{host}:{}", http_cfg.port).parse().map_err(|e| {
            GatewayError::new(400, "E_INPUT_INVALID", format!("Invalid bind address: {e}"), false)
        })?;
        let std_listener = std::net::TcpListener::bind(bind_addr).map_err(|e| {
            GatewayError::new(
                503,
                "E_TRAIN_UNREACHABLE",
                format!("Failed to bind {bind_addr}: {e}"),
                true,
            )
        })?;
        std_listener.set_nonblocking(true).map_err(|e| {
            GatewayError::new(500, "E_INTERNAL", format!("set_nonblocking failed: {e}"), false)
        })?;
        let local_addr = std_listener.local_addr().map_err(|e| {
            GatewayError::new(500, "E_INTERNAL", format!("local_addr failed: {e}"), false)
        })?;

        let (stop_tx, stop_rx) = watch::channel(false);
        let loop_stop_rx = stop_rx.clone();
        let core_bg = Arc::clone(&core);
        let thread = thread::Builder::new()
            .name("dorobot-train-gw-http".into())
            .spawn(move || {
                let rt = tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                    .expect("build tokio runtime for training gateway");
                rt.block_on(async move {
                    let listener = TcpListener::from_std(std_listener).expect("tokio TcpListener");
                    let sem = Arc::new(Semaphore::new(MAX_CONCURRENT_CONNS));
                    let overload_writers = Arc::new(AtomicUsize::new(0));
                    let mut stop = loop_stop_rx;
                    loop {
                        tokio::select! {
                            _ = stop.changed() => {
                                if *stop.borrow() {
                                    break;
                                }
                            }
                            accept_res = listener.accept() => {
                                let Ok((stream, peer)) = accept_res else {
                                    continue;
                                };
                                let Ok(permit) = Arc::clone(&sem).try_acquire_owned() else {
                                    if overload_writers.fetch_add(1, Ordering::AcqRel) < 16 {
                                        let ow = Arc::clone(&overload_writers);
                                        tokio::spawn(async move {
                                            let mut s = stream;
                                            let _ = tokio::time::timeout(Duration::from_secs(1), async {
                                                s.write_all(
                                                    b"HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: 73\r\nConnection: close\r\n\r\n{\"error\":\"too many connections\",\"error_code\":\"E_BUSY\",\"recoverable\":true}",
                                                ).await?;
                                                s.flush().await
                                            }).await;
                                            let _ = tokio::time::timeout(Duration::from_millis(250), s.shutdown()).await;
                                            ow.fetch_sub(1, Ordering::AcqRel);
                                        });
                                    } else {
                                        overload_writers.fetch_sub(1, Ordering::AcqRel);
                                        drop(stream);
                                    }
                                    continue;
                                };
                                let c = Arc::clone(&core_bg);
                                let acc = tls_acceptor.clone();
                                let peer_ip = peer.ip().to_string();
                                tokio::spawn(async move {
                                    let _permit = permit;
                                    if let Some(acceptor) = acc {
                                        if let Ok(Ok(tls_stream)) = tokio::time::timeout(
                                            Duration::from_secs(5),
                                            acceptor.accept(stream),
                                        )
                                        .await
                                        {
                                            handle_http_conn(tls_stream, c, &peer_ip).await;
                                        }
                                    } else {
                                        handle_http_conn(stream, c, &peer_ip).await;
                                    }
                                });
                            }
                        }
                    }
                });
            })
            .map_err(|e| GatewayError::new(500, "E_INTERNAL", format!("spawn gateway: {e}"), false))?;

        Ok(Self {
            local_addr,
            tls_enabled: has_tls,
            core,
            stop_tx,
            _stop_rx: stop_rx,
            thread: Some(thread),
        })
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub fn url(&self) -> String {
        let scheme = if self.tls_enabled { "https" } else { "http" };
        format!("{scheme}://{}:{}", self.local_addr.ip(), self.local_addr.port())
    }

    pub fn core(&self) -> &Arc<TrainingGatewayCore> {
        &self.core
    }

    pub fn stop(&mut self) {
        self.stop_tx.send_replace(true);
        if let Some(h) = self.thread.take() {
            let _ = h.join();
        }
    }
}

impl Drop for TrainingGatewayHttpServer {
    fn drop(&mut self) {
        self.stop();
    }
}

async fn write_http_json<S: AsyncWrite + Unpin>(stream: &mut S, status: u16, body: &Value) {
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        409 => "Conflict",
        413 => "Payload Too Large",
        422 => "Unprocessable Entity",
        499 => "Client Closed Request",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Internal Server Error",
    };
    let raw = serde_json::to_vec(body).unwrap_or_else(|_| b"{}".to_vec());
    let hdr = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        raw.len()
    );
    let _ = tokio::time::timeout(Duration::from_secs(5), async {
        stream.write_all(hdr.as_bytes()).await?;
        stream.write_all(&raw).await?;
        stream.flush().await
    })
    .await;
    let _ = tokio::time::timeout(Duration::from_millis(500), stream.shutdown()).await;
}

async fn write_http_binary<S: AsyncWrite + Unpin>(
    stream: &mut S,
    content_type: &str,
    extra_headers: &[(&str, &str)],
    body: &[u8],
) {
    let mut hdr = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n",
        body.len()
    );
    for (k, v) in extra_headers {
        hdr.push_str(&format!("{k}: {v}\r\n"));
    }
    hdr.push_str("Connection: close\r\n\r\n");
    let _ = tokio::time::timeout(Duration::from_secs(60), async {
        stream.write_all(hdr.as_bytes()).await?;
        stream.write_all(body).await?;
        stream.flush().await
    })
    .await;
    let _ = tokio::time::timeout(Duration::from_millis(500), stream.shutdown()).await;
}

async fn read_exact_body<S: AsyncRead + Unpin>(
    stream: &mut S,
    initial: Vec<u8>,
    limit: usize,
    cl_opt: Option<&str>,
) -> Result<Vec<u8>, GatewayError> {
    let Some(raw_len) = cl_opt.map(str::trim).filter(|s| !s.is_empty()) else {
        return Err(GatewayError::new(
            400,
            "E_INPUT_INVALID",
            "Missing or invalid Content-Length",
            false,
        ));
    };
    if !raw_len.bytes().all(|b| b.is_ascii_digit()) {
        return Err(GatewayError::new(
            400,
            "E_INPUT_INVALID",
            "Missing or invalid Content-Length",
            false,
        ));
    }
    let len: usize = raw_len
        .parse()
        .map_err(|_| GatewayError::new(400, "E_INPUT_INVALID", "Invalid Content-Length", false))?;
    if len == 0 {
        return Err(GatewayError::new(
            400,
            "E_INPUT_INVALID",
            "Request body must not be empty",
            false,
        ));
    }
    if len > limit {
        return Err(GatewayError::new(
            413,
            "E_PAYLOAD_TOO_LARGE",
            "Request body exceeds size limit",
            false,
        ));
    }
    let mut body = initial;
    if body.len() > len {
        body.truncate(len);
        return Ok(body);
    }
    let mut chunk = [0u8; 64 * 1024];
    let body_deadline = Instant::now() + Duration::from_secs(60);
    while body.len() < len {
        let rem = body_deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return Err(GatewayError::new(
                400,
                "E_INPUT_INVALID",
                "Body read timed out",
                false,
            ));
        }
        let want = (len - body.len()).min(chunk.len());
        match tokio::time::timeout(rem, stream.read(&mut chunk[..want])).await {
            Ok(Ok(0)) => {
                return Err(GatewayError::new(
                    400,
                    "E_INPUT_INVALID",
                    "Truncated request body",
                    false,
                ));
            }
            Ok(Ok(n)) => body.extend_from_slice(&chunk[..n]),
            _ => {
                return Err(GatewayError::new(
                    400,
                    "E_INPUT_INVALID",
                    "Failed to read request body",
                    false,
                ));
            }
        }
    }
    Ok(body)
}

async fn handle_http_conn<S: AsyncRead + AsyncWrite + Unpin>(
    mut stream: S,
    core: Arc<TrainingGatewayCore>,
    peer_ip: &str,
) {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 4096];
    let deadline = Instant::now() + Duration::from_secs(15);
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            let err = GatewayError::new(400, "E_INPUT_INVALID", "Header too large", false);
            write_http_json(&mut stream, err.status, &err.to_json()).await;
            return;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        if rem.is_zero() {
            return;
        }
        match tokio::time::timeout(rem, stream.read(&mut tmp)).await {
            Ok(Ok(0)) | Err(_) | Ok(Err(_)) => return,
            Ok(Ok(n)) => buf.extend_from_slice(&tmp[..n]),
        }
    };

    let Ok(hdr_str) = std::str::from_utf8(&buf[..header_end]) else {
        let err = GatewayError::new(400, "E_INPUT_INVALID", "Headers must be UTF-8", false);
        write_http_json(&mut stream, err.status, &err.to_json()).await;
        return;
    };
    let mut lines = hdr_str.split("\r\n");
    let Some(req_line) = lines.next() else {
        let err = GatewayError::new(400, "E_INPUT_INVALID", "Empty request line", false);
        write_http_json(&mut stream, err.status, &err.to_json()).await;
        return;
    };
    let mut parts = req_line.split_whitespace();
    let Some(method) = parts.next() else { return };
    let Some(target) = parts.next() else { return };
    let (path, query_str) = target.split_once('?').unwrap_or((target, ""));

    let mut content_length: Option<String> = None;
    let mut auth_header: Option<String> = None;
    let mut release_sha_hdr: Option<String> = None;
    for line in lines {
        let Some((k, v)) = line.split_once(':') else {
            let err = GatewayError::new(400, "E_INPUT_INVALID", "Malformed header line", false);
            write_http_json(&mut stream, err.status, &err.to_json()).await;
            return;
        };
        if k.is_empty() || k != k.trim() || k.bytes().any(|b| b.is_ascii_whitespace()) {
            let err = GatewayError::new(
                400,
                "E_INPUT_INVALID",
                "Invalid header field name",
                false,
            );
            write_http_json(&mut stream, err.status, &err.to_json()).await;
            return;
        }
        let val = v.trim();
        if k.eq_ignore_ascii_case("transfer-encoding") {
            let err = GatewayError::new(
                400,
                "E_INPUT_INVALID",
                "Transfer-Encoding is not supported",
                false,
            );
            write_http_json(&mut stream, err.status, &err.to_json()).await;
            return;
        } else if k.eq_ignore_ascii_case("content-length") {
            if content_length.is_some() {
                let err = GatewayError::new(
                    400,
                    "E_INPUT_INVALID",
                    "Duplicate Content-Length header",
                    false,
                );
                write_http_json(&mut stream, err.status, &err.to_json()).await;
                return;
            }
            content_length = Some(val.to_string());
        } else if k.eq_ignore_ascii_case("authorization") {
            auth_header = Some(val.to_string());
        } else if k.eq_ignore_ascii_case("x-release-sha256") {
            release_sha_hdr = Some(val.to_string());
        }
    }

    if method == "GET" && path == "/health" {
        let core_c = Arc::clone(&core);
        let body = tokio::task::spawn_blocking(move || core_c.probe_health())
            .await
            .unwrap_or_else(|_| json!({"ok": false, "error": "probe panicked"}));
        write_http_json(&mut stream, 200, &body).await;
        return;
    }

    if !core.check_auth(auth_header.as_deref()) {
        let err = GatewayError::new(401, "E_UNAUTHORIZED", "unauthorized", false);
        write_http_json(&mut stream, err.status, &err.to_json()).await;
        return;
    }

    let initial_body = buf[header_end + 4..].to_vec();
    match method {
        "GET" => {
            if path == "/v1/node/status" {
                let core_c = Arc::clone(&core);
                let status = tokio::task::spawn_blocking(move || core_c.node_status())
                    .await
                    .ok();
                match status {
                    Some(st) => {
                        let val = serde_json::to_value(st).unwrap_or(Value::Null);
                        write_http_json(&mut stream, 200, &val).await;
                    }
                    None => {
                        let e = GatewayError::new(500, "E_INTERNAL", "node status panicked", false);
                        write_http_json(&mut stream, e.status, &e.to_json()).await;
                    }
                }
                return;
            }
            if let Some(rest) = path.strip_prefix("/v1/training/jobs/") {
                if let Some(job_id) = rest.strip_suffix("/telemetry") {
                    if !job_id.contains('/') {
                        let mut since_step = 0u64;
                        let mut log_cursor = 0usize;
                        for kv in query_str.split('&').filter(|s| !s.is_empty()) {
                            let Some((k, v)) = kv.split_once('=') else { continue };
                            if k == "since_step" {
                                match v.parse::<u64>() {
                                    Ok(n) => since_step = n,
                                    Err(_) => {
                                        let e = GatewayError::new(
                                            400,
                                            "E_INPUT_INVALID",
                                            "since_step must be a non-negative integer",
                                            false,
                                        );
                                        write_http_json(&mut stream, e.status, &e.to_json()).await;
                                        return;
                                    }
                                }
                            } else if k == "log_cursor" {
                                match v.parse::<usize>() {
                                    Ok(n) => log_cursor = n,
                                    Err(_) => {
                                        let e = GatewayError::new(
                                            400,
                                            "E_INPUT_INVALID",
                                            "log_cursor must be a non-negative integer",
                                            false,
                                        );
                                        write_http_json(&mut stream, e.status, &e.to_json()).await;
                                        return;
                                    }
                                }
                            }
                        }
                        match core.get_job_telemetry(job_id, since_step, log_cursor) {
                            Ok(tel) => {
                                let val = serde_json::to_value(tel).unwrap_or(Value::Null);
                                write_http_json(&mut stream, 200, &val).await;
                            }
                            Err(e) => write_http_json(&mut stream, e.status, &e.to_json()).await,
                        }
                        return;
                    }
                }
                if let Some(job_id) = rest.strip_suffix("/artifacts") {
                    if !job_id.contains('/') {
                        let core_c = Arc::clone(&core);
                        let jid = job_id.to_string();
                        let res = tokio::task::spawn_blocking(move || core_c.get_job_artifacts(&jid))
                            .await
                            .unwrap_or_else(|_| {
                                Err(GatewayError::new(500, "E_INTERNAL", "artifacts task panicked", false))
                            });
                        match res {
                            Ok(art) => {
                                let val = serde_json::to_value(art).unwrap_or(Value::Null);
                                write_http_json(&mut stream, 200, &val).await;
                            }
                            Err(e) => write_http_json(&mut stream, e.status, &e.to_json()).await,
                        }
                        return;
                    }
                }
                if let Some(job_id) = rest.strip_suffix("/checkpoint.tar") {
                    if !job_id.contains('/') {
                        let core_c = Arc::clone(&core);
                        let jid = job_id.to_string();
                        let res = tokio::task::spawn_blocking(move || {
                            core_c.pack_job_checkpoint_tar(&jid)
                        })
                        .await
                        .unwrap_or_else(|_| {
                            Err(GatewayError::new(500, "E_INTERNAL", "checkpoint pack panicked", false))
                        });
                        match res {
                            Ok((bytes, sha)) => {
                                write_http_binary(
                                    &mut stream,
                                    "application/x-tar",
                                    &[("X-Checkpoint-Sha256", &sha)],
                                    &bytes,
                                )
                                .await;
                            }
                            Err(e) => write_http_json(&mut stream, e.status, &e.to_json()).await,
                        }
                        return;
                    }
                }
                if !rest.contains('/') {
                    match core.get_phase(rest) {
                        Ok(phase) => {
                            let val = serde_json::to_value(phase).unwrap_or(Value::Null);
                            write_http_json(&mut stream, 200, &val).await;
                        }
                        Err(e) => write_http_json(&mut stream, e.status, &e.to_json()).await,
                    }
                    return;
                }
            }
            let err = GatewayError::new(404, "E_NOT_FOUND", "not found", false);
            write_http_json(&mut stream, err.status, &err.to_json()).await;
        }
        "POST" => match path {
            "/v1/releases/upload" => {
                let expected_sha = release_sha_hdr.as_deref().unwrap_or("");
                let raw = match read_exact_body(
                    &mut stream,
                    initial_body,
                    core.config.max_upload_bytes,
                    content_length.as_deref(),
                )
                .await
                {
                    Ok(b) => b,
                    Err(e) => {
                        write_http_json(&mut stream, e.status, &e.to_json()).await;
                        return;
                    }
                };
                let core_c = Arc::clone(&core);
                let sha_owned = expected_sha.to_string();
                let res = tokio::task::spawn_blocking(move || {
                    core_c.store_verified_release_tar(&sha_owned, &raw)
                })
                .await
                .unwrap_or_else(|_| {
                    Err(GatewayError::new(500, "E_INTERNAL", "upload task panicked", false))
                });
                match res {
                    Ok(v) => write_http_json(&mut stream, 200, &v).await,
                    Err(e) => write_http_json(&mut stream, e.status, &e.to_json()).await,
                }
            }
            "/v1/training/jobs" => {
                let raw = match read_exact_body(
                    &mut stream,
                    initial_body,
                    MAX_JSON_BODY_BYTES,
                    content_length.as_deref(),
                )
                .await
                {
                    Ok(b) => b,
                    Err(e) => {
                        write_http_json(&mut stream, e.status, &e.to_json()).await;
                        return;
                    }
                };
                let payload = match parse_strict_json(&raw) {
                    Ok(v) => v,
                    Err(msg) => {
                        let e = GatewayError::new(
                            400,
                            "E_INPUT_INVALID",
                            format!("Invalid JSON: {msg}"),
                            false,
                        );
                        write_http_json(&mut stream, e.status, &e.to_json()).await;
                        return;
                    }
                };
                let core_c = Arc::clone(&core);
                let peer_owned = peer_ip.to_string();
                let res = tokio::task::spawn_blocking(move || {
                    core_c.submit_job(&payload, &peer_owned)
                })
                .await
                .unwrap_or_else(|_| {
                    Err(GatewayError::new(500, "E_INTERNAL", "submit task panicked", false))
                });
                match res {
                    Ok(v) => write_http_json(&mut stream, 200, &v).await,
                    Err(e) => write_http_json(&mut stream, e.status, &e.to_json()).await,
                }
            }
            _ => {
                if let Some(rest) = path.strip_prefix("/v1/training/jobs/") {
                    if let Some(job_id) = rest.strip_suffix("/cancel") {
                        if !job_id.contains('/') {
                            let core_c = Arc::clone(&core);
                            let jid_owned = job_id.to_string();
                            let res = tokio::task::spawn_blocking(move || {
                                core_c.cancel_job(&jid_owned)
                            })
                            .await
                            .unwrap_or_else(|_| {
                                Err(GatewayError::new(500, "E_INTERNAL", "cancel task panicked", false))
                            });
                            match res {
                                Ok(()) => write_http_json(&mut stream, 200, &json!({"ok": true})).await,
                                Err(e) => write_http_json(&mut stream, e.status, &e.to_json()).await,
                            }
                            return;
                        }
                    }
                }
                let err = GatewayError::new(404, "E_NOT_FOUND", "not found", false);
                write_http_json(&mut stream, err.status, &err.to_json()).await;
            }
        },
        _ => {
            let err = GatewayError::new(404, "E_NOT_FOUND", "not found", false);
            write_http_json(&mut stream, err.status, &err.to_json()).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::closed_loop::{QaMetrics, RobotProfileId};
    use arrow_array::{
        builder::{Float32Builder, ListBuilder},
        Int64Array, RecordBatch, StringArray,
    };
    use arrow_schema::{DataType, Field, Schema};
    use parquet::arrow::ArrowWriter;
    use std::io::Write;
    use std::net::TcpStream;

    fn make_valid_v3_release(root: &Path, provenance: EnvironmentMode, profile_id: &str) -> ReleaseManifest {
        fs::create_dir_all(root.join("meta/episodes/chunk-000")).unwrap();
        fs::create_dir_all(root.join("data/chunk-000")).unwrap();
        let info = json!({
            "codebase_version": "v3.0",
            "robot_type": profile_id,
            "fps": 20.0,
            "total_episodes": 1,
            "total_frames": 2,
            "features": {
                "observation.state": {"dtype": "float32", "shape": [2], "names": ["s0", "s1"]},
                "action": {"dtype": "float32", "shape": [2], "names": ["j0", "j1"]},
            }
        });
        fs::write(root.join("meta/info.json"), serde_json::to_vec_pretty(&info).unwrap()).unwrap();

        let t_schema = Arc::new(Schema::new(vec![Field::new("task", DataType::Utf8, false)]));
        let t_batch = RecordBatch::try_new(
            t_schema.clone(),
            vec![Arc::new(StringArray::from(vec!["pick"]))],
        )
        .unwrap();
        let mut tw = ArrowWriter::try_new(File::create(root.join("meta/tasks.parquet")).unwrap(), t_schema, None).unwrap();
        tw.write(&t_batch).unwrap();
        tw.close().unwrap();

        let e_schema = Arc::new(Schema::new(vec![
            Field::new("episode_index", DataType::Int64, false),
            Field::new("length", DataType::Int64, false),
        ]));
        let e_batch = RecordBatch::try_new(
            e_schema.clone(),
            vec![
                Arc::new(Int64Array::from(vec![0i64])),
                Arc::new(Int64Array::from(vec![2i64])),
            ],
        )
        .unwrap();
        let mut ew = ArrowWriter::try_new(
            File::create(root.join("meta/episodes/chunk-000/file-000.parquet")).unwrap(),
            e_schema,
            None,
        )
        .unwrap();
        ew.write(&e_batch).unwrap();
        ew.close().unwrap();

        let list_field = Arc::new(Field::new("item", DataType::Float32, true));
        let d_schema = Arc::new(Schema::new(vec![
            Field::new("episode_index", DataType::Int64, false),
            Field::new("frame_index", DataType::Int64, false),
            Field::new("observation.state", DataType::List(list_field.clone()), false),
            Field::new("action", DataType::List(list_field), false),
        ]));
        let mut sb = ListBuilder::new(Float32Builder::new());
        let mut ab = ListBuilder::new(Float32Builder::new());
        for _ in 0..2 {
            sb.values().append_slice(&[0.1, 0.2]);
            sb.append(true);
            ab.values().append_slice(&[0.3, 0.4]);
            ab.append(true);
        }
        let d_batch = RecordBatch::try_new(
            d_schema.clone(),
            vec![
                Arc::new(Int64Array::from(vec![0i64, 0i64])),
                Arc::new(Int64Array::from(vec![0i64, 1i64])),
                Arc::new(sb.finish()),
                Arc::new(ab.finish()),
            ],
        )
        .unwrap();
        let mut dw = ArrowWriter::try_new(
            File::create(root.join("data/chunk-000/file-000.parquet")).unwrap(),
            d_schema,
            None,
        )
        .unwrap();
        dw.write(&d_batch).unwrap();
        dw.close().unwrap();

        let qa = QaMetrics {
            total_frames: 2,
            dropped_frames: 0,
            missing_camera_frames: 0,
            actual_hz: 20.0,
            target_hz: 20.0,
        };
        let manifest = RecordingReleaseAdapter::build_release_for_profile(
            root,
            "rel-gw-test",
            RobotProfileId::from_profile_id(profile_id).unwrap(),
            profile_id,
            provenance,
            qa,
        )
        .unwrap();
        let mut sanitized = manifest.clone();
        sanitized.dataset_root = PathBuf::new();
        fs::write(
            root.join(RecordingReleaseAdapter::MANIFEST_FILENAME),
            serde_json::to_vec_pretty(&sanitized).unwrap(),
        )
        .unwrap();
        manifest
    }

    fn raw_http(addr: SocketAddr, req: &[u8]) -> (u16, String) {
        let mut s = TcpStream::connect(addr).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        s.write_all(req).unwrap();
        s.flush().unwrap();
        let mut out = Vec::new();
        s.read_to_end(&mut out).unwrap();
        let text = String::from_utf8_lossy(&out).into_owned();
        let status = text
            .lines()
            .next()
            .and_then(|l| l.split_whitespace().nth(1))
            .and_then(|c| c.parse().ok())
            .unwrap_or(0);
        (status, text)
    }

    fn build_raw_tar_with_path(name: &str, etype: EntryType, data: &[u8]) -> Vec<u8> {
        let mut hdr = tar::Header::new_gnu();
        let bytes = hdr.as_mut_bytes();
        let nb = name.as_bytes();
        bytes[..nb.len()].copy_from_slice(nb);
        hdr.set_entry_type(etype);
        hdr.set_size(data.len() as u64);
        hdr.set_mode(0o644);
        hdr.set_cksum();
        let mut out = Vec::with_capacity(512 + data.len() + 1536);
        out.extend_from_slice(hdr.as_bytes());
        out.extend_from_slice(data);
        let rem = data.len() % 512;
        if rem != 0 {
            out.resize(out.len() + (512 - rem), 0);
        }
        out.resize(out.len() + 1024, 0);
        out
    }

    fn build_tar(entries: &[(&str, EntryType, &[u8])]) -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut b = tar::Builder::new(&mut out);
            for (name, etype, data) in entries {
                let mut hdr = tar::Header::new_gnu();
                hdr.set_entry_type(*etype);
                hdr.set_size(data.len() as u64);
                hdr.set_mode(0o644);
                hdr.set_cksum();
                b.append_data(&mut hdr, *name, *data).unwrap();
            }
            b.finish().unwrap();
        }
        out
    }

    #[test]
    fn auth_tar_security_sha_mismatch_and_file_uri_gate() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = TrainingGatewayConfig::for_work_dir(tmp.path().join("gw"));
        cfg.token = Some("secret-tok".into());
        cfg.max_upload_bytes = 4 * 1024 * 1024;
        let core = Arc::new(TrainingGatewayCore::new(cfg).unwrap());
        let mut srv = TrainingGatewayHttpServer::start(
            Arc::clone(&core),
            TrainingGatewayHttpConfig {
                host: "127.0.0.1".into(),
                port: 0,
                tls_cert: None,
                tls_key: None,
            },
        )
        .unwrap();
        let addr = srv.local_addr();

        // Unauthenticated GET /health succeeds; protected route returns 401.
        let (st, _) = raw_http(addr, b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        assert_eq!(st, 200);
        let (st, body) = raw_http(addr, b"GET /v1/training/jobs/j1 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n");
        assert_eq!(st, 401);
        assert!(body.contains("E_UNAUTHORIZED"));

        // Pre-read Content-Length 413 rejects without buffering huge body.
        let (st, body) = raw_http(
            addr,
            b"POST /v1/releases/upload HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer secret-tok\r\nContent-Length: 999999999\r\nConnection: close\r\n\r\n",
        );
        assert_eq!(st, 413);
        assert!(body.contains("E_PAYLOAD_TOO_LARGE"));

        // Strict JSON rejects duplicate keys and NaN.
        assert!(parse_strict_json(br#"{"a":1,"a":2}"#).is_err());
        assert!(parse_strict_json(br#"{"a":NaN}"#).is_err());
        let (st, _) = raw_http(
            addr,
            b"POST /v1/training/jobs HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer secret-tok\r\nContent-Length: 13\r\nConnection: close\r\n\r\n{\"a\":1,\"a\":2}",
        );
        assert_eq!(st, 400);

        // Tar traversal, symlink, and case-fold dupes rejected.
        let bad_trav = build_raw_tar_with_path("a/../evil.txt", EntryType::Regular, b"x");
        assert!(core.store_verified_release_tar(&"a".repeat(64), &bad_trav).is_err());
        let bad_sym = build_tar(&[("link", EntryType::Symlink, b"")]);
        assert!(core.store_verified_release_tar(&"a".repeat(64), &bad_sym).is_err());
        let bad_dup = build_tar(&[
            ("Data/a.txt", EntryType::Regular, b"1"),
            ("data/A.txt", EntryType::Regular, b"2"),
        ]);
        assert!(core.store_verified_release_tar(&"a".repeat(64), &bad_dup).is_err());

        // Valid release upload with wrong SHA returns 422 E_RELEASE_SHA_MISMATCH.
        let ds_dir = tmp.path().join("ds");
        let manifest = make_valid_v3_release(&ds_dir, EnvironmentMode::Sim, "unitree_g1_23dof_dex1");
        let tar = pack_verified_release_tar(&ds_dir, &manifest).unwrap();
        let mismatch = core
            .store_verified_release_tar(&"0".repeat(64), &tar)
            .unwrap_err();
        assert_eq!(mismatch.status, 422);
        assert_eq!(mismatch.error_code, "E_RELEASE_SHA_MISMATCH");

        // file:// URI rejected when allow_local_file_uri == false.
        let ds_uri = format!("file:///{}", ds_dir.to_string_lossy().replace('\\', "/"));
        let submit_err = core
            .submit_job(
                &json!({
                    "job_id": "j-file",
                    "dataset_release_sha256": manifest.bundle_sha256,
                    "dataset_uri": ds_uri,
                    "provenance": "sim",
                    "policy_arch": "act",
                    "epochs": 1,
                }),
                "127.0.0.1",
            )
            .unwrap_err();
        assert_eq!(submit_err.status, 400);

        // Valid upload succeeds idempotently.
        let up = core
            .store_verified_release_tar(&manifest.bundle_sha256, &tar)
            .unwrap();
        assert_eq!(up["dataset_uri"], format!("release://{}", manifest.bundle_sha256));
        let up2 = core
            .store_verified_release_tar(&manifest.bundle_sha256, &tar)
            .unwrap();
        assert_eq!(up2, up);

        srv.stop();
    }

    #[test]
    fn non_loopback_requires_token_and_tls() {
        let tmp = tempfile::tempdir().unwrap();
        let core = Arc::new(TrainingGatewayCore::new(TrainingGatewayConfig::for_work_dir(tmp.path().join("gw"))).unwrap());
        let err = TrainingGatewayHttpServer::start(
            Arc::clone(&core),
            TrainingGatewayHttpConfig {
                host: "0.0.0.0".into(),
                port: 0,
                tls_cert: None,
                tls_key: None,
            },
        )
        .err()
        .expect("non-loopback without token+TLS must fail closed");
        assert_eq!(err.status, 400);
        assert_eq!(err.error_code, "E_INPUT_INVALID");

        let mut cfg_tok = TrainingGatewayConfig::for_work_dir(tmp.path().join("gw2"));
        cfg_tok.token = Some("tok".into());
        let core_tok = Arc::new(TrainingGatewayCore::new(cfg_tok).unwrap());
        let err2 = TrainingGatewayHttpServer::start(
            core_tok,
            TrainingGatewayHttpConfig {
                host: "0.0.0.0".into(),
                port: 0,
                tls_cert: None,
                tls_key: None,
            },
        )
        .err()
        .expect("non-loopback with token but without TLS must fail closed");
        assert_eq!(err2.status, 400);
    }

    #[test]
    fn tls_https_health_and_structured_auth_errors() {
        let tmp = tempfile::tempdir().unwrap();
        let bundle = crate::unified_orchestration::pico4_xr::tls::ensure_tls_cert(
            tmp.path(),
            "127.0.0.1",
        )
        .unwrap();
        let mut cfg = TrainingGatewayConfig::for_work_dir(tmp.path().join("gw"));
        cfg.token = Some("https-tok".into());
        let core = Arc::new(TrainingGatewayCore::new(cfg).unwrap());
        let mut srv = TrainingGatewayHttpServer::start(
            core,
            TrainingGatewayHttpConfig {
                host: "127.0.0.1".into(),
                port: 0,
                tls_cert: Some(bundle.cert_path),
                tls_key: Some(bundle.key_path),
            },
        )
        .unwrap();
        assert!(srv.url().starts_with("https://127.0.0.1:"));

        // Connect using rustls client trusting only our self-signed cert.
        let mut root_store = rustls::RootCertStore::empty();
        let certs: Vec<rustls_pki_types::CertificateDer<'static>> =
            rustls_pki_types::pem::PemObject::pem_slice_iter(&bundle.cert_pem)
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
        root_store.add_parsable_certificates(certs);
        let client_cfg = Arc::new(
            rustls::ClientConfig::builder_with_provider(Arc::new(
                rustls::crypto::ring::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(root_store)
            .with_no_client_auth(),
        );
        let server_name = rustls_pki_types::ServerName::try_from("127.0.0.1".to_string()).unwrap();
        let mut conn = rustls::ClientConnection::new(client_cfg, server_name).unwrap();
        let mut sock = TcpStream::connect(srv.local_addr()).unwrap();
        let mut tls = rustls::Stream::new(&mut conn, &mut sock);
        tls.write_all(b"GET /health HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut out = String::new();
        let _ = tls.read_to_string(&mut out);
        assert!(out.starts_with("HTTP/1.1 200"), "got {out}");
        assert!(out.contains("\"ok\":true"));

        // Auth error over TLS returns 401 E_UNAUTHORIZED.
        let mut conn2 = rustls::ClientConnection::new(
            Arc::new(
                rustls::ClientConfig::builder_with_provider(Arc::new(
                    rustls::crypto::ring::default_provider(),
                ))
                .with_safe_default_protocol_versions()
                .unwrap()
                .with_root_certificates({
                    let mut rs = rustls::RootCertStore::empty();
                    let cs: Vec<rustls_pki_types::CertificateDer<'static>> =
                        rustls_pki_types::pem::PemObject::pem_slice_iter(&bundle.cert_pem)
                            .collect::<Result<Vec<_>, _>>()
                            .unwrap();
                    rs.add_parsable_certificates(cs);
                    rs
                })
                .with_no_client_auth(),
            ),
            rustls_pki_types::ServerName::try_from("127.0.0.1".to_string()).unwrap(),
        )
        .unwrap();
        let mut sock2 = TcpStream::connect(srv.local_addr()).unwrap();
        let mut tls2 = rustls::Stream::new(&mut conn2, &mut sock2);
        tls2.write_all(b"GET /v1/training/jobs/nope HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
            .unwrap();
        let mut out2 = String::new();
        let _ = tls2.read_to_string(&mut out2);
        assert!(out2.starts_with("HTTP/1.1 401"), "got {out2}");
        assert!(out2.contains("E_UNAUTHORIZED"));
        srv.stop();
    }

    #[test]
    fn windows_long_path_boundary_upload_and_resolve() {
        let tmp = tempfile::tempdir().unwrap();
        let deep = tmp.path().join("a".repeat(40)).join("b".repeat(40)).join("gw");
        let core = Arc::new(TrainingGatewayCore::new(TrainingGatewayConfig::for_work_dir(deep)).unwrap());
        let ds_dir = tmp.path().join("ds_long");
        let manifest = make_valid_v3_release(&ds_dir, EnvironmentMode::Sim, "unitree_g1_23dof_dex1");
        let tar = pack_verified_release_tar(&ds_dir, &manifest).unwrap();
        let up = core.store_verified_release_tar(&manifest.bundle_sha256, &tar).unwrap();
        let uri = up["dataset_uri"].as_str().unwrap();
        let resolved = core.resolve_dataset_uri(uri, &manifest.bundle_sha256, "127.0.0.1").unwrap();
        assert!(resolved.is_dir());
        assert!(!resolved.to_string_lossy().starts_with(r"\\?\"));
    }

    #[test]
    fn s3_gateway_error_contract_and_rust_python_ckpt_sha_parity() {
        let tmp = tempfile::tempdir().unwrap();
        let ckpt = tmp.path().join("ckpt");
        fs::create_dir_all(&ckpt).unwrap();
        fs::write(ckpt.join("model.safetensors"), b"fake-weights-123").unwrap();
        fs::write(ckpt.join("config.json"), b"{\"type\":\"act\"}").unwrap();
        fs::write(ckpt.join("act-contract.json"), b"{\"dataset_release_sha256\":\"0000\"}").unwrap();
        const GOLDEN_CKPT_SHA256: &str =
            "32ede17426a2e1e63c57ab7533de242d2c8bd8e63513085fceeea8909373e8cb";
        let rust_sha = compute_checkpoint_sha256(&ckpt).unwrap();
        assert_eq!(rust_sha, GOLDEN_CKPT_SHA256);

        // Optional live Python parity cross-check (runs whenever numpy is available).
        if let Ok(root) = resolve_studio_root() {
            if let Ok(py) = discover_python(&root) {
                let has_numpy = std::process::Command::new(&py)
                    .args(["-c", "import numpy"])
                    .output()
                    .is_ok_and(|o| o.status.success());
                if has_numpy {
                    let script = root.join("tools/g1_workbench");
                    let out = std::process::Command::new(&py)
                        .args([
                            "-c",
                            &format!(
                                "import sys; sys.path.insert(0, r'{}'); from pathlib import Path; from studio_edge_export import compute_checkpoint_sha256; print(compute_checkpoint_sha256(Path(r'{}')))",
                                script.display(),
                                ckpt.display()
                            ),
                        ])
                        .output()
                        .unwrap();
                    assert!(out.status.success(), "python failed: {}", String::from_utf8_lossy(&out.stderr));
                    let py_sha = String::from_utf8_lossy(&out.stdout).trim().to_string();
                    assert_eq!(rust_sha, py_sha, "Rust vs Python checkpoint SHA-256 mismatch!");
                }
            }
        }

        // S3 error contract table check.
        let cases = [
            (GatewayError::new(400, "E_INPUT_INVALID", "bad", false), 400, "E_INPUT_INVALID", false),
            (GatewayError::new(401, "E_UNAUTHORIZED", "no", false), 401, "E_UNAUTHORIZED", false),
            (GatewayError::new(409, "E_BUSY", "busy", true), 409, "E_BUSY", true),
            (GatewayError::new(413, "E_PAYLOAD_TOO_LARGE", "big", false), 413, "E_PAYLOAD_TOO_LARGE", false),
            (GatewayError::new(422, "E_RELEASE_SHA_MISMATCH", "sha", false), 422, "E_RELEASE_SHA_MISMATCH", false),
        ];
        for (err, st, code, rec) in cases {
            let j = err.to_json();
            assert_eq!(err.status, st);
            assert_eq!(j["error_code"], code);
            assert_eq!(j["recoverable"], rec);
        }
    }

    #[test]
    fn e2e_in_process_upload_and_train_validation_plus_probe_gpu() {
        let tmp = tempfile::tempdir().unwrap();
        let ds_dir = tmp.path().join("ds");
        let manifest = make_valid_v3_release(&ds_dir, EnvironmentMode::Sim, "unitree_g1_23dof_dex1");
        let core = Arc::new(TrainingGatewayCore::new(TrainingGatewayConfig::for_work_dir(tmp.path().join("gw"))).unwrap());
        let mut client = InProcessTrainingClient::new(Arc::clone(&core));
        let uri = client.upload_release(&ds_dir, &manifest).unwrap();
        assert_eq!(uri, format!("release://{}", manifest.bundle_sha256));

        // Unsupported arch rejected cleanly before spawn.
        let bad_arch = client
            .submit(&TrainingJobRequest {
                job_id: "j-bad-arch".into(),
                dataset_release_sha256: manifest.bundle_sha256.clone(),
                dataset_uri: uri.clone(),
                robot: RobotProfileId::UnitreeG1Dex1,
                profile_id: "unitree_g1_23dof_dex1".into(),
                provenance: EnvironmentMode::Sim,
                policy_arch: "diffusion".into(),
                epochs: 1,
            })
            .unwrap_err();
        assert!(bad_arch.to_string().contains("E_UNSUPPORTED_ARCH"));

        // Provenance mismatch rejected cleanly.
        let bad_prov = client
            .submit(&TrainingJobRequest {
                job_id: "j-bad-prov".into(),
                dataset_release_sha256: manifest.bundle_sha256.clone(),
                dataset_uri: uri,
                robot: RobotProfileId::UnitreeG1Dex1,
                profile_id: "unitree_g1_23dof_dex1".into(),
                provenance: EnvironmentMode::Real,
                policy_arch: "act".into(),
                epochs: 1,
            })
            .unwrap_err();
        assert!(bad_prov.to_string().contains("E_PROVENANCE_MISMATCH"));

        // Verify train_worker.py --probe-gpu and --parent-watchdog-stdin EOF exit (CI-safe).
        if let Ok(root) = resolve_studio_root() {
            if let Ok(py) = discover_python(&root) {
                let worker = root.join("tools/g1_workbench/train_worker.py");
                let probe_out = std::process::Command::new(&py)
                    .args([worker.to_str().unwrap(), "--probe-gpu"])
                    .output()
                    .unwrap();
                assert!(probe_out.status.success());
                let probe_json: Value = serde_json::from_slice(&probe_out.stdout).unwrap();
                assert!(probe_json.get("cuda").is_some());
                assert!(probe_json.get("device").is_some());

                // Verify stdin EOF triggers clean exit within watchdog timeout (invalid config fails immediately after EOF or exits cleanly).
                use std::process::{Command, Stdio};
                let cfg_path = tmp.path().join("watchdog-cfg.json");
                let bad_ds = tmp.path().join("missing-ds");
                let _ = fs::create_dir_all(&bad_ds);
                fs::write(
                    &cfg_path,
                    serde_json::to_vec(&json!({
                        "job_id": "wd-test",
                        "dataset_release_sha256": manifest.bundle_sha256,
                        "dataset_path": bad_ds,
                        "output_dir": tmp.path().join("wd-out"),
                        "parameters": {"provider": "act", "steps": 1}
                    }))
                    .unwrap(),
                )
                .unwrap();
                let mut child = Command::new(&py)
                    .args([
                        worker.to_str().unwrap(),
                        "--job-config",
                        cfg_path.to_str().unwrap(),
                        "--parent-watchdog-stdin",
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                drop(child.stdin.take());
                let deadline = Instant::now() + Duration::from_secs(5);
                let exited = loop {
                    if child.try_wait().unwrap().is_some() {
                        break true;
                    }
                    if Instant::now() >= deadline {
                        let _ = child.kill();
                        break false;
                    }
                    thread::sleep(Duration::from_millis(50));
                };
                assert!(exited, "train_worker.py did not exit promptly after stdin EOF");
                let out1 = child.wait_with_output().unwrap();
                let err1 = String::from_utf8_lossy(&out1.stderr);
                assert!(!err1.contains("_enter_buffered_busy"), "stdin EOF stderr: {err1}");
                assert!(!err1.contains("Fatal Python error"), "stdin EOF stderr: {err1}");

                // Verify normal/error exit with stdin STILL OPEN triggers zero _enter_buffered_busy abort.
                let mut child2 = Command::new(&py)
                    .args([
                        worker.to_str().unwrap(),
                        "--job-config",
                        cfg_path.to_str().unwrap(),
                        "--parent-watchdog-stdin",
                    ])
                    .stdin(Stdio::piped())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped())
                    .spawn()
                    .unwrap();
                let _keep_stdin = child2.stdin.take();
                let deadline2 = Instant::now() + Duration::from_secs(8);
                let exited2 = loop {
                    if child2.try_wait().unwrap().is_some() {
                        break true;
                    }
                    if Instant::now() >= deadline2 {
                        let _ = child2.kill();
                        break false;
                    }
                    thread::sleep(Duration::from_millis(50));
                };
                assert!(exited2, "train_worker.py did not exit cleanly with open stdin");
                let out2 = child2.wait_with_output().unwrap();
                let err2 = String::from_utf8_lossy(&out2.stderr);
                assert!(!err2.contains("_enter_buffered_busy"), "open stdin stderr: {err2}");
                assert!(!err2.contains("Fatal Python error"), "open stdin stderr: {err2}");
                drop(_keep_stdin);
            }
        }

        // Verify completed event verification (valid vs tampered act-contract.json vs uncontained dir vs wrong job_id).
        let job_dir_v = core.jobs_dir.join("j-verify");
        let ckpt_ok = job_dir_v.join("ckpt-ok");
        fs::create_dir_all(&ckpt_ok).unwrap();
        fs::write(ckpt_ok.join("model.safetensors"), b"fake-weights-123").unwrap();
        fs::write(ckpt_ok.join("config.json"), b"{\"type\":\"act\"}").unwrap();
        fs::write(
            ckpt_ok.join("act-contract.json"),
            serde_json::to_vec(&json!({ "dataset_release_sha256": manifest.bundle_sha256 })).unwrap(),
        )
        .unwrap();
        let (phase_ok, _) = core.verify_completed_event(
            "j-verify",
            &json!({
                "type": "completed",
                "job_id": "j-verify",
                "checkpoint_dir": ckpt_ok,
                "dataset_release_sha256": manifest.bundle_sha256,
                "completed_steps": 2,
                "final_loss": 0.125,
            }),
            &manifest.bundle_sha256,
            EnvironmentMode::Sim,
        );
        assert!(matches!(
            phase_ok,
            TrainingJobPhase::Succeeded {
                ref checkpoint_sha256,
                ref dataset_release_sha256,
                provenance: EnvironmentMode::Sim,
                ..
            } if is_valid_sha256_hex(checkpoint_sha256) && dataset_release_sha256 == &manifest.bundle_sha256
        ));
        let (phase_tampered, _) = core.verify_completed_event(
            "j-verify",
            &json!({
                "type": "completed",
                "job_id": "j-verify",
                "checkpoint_dir": ckpt_ok,
                "dataset_release_sha256": manifest.bundle_sha256,
                "completed_steps": 2,
                "final_loss": 0.125,
            }),
            &"f".repeat(64),
            EnvironmentMode::Sim,
        );
        assert!(matches!(phase_tampered, TrainingJobPhase::Failed { .. }));
        let (phase_wrong_job, _) = core.verify_completed_event(
            "j-other",
            &json!({
                "type": "completed",
                "job_id": "j-verify",
                "checkpoint_dir": ckpt_ok,
                "dataset_release_sha256": manifest.bundle_sha256,
                "completed_steps": 2,
                "final_loss": 0.125,
            }),
            &manifest.bundle_sha256,
            EnvironmentMode::Sim,
        );
        assert!(matches!(phase_wrong_job, TrainingJobPhase::Failed { .. }));
        let ckpt_outside = tmp.path().join("ckpt-outside");
        fs::create_dir_all(&ckpt_outside).unwrap();
        fs::write(ckpt_outside.join("model.safetensors"), b"fake").unwrap();
        fs::write(ckpt_outside.join("config.json"), b"{}").unwrap();
        fs::write(
            ckpt_outside.join("act-contract.json"),
            serde_json::to_vec(&json!({ "dataset_release_sha256": manifest.bundle_sha256 })).unwrap(),
        )
        .unwrap();
        let (phase_outside, _) = core.verify_completed_event(
            "j-verify",
            &json!({
                "type": "completed",
                "job_id": "j-verify",
                "checkpoint_dir": ckpt_outside,
                "dataset_release_sha256": manifest.bundle_sha256,
                "completed_steps": 2,
                "final_loss": 0.125,
            }),
            &manifest.bundle_sha256,
            EnvironmentMode::Sim,
        );
        assert!(matches!(phase_outside, TrainingJobPhase::Failed { .. }));

        // Verify monitor_worker detects unexpected exit without terminal event (P1-B).
        let exit_cmd = if cfg!(windows) { "exit /b 1" } else { "exit 1" };
        let dying_child = Arc::new(Mutex::new(ManagedChild::spawn_test_shell(
            ManagedServiceKind::TrainWorker,
            exit_cmd,
        )));
        let (_ltx, lrx) = mpsc::channel();
        let cfg_tmp = tmp.path().join("cfg-die");
        fs::create_dir_all(&cfg_tmp).unwrap();
        core.state.lock().unwrap().jobs.insert(
            "j-die".into(),
            JobRecord {
                phase: TrainingJobPhase::Preparing,
                started_at: Instant::now(),
                finished_at: None,
                dataset_release_sha256: manifest.bundle_sha256.clone(),
                checkpoint_dir: None,
                checkpoint_sha256: None,
                cancel_flag: Arc::new(AtomicBool::new(false)),
                child: None,
                monitor: None,
                log_tail: Arc::new(Mutex::new(Vec::new())),
                loss_curve: Arc::new(Mutex::new(Vec::new())),
                log_lines: Arc::new(Mutex::new(Vec::new())),
                log_dropped_count: Arc::new(Mutex::new(0)),
            },
        );
        core.monitor_worker(
            "j-die".into(),
            manifest.bundle_sha256.clone(),
            EnvironmentMode::Sim,
            dying_child,
            lrx,
            Arc::new(AtomicBool::new(false)),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(Vec::new())),
            Arc::new(Mutex::new(0)),
            cfg_tmp,
        );
        assert!(matches!(
            core.get_phase("j-die").unwrap(),
            TrainingJobPhase::Failed { reason } if reason.contains("exited unexpectedly")
        ));

        // Single-GPU E_BUSY & cancel/grandchild reap covered with a fake active job record.
        let cmd = if cfg!(windows) { "ping -n 30 127.0.0.1 >nul" } else { "sleep 30" };
        let child = ManagedChild::spawn_test_shell(ManagedServiceKind::TrainWorker, cmd);
        {
            let mut g = core.state.lock().unwrap();
            g.active_job_id = Some("j-live".into());
            g.jobs.insert(
                "j-live".into(),
                JobRecord {
                    phase: TrainingJobPhase::Running { epoch: 1, total_epochs: 10, loss: 0.5 },
                    started_at: Instant::now(),
                    finished_at: None,
                    dataset_release_sha256: manifest.bundle_sha256.clone(),
                    checkpoint_dir: None,
                    checkpoint_sha256: None,
                    cancel_flag: Arc::new(AtomicBool::new(false)),
                    child: Some(Arc::new(Mutex::new(child))),
                    monitor: None,
                    log_tail: Arc::new(Mutex::new(Vec::new())),
                    loss_curve: Arc::new(Mutex::new(Vec::new())),
                    log_lines: Arc::new(Mutex::new(Vec::new())),
                    log_dropped_count: Arc::new(Mutex::new(0)),
                },
            );
        }
        let busy_err = core
            .submit_job(
                &json!({
                    "job_id": "j-second",
                    "dataset_release_sha256": manifest.bundle_sha256,
                    "dataset_uri": format!("release://{}", manifest.bundle_sha256),
                    "provenance": "sim",
                    "policy_arch": "act",
                    "epochs": 1,
                }),
                "127.0.0.1",
            )
            .unwrap_err();
        assert_eq!(busy_err.status, 409);
        assert_eq!(busy_err.error_code, "E_BUSY");
        core.cancel_job("j-live").unwrap();
        core.shutdown_jobs();
        assert!(core.active_log_tail().is_empty());
    }

    #[test]
    fn carbon_p1_3_to_p1_7_and_p2_5_regressions() {
        // P1-3: GatewayError preserves S3 contract (status, code, recoverable).
        let busy_te = GatewayError::new(409, "E_BUSY", "gpu busy", true).to_training_error();
        assert_eq!(busy_te.contract(), (409, "E_BUSY", true));
        assert!(!busy_te.is_permanent());
        assert_eq!(
            GatewayError::new(404, "E_NOT_FOUND", "missing", false).to_training_error().contract(),
            (404, "E_NOT_FOUND", false)
        );
        assert_eq!(
            GatewayError::new(413, "E_PAYLOAD_TOO_LARGE", "big", false).to_training_error().contract(),
            (413, "E_PAYLOAD_TOO_LARGE", false)
        );
        assert_eq!(
            GatewayError::new(422, "E_RELEASE_SHA_MISMATCH", "sha", false).to_training_error().contract(),
            (422, "E_RELEASE_SHA_MISMATCH", false)
        );

        // P1-4: submit_job after shutdown_jobs fails closed with 503 E_SERVICE_STOPPING.
        let tmp = tempfile::tempdir().unwrap();
        let ds_dir = tmp.path().join("ds");
        let manifest = make_valid_v3_release(&ds_dir, EnvironmentMode::Sim, "unitree_g1_23dof_dex1");
        let tar = pack_verified_release_tar(&ds_dir, &manifest).unwrap();
        let core = Arc::new(TrainingGatewayCore::new(TrainingGatewayConfig::for_work_dir(tmp.path().join("gw"))).unwrap());
        core.store_verified_release_tar(&manifest.bundle_sha256, &tar).unwrap();
        core.shutdown_jobs();
        let shut_err = core
            .submit_job(
                &json!({
                    "job_id": "j-after-stop",
                    "dataset_release_sha256": manifest.bundle_sha256,
                    "dataset_uri": format!("release://{}", manifest.bundle_sha256),
                    "provenance": "sim",
                    "policy_arch": "act",
                    "epochs": 1,
                }),
                "127.0.0.1",
            )
            .unwrap_err();
        assert_eq!(shut_err.status, 503);
        assert_eq!(shut_err.error_code, "E_SERVICE_STOPPING");

        // P1-5: HTTP/1.1 framing rejects Transfer-Encoding, duplicate Content-Length, and header-name whitespace.
        let core_http = Arc::new(TrainingGatewayCore::new(TrainingGatewayConfig::for_work_dir(tmp.path().join("gw_http"))).unwrap());
        let mut srv = TrainingGatewayHttpServer::start(
            core_http,
            TrainingGatewayHttpConfig {
                host: "127.0.0.1".into(),
                port: 0,
                tls_cert: None,
                tls_key: None,
            },
        )
        .unwrap();
        let addr = srv.local_addr();
        for bad in [
            b"POST /v1/training/jobs HTTP/1.1\r\nHost: 127.0.0.1\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n".as_slice(),
            b"POST /v1/training/jobs HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 999\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}".as_slice(),
            b"GET /health HTTP/1.1\r\nHost : 127.0.0.1\r\nConnection: close\r\n\r\n".as_slice(),
        ] {
            let (st, body) = raw_http(addr, bad);
            assert_eq!(st, 400, "expected 400 for framing attack, got {st}: {body}");
            assert!(body.contains("E_INPUT_INVALID"));
        }
        srv.stop();

        // P1-6: Partial weightless checkpoint rejected by compute_checkpoint_sha256.
        let ckpt_partial = tmp.path().join("ckpt-partial");
        fs::create_dir_all(&ckpt_partial).unwrap();
        fs::write(ckpt_partial.join("act-contract.json"), b"{}").unwrap();
        assert!(compute_checkpoint_sha256(&ckpt_partial).is_err());

        // P1-7: Outer-NULL Arrow list, empty list row, missing action.names, and total_frames mismatch rejected.
        let mut null_lb = ListBuilder::new(Float32Builder::new());
        null_lb.append(false);
        let null_arr = null_lb.finish();
        assert!(check_list_floats_finite(&null_arr, "action", 2).is_err());

        let mut empty_lb = ListBuilder::new(Float32Builder::new());
        empty_lb.append(true);
        let empty_arr = empty_lb.finish();
        assert!(check_list_floats_finite(&empty_arr, "action", 2).is_err());

        let mut short_lb = ListBuilder::new(Float32Builder::new());
        short_lb.values().append_slice(&[0.1]);
        short_lb.append(true);
        let short_arr = short_lb.finish();
        assert!(check_list_floats_finite(&short_arr, "action", 2).is_err());

        let bad_names_dir = tmp.path().join("ds_bad_names");
        let _ = make_valid_v3_release(&bad_names_dir, EnvironmentMode::Sim, "unitree_g1_23dof_dex1");
        let info_path = bad_names_dir.join("meta/info.json");
        let mut info_doc: Value = serde_json::from_slice(&fs::read(&info_path).unwrap()).unwrap();
        info_doc["features"]["action"].as_object_mut().unwrap().remove("names");
        fs::write(&info_path, serde_json::to_vec_pretty(&info_doc).unwrap()).unwrap();
        let bad_qa = QaMetrics { total_frames: 2, dropped_frames: 0, missing_camera_frames: 0, actual_hz: 20.0, target_hz: 20.0 };
        let bad_m = RecordingReleaseAdapter::build_release_for_profile(
            &bad_names_dir, "rel-bad-names", RobotProfileId::UnitreeG1Dex1, "unitree_g1_23dof_dex1", EnvironmentMode::Sim, bad_qa
        ).unwrap();
        let mut bad_m_san = bad_m.clone();
        bad_m_san.dataset_root = PathBuf::new();
        fs::write(bad_names_dir.join(RecordingReleaseAdapter::MANIFEST_FILENAME), serde_json::to_vec_pretty(&bad_m_san).unwrap()).unwrap();
        assert_eq!(verify_lerobot_v3_release_rust(&bad_names_dir, None).unwrap_err().error_code, "E_RELEASE_INVALID");

        // P2-5: Non-UTF-8 tar path, Windows reserved device names, and file/dir case collision rejected.
        let stage = tmp.path().join("stage");
        fs::create_dir_all(&stage).unwrap();
        let mut raw_non_utf8 = tar::Header::new_gnu();
        raw_non_utf8.as_mut_bytes()[0..4].copy_from_slice(&[b'a', b'/', 0xFF, b'b']);
        raw_non_utf8.set_entry_type(EntryType::Regular);
        raw_non_utf8.set_size(1);
        raw_non_utf8.set_mode(0o644);
        raw_non_utf8.set_cksum();
        let mut non_utf8_tar = Vec::new();
        non_utf8_tar.extend_from_slice(raw_non_utf8.as_bytes());
        non_utf8_tar.push(b'x');
        non_utf8_tar.resize(512 + 512 + 1024, 0);
        assert!(safe_extract_tar(&non_utf8_tar, &stage, 1024 * 1024).is_err());

        let bad_nul = build_tar(&[("data/NUL.parquet", EntryType::Regular, b"x")]);
        assert!(safe_extract_tar(&bad_nul, &stage, 1024 * 1024).is_err());
        let bad_con = build_tar(&[("CON/file.txt", EntryType::Regular, b"x")]);
        assert!(safe_extract_tar(&bad_con, &stage, 1024 * 1024).is_err());
        let bad_dir_file_col = build_tar(&[
            ("data/foo", EntryType::Regular, b"1"),
            ("data/FOO/", EntryType::Directory, b""),
        ]);
        assert!(safe_extract_tar(&bad_dir_file_col, &stage, 1024 * 1024).is_err());
    }

    #[test]
    fn p1_1_daemon_endpoints_auth_telemetry_artifacts_and_checkpoint_tar() {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = TrainingGatewayConfig::for_work_dir(tmp.path().join("work"));
        cfg.node_id = Some("test-node-01".into());
        cfg.token = Some("tok-daemon-test".into());
        let core = Arc::new(TrainingGatewayCore::new(cfg).unwrap());

        // Seed a completed synthetic job record with canonical checkpoint files.
        let rel_sha = "c".repeat(64);
        let ckpt_dir = core.jobs_dir.join("j-done").join("policy");
        fs::create_dir_all(&ckpt_dir).unwrap();
        fs::write(ckpt_dir.join("model.safetensors"), b"fake-safetensors").unwrap();
        fs::write(ckpt_dir.join("config.json"), b"{\"type\":\"act\"}").unwrap();
        fs::write(
            ckpt_dir.join("act-contract.json"),
            serde_json::to_vec(&json!({
                "dataset_release_sha256": rel_sha,
                "completed_steps": 4,
                "final_loss": 0.125
            }))
            .unwrap(),
        )
        .unwrap();
        let ckpt_sha = compute_checkpoint_sha256(&ckpt_dir).unwrap();
        {
            let mut g = core.state.lock().unwrap();
            g.jobs.insert(
                "j-done".into(),
                JobRecord {
                    phase: TrainingJobPhase::Succeeded {
                        checkpoint_sha256: ckpt_sha.clone(),
                        dataset_release_sha256: rel_sha.clone(),
                        provenance: EnvironmentMode::Sim,
                        eval_summary: "steps=4 final_loss=0.125".into(),
                    },
                    started_at: Instant::now() - Duration::from_secs(5),
                    finished_at: Some(Instant::now()),
                    dataset_release_sha256: rel_sha.clone(),
                    checkpoint_dir: Some(ckpt_dir.clone()),
                    checkpoint_sha256: Some(ckpt_sha.clone()),
                    cancel_flag: Arc::new(AtomicBool::new(false)),
                    child: None,
                    monitor: None,
                    log_tail: Arc::new(Mutex::new(vec!["done".into()])),
                    loss_curve: Arc::new(Mutex::new(vec![
                        LossCurvePoint { step: 1, epoch: 1, loss: 0.5, lr: 1e-5 },
                        LossCurvePoint { step: 2, epoch: 1, loss: 0.25, lr: 1e-5 },
                        LossCurvePoint { step: 3, epoch: 2, loss: 0.125, lr: 5e-6 },
                    ])),
                    log_lines: Arc::new(Mutex::new(vec!["line0".into(), "line1".into()])),
                    log_dropped_count: Arc::new(Mutex::new(0)),
                },
            );
        }

        let mut srv = TrainingGatewayHttpServer::start(
            Arc::clone(&core),
            TrainingGatewayHttpConfig {
                host: "127.0.0.1".into(),
                port: 0,
                tls_cert: None,
                tls_key: None,
            },
        )
        .unwrap();
        let addr = srv.local_addr();
        let raw_get = |path: &str, tok: Option<&str>| -> Vec<u8> {
            let mut s = TcpStream::connect(addr).unwrap();
            let auth = tok.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
            write!(s, "GET {path} HTTP/1.1\r\nHost: 127.0.0.1\r\n{auth}Connection: close\r\n\r\n").unwrap();
            let mut out = Vec::new();
            s.read_to_end(&mut out).unwrap();
            out
        };

        // All 4 new endpoints require Bearer token.
        for p in [
            "/v1/node/status",
            "/v1/training/jobs/j-done/telemetry",
            "/v1/training/jobs/j-done/artifacts",
            "/v1/training/jobs/j-done/checkpoint.tar",
        ] {
            let r = String::from_utf8_lossy(&raw_get(p, None)).into_owned();
            assert!(r.starts_with("HTTP/1.1 401"), "{p} must fail 401 without token: {r}");
        }

        // Invalid query param -> 400
        let bad_q = String::from_utf8_lossy(&raw_get("/v1/training/jobs/j-done/telemetry?since_step=abc", Some("tok-daemon-test"))).into_owned();
        assert!(bad_q.starts_with("HTTP/1.1 400"));

        // Node status OK
        let st_raw = raw_get("/v1/node/status", Some("tok-daemon-test"));
        let st_body = String::from_utf8_lossy(&st_raw).split("\r\n\r\n").nth(1).unwrap().to_string();
        let st: NodeStatusResponse = serde_json::from_str(&st_body).unwrap();
        assert_eq!(st.node_id, "test-node-01");
        assert_eq!(st.daemon_version, DAEMON_VERSION);

        // Incremental telemetry OK
        let tel_raw = raw_get("/v1/training/jobs/j-done/telemetry?since_step=1&log_cursor=1", Some("tok-daemon-test"));
        let tel_body = String::from_utf8_lossy(&tel_raw).split("\r\n\r\n").nth(1).unwrap().to_string();
        let tel: JobTelemetrySnapshot = serde_json::from_str(&tel_body).unwrap();
        assert_eq!(tel.loss_curve.len(), 2);
        assert_eq!(tel.loss_curve[0].step, 2);
        assert_eq!(tel.log_lines, vec!["line1"]);
        assert_eq!(tel.next_log_cursor, 2);

        // Artifacts OK
        let art_raw = raw_get("/v1/training/jobs/j-done/artifacts", Some("tok-daemon-test"));
        let art_body = String::from_utf8_lossy(&art_raw).split("\r\n\r\n").nth(1).unwrap().to_string();
        let art: JobArtifactsResponse = serde_json::from_str(&art_body).unwrap();
        assert_eq!(art.checkpoint_sha256, ckpt_sha);
        assert_eq!(art.files.len(), 3);

        // Checkpoint tar download & X-Checkpoint-Sha256 header + local verify roundtrip
        let tar_resp = raw_get("/v1/training/jobs/j-done/checkpoint.tar", Some("tok-daemon-test"));
        let split = tar_resp.windows(4).position(|w| w == b"\r\n\r\n").unwrap();
        let hdrs = String::from_utf8_lossy(&tar_resp[..split]);
        assert!(hdrs.starts_with("HTTP/1.1 200"));
        assert!(hdrs.to_ascii_lowercase().contains(&format!("x-checkpoint-sha256: {ckpt_sha}")));
        let mut client = InProcessTrainingClient::new(Arc::clone(&core));
        let imported = crate::closed_loop::ssh_provision::download_and_verify_checkpoint(
            &mut client,
            "j-done",
            &ckpt_sha,
            &rel_sha,
            &tmp.path().join("imported_models"),
            "m-done",
        )
        .unwrap();
        assert_eq!(imported.checkpoint_sha256, ckpt_sha);
        assert_eq!(imported.completed_steps, 4);
        srv.stop();
    }
}
