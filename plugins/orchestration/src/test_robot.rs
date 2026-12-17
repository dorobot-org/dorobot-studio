//! A robot-exec/1 gateway and a Zenoh robot, for tests that drive the real control worker.

use dorobot_studio_core::arp_backend::GET_CAPABILITIES;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    io::ErrorKind,
    net::{SocketAddr, TcpListener, TcpStream},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use tungstenite::Message;
use zenoh::{handlers::RingChannel, Wait};

/// The calls a fake received, oldest first: (op or verb, params).
pub type Calls = Arc<Mutex<Vec<(String, Value)>>>;

/// The ids of the stops a fake received and when they came, oldest first.
pub type StopIds = Arc<Mutex<Vec<(Instant, String)>>>;

fn record_stop(stops: &StopIds, id: &Value) {
    let id = id.as_str().unwrap().to_owned();
    stops.lock().unwrap().push((Instant::now(), id));
}

/// How long an answer to this op with these params takes, and the code it is refused with, with
/// the reason after it if it has one (`CODE: reason`).
pub type Answer = fn(&str, &Value) -> (Duration, Option<&'static str>);

/// Answers robot-exec/1 calls on `addr` until dropped: sessions, claims, heartbeats, releases.
pub struct FakeGateway {
    stop: Arc<AtomicBool>,
    answer: Arc<Mutex<Answer>>,
    /// Every call, in order.
    pub calls: Calls,
    /// The `call_id` of every `stop`.
    pub stops: StopIds,
}

impl FakeGateway {
    pub fn start(addr: SocketAddr) -> Self {
        let listener = TcpListener::bind(addr).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let calls = Calls::default();
        let recorded = calls.clone();
        let stops = StopIds::default();
        let stop_ids = stops.clone();
        let answer = Arc::new(Mutex::new((|_, _| (Duration::ZERO, None)) as Answer));
        let answers = answer.clone();
        thread::spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        let stopped = stopped.clone();
                        let recorded = recorded.clone();
                        let answers = answers.clone();
                        let ids = stop_ids.clone();
                        thread::spawn(move || serve(stream, &stopped, &recorded, &ids, &answers));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(5)),
                }
            }
        });
        Self {
            stop,
            answer,
            calls,
            stops,
        }
    }

    /// Answer late or with a refusal from now on. Every call is accepted at once by default.
    pub fn answer_with(&self, answer: Answer) {
        *self.answer.lock().unwrap() = answer;
    }

    /// The params of every `op` call so far.
    pub fn params(&self, op: &str) -> Vec<Value> {
        params(&self.calls, op)
    }
}

fn params(calls: &Calls, which: &str) -> Vec<Value> {
    calls
        .lock()
        .unwrap()
        .iter()
        .filter(|(name, _)| name == which)
        .map(|(_, params)| params.clone())
        .collect()
}

impl Drop for FakeGateway {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
    }
}

fn serve(
    stream: TcpStream,
    stop: &AtomicBool,
    calls: &Calls,
    stops: &StopIds,
    answer: &Mutex<Answer>,
) {
    stream.set_nonblocking(false).unwrap();
    let Ok(mut socket) = tungstenite::accept(stream) else {
        return;
    };
    socket
        .get_ref()
        .set_read_timeout(Some(Duration::from_millis(20)))
        .unwrap();
    let mut sessions = 0;
    while !stop.load(Ordering::Acquire) {
        let request = match socket.read() {
            Ok(Message::Text(request)) => request,
            Ok(Message::Close(_)) => return,
            Ok(_) => continue,
            Err(tungstenite::Error::Io(error))
                if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) =>
            {
                continue
            }
            Err(_) => return,
        };
        let request: Value = serde_json::from_str(&request).unwrap();
        let operation = &request["operation"];
        calls.lock().unwrap().push((
            operation["op"].as_str().unwrap().into(),
            operation["params"].clone(),
        ));
        let op = operation["op"].as_str().unwrap();
        if op == "stop" {
            record_stop(stops, &request["call_id"]);
        }
        let answer = *answer.lock().unwrap();
        let (delay, refusal) = answer(op, &operation["params"]);
        thread::sleep(delay);
        let value = match op {
            "open_session" => {
                sessions += 1;
                json!({"session_id":format!("lease-{sessions}"),"claimed":false,
                       "heartbeat_interval_ns":"200000000"})
            }
            "claim" => json!({"session_id":operation["params"]["session_id"],"claimed":true,
                              "heartbeat_interval_ns":"200000000"}),
            "heartbeat" => json!({"released":false,"session":{"claimed":true}}),
            "stop" | "rearm" => json!({"control_epoch":"7"}),
            _ => json!({"released":true}),
        };
        let outcome = match refusal {
            Some(refusal) => {
                let (code, message) = refusal.split_once(": ").unwrap_or((refusal, ""));
                json!({"status":"error","error":{"code":code,"message":message}})
            }
            None => json!({"status":"ok","value":value}),
        };
        let reply = json!({
            "schema":"robot-exec/1","call_id":request["call_id"],"outcome":outcome
        });
        if socket.send(Message::Text(reply.to_string())).is_err() {
            return;
        }
    }
}

/// Answers the robot's Zenoh vendor verbs until dropped: `advert` for its capabilities,
/// heartbeat deadlines, `{}` otherwise.
pub struct FakeRobot {
    stop: Arc<AtomicBool>,
    worker: Option<thread::JoinHandle<()>>,
    /// Every request but the capability reads, in order: (verb, params).
    pub requests: Calls,
    /// The `request_id` of every `robot.estop`.
    pub stops: StopIds,
}

impl FakeRobot {
    pub fn start(zenoh: &zenoh::Session, robot_id: &str, advert: Value) -> Self {
        Self::start_with(zenoh, robot_id, advert, HashMap::new())
    }

    /// Like `start`, answering the verbs in `replies` with their data, or refusing one whose
    /// data is `{"refused": code, "msg": reason}`.
    pub fn start_with(
        zenoh: &zenoh::Session,
        robot_id: &str,
        advert: Value,
        replies: HashMap<&'static str, Value>,
    ) -> Self {
        let requests = zenoh
            .declare_subscriber(format!("robot/{robot_id}/cmd/request"))
            .with(RingChannel::new(64))
            .wait()
            .unwrap();
        let zenoh = zenoh.clone();
        let responses = format!("robot/{robot_id}/cmd/response");
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = stop.clone();
        let requests_seen = Calls::default();
        let recorded = requests_seen.clone();
        let stops = StopIds::default();
        let stop_ids = stops.clone();
        let worker = thread::spawn(move || {
            while !stopped.load(Ordering::Acquire) {
                let deadline = Instant::now() + Duration::from_millis(20);
                let Ok(Some(sample)) = requests.recv_deadline(deadline) else {
                    continue;
                };
                let request: Value = serde_json::from_slice(&sample.payload().to_bytes()).unwrap();
                let verb = request["verb"].as_str().unwrap();
                if verb != GET_CAPABILITIES {
                    recorded
                        .lock()
                        .unwrap()
                        .push((verb.into(), request["params"].clone()));
                }
                if verb == "robot.estop" {
                    record_stop(&stop_ids, &request["request_id"]);
                }
                let data = match verb {
                    GET_CAPABILITIES => advert.clone(),
                    verb => replies.get(verb).cloned().unwrap_or_else(|| match verb {
                        "robot.heartbeat" => json!({"deadline_ms":500}),
                        _ => json!({}),
                    }),
                };
                let response = match data.get("refused") {
                    Some(code) => json!({"request_id":request["request_id"],"ok":false,
                                         "code":code,"msg":data["msg"]}),
                    None => json!({"request_id":request["request_id"],"ok":true,"data":data}),
                };
                zenoh.put(&responses, response.to_string()).wait().unwrap();
            }
        });
        Self {
            stop,
            worker: Some(worker),
            requests: requests_seen,
            stops,
        }
    }

    /// The params of every `verb` request so far.
    pub fn params(&self, verb: &str) -> Vec<Value> {
        params(&self.requests, verb)
    }
}

impl Drop for FakeRobot {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}
