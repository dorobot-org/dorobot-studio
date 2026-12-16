// SPDX-License-Identifier: Apache-2.0
//! Pure-Rust HTTP/1.1 `SimControlV1` loopback client with capability gating and
//! monotonic `id`/`ack` verification (zero external crate dependencies).

use std::collections::BTreeMap;
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::time::Duration;

/// Protocol version matching `sim_control.py` (`CONTROL_PROTOCOL_VERSION = 1`).
pub const CONTROL_PROTOCOL_VERSION: u32 = 1;

/// Maximum HTTP response payload accepted by the control client (1 MiB).
const MAX_HTTP_BODY_BYTES: usize = 1024 * 1024;

/// Camera stream advertised by a backend in `/capabilities`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CameraDescriptor {
    pub name: String,
    pub tag_name: String,
    pub width: u32,
    pub height: u32,
    pub encoding: String,
}

/// Runtime capability flags advertised by a backend in `/capabilities`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackendCapabilities {
    pub reset: bool,
    pub pause_step: bool,
    pub record_episode: bool,
    pub export_lerobot_v3: bool,
    pub remote_host: bool,
    pub estop: bool,
}

impl Default for BackendCapabilities {
    fn default() -> Self {
        Self {
            reset: true,
            pause_step: true,
            record_episode: true,
            export_lerobot_v3: true,
            remote_host: true,
            estop: true,
        }
    }
}

/// Full capability descriptor returned by `GET /capabilities`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BackendDescriptor {
    pub protocol_version: u32,
    pub backend_id: String,
    pub robot_id: String,
    pub joint_names: Vec<String>,
    pub cameras: Vec<CameraDescriptor>,
    pub transports: Vec<String>,
    pub capabilities: BackendCapabilities,
    pub data_port: u16,
}

/// Control-plane state snapshot returned by `GET /status` and command responses.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlSnapshot {
    pub version: u32,
    pub phase: String,
    pub message: String,
    pub ack: u64,
    pub control_epoch: u64,
    pub reset_id: u64,
    pub sim_tick: u64,
    pub paused: bool,
    pub estop_latched: bool,
    pub recorded_frames: u64,
    pub saved_episodes: u64,
    pub task_success: Option<bool>,
}

/// Envelope returned by `POST /control` (or `POST /command`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ControlResponse {
    pub ok: bool,
    pub code: String,
    pub reason: Option<String>,
    pub snapshot: ControlSnapshot,
}

/// Supported `SimControlV1` actions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlAction {
    Reset,
    Pause,
    Resume,
    Step(u32),
    Record,
    Finish,
    Save,
    Discard,
    Estop,
    Rearm,
    Stop,
}

impl ControlAction {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reset => "reset",
            Self::Pause => "pause",
            Self::Resume => "resume",
            Self::Step(_) => "step",
            Self::Record => "record",
            Self::Finish => "finish",
            Self::Save => "save",
            Self::Discard => "discard",
            Self::Estop => "estop",
            Self::Rearm => "rearm",
            Self::Stop => "stop",
        }
    }

    /// Returns the capability field required by this action, if gated.
    pub fn required_capability(self) -> Option<&'static str> {
        match self {
            Self::Reset => Some("reset"),
            Self::Pause | Self::Resume | Self::Step(_) => Some("pause_step"),
            Self::Record | Self::Finish => Some("record_episode"),
            Self::Save => Some("export_lerobot_v3"),
            Self::Estop => Some("estop"),
            Self::Discard | Self::Rearm | Self::Stop => None,
        }
    }

    pub fn is_supported_by(self, caps: &BackendCapabilities) -> bool {
        match self {
            Self::Reset => caps.reset,
            Self::Pause | Self::Resume | Self::Step(_) => caps.pause_step,
            Self::Record | Self::Finish => caps.record_episode,
            Self::Save => caps.export_lerobot_v3,
            Self::Estop => caps.estop,
            Self::Discard | Self::Rearm | Self::Stop => true,
        }
    }
}

/// Errors returned by [`SimControlClient`].
#[derive(Debug)]
pub enum SimControlError {
    Io(io::Error),
    InvalidHttp(String),
    HttpStatus { status: u16, body: String },
    InvalidJson(String),
    MissingField(&'static str),
    UnsupportedCapability { action: &'static str, capability: &'static str },
    InvalidArgument(String),
    StaleAck { expected_min: u64, got: u64 },
    CommandRejected { action: &'static str, code: String, reason: Option<String> },
}

impl fmt::Display for SimControlError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(e) => write!(f, "SimControl I/O error: {e}"),
            Self::InvalidHttp(msg) => write!(f, "invalid HTTP/1.1 response: {msg}"),
            Self::HttpStatus { status, body } => {
                write!(f, "unexpected HTTP status {status}: {body}")
            }
            Self::InvalidJson(msg) => write!(f, "invalid JSON payload: {msg}"),
            Self::MissingField(field) => write!(f, "missing required JSON field '{field}'"),
            Self::UnsupportedCapability { action, capability } => {
                write!(
                    f,
                    "capability-gated: action '{action}' requires capability '{capability}'"
                )
            }
            Self::InvalidArgument(msg) => write!(f, "invalid control argument: {msg}"),
            Self::StaleAck { expected_min, got } => {
                write!(
                    f,
                    "monotonic ack violation: expected ack >= {expected_min}, got {got}"
                )
            }
            Self::CommandRejected {
                action,
                code,
                reason,
            } => write!(
                f,
                "control action '{action}' rejected ({code}): {}",
                reason.as_deref().unwrap_or("no reason provided")
            ),
        }
    }
}

impl std::error::Error for SimControlError {}

impl From<io::Error> for SimControlError {
    fn from(err: io::Error) -> Self {
        Self::Io(err)
    }
}

/// Pure-`std` HTTP/1.1 loopback client for `SimControlV1`.
#[derive(Clone, Debug)]
pub struct SimControlClient {
    host: String,
    port: u16,
    timeout: Duration,
    command_path: String,
    next_id: u64,
    last_ack: u64,
    capabilities: Option<BackendCapabilities>,
}

impl SimControlClient {
    /// Create a new client targeting `http://{host}:{port}`.
    ///
    /// Defaults to `POST /control` (matching `NexusSimServer`) and automatically
    /// falls back to `POST /command` (or vice-versa) on HTTP 404.
    pub fn new(host: impl Into<String>, port: u16) -> Self {
        Self {
            host: host.into(),
            port,
            timeout: Duration::from_secs(5),
            command_path: "/control".to_string(),
            next_id: 0,
            last_ack: 0,
            capabilities: None,
        }
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    pub fn with_command_path(mut self, path: impl Into<String>) -> Self {
        self.command_path = path.into();
        self
    }

    /// Explicitly seed capability gating (useful in unit tests or offline negotiation).
    pub fn set_capabilities(&mut self, caps: BackendCapabilities) {
        self.capabilities = Some(caps);
    }

    pub fn capabilities(&self) -> Option<BackendCapabilities> {
        self.capabilities
    }

    pub fn last_ack(&self) -> u64 {
        self.last_ack
    }

    pub fn next_command_id(&self) -> u64 {
        self.next_id + 1
    }

    /// `GET /capabilities` — fetches backend metadata and caches capability gates.
    pub fn get_capabilities(&mut self) -> Result<BackendDescriptor, SimControlError> {
        let (status, body) = self.http_request("GET", "/capabilities", None)?;
        if status != 200 {
            return Err(SimControlError::HttpStatus { status, body });
        }
        let json = parse_json(&body)?;
        let desc = parse_backend_descriptor(&json)?;
        self.capabilities = Some(desc.capabilities);
        Ok(desc)
    }

    /// `GET /status` — fetches current `ControlSnapshot`.
    pub fn get_status(&mut self) -> Result<ControlSnapshot, SimControlError> {
        let (status, body) = self.http_request("GET", "/status", None)?;
        if status != 200 {
            return Err(SimControlError::HttpStatus { status, body });
        }
        let json = parse_json(&body)?;
        let snap = parse_control_snapshot(&json)?;
        if snap.ack > self.last_ack {
            self.last_ack = snap.ack;
        }
        if snap.ack > self.next_id {
            self.next_id = snap.ack;
        }
        Ok(snap)
    }

    /// Sends one `SimControlV1` command with client-side capability gating and
    /// strict monotonic `id`/`ack` verification.
    pub fn send_command(
        &mut self,
        action: ControlAction,
    ) -> Result<ControlResponse, SimControlError> {
        if let ControlAction::Step(steps) = action {
            if steps == 0 || steps > 1000 {
                return Err(SimControlError::InvalidArgument(format!(
                    "step count must be in 1..=1000, got {steps}"
                )));
            }
        }

        if let Some(caps) = &self.capabilities {
            if !action.is_supported_by(caps) {
                return Err(SimControlError::UnsupportedCapability {
                    action: action.as_str(),
                    capability: action.required_capability().unwrap_or("unknown"),
                });
            }
        }

        let cmd_id = self.next_id.max(self.last_ack) + 1;
        let payload = build_command_json(cmd_id, action);

        let primary_path = self.command_path.clone();
        let (status, body) = match self.http_request("POST", &primary_path, Some(&payload))? {
            (404, _) if primary_path == "/control" => {
                let res = self.http_request("POST", "/command", Some(&payload))?;
                if res.0 != 404 {
                    self.command_path = "/command".to_string();
                }
                res
            }
            (404, _) if primary_path == "/command" => {
                let res = self.http_request("POST", "/control", Some(&payload))?;
                if res.0 != 404 {
                    self.command_path = "/control".to_string();
                }
                res
            }
            other => other,
        };

        if status != 200 {
            return Err(SimControlError::HttpStatus { status, body });
        }

        let json = parse_json(&body)?;
        let resp = parse_control_response(&json)?;

        // Advance sent ID once the server received the request.
        self.next_id = cmd_id;

        if resp.snapshot.ack < self.last_ack {
            return Err(SimControlError::StaleAck {
                expected_min: self.last_ack,
                got: resp.snapshot.ack,
            });
        }
        if resp.ok && resp.snapshot.ack < cmd_id {
            return Err(SimControlError::StaleAck {
                expected_min: cmd_id,
                got: resp.snapshot.ack,
            });
        }
        self.last_ack = resp.snapshot.ack;

        if !resp.ok {
            return Err(SimControlError::CommandRejected {
                action: action.as_str(),
                code: resp.code,
                reason: resp.reason,
            });
        }
        Ok(resp)
    }

    pub fn reset(&mut self) -> Result<ControlResponse, SimControlError> {
        self.send_command(ControlAction::Reset)
    }

    pub fn pause(&mut self) -> Result<ControlResponse, SimControlError> {
        self.send_command(ControlAction::Pause)
    }

    pub fn resume(&mut self) -> Result<ControlResponse, SimControlError> {
        self.send_command(ControlAction::Resume)
    }

    pub fn step(&mut self, steps: u32) -> Result<ControlResponse, SimControlError> {
        self.send_command(ControlAction::Step(steps))
    }

    pub fn estop(&mut self) -> Result<ControlResponse, SimControlError> {
        self.send_command(ControlAction::Estop)
    }

    pub fn rearm(&mut self) -> Result<ControlResponse, SimControlError> {
        self.send_command(ControlAction::Rearm)
    }

    pub fn stop(&mut self) -> Result<ControlResponse, SimControlError> {
        self.send_command(ControlAction::Stop)
    }

    fn resolve_addr(&self) -> Result<SocketAddr, SimControlError> {
        let addr_str = format!("{}:{}", self.host, self.port);
        addr_str
            .to_socket_addrs()?
            .next()
            .ok_or_else(|| SimControlError::InvalidHttp(format!("cannot resolve {addr_str}")))
    }

    fn http_request(
        &self,
        method: &str,
        path: &str,
        body: Option<&str>,
    ) -> Result<(u16, String), SimControlError> {
        let addr = self.resolve_addr()?;
        let mut stream = TcpStream::connect_timeout(&addr, self.timeout)?;
        stream.set_read_timeout(Some(self.timeout))?;
        stream.set_write_timeout(Some(self.timeout))?;

        let body_bytes = body.map(|s| s.as_bytes()).unwrap_or(&[]);
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\nAccept: application/json\r\n",
            self.host, self.port
        );
        if body.is_some() {
            req.push_str("Content-Type: application/json\r\n");
            req.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
        }
        req.push_str("\r\n");

        let mut wire = req.into_bytes();
        if !body_bytes.is_empty() {
            wire.extend_from_slice(body_bytes);
        }
        stream.write_all(&wire)?;
        stream.flush()?;

        let mut raw = Vec::new();
        let mut limited = stream.take((MAX_HTTP_BODY_BYTES + 16 * 1024) as u64);
        limited.read_to_end(&mut raw)?;

        parse_http_response(&raw)
    }
}

fn build_command_json(cmd_id: u64, action: ControlAction) -> String {
    match action {
        ControlAction::Step(steps) => format!(
            "{{\"version\":{CONTROL_PROTOCOL_VERSION},\"id\":{cmd_id},\"action\":\"step\",\"steps\":{steps}}}"
        ),
        other => format!(
            "{{\"version\":{CONTROL_PROTOCOL_VERSION},\"id\":{cmd_id},\"action\":\"{}\"}}",
            other.as_str()
        ),
    }
}

fn parse_http_response(raw: &[u8]) -> Result<(u16, String), SimControlError> {
    let header_end = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| SimControlError::InvalidHttp("missing CRLFCRLF header terminator".into()))?;
    let header_str = std::str::from_utf8(&raw[..header_end])
        .map_err(|e| SimControlError::InvalidHttp(format!("non-UTF8 HTTP headers: {e}")))?;
    let mut lines = header_str.split("\r\n");
    let status_line = lines
        .next()
        .ok_or_else(|| SimControlError::InvalidHttp("empty HTTP status line".into()))?;
    let mut parts = status_line.split_whitespace();
    let _http_ver = parts
        .next()
        .ok_or_else(|| SimControlError::InvalidHttp("missing HTTP version".into()))?;
    let status: u16 = parts
        .next()
        .ok_or_else(|| SimControlError::InvalidHttp("missing HTTP status code".into()))?
        .parse()
        .map_err(|_| SimControlError::InvalidHttp(format!("bad status line: {status_line}")))?;

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_ascii_lowercase();
            let val = v.trim();
            if key == "content-length" {
                content_length = val.parse::<usize>().ok();
            } else if key == "transfer-encoding" && val.to_ascii_lowercase().contains("chunked") {
                chunked = true;
            }
        }
    }

    let body_slice = &raw[header_end + 4..];
    let body_bytes = if chunked {
        decode_chunked_body(body_slice)?
    } else if let Some(len) = content_length {
        if body_slice.len() < len {
            return Err(SimControlError::InvalidHttp(format!(
                "truncated HTTP body: need {len} bytes, got {}",
                body_slice.len()
            )));
        }
        body_slice[..len].to_vec()
    } else {
        body_slice.to_vec()
    };

    let body_str = String::from_utf8(body_bytes)
        .map_err(|e| SimControlError::InvalidHttp(format!("non-UTF8 HTTP body: {e}")))?;
    Ok((status, body_str))
}

fn decode_chunked_body(mut input: &[u8]) -> Result<Vec<u8>, SimControlError> {
    let mut out = Vec::new();
    loop {
        let Some(pos) = input.windows(2).position(|w| w == b"\r\n") else {
            return Err(SimControlError::InvalidHttp("malformed chunked framing".into()));
        };
        let size_str = std::str::from_utf8(&input[..pos])
            .map_err(|_| SimControlError::InvalidHttp("invalid chunk size UTF-8".into()))?
            .split(';')
            .next()
            .unwrap_or("")
            .trim();
        let size = usize::from_str_radix(size_str, 16)
            .map_err(|_| SimControlError::InvalidHttp(format!("invalid chunk size '{size_str}'")))?;
        input = &input[pos + 2..];
        if size == 0 {
            break;
        }
        if input.len() < size + 2 {
            return Err(SimControlError::InvalidHttp("truncated chunk payload".into()));
        }
        out.extend_from_slice(&input[..size]);
        input = &input[size + 2..];
    }
    Ok(out)
}

// ------------------------------------------------------------------ Pure-std JSON parser

#[derive(Clone, Debug, PartialEq)]
enum JsonValue {
    Null,
    Bool(bool),
    Number(f64),
    Int(i64),
    String(String),
    Array(Vec<JsonValue>),
    Object(BTreeMap<String, JsonValue>),
}

impl JsonValue {
    fn as_object(&self) -> Result<&BTreeMap<String, JsonValue>, SimControlError> {
        match self {
            Self::Object(map) => Ok(map),
            _ => Err(SimControlError::InvalidJson("expected JSON object".into())),
        }
    }

    fn as_array(&self) -> Result<&[JsonValue], SimControlError> {
        match self {
            Self::Array(arr) => Ok(arr),
            _ => Err(SimControlError::InvalidJson("expected JSON array".into())),
        }
    }

    fn as_str(&self) -> Result<&str, SimControlError> {
        match self {
            Self::String(s) => Ok(s),
            _ => Err(SimControlError::InvalidJson("expected JSON string".into())),
        }
    }

    fn as_bool(&self) -> Result<bool, SimControlError> {
        match self {
            Self::Bool(b) => Ok(*b),
            _ => Err(SimControlError::InvalidJson("expected JSON boolean".into())),
        }
    }

    fn as_u64(&self) -> Result<u64, SimControlError> {
        match self {
            Self::Int(v) if *v >= 0 => Ok(*v as u64),
            Self::Number(v) if v.is_finite() && *v >= 0.0 && v.fract() == 0.0 => Ok(*v as u64),
            _ => Err(SimControlError::InvalidJson("expected non-negative integer".into())),
        }
    }
}

struct JsonParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> JsonParser<'a> {
    fn new(input: &'a str) -> Self {
        Self {
            bytes: input.as_bytes(),
            pos: 0,
        }
    }

    fn skip_ws(&mut self) {
        while self.pos < self.bytes.len() && matches!(self.bytes[self.pos], b' ' | b'\t' | b'\r' | b'\n') {
            self.pos += 1;
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn parse_value(&mut self) -> Result<JsonValue, SimControlError> {
        self.skip_ws();
        let b = self
            .peek()
            .ok_or_else(|| SimControlError::InvalidJson("unexpected EOF".into()))?;
        match b {
            b'{' => self.parse_object(),
            b'[' => self.parse_array(),
            b'"' => self.parse_string().map(JsonValue::String),
            b't' => self.expect_literal(b"true", JsonValue::Bool(true)),
            b'f' => self.expect_literal(b"false", JsonValue::Bool(false)),
            b'n' => self.expect_literal(b"null", JsonValue::Null),
            b'-' | b'0'..=b'9' => self.parse_number(),
            other => Err(SimControlError::InvalidJson(format!(
                "unexpected byte 0x{other:02X} at offset {}",
                self.pos
            ))),
        }
    }

    fn expect_literal(&mut self, lit: &[u8], val: JsonValue) -> Result<JsonValue, SimControlError> {
        if self.bytes.get(self.pos..self.pos + lit.len()) == Some(lit) {
            self.pos += lit.len();
            Ok(val)
        } else {
            Err(SimControlError::InvalidJson(format!(
                "invalid literal at offset {}",
                self.pos
            )))
        }
    }

    fn parse_object(&mut self) -> Result<JsonValue, SimControlError> {
        self.pos += 1; // '{'
        let mut map = BTreeMap::new();
        self.skip_ws();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            return Ok(JsonValue::Object(map));
        }
        loop {
            self.skip_ws();
            if self.peek() != Some(b'"') {
                return Err(SimControlError::InvalidJson("expected object key string".into()));
            }
            let key = self.parse_string()?;
            self.skip_ws();
            if self.peek() != Some(b':') {
                return Err(SimControlError::InvalidJson("expected ':' in object".into()));
            }
            self.pos += 1;
            let val = self.parse_value()?;
            map.insert(key, val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(SimControlError::InvalidJson("expected ',' or '}'".into())),
            }
        }
        Ok(JsonValue::Object(map))
    }

    fn parse_array(&mut self) -> Result<JsonValue, SimControlError> {
        self.pos += 1; // '['
        let mut arr = Vec::new();
        self.skip_ws();
        if self.peek() == Some(b']') {
            self.pos += 1;
            return Ok(JsonValue::Array(arr));
        }
        loop {
            let val = self.parse_value()?;
            arr.push(val);
            self.skip_ws();
            match self.peek() {
                Some(b',') => self.pos += 1,
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(SimControlError::InvalidJson("expected ',' or ']'".into())),
            }
        }
        Ok(JsonValue::Array(arr))
    }

    fn parse_string(&mut self) -> Result<String, SimControlError> {
        self.pos += 1; // opening '"'
        let mut out = String::new();
        while self.pos < self.bytes.len() {
            let b = self.bytes[self.pos];
            self.pos += 1;
            match b {
                b'"' => return Ok(out),
                b'\\' => {
                    if self.pos >= self.bytes.len() {
                        return Err(SimControlError::InvalidJson("unterminated escape".into()));
                    }
                    let esc = self.bytes[self.pos];
                    self.pos += 1;
                    match esc {
                        b'"' => out.push('"'),
                        b'\\' => out.push('\\'),
                        b'/' => out.push('/'),
                        b'b' => out.push('\u{0008}'),
                        b'f' => out.push('\u{000C}'),
                        b'n' => out.push('\n'),
                        b'r' => out.push('\r'),
                        b't' => out.push('\t'),
                        b'u' => {
                            let hex = self
                                .bytes
                                .get(self.pos..self.pos + 4)
                                .ok_or_else(|| SimControlError::InvalidJson("short \\u escape".into()))?;
                            let hex_str = std::str::from_utf8(hex)
                                .map_err(|_| SimControlError::InvalidJson("bad \\u escape".into()))?;
                            let code = u32::from_str_radix(hex_str, 16)
                                .map_err(|_| SimControlError::InvalidJson("bad hex in \\u".into()))?;
                            self.pos += 4;
                            if let Some(ch) = char::from_u32(code) {
                                out.push(ch);
                            }
                        }
                        _ => return Err(SimControlError::InvalidJson("unsupported escape".into())),
                    }
                }
                _ => {
                    // Decode UTF-8 multi-byte sequences cleanly
                    let start = self.pos - 1;
                    let width = if b < 0x80 {
                        1
                    } else if b & 0xE0 == 0xC0 {
                        2
                    } else if b & 0xF0 == 0xE0 {
                        3
                    } else {
                        4
                    };
                    let end = start + width;
                    if end > self.bytes.len() {
                        return Err(SimControlError::InvalidJson("truncated UTF-8 string".into()));
                    }
                    let s = std::str::from_utf8(&self.bytes[start..end])
                        .map_err(|_| SimControlError::InvalidJson("invalid UTF-8 in string".into()))?;
                    out.push_str(s);
                    self.pos = end;
                }
            }
        }
        Err(SimControlError::InvalidJson("unterminated string".into()))
    }

    fn parse_number(&mut self) -> Result<JsonValue, SimControlError> {
        let start = self.pos;
        let mut is_float = false;
        if self.peek() == Some(b'-') {
            self.pos += 1;
        }
        while let Some(b) = self.peek() {
            match b {
                b'0'..=b'9' => self.pos += 1,
                b'.' | b'e' | b'E' | b'+' | b'-' => {
                    is_float = true;
                    self.pos += 1;
                }
                _ => break,
            }
        }
        let token = std::str::from_utf8(&self.bytes[start..self.pos])
            .map_err(|_| SimControlError::InvalidJson("bad number".into()))?;
        if !is_float {
            if let Ok(i) = token.parse::<i64>() {
                return Ok(JsonValue::Int(i));
            }
        }
        let f = token
            .parse::<f64>()
            .map_err(|_| SimControlError::InvalidJson(format!("invalid number '{token}'")))?;
        Ok(JsonValue::Number(f))
    }
}

fn parse_json(input: &str) -> Result<JsonValue, SimControlError> {
    let mut parser = JsonParser::new(input);
    let val = parser.parse_value()?;
    parser.skip_ws();
    if parser.pos != parser.bytes.len() {
        return Err(SimControlError::InvalidJson("trailing data after JSON".into()));
    }
    Ok(val)
}

fn req<'a>(obj: &'a BTreeMap<String, JsonValue>, key: &'static str) -> Result<&'a JsonValue, SimControlError> {
    obj.get(key).ok_or(SimControlError::MissingField(key))
}

fn parse_backend_descriptor(val: &JsonValue) -> Result<BackendDescriptor, SimControlError> {
    let obj = val.as_object()?;
    let protocol_version = req(obj, "protocol_version")?.as_u64()? as u32;
    let backend_id = req(obj, "backend_id")?.as_str()?.to_string();
    let robot_id = req(obj, "robot_id")?.as_str()?.to_string();
    let joint_names = req(obj, "joint_names")?
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(|s| s.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let transports = req(obj, "transports")?
        .as_array()?
        .iter()
        .map(|v| v.as_str().map(|s| s.to_string()))
        .collect::<Result<Vec<_>, _>>()?;
    let cameras = req(obj, "cameras")?
        .as_array()?
        .iter()
        .map(|v| {
            let co = v.as_object()?;
            Ok(CameraDescriptor {
                name: req(co, "name")?.as_str()?.to_string(),
                tag_name: req(co, "tag_name")?.as_str()?.to_string(),
                width: req(co, "width")?.as_u64()? as u32,
                height: req(co, "height")?.as_u64()? as u32,
                encoding: req(co, "encoding")?.as_str()?.to_string(),
            })
        })
        .collect::<Result<Vec<_>, SimControlError>>()?;
    let caps_obj = req(obj, "capabilities")?.as_object()?;
    let capabilities = BackendCapabilities {
        reset: req(caps_obj, "reset")?.as_bool()?,
        pause_step: req(caps_obj, "pause_step")?.as_bool()?,
        record_episode: req(caps_obj, "record_episode")?.as_bool()?,
        export_lerobot_v3: req(caps_obj, "export_lerobot_v3")?.as_bool()?,
        remote_host: req(caps_obj, "remote_host")?.as_bool()?,
        estop: req(caps_obj, "estop")?.as_bool()?,
    };
    let data_port = obj
        .get("data_port")
        .map(|v| v.as_u64())
        .transpose()?
        .unwrap_or(0) as u16;
    Ok(BackendDescriptor {
        protocol_version,
        backend_id,
        robot_id,
        joint_names,
        cameras,
        transports,
        capabilities,
        data_port,
    })
}

fn parse_control_snapshot(val: &JsonValue) -> Result<ControlSnapshot, SimControlError> {
    let obj = val.as_object()?;
    let task_success = match obj.get("task_success") {
        Some(JsonValue::Null) | None => None,
        Some(v) => Some(v.as_bool()?),
    };
    Ok(ControlSnapshot {
        version: req(obj, "version")?.as_u64()? as u32,
        phase: req(obj, "phase")?.as_str()?.to_string(),
        message: req(obj, "message")?.as_str()?.to_string(),
        ack: req(obj, "ack")?.as_u64()?,
        control_epoch: obj
            .get("control_epoch")
            .map(|v| v.as_u64())
            .transpose()?
            .unwrap_or(1),
        reset_id: obj
            .get("reset_id")
            .map(|v| v.as_u64())
            .transpose()?
            .unwrap_or(0),
        sim_tick: obj
            .get("sim_tick")
            .map(|v| v.as_u64())
            .transpose()?
            .unwrap_or(0),
        paused: obj
            .get("paused")
            .map(|v| v.as_bool())
            .transpose()?
            .unwrap_or(false),
        estop_latched: obj
            .get("estop_latched")
            .map(|v| v.as_bool())
            .transpose()?
            .unwrap_or(false),
        recorded_frames: obj
            .get("recorded_frames")
            .map(|v| v.as_u64())
            .transpose()?
            .unwrap_or(0),
        saved_episodes: obj
            .get("saved_episodes")
            .map(|v| v.as_u64())
            .transpose()?
            .unwrap_or(0),
        task_success,
    })
}

fn parse_control_response(val: &JsonValue) -> Result<ControlResponse, SimControlError> {
    let obj = val.as_object()?;
    let ok = req(obj, "ok")?.as_bool()?;
    let code = req(obj, "code")?.as_str()?.to_string();
    let reason = match obj.get("reason") {
        Some(JsonValue::Null) | None => None,
        Some(v) => Some(v.as_str()?.to_string()),
    };
    let snapshot = parse_control_snapshot(req(obj, "snapshot")?)?;
    Ok(ControlResponse {
        ok,
        code,
        reason,
        snapshot,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::thread;

    fn read_http_request(stream: &mut TcpStream) -> String {
        let mut data = Vec::new();
        let mut buf = [0u8; 1024];
        loop {
            let n = stream.read(&mut buf).unwrap_or(0);
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n]);
            if let Some(hdr_end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                let hdr_str = String::from_utf8_lossy(&data[..hdr_end]);
                let content_len = hdr_str
                    .lines()
                    .find_map(|l| {
                        let (k, v) = l.split_once(':')?;
                        if k.trim().eq_ignore_ascii_case("content-length") {
                            v.trim().parse::<usize>().ok()
                        } else {
                            None
                        }
                    })
                    .unwrap_or(0);
                if data.len() >= hdr_end + 4 + content_len {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&data).into_owned()
    }

    fn spawn_one_shot_http(response: &'static str) -> u16 {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            if let Ok((mut stream, _)) = listener.accept() {
                let _ = read_http_request(&mut stream);
                let _ = stream.write_all(response.as_bytes());
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        });
        port
    }

    #[test]
    fn capability_gating_blocks_unsupported_pause_step_before_network() {
        let mut client = SimControlClient::new("127.0.0.1", 9); // unreachable port
        client.set_capabilities(BackendCapabilities {
            reset: true,
            pause_step: false, // like stock Isaac Sim UCX
            record_episode: true,
            export_lerobot_v3: false,
            remote_host: true,
            estop: true,
        });
        let err = client.pause().unwrap_err();
        assert!(matches!(
            err,
            SimControlError::UnsupportedCapability {
                action: "pause",
                capability: "pause_step"
            }
        ));
        let err = client.step(3).unwrap_err();
        assert!(matches!(
            err,
            SimControlError::UnsupportedCapability {
                action: "step",
                capability: "pause_step"
            }
        ));
        let err = client.send_command(ControlAction::Save).unwrap_err();
        assert!(matches!(
            err,
            SimControlError::UnsupportedCapability {
                action: "save",
                capability: "export_lerobot_v3"
            }
        ));
    }

    #[test]
    fn monotonic_ack_violation_is_rejected() {
        let body = r#"{"ok":true,"code":"ok","snapshot":{"version":1,"phase":"ready","message":"stale","ack":0,"control_epoch":1,"reset_id":1,"sim_tick":0,"paused":false,"estop_latched":false,"recorded_frames":0,"saved_episodes":0,"task_success":null}}"#;
        let resp = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{}",
            body.len(),
            body
        );
        let leaked: &'static str = Box::leak(resp.into_boxed_str());
        let port = spawn_one_shot_http(leaked);
        let mut client = SimControlClient::new("127.0.0.1", port);
        let err = client.reset().unwrap_err();
        assert!(matches!(
            err,
            SimControlError::StaleAck {
                expected_min: 1,
                got: 0
            }
        ));
    }

    #[test]
    fn command_path_auto_falls_back_from_control_to_command() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        thread::spawn(move || {
            for _ in 0..2 {
                let (mut stream, _) = listener.accept().unwrap();
                let req = read_http_request(&mut stream);
                if req.starts_with("POST /control ") {
                    let b = r#"{"error":"not_found"}"#;
                    let r = format!(
                        "HTTP/1.1 404 Not Found\r\nContent-Length: {}\r\n\r\n{}",
                        b.len(),
                        b
                    );
                    stream.write_all(r.as_bytes()).unwrap();
                } else if req.starts_with("POST /command ") {
                    let b = r#"{"ok":true,"code":"ok","snapshot":{"version":1,"phase":"ready","message":"ok","ack":1,"control_epoch":1,"reset_id":1,"sim_tick":0,"paused":false,"estop_latched":false,"recorded_frames":0,"saved_episodes":0,"task_success":null}}"#;
                    let r = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{}",
                        b.len(),
                        b
                    );
                    stream.write_all(r.as_bytes()).unwrap();
                }
                let _ = stream.flush();
                let _ = stream.shutdown(std::net::Shutdown::Both);
            }
        });
        let mut client = SimControlClient::new("127.0.0.1", port);
        let resp = client.reset().expect("fallback to /command should succeed");
        assert!(resp.ok);
        assert_eq!(resp.snapshot.ack, 1);
        assert_eq!(resp.snapshot.phase, "ready");
    }
}
