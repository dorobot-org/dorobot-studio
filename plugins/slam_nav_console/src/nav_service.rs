//! Local Nav service transport. Request workers keep I/O off Makepad's UI thread.

use serde::de::DeserializeOwned;
use serde_json::Value;
use std::{
    collections::{HashMap, VecDeque},
    fs::File,
    io::{self, Cursor, Read},
    path::Path,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc, Condvar, Mutex,
    },
    time::Duration,
};
use url::{Host, Url};

const JSON_LIMIT: usize = 8 * 1024 * 1024;
pub(crate) const DEFAULT_ORIGIN: &str = "http://127.0.0.1:8000";
static NEXT_ATTACHMENT: AtomicU64 = AtomicU64::new(1);

pub(crate) fn configured_origin() -> Option<String> {
    std::env::var("DOROBOT_NAV_URL")
        .or_else(|_| std::env::var("DOROBOT_AUTONAV_URL"))
        .ok()
}

#[derive(Clone)]
pub(crate) struct Api {
    id: u64,
    origin: String,
    agent: ureq::Agent,
    control: Arc<ControlGate>,
    control_epoch: u64,
    active: Arc<AtomicBool>,
}

impl Api {
    pub(crate) fn new(address: &str) -> Result<Self, String> {
        let mut url =
            Url::parse(address.trim()).map_err(|_| "Enter a local Nav HTTP address.")?;
        let loopback = match url.host() {
            Some(Host::Ipv4(ip)) => ip.is_loopback(),
            Some(Host::Ipv6(ip)) => ip.is_loopback(),
            Some(Host::Domain(name)) => name == "localhost",
            None => false,
        };
        if !loopback
            || url.scheme() != "http"
            || !url.username().is_empty()
            || url.password().is_some()
            || url.path() != "/"
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err("Use a local Nav origin such as http://127.0.0.1:8000.".into());
        }
        if url.host_str() == Some("localhost") {
            url.set_host(Some("127.0.0.1"))
                .map_err(|_| "Invalid localhost address")?;
        }
        let agent = ureq::AgentBuilder::new()
            .try_proxy_from_env(false)
            .redirects(0)
            .timeout_connect(Duration::from_secs(2))
            .timeout(Duration::from_secs(15))
            .build();
        Ok(Self {
            id: NEXT_ATTACHMENT.fetch_add(1, Ordering::Relaxed),
            origin: url.origin().ascii_serialization(),
            agent,
            control: Arc::default(),
            control_epoch: 0,
            active: Arc::new(AtomicBool::new(true)),
        })
    }

    pub(crate) fn id(&self) -> u64 {
        self.id
    }

    pub(crate) fn origin(&self) -> &str {
        &self.origin
    }

    pub(crate) fn latch_stop(&self) -> bool {
        let mut state = self.control.state.lock().unwrap();
        if state.stopped && state.in_flight == 0 {
            state.uncertain = false;
        }
        state.stopped = true;
        state.epoch += 1;
        state.in_flight > 0
    }

    pub(crate) fn for_actions(&self) -> Self {
        let mut api = self.clone();
        api.control_epoch = self.control.state.lock().unwrap().epoch;
        api
    }

    pub(crate) fn stopped(&self) -> bool {
        !self.active.load(Ordering::Acquire) || self.control.state.lock().unwrap().stopped
    }

    pub(crate) fn enable_controls(&self) {
        self.control.state.lock().unwrap().stopped = false;
    }

    pub(crate) fn stop(&self, wait_for_prior_commands: bool) -> Result<Value, String> {
        let first = self.post("/api/estop", &[], None);
        if !wait_for_prior_commands {
            return self.confirm_stop(first, false);
        }
        // Stop immediately, then again after every earlier start request has settled.
        // Its HTTP response may otherwise arrive after the first stop has run.
        let (state, timeout) = self
            .control
            .finished
            .wait_timeout_while(
                self.control.state.lock().unwrap(),
                Duration::from_secs(16),
                |state| state.in_flight > 0,
            )
            .unwrap();
        drop(state);
        let final_stop = self.post("/api/estop", &[], None);
        self.confirm_stop(final_stop, timeout.timed_out())
    }

    fn confirm_stop(
        &self,
        result: Result<Value, String>,
        waiting_timed_out: bool,
    ) -> Result<Value, String> {
        if waiting_timed_out || self.control.state.lock().unwrap().uncertain {
            return Err("Nav could not confirm completion of the earlier control request. Send E-STOP again before enabling controls.".into());
        }
        result
    }

    fn deactivate(&self) {
        let _state = self.control.state.lock().unwrap();
        self.active.store(false, Ordering::Release);
    }

    pub(crate) fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, String> {
        self.get_with(path, &[])
    }

    pub(crate) fn get_with<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, String> {
        self.json("GET", path, query, None)
    }

    pub(crate) fn post<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<T, String> {
        self.json("POST", path, query, body)
    }

    pub(crate) fn post_bytes(
        &self,
        path: &str,
        query: &[(&str, &str)],
        body: &[u8],
    ) -> Result<Value, String> {
        let request = self
            .build_request("POST", path, query)?
            .set("Content-Type", "application/octet-stream");
        let response = check_response("POST", path, request.send_bytes(body))?;
        serde_json::from_slice(&read_body(response, JSON_LIMIT)?)
            .map_err(|error| format!("Invalid Nav write response: {error}"))
    }

    pub(crate) fn put<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<T, String> {
        self.json("PUT", path, query, body)
    }

    pub(crate) fn put_file(
        &self,
        path: &str,
        query: &[(&str, &str)],
        file_path: &Path,
    ) -> Result<Value, String> {
        self.upload_file("PUT", path, query, file_path)
    }

    pub(crate) fn post_file(
        &self,
        path: &str,
        query: &[(&str, &str)],
        file_path: &Path,
    ) -> Result<Value, String> {
        self.upload_file("POST", path, query, file_path)
    }

    fn upload_file(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        file_path: &Path,
    ) -> Result<Value, String> {
        let file = File::open(file_path).map_err(|error| format!("Open upload file: {error}"))?;
        let meta = file
            .metadata()
            .map_err(|error| format!("Read upload file metadata: {error}"))?;
        if !meta.is_file() {
            return Err("Choose a regular file to upload.".into());
        }
        let request = self
            .build_request(method, path, query)?
            .timeout(Duration::from_secs(900))
            .set("Content-Type", "application/octet-stream")
            .set("Content-Length", &meta.len().to_string());
        let response = check_response(method, path, request.send(file))?;
        serde_json::from_slice(&read_body(response, JSON_LIMIT)?)
            .map_err(|error| format!("Invalid Nav upload response: {error}"))
    }

    pub(crate) fn post_files(
        &self,
        path: &str,
        fields: &[(&str, &str)],
        files: &[(&str, &Path)],
    ) -> Result<Value, String> {
        let nonce = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let boundary = format!("StudioNav{nonce:x}");
        let mut body = Multipart::default();
        for (name, value) in fields {
            validate_part_name(name)?;
            if value.len() > 64 * 1024 {
                return Err("Nav upload field is too long.".into());
            }
            body.string(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{value}\r\n"));
        }
        for (name, path) in files {
            validate_part_name(name)?;
            let filename = path
                .file_name()
                .and_then(|name| name.to_str())
                .filter(|name| {
                    !name
                        .chars()
                        .any(|ch| ch.is_control() || matches!(ch, '"' | '\\'))
                })
                .ok_or("Choose an upload file with a valid name.")?;
            let file = File::open(path).map_err(|error| format!("Open {filename}: {error}"))?;
            let meta = file
                .metadata()
                .map_err(|error| format!("Read {filename}: {error}"))?;
            if !meta.is_file() || meta.len() > 256 * 1024 * 1024 {
                return Err(format!(
                    "{filename} must be a regular file of at most 256 MiB."
                ));
            }
            body.string(format!("--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"; filename=\"{filename}\"\r\nContent-Type: application/octet-stream\r\n\r\n"));
            body.size += meta.len();
            body.parts.push_back(Box::new(file.take(meta.len())));
            body.string("\r\n".into());
        }
        body.string(format!("--{boundary}--\r\n"));
        let request = self
            .build_request("POST", path, &[])?
            .timeout(Duration::from_secs(900))
            .set(
                "Content-Type",
                &format!("multipart/form-data; boundary={boundary}"),
            )
            .set("Content-Length", &body.size.to_string());
        let response = check_response("POST", path, request.send(body))?;
        serde_json::from_slice(&read_body(response, JSON_LIMIT)?)
            .map_err(|error| format!("Invalid Nav import response: {error}"))
    }

    pub(crate) fn delete<T: DeserializeOwned>(
        &self,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<T, String> {
        self.json("DELETE", path, query, None)
    }

    pub(crate) fn bytes(&self, path: &str, limit: usize) -> Result<Vec<u8>, String> {
        self.bytes_with_headers(path, limit, &[])
            .map(|(data, _)| data)
    }

    pub(crate) fn bytes_with_headers(
        &self,
        path: &str,
        limit: usize,
        headers: &[&str],
    ) -> Result<(Vec<u8>, Vec<Option<String>>), String> {
        let response = self.request("GET", path, &[], None)?;
        let values = headers
            .iter()
            .map(|name| response.header(name).map(str::to_owned))
            .collect();
        Ok((read_body(response, limit)?, values))
    }

    fn json<T: DeserializeOwned>(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<T, String> {
        let bytes = read_body(self.request(method, path, query, body)?, JSON_LIMIT)?;
        serde_json::from_slice(&bytes)
            .map_err(|error| format!("Invalid Nav response from {path}: {error}"))
    }

    fn request(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<ureq::Response, String> {
        let request = self.build_request(method, path, query)?;
        let _control = if method == "POST" && starts_control(path) {
            Some(self.control.begin(self.control_epoch, &self.active)?)
        } else {
            None
        };
        let result = if let Some(body) = body {
            request
                .set("Content-Type", "application/json")
                .send_string(&body.to_string())
        } else {
            request.call()
        };
        if let (Some(control), Err(ureq::Error::Transport(_))) = (&_control, &result) {
            control.0.state.lock().unwrap().uncertain = true;
        }
        check_response(method, path, result)
    }

    fn build_request(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
    ) -> Result<ureq::Request, String> {
        let url = Url::parse(&format!("{}{path}", self.origin))
            .map_err(|_| "Invalid Nav API path")?;
        if url.origin().ascii_serialization() != self.origin
            || !url.path().starts_with("/api/")
            || url.query().is_some()
            || url.fragment().is_some()
            || !path.starts_with("/api/")
        {
            return Err("Invalid Nav API path".into());
        }
        let mut request = self.agent.request(method, url.as_str());
        for (key, value) in query {
            request = request.query(key, value);
        }
        Ok(request)
    }
}

#[derive(Default)]
struct ControlState {
    stopped: bool,
    epoch: u64,
    in_flight: usize,
    uncertain: bool,
}

#[derive(Default)]
struct ControlGate {
    state: Mutex<ControlState>,
    finished: Condvar,
}

impl ControlGate {
    fn begin(&self, epoch: u64, active: &AtomicBool) -> Result<ControlRequest<'_>, String> {
        let mut state = self.state.lock().unwrap();
        if !active.load(Ordering::Acquire) {
            return Err("This Nav source was disconnected.".into());
        }
        if state.stopped {
            return Err(
                "Nav controls are stopped. Enable controls in the Nav toolbar to continue."
                    .into(),
            );
        }
        if state.epoch != epoch {
            return Err("Nav discarded a control request queued before E-STOP.".into());
        }
        state.in_flight += 1;
        Ok(ControlRequest(self))
    }
}

struct ControlRequest<'a>(&'a ControlGate);

impl Drop for ControlRequest<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state.lock().unwrap();
        state.in_flight -= 1;
        self.0.finished.notify_all();
    }
}

fn starts_control(path: &str) -> bool {
    (path.starts_with("/api/stacks/") && path.ends_with("/start"))
        || matches!(
            path,
            "/api/navigation/start"
                | "/api/navigation/sim/start"
                | "/api/navigation/sim/restart"
                | "/api/navigation/initial_pose"
                | "/api/navigation/goal"
                | "/api/navigation/mission"
                | "/api/navigation/max/prepare"
                | "/api/navigation/max/execute"
                | "/api/navigation/max/watch"
                | "/api/navigation/speed"
                | "/api/playback/start"
                | "/api/playback/pause"
                | "/api/batch/start"
                | "/api/nav-batch/start"
                | "/api/teleop/unlock"
        )
}

fn validate_part_name(name: &str) -> Result<(), String> {
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Err("Invalid Nav upload field name.".into());
    }
    Ok(())
}

#[derive(Default)]
struct Multipart {
    parts: VecDeque<Box<dyn Read>>,
    size: u64,
}

impl Multipart {
    fn string(&mut self, text: String) {
        self.size += text.len() as u64;
        self.parts
            .push_back(Box::new(Cursor::new(text.into_bytes())));
    }
}

impl Read for Multipart {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        if buffer.is_empty() {
            return Ok(0);
        }
        while let Some(part) = self.parts.front_mut() {
            let read = part.read(buffer)?;
            if read != 0 {
                return Ok(read);
            }
            self.parts.pop_front();
        }
        Ok(0)
    }
}

fn check_response(
    method: &str,
    path: &str,
    result: Result<ureq::Response, ureq::Error>,
) -> Result<ureq::Response, String> {
    match result {
        Ok(response) if (200..300).contains(&response.status()) => Ok(response),
        Ok(response) | Err(ureq::Error::Status(_, response)) => {
            let status = response.status();
            let message = read_body(response, 16 * 1024)
                .ok()
                .and_then(|body| serde_json::from_slice::<Value>(&body).ok())
                .and_then(|value| {
                    let detail = value.get("detail")?;
                    let code = detail.get("code").unwrap_or(detail).as_str()?;
                    let reason = detail.pointer("/params/reason").and_then(Value::as_str);
                    Some(if let Some(reason) = reason {
                        format!("{code}: {reason}")
                    } else {
                        code.replace('_', " ")
                    })
                });
            let base = format!("Nav {method} {path} failed ({status})");
            Err(message.map_or_else(|| base.clone(), |message| format!("{base}: {message}")))
        }
        Err(ureq::Error::Transport(error)) => Err(format!("Nav connection: {error}")),
    }
}

fn read_body(response: ureq::Response, limit: usize) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    response
        .into_reader()
        .take(limit.saturating_add(1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|error| format!("Reading Nav response: {error}"))?;
    if bytes.len() > limit {
        return Err("Nav response is larger than Studio can load.".into());
    }
    Ok(bytes)
}

pub(crate) fn segment(value: &str) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::new();
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') {
            encoded.push(char::from(byte));
        } else {
            write!(encoded, "%{byte:02X}").expect("writing to String");
        }
    }
    encoded
}

pub(crate) struct Task<T> {
    pending: Option<Receiver<Result<T, String>>>,
}

#[derive(Default)]
pub(crate) struct Connection {
    pub api: Option<Api>,
    probe: Task<Api>,
    error: Option<String>,
    controls: HashMap<String, Arc<ControlGate>>,
}

impl Connection {
    pub fn attach(&mut self, address: &str) {
        if self.probe.busy() {
            return;
        }
        self.error = None;
        match Api::new(address) {
            Ok(mut api) => {
                api.control = self
                    .controls
                    .entry(api.origin().to_owned())
                    .or_default()
                    .clone();
                self.probe.spawn(move || {
                    let status: Value = api.get("/api/status")?;
                    if status["type"] != "status" || !status["stacks"].is_array() {
                        return Err("The address did not return an Nav status response.".into());
                    }
                    Ok(api)
                });
            }
            Err(error) => self.error = Some(error),
        }
    }

    pub fn poll(&mut self) -> bool {
        match self.probe.poll() {
            Some(Ok(api)) => {
                if let Some(previous) = self.api.replace(api) {
                    previous.deactivate();
                }
                true
            }
            Some(Err(error)) => {
                self.error = Some(error);
                false
            }
            None => false,
        }
    }

    pub fn detach(&mut self) {
        if let Some(api) = self.api.take() {
            api.deactivate();
        }
        self.probe = Task::default();
        self.error = None;
    }

    pub fn connecting(&self) -> bool {
        self.probe.busy()
    }

    pub fn status(&self) -> String {
        if let Some(error) = &self.error {
            error.clone()
        } else if self.connecting() {
            "Connecting to Nav…".into()
        } else if let Some(api) = &self.api {
            format!("Nav · {}", api.origin())
        } else {
            "Nav service detached. Studio is using its native sources.".into()
        }
    }
}

impl<T> Default for Task<T> {
    fn default() -> Self {
        Self { pending: None }
    }
}

impl<T: Send + 'static> Task<T> {
    pub(crate) fn spawn(
        &mut self,
        run: impl FnOnce() -> Result<T, String> + Send + 'static,
    ) -> bool {
        if self.busy() {
            return false;
        }
        let (send, receive) = mpsc::channel();
        let failure = send.clone();
        if let Err(error) = std::thread::Builder::new()
            .name("studio-nav".into())
            .spawn(move || {
                let _ = send.send(run());
            })
        {
            let _ = failure.send(Err(format!("Could not start Nav request: {error}")));
        }
        self.pending = Some(receive);
        true
    }

    pub(crate) fn busy(&self) -> bool {
        self.pending.is_some()
    }

    pub(crate) fn poll(&mut self) -> Option<Result<T, String>> {
        let result = match self.pending.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err("Nav request worker stopped.".into()),
        };
        self.pending = None;
        Some(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader, Write};
    use std::net::TcpListener;

    #[test]
    fn loopback_requests_encode_query_and_use_the_requested_method() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = String::new();
            let mut reader = BufReader::new(&mut stream);
            reader.read_line(&mut request).unwrap();
            assert_eq!(
                request.trim(),
                "POST /api/maps/a%20%23b?name=a+b%26c HTTP/1.1"
            );
            loop {
                request.clear();
                if reader.read_line(&mut request).unwrap() == 0 || request == "\r\n" {
                    break;
                }
            }
            stream.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 11\r\nConnection: close\r\n\r\n{\"ok\":true}").unwrap();
        });
        let api = Api::new(&format!("http://{address}")).unwrap();
        let path = format!("/api/maps/{}", segment("a #b"));
        let value: serde_json::Value = api.post(&path, &[("name", "a b&c")], None).unwrap();
        assert_eq!(value["ok"], true);
        server.join().unwrap();
    }

    #[test]
    fn only_accepts_plain_loopback_origins() {
        assert!(Api::new("http://localhost:8000/").is_ok());
        assert!(Api::new("http://[::1]:8000").is_ok());
        for address in [
            "http://192.168.1.8:8000",
            "http://localhost.example:8000",
            "http://localhost:8000/private",
            "http://localhost:8000/?token=abcd",
            "http://a@127.0.0.1:8000",
            "file:///tmp/console",
        ] {
            assert!(Api::new(address).is_err(), "{address}");
        }
    }

    #[test]
    fn reconnect_keeps_the_loopback_stop_latch_and_retires_old_controls() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            for _ in 0..2 {
                let (mut socket, _) = listener.accept().unwrap();
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut request = String::new();
                let mut reader = BufReader::new(&mut socket);
                reader.read_line(&mut request).unwrap();
                assert_eq!(request.trim(), "GET /api/status HTTP/1.1");
                loop {
                    request.clear();
                    if reader.read_line(&mut request).unwrap() == 0 || request == "\r\n" {
                        break;
                    }
                }
                let body = r#"{"type":"status","stacks":[]}"#;
                write!(
                    socket,
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .unwrap();
            }
        });
        let await_attach = |connection: &mut Connection| {
            let until = std::time::Instant::now() + Duration::from_secs(2);
            while !connection.poll() {
                assert!(std::time::Instant::now() < until, "{}", connection.status());
                std::thread::sleep(Duration::from_millis(5));
            }
            connection.api.as_ref().unwrap().clone()
        };
        let mut connection = Connection::default();
        connection.attach(&format!("http://{address}"));
        let original = await_attach(&mut connection);
        original.latch_stop();
        connection.detach();
        connection.attach(&format!("http://localhost:{}", address.port()));
        let current = await_attach(&mut connection);
        assert_ne!(original.id(), current.id());
        assert!(current.stopped());
        current.enable_controls();
        assert!(original.stopped());
        assert!(!current.stopped());
        server.join().unwrap();
    }

    #[test]
    fn emergency_stop_reissues_after_in_flight_control_and_invalidates_queued_control() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let api = Api::new(&format!("http://{}", listener.local_addr().unwrap())).unwrap();
        let queued = api.for_actions();
        let prior = api
            .control
            .begin(queued.control_epoch, &queued.active)
            .unwrap();
        assert!(api.latch_stop());
        assert!(api
            .control
            .begin(queued.control_epoch, &queued.active)
            .is_err());
        let (observed, first_stop) = mpsc::channel();
        let server = std::thread::spawn(move || {
            for index in 0..2 {
                let until = std::time::Instant::now() + Duration::from_secs(2);
                let mut socket = loop {
                    match listener.accept() {
                        Ok((socket, _)) => break socket,
                        Err(error)
                            if error.kind() == io::ErrorKind::WouldBlock
                                && std::time::Instant::now() < until =>
                        {
                            std::thread::sleep(Duration::from_millis(5));
                        }
                        Err(error) => panic!("Expected E-STOP request {index}: {error}"),
                    }
                };
                socket
                    .set_read_timeout(Some(Duration::from_secs(2)))
                    .unwrap();
                let mut reader = BufReader::new(&mut socket);
                let mut request = String::new();
                reader.read_line(&mut request).unwrap();
                assert_eq!(request.trim(), "POST /api/estop HTTP/1.1");
                loop {
                    request.clear();
                    if reader.read_line(&mut request).unwrap() == 0 || request == "\r\n" {
                        break;
                    }
                }
                socket
                    .write_all(
                        b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}",
                    )
                    .unwrap();
                if index == 0 {
                    observed.send(()).unwrap();
                }
            }
        });
        let stopping = api.clone();
        let stop = std::thread::spawn(move || stopping.stop(true));
        first_stop.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(!stop.is_finished());
        drop(prior);
        stop.join().unwrap().unwrap();
        server.join().unwrap();
        api.enable_controls();
        assert!(api
            .control
            .begin(queued.control_epoch, &queued.active)
            .is_err());
        assert!(api
            .control
            .begin(api.for_actions().control_epoch, &api.active)
            .is_ok());
    }
}
