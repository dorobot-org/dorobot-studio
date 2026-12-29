//! Embedded loopback HTTP/1.1 server for the browser-based Virtual VR simulator.
//!
//! Uses only `std::net::TcpListener` (zero extra crates, zero `Cargo.lock` changes)
//! and binds strictly to `127.0.0.1:<port>`.

use super::{
    default_demo_sequence, service::WorkerMsg, SimVrGesture, SimVrPose, StartGateStatus,
    UnifiedOrchError, UnifiedOrchIntent, UnifiedOrchSnapshot, UnifiedSequenceStep,
};
use dorobot_studio_core::{api::nexus::NexusPreview, guided_session::TrackingState};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use serde::Deserialize;
use serde_json::json;
use std::{
    io::{ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Sender},
        Arc, RwLock,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

const MAX_HEADER_BYTES: usize = 16 * 1024;
const MAX_BODY_BYTES: usize = 64 * 1024;
const MAX_CONCURRENT_CONNS: usize = 32;
const WORKER_REPLY_TIMEOUT: Duration = Duration::from_secs(4);
const WEB_VR_HTML: &str = include_str!("web_vr_ui.html");

pub(crate) struct WebVrServer {
    url: String,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl WebVrServer {
    pub(crate) fn start(
        port: u16,
        shared_snap: Arc<RwLock<UnifiedOrchSnapshot>>,
        cmd_tx: Sender<WorkerMsg>,
    ) -> Result<Self, UnifiedOrchError> {
        let listener = match TcpListener::bind(("127.0.0.1", port)) {
            Ok(l) => l,
            Err(e) if port != 0 && e.kind() == ErrorKind::AddrInUse => {
                TcpListener::bind(("127.0.0.1", 0)).map_err(|e2| {
                    UnifiedOrchError::TransportUnreachable(format!(
                        "Web VR bind 127.0.0.1:{port} in use and fallback failed: {e2}"
                    ))
                })?
            }
            Err(e) => {
                return Err(UnifiedOrchError::TransportUnreachable(format!(
                    "Web VR bind 127.0.0.1:{port}: {e}"
                )));
            }
        };
        let bound_port = listener
            .local_addr()
            .map_err(|e| UnifiedOrchError::Internal(e.to_string()))?
            .port();
        listener
            .set_nonblocking(true)
            .map_err(|e| UnifiedOrchError::Internal(e.to_string()))?;

        let csrf_token = uuid::Uuid::new_v4().simple().to_string();
        let stop = Arc::new(AtomicBool::new(false));
        let bg_stop = Arc::clone(&stop);
        let bg_token = csrf_token.clone();
        let handle = thread::Builder::new()
            .name("web-vr-http".into())
            .spawn(move || {
                run_accept_loop(listener, bound_port, bg_token, bg_stop, shared_snap, cmd_tx)
            })
            .map_err(|e| UnifiedOrchError::Internal(format!("spawn web-vr-http: {e}")))?;

        Ok(Self {
            url: format!("http://127.0.0.1:{bound_port}"),
            stop,
            handle: Some(handle),
        })
    }

    pub(crate) fn url(&self) -> &str {
        &self.url
    }
}

impl Drop for WebVrServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

struct ConnSlotGuard(Arc<AtomicUsize>);
impl Drop for ConnSlotGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

fn run_accept_loop(
    listener: TcpListener,
    bound_port: u16,
    csrf_token: String,
    stop: Arc<AtomicBool>,
    shared_snap: Arc<RwLock<UnifiedOrchSnapshot>>,
    cmd_tx: Sender<WorkerMsg>,
) {
    let active_conns = Arc::new(AtomicUsize::new(0));
    let mut workers: Vec<JoinHandle<()>> = Vec::new();
    while !stop.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                workers.retain(|h| !h.is_finished());
                if active_conns.fetch_add(1, Ordering::AcqRel) >= MAX_CONCURRENT_CONNS {
                    active_conns.fetch_sub(1, Ordering::AcqRel);
                    let _ = stream.set_write_timeout(Some(Duration::from_millis(200)));
                    let _ = stream.write_all(
                        b"HTTP/1.1 503 Service Unavailable\r\nContent-Type: application/json\r\nContent-Length: 43\r\nConnection: close\r\n\r\n{\"ok\":false,\"error\":\"too many connections\"}",
                    );
                    continue;
                }
                let guard = ConnSlotGuard(Arc::clone(&active_conns));
                let s_stop = Arc::clone(&stop);
                let s_snap = Arc::clone(&shared_snap);
                let s_tx = cmd_tx.clone();
                let s_token = csrf_token.clone();
                if let Ok(h) = thread::Builder::new()
                    .name("web-vr-conn".into())
                    .spawn(move || {
                        let _guard = guard;
                        handle_connection(stream, bound_port, &s_token, s_stop, s_snap, s_tx)
                    })
                {
                    workers.push(h);
                }
            }
            Err(err) if err.kind() == ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => break,
        }
    }
    for w in workers {
        let _ = w.join();
    }
}

struct HttpRequest {
    method: String,
    path: String,
    host: Option<String>,
    origin: Option<String>,
    content_type: Option<String>,
    csrf_token: Option<String>,
    body: Vec<u8>,
}

enum ReadReqError {
    BadRequest(String),
    PayloadTooLarge,
    Io,
}

fn read_http_request(stream: &mut TcpStream) -> Result<HttpRequest, ReadReqError> {
    let mut buf = Vec::with_capacity(4096);
    let mut tmp = [0u8; 2048];
    let header_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err(ReadReqError::BadRequest("Header too large".into()));
        }
        match stream.read(&mut tmp) {
            Ok(0) => return Err(ReadReqError::Io),
            Ok(n) => buf.extend_from_slice(&tmp[..n]),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return Err(ReadReqError::Io);
            }
            Err(_) => return Err(ReadReqError::Io),
        }
    };

    let header_bytes = &buf[..header_end];
    let header_text = std::str::from_utf8(header_bytes)
        .map_err(|_| ReadReqError::BadRequest("Headers must be UTF-8".into()))?;
    let mut lines = header_text.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| ReadReqError::BadRequest("Empty request line".into()))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| ReadReqError::BadRequest("Missing method".into()))?
        .to_string();
    let raw_target = parts
        .next()
        .ok_or_else(|| ReadReqError::BadRequest("Missing target".into()))?;
    let path = raw_target
        .split_once('?')
        .map(|(p, _)| p)
        .unwrap_or(raw_target)
        .to_string();

    let mut content_length: usize = 0;
    let mut saw_content_length = false;
    let mut host = None;
    let mut origin = None;
    let mut content_type = None;
    let mut csrf_token = None;
    for line in lines {
        let Some((name, val)) = line.split_once(':') else {
            return Err(ReadReqError::BadRequest("Malformed header line".into()));
        };
        if name.is_empty() || name != name.trim() || name.bytes().any(|b| b.is_ascii_whitespace()) {
            return Err(ReadReqError::BadRequest("Invalid header field name".into()));
        }
        let trimmed = val.trim();
        if name.eq_ignore_ascii_case("transfer-encoding") {
            return Err(ReadReqError::BadRequest("Transfer-Encoding not supported".into()));
        } else if name.eq_ignore_ascii_case("content-length") {
            if saw_content_length {
                return Err(ReadReqError::BadRequest("Duplicate Content-Length".into()));
            }
            saw_content_length = true;
            if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ReadReqError::BadRequest("Invalid Content-Length".into()));
            }
            content_length = trimmed
                .parse::<usize>()
                .map_err(|_| ReadReqError::BadRequest("Invalid Content-Length".into()))?;
            if content_length > MAX_BODY_BYTES {
                return Err(ReadReqError::PayloadTooLarge);
            }
        } else if name.eq_ignore_ascii_case("host") {
            host = Some(trimmed.to_string());
        } else if name.eq_ignore_ascii_case("origin") {
            origin = Some(trimmed.to_string());
        } else if name.eq_ignore_ascii_case("content-type") {
            content_type = Some(trimmed.to_string());
        } else if name.eq_ignore_ascii_case("x-webvr-token") {
            csrf_token = Some(trimmed.to_string());
        }
    }

    let mut body = buf[header_end + 4..].to_vec();
    while body.len() < content_length {
        match stream.read(&mut tmp) {
            Ok(0) => return Err(ReadReqError::BadRequest("Truncated body".into())),
            Ok(n) => {
                body.extend_from_slice(&tmp[..n]);
                if body.len() > MAX_BODY_BYTES {
                    return Err(ReadReqError::PayloadTooLarge);
                }
            }
            Err(_) => return Err(ReadReqError::Io),
        }
    }
    body.truncate(content_length);

    Ok(HttpRequest {
        method,
        path,
        host,
        origin,
        content_type,
        csrf_token,
        body,
    })
}

fn is_allowed_loopback_host(host: &str, bound_port: u16) -> bool {
    let h = host.trim().to_ascii_lowercase();
    h == format!("127.0.0.1:{bound_port}") || h == format!("localhost:{bound_port}")
}

fn is_allowed_loopback_origin(origin: &str, bound_port: u16) -> bool {
    let o = origin.trim().to_ascii_lowercase();
    o == format!("http://127.0.0.1:{bound_port}") || o == format!("http://localhost:{bound_port}")
}

fn constant_time_eq_str(a: &str, b: &str) -> bool {
    let ha = Sha256::digest(a.as_bytes());
    let hb = Sha256::digest(b.as_bytes());
    bool::from(ha.ct_eq(&hb))
}

fn validate_post_security(req: &HttpRequest, bound_port: u16, expected_token: &str) -> Result<(), (u16, &'static str, &'static str)> {
    if !req
        .host
        .as_deref()
        .is_some_and(|h| is_allowed_loopback_host(h, bound_port))
    {
        return Err((403, "E_FORBIDDEN", "Missing or non-loopback Host header"));
    }
    if let Some(ref origin) = req.origin {
        if !is_allowed_loopback_origin(origin, bound_port) {
            return Err((403, "E_FORBIDDEN", "Rejected cross-origin POST request"));
        }
    }
    let token_ok = req
        .csrf_token
        .as_deref()
        .is_some_and(|tok| constant_time_eq_str(tok, expected_token));
    if !token_ok {
        return Err((403, "E_FORBIDDEN", "Missing or invalid X-WebVR-Token header"));
    }
    let is_json = req
        .content_type
        .as_deref()
        .is_some_and(|ct| ct.trim().to_ascii_lowercase().starts_with("application/json"));
    if !is_json {
        return Err((415, "E_UNSUPPORTED_MEDIA_TYPE", "POST requires Content-Type: application/json"));
    }
    Ok(())
}

fn handle_connection(
    mut stream: TcpStream,
    bound_port: u16,
    expected_token: &str,
    stop: Arc<AtomicBool>,
    shared_snap: Arc<RwLock<UnifiedOrchSnapshot>>,
    cmd_tx: Sender<WorkerMsg>,
) {
    // On Windows, accepted sockets inherit nonblocking mode from the listener.
    // Force blocking mode so large responses (e.g. /api/preview.bmp) never hit WouldBlock.
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let req = match read_http_request(&mut stream) {
        Ok(r) => r,
        Err(ReadReqError::BadRequest(msg)) => {
            write_json_error(&mut stream, 400, "E_INPUT_INVALID", false, &msg);
            return;
        }
        Err(ReadReqError::PayloadTooLarge) => {
            write_json_error(
                &mut stream,
                413,
                "E_PAYLOAD_TOO_LARGE",
                false,
                "Request body exceeds 64 KiB limit",
            );
            return;
        }
        Err(ReadReqError::Io) => return,
    };

    if !req
        .host
        .as_deref()
        .is_some_and(|h| is_allowed_loopback_host(h, bound_port))
    {
        write_json_error(
            &mut stream,
            403,
            "E_FORBIDDEN",
            false,
            "Missing or non-loopback Host header",
        );
        return;
    }

    if req.method == "POST" {
        if let Err((status, code, msg)) = validate_post_security(&req, bound_port, expected_token) {
            write_json_error(&mut stream, status, code, false, msg);
            return;
        }
    }

    match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") | ("GET", "/index.html") => {
            let rendered = WEB_VR_HTML.replace("__WEBVR_CSRF_TOKEN__", expected_token);
            write_response(
                &mut stream,
                200,
                "text/html; charset=utf-8",
                rendered.as_bytes(),
                true,
            );
        }
        ("GET", "/api/state") => {
            let body = match shared_snap.read() {
                Ok(snap) => serde_json::to_vec(&snap.to_web_json()).unwrap_or_else(|_| b"{}".to_vec()),
                Err(_) => {
                    write_json_error(&mut stream, 500, "E_INTERNAL", false, "State lock poisoned");
                    return;
                }
            };
            write_response(&mut stream, 200, "application/json", &body, true);
        }
        ("GET", "/api/preview.bmp") => {
            let preview = shared_snap
                .read()
                .ok()
                .and_then(|s| s.dsim_preview.clone());
            match preview {
                Some(frame) => {
                    let bmp = encode_rgb8_bmp(&frame);
                    write_response(&mut stream, 200, "image/bmp", &bmp, true);
                }
                None => {
                    let resp = "HTTP/1.1 204 No Content\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
            }
        }
        ("GET", p) if p.starts_with("/api/camera/") && p.ends_with(".bmp") => {
            let cam = &p["/api/camera/".len()..p.len() - ".bmp".len()];
            if cam.is_empty()
                || cam.len() > 64
                || !cam
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
            {
                write_json_error(
                    &mut stream,
                    400,
                    "E_INPUT_INVALID",
                    false,
                    "Invalid camera name",
                );
                return;
            }
            let preview = shared_snap
                .read()
                .ok()
                .and_then(|s| {
                    s.dsim_cameras.get(cam).cloned().or_else(|| {
                        if cam == "overview" {
                            s.dsim_cameras
                                .get("studio_workstation")
                                .or(s.dsim_preview.as_ref())
                                .cloned()
                        } else {
                            None
                        }
                    })
                });
            match preview {
                Some(frame) => {
                    let bmp = encode_rgb8_bmp(&frame);
                    write_response(&mut stream, 200, "image/bmp", &bmp, true);
                }
                None => {
                    let resp = "HTTP/1.1 204 No Content\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.flush();
                }
            }
        }
        ("POST", "/api/pose") => {
            let partial = match serde_json::from_slice::<PartialPose>(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    write_json_error(
                        &mut stream,
                        400,
                        "E_INPUT_INVALID",
                        false,
                        &format!("Invalid pose JSON: {e}"),
                    );
                    return;
                }
            };
            let base = shared_snap
                .read()
                .map(|s| s.vr_pose.clone())
                .unwrap_or_default();
            let merged = partial.apply_to(base);
            dispatch_and_reply(
                &mut stream,
                &stop,
                &cmd_tx,
                &shared_snap,
                UnifiedOrchIntent::SimVrUpdatePose(merged),
                "vr_controller",
            );
        }
        ("POST", "/api/action") => {
            let payload = match serde_json::from_slice::<ActionRequest>(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    write_json_error(
                        &mut stream,
                        400,
                        "E_INPUT_INVALID",
                        false,
                        &format!("Invalid action JSON: {e}"),
                    );
                    return;
                }
            };
            let source = match payload.source.as_deref().unwrap_or("sim_ui").trim() {
                "vr_hud" => "vr_hud",
                "vr_controller" => "vr_controller",
                "sim_ui" => "sim_ui",
                other => {
                    write_json_error(
                        &mut stream,
                        400,
                        "E_INPUT_INVALID",
                        false,
                        &format!("Unknown action source: {other}"),
                    );
                    return;
                }
            };
            let intent = match payload.action.trim() {
                "start" => UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::StartEpisode),
                "home" => UnifiedOrchIntent::HomeRobot,
                "accept" => UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::KeepAndSave),
                "discard" => {
                    if source == "vr_controller" {
                        UnifiedOrchIntent::ControllerDiscard {
                            pressed_early: payload.pressed_early.unwrap_or(false),
                        }
                    } else {
                        UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::DiscardEpisode)
                    }
                }
                "next" => UnifiedOrchIntent::NextEpisode,
                "stop" => UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::StopEpisode),
                "record_toggle" => {
                    UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::RecordToggle)
                }
                "mark_step" => UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::MarkStep),
                "calibrate" => UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::CalibrateXr),
                "pinch" => UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::Pinch),
                "open_palm" => UnifiedOrchIntent::SimVrTriggerGesture(SimVrGesture::OpenPalm),
                "estop" => UnifiedOrchIntent::TriggerEstop,
                "rearm" => UnifiedOrchIntent::RearmAndReset,
                "tracking_ok" => UnifiedOrchIntent::SimVrSetTrackingState(TrackingState::Ok),
                "tracking_degraded" => {
                    UnifiedOrchIntent::SimVrSetTrackingState(TrackingState::Degraded)
                }
                "tracking_lost" => UnifiedOrchIntent::SimVrSetTrackingState(TrackingState::Lost),
                "run_demo_sequence" => UnifiedOrchIntent::RunSkillSequence {
                    name: "web-vr-demo-sequence".into(),
                    steps: default_demo_sequence(),
                    timeout_sim_s: 30.0,
                },
                "cancel_sequence" => UnifiedOrchIntent::CancelSkillSequence,
                other => {
                    write_json_error(
                        &mut stream,
                        400,
                        "E_INPUT_INVALID",
                        false,
                        &format!("Unknown action: {other}"),
                    );
                    return;
                }
            };
            dispatch_and_reply(&mut stream, &stop, &cmd_tx, &shared_snap, intent, source);
        }
        ("POST", "/api/sequence") => {
            let payload = match serde_json::from_slice::<SequenceRequest>(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    write_json_error(
                        &mut stream,
                        400,
                        "E_INPUT_INVALID",
                        false,
                        &format!("Invalid sequence JSON: {e}"),
                    );
                    return;
                }
            };
            let source = match payload.source.as_deref().unwrap_or("sim_ui").trim() {
                "vr_hud" => "vr_hud",
                "vr_controller" => "vr_controller",
                "sim_ui" => "sim_ui",
                other => {
                    write_json_error(
                        &mut stream,
                        400,
                        "E_INPUT_INVALID",
                        false,
                        &format!("Unknown action source: {other}"),
                    );
                    return;
                }
            };
            dispatch_and_reply(
                &mut stream,
                &stop,
                &cmd_tx,
                &shared_snap,
                UnifiedOrchIntent::RunSkillSequence {
                    name: payload.name.unwrap_or_else(|| "api-sequence".into()),
                    steps: payload.steps,
                    timeout_sim_s: payload.timeout_sim_s.unwrap_or(30.0),
                },
                source,
            );
        }
        ("POST", "/api/webxr_status") => {
            let payload = match serde_json::from_slice::<WebXrStatusRequest>(&req.body) {
                Ok(p) => p,
                Err(e) => {
                    write_json_error(
                        &mut stream,
                        400,
                        "E_INPUT_INVALID",
                        false,
                        &format!("Invalid webxr_status JSON: {e}"),
                    );
                    return;
                }
            };
            if let Some(ref u) = payload.url {
                if let Err(err) = super::validate_webxr_url(u) {
                    let (status, code, recoverable) = err.contract();
                    write_json_error(&mut stream, status, code, recoverable, &err.to_string());
                    return;
                }
            }
            dispatch_and_reply(
                &mut stream,
                &stop,
                &cmd_tx,
                &shared_snap,
                UnifiedOrchIntent::SetPico4WebXrEndpoint {
                    url: payload.url,
                    headset_connected: payload.headset_connected,
                    client_label: payload.client_label,
                    start_gate: payload.start_gate,
                    synced_home_seq: payload.synced_home_seq,
                    enforce_start_gate: payload.enforce_start_gate,
                },
                "vr_hud",
            );
        }
        _ => {
            write_json_error(&mut stream, 404, "E_NOT_FOUND", false, "Route not found");
        }
    }
}

#[derive(Deserialize)]
struct ActionRequest {
    source: Option<String>,
    action: String,
    pressed_early: Option<bool>,
}

#[derive(Deserialize)]
struct SequenceRequest {
    source: Option<String>,
    name: Option<String>,
    timeout_sim_s: Option<f64>,
    steps: Vec<UnifiedSequenceStep>,
}

#[derive(Deserialize)]
struct WebXrStatusRequest {
    url: Option<String>,
    headset_connected: bool,
    client_label: Option<String>,
    #[serde(default)]
    start_gate: Option<StartGateStatus>,
    #[serde(default)]
    synced_home_seq: Option<u64>,
    #[serde(default)]
    enforce_start_gate: Option<bool>,
}

#[derive(Deserialize)]
struct PartialPose {
    head_yaw_deg: Option<f32>,
    head_pitch_deg: Option<f32>,
    left_xyz: Option<[f32; 3]>,
    left_gripper: Option<f32>,
    left_grip_held: Option<bool>,
    right_xyz: Option<[f32; 3]>,
    right_gripper: Option<f32>,
    right_grip_held: Option<bool>,
}

impl PartialPose {
    fn apply_to(self, mut base: SimVrPose) -> SimVrPose {
        if let Some(v) = self.head_yaw_deg {
            base.head_yaw_deg = v;
        }
        if let Some(v) = self.head_pitch_deg {
            base.head_pitch_deg = v;
        }
        if let Some(v) = self.left_xyz {
            base.left_xyz = v;
        }
        if let Some(v) = self.left_gripper {
            base.left_gripper = v;
        }
        if let Some(v) = self.left_grip_held {
            base.left_grip_held = v;
        }
        if let Some(v) = self.right_xyz {
            base.right_xyz = v;
        }
        if let Some(v) = self.right_gripper {
            base.right_gripper = v;
        }
        if let Some(v) = self.right_grip_held {
            base.right_grip_held = v;
        }
        base
    }
}

fn dispatch_and_reply(
    stream: &mut TcpStream,
    stop: &Arc<AtomicBool>,
    cmd_tx: &Sender<WorkerMsg>,
    shared_snap: &Arc<RwLock<UnifiedOrchSnapshot>>,
    intent: UnifiedOrchIntent,
    source: &'static str,
) {
    let (reply_tx, reply_rx) = mpsc::channel();
    if cmd_tx
        .send(WorkerMsg::Intent {
            intent,
            source,
            reply: Some(reply_tx),
        })
        .is_err()
    {
        write_json_error(
            stream,
            503,
            "E_ORCH_UNREACHABLE",
            true,
            "Orchestration worker unavailable",
        );
        return;
    }

    let deadline = Instant::now() + WORKER_REPLY_TIMEOUT;
    loop {
        if stop.load(Ordering::Acquire) {
            write_json_error(
                stream,
                503,
                "E_ORCH_UNREACHABLE",
                true,
                "Web VR server stopping",
            );
            return;
        }
        match reply_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(Ok(snap)) => {
                let body = json!({
                    "ok": true,
                    "state": snap.to_web_json(),
                });
                let bytes = serde_json::to_vec(&body).unwrap_or_else(|_| b"{}".to_vec());
                write_response(stream, 200, "application/json", &bytes, true);
                return;
            }
            Ok(Err(err)) => {
                let (status, code, recoverable) = err.contract();
                let msg = err.to_string();
                if matches!(err, UnifiedOrchError::InvalidState(ref s) if s.contains("START_GATE_BLOCKED")) {
                    let gate = shared_snap.read().ok().map(|s| s.start_gate.clone());
                    let block_reason = gate
                        .as_ref()
                        .and_then(|g| g.block_reason.clone())
                        .or_else(|| {
                            msg.split("START_GATE_BLOCKED:")
                                .nth(1)
                                .map(|s| s.trim().to_string())
                        });
                    let body = json!({
                        "ok": false,
                        "error_code": code,
                        "recoverable": recoverable,
                        "error": msg,
                        "block_reason": block_reason,
                        "start_gate": gate,
                    });
                    let bytes = serde_json::to_vec(&body).unwrap_or_else(|_| b"{}".to_vec());
                    write_response(stream, status, "application/json", &bytes, true);
                } else {
                    write_json_error(stream, status, code, recoverable, &msg);
                }
                return;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if Instant::now() >= deadline {
                    write_json_error(
                        stream,
                        504,
                        "E_ORCH_TIMEOUT",
                        true,
                        "Timed out waiting for orchestration worker",
                    );
                    return;
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                write_json_error(
                    stream,
                    503,
                    "E_ORCH_UNREACHABLE",
                    true,
                    "Orchestration worker disconnected",
                );
                return;
            }
        }
    }
}

fn encode_rgb8_bmp(frame: &NexusPreview) -> Vec<u8> {
    let w = frame.width as usize;
    let h = frame.height as usize;
    let row_bytes = w * 3;
    let padded_row = (row_bytes + 3) & !3;
    let pixel_bytes = padded_row * h;
    let file_size = 54 + pixel_bytes;

    let mut out = Vec::with_capacity(file_size);
    // BITMAPFILEHEADER (14 bytes)
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    // BITMAPINFOHEADER (40 bytes)
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(frame.width as i32).to_le_bytes());
    out.extend_from_slice(&(frame.height as i32).to_le_bytes()); // positive => bottom-up
    out.extend_from_slice(&1u16.to_le_bytes()); // planes
    out.extend_from_slice(&24u16.to_le_bytes()); // bits per pixel
    out.extend_from_slice(&0u32.to_le_bytes()); // BI_RGB
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    let pad = padded_row - row_bytes;
    for y in (0..h).rev() {
        let start = y * row_bytes;
        for x in 0..w {
            let idx = start + x * 3;
            let r = frame.rgb.get(idx).copied().unwrap_or(0);
            let g = frame.rgb.get(idx + 1).copied().unwrap_or(0);
            let b = frame.rgb.get(idx + 2).copied().unwrap_or(0);
            out.push(b);
            out.push(g);
            out.push(r);
        }
        for _ in 0..pad {
            out.push(0);
        }
    }
    out
}

fn status_reason(status: u16) -> &'static str {
    match status {
        200 => "OK",
        204 => "No Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        423 => "Locked",
        499 => "Client Closed Request",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        504 => "Gateway Timeout",
        _ => "Error",
    }
}

fn write_json_error(
    stream: &mut TcpStream,
    status: u16,
    code: &str,
    recoverable: bool,
    message: &str,
) {
    let body = json!({
        "ok": false,
        "error_code": code,
        "recoverable": recoverable,
        "error": message,
    });
    let bytes = serde_json::to_vec(&body).unwrap_or_else(|_| b"{}".to_vec());
    write_response(stream, status, "application/json", &bytes, true);
}

fn write_response(
    stream: &mut TcpStream,
    status: u16,
    content_type: &str,
    body: &[u8],
    no_store: bool,
) {
    let cache = if no_store {
        "Cache-Control: no-store\r\n"
    } else {
        ""
    };
    let head = format!(
        "HTTP/1.1 {status} {}\r\nContent-Type: {content_type}\r\n{cache}Content-Length: {}\r\nConnection: close\r\n\r\n",
        status_reason(status),
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(body);
    let _ = stream.flush();
}
