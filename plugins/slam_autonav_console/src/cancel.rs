use dorobot_plugin_dviz::{load_cmd_token, status_is_stale, SessionSnapshot};
use serde_json::{json, Value};
use std::{
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use zenoh::Wait;

pub(crate) struct NavCancellation {
    endpoint: String,
    token_file: PathBuf,
    pending: Option<mpsc::Receiver<Result<(), String>>>,
}

impl NavCancellation {
    pub(crate) fn configured() -> Option<Self> {
        let endpoint = std::env::var("DOROBOT_NAV_API_ENDPOINT").ok()?;
        let endpoint = endpoint.trim();
        if !endpoint.starts_with("tcp/") || endpoint.parse::<zenoh::config::EndPoint>().is_err() {
            return None;
        }
        Some(Self {
            endpoint: endpoint.to_owned(),
            token_file: std::env::var_os("DOROBOT_NAV_API_TOKEN_FILE")?.into(),
            pending: None,
        })
    }

    pub(crate) fn can_cancel(&self, snapshot: &SessionSnapshot) -> bool {
        self.pending.is_none() && active_goal(snapshot).is_some()
    }

    pub(crate) fn request(&mut self, snapshot: &SessionSnapshot) -> Result<(), String> {
        if self.pending.is_some() {
            return Err("Cancel is already pending".into());
        }
        let (robot, goal) = active_goal(snapshot).ok_or("Waiting for a current, active goal")?;
        let (robot, goal) = (robot.to_owned(), goal.to_owned());
        let endpoint = self.endpoint.clone();
        let token_file = self.token_file.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("slam-nav-cancel".into())
            .spawn(move || {
                let result = load_cmd_token(&token_file)
                    .ok_or_else(|| "The navigation API token file is missing or invalid".into())
                    .and_then(|token| cancel(&endpoint, &robot, &goal, &token));
                let _ = tx.send(result);
            })
            .map_err(|error| format!("Could not start the cancel request: {error}"))?;
        self.pending = Some(rx);
        Ok(())
    }

    pub(crate) fn poll(&mut self) -> Option<Result<(), String>> {
        let result = match self.pending.as_ref()?.try_recv() {
            Ok(result) => result,
            Err(mpsc::TryRecvError::Empty) => return None,
            Err(mpsc::TryRecvError::Disconnected) => Err("The cancel request stopped".into()),
        };
        self.pending = None;
        Some(result)
    }
}

fn active_goal(snapshot: &SessionSnapshot) -> Option<(&str, &str)> {
    let [robot] = snapshot.robots.as_slice() else {
        return None;
    };
    let nav = snapshot.navigation_scene()?;
    if status_is_stale(nav.status_at.map(|stamp| stamp.elapsed())) {
        return None;
    }
    let status = nav.status.as_ref()?;
    let goal = status.goal_id.as_deref().filter(|id| !id.is_empty())?;
    (status.goal_state.as_deref() == Some("ACTIVE")).then_some((robot, goal))
}

fn cancel(endpoint: &str, robot: &str, goal: &str, token: &str) -> Result<(), String> {
    let endpoints = serde_json::to_string(&[endpoint]).map_err(|error| error.to_string())?;
    let mut config = zenoh::Config::default();
    for (key, value) in [
        ("mode", r#""client""#),
        ("connect/endpoints", endpoints.as_str()),
        ("connect/timeout_ms", "1000"),
        ("scouting/multicast/enabled", "false"),
        ("scouting/gossip/enabled", "false"),
    ] {
        config
            .insert_json5(key, value)
            .map_err(|error| format!("Navigation API config: {error}"))?;
    }
    let session = zenoh::open(config)
        .wait()
        .map_err(|_| "Could not connect to the navigation API")?;
    let key = format!("navapi/{robot}/v1/cmd");
    let request = request_id();
    let status = query(
        &session,
        &key,
        "status",
        &format!("{request}-s"),
        token,
        None,
    )?;
    check_goal(&status["status"], robot, goal)?;
    query(
        &session,
        &key,
        "cancel",
        &format!("{request}-c"),
        token,
        Some(goal),
    )?;
    Ok(())
}

fn request_id() -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let millis = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    format!("autonav-{millis}-{}", NEXT.fetch_add(1, Ordering::Relaxed))
}

fn query(
    session: &zenoh::Session,
    key: &str,
    cmd: &str,
    id: &str,
    token: &str,
    goal: Option<&str>,
) -> Result<Value, String> {
    let mut body = json!({"cmd": cmd, "token": token, "id": id});
    if let Some(goal) = goal {
        body["goal_id"] = json!(goal);
    }
    let replies = session
        .get(key)
        .payload(body.to_string())
        .timeout(Duration::from_secs(2))
        .wait()
        .map_err(|_| "Could not send the navigation API query")?;
    let reply = replies
        .recv()
        .map_err(|_| "No reply from the navigation API")?;
    let sample = reply
        .result()
        .map_err(|_| "The navigation API returned an error")?;
    let valid: Value = serde_json::from_slice(&sample.payload().to_bytes())
        .map_err(|_| "Invalid navigation API reply")?;
    if valid["v"].as_u64() != Some(1)
        || valid["id"].as_str() != Some(id)
        || valid["cmd"].as_str() != Some(cmd)
    {
        return Err("The navigation API reply did not match the request".into());
    }
    if valid["ok"].as_bool() != Some(true) || valid["result"].as_str() != Some("ok") {
        let message = match valid["result"].as_str() {
            Some("bad_token") => "The navigation API rejected the token",
            Some("not_active") => "The goal is no longer active",
            Some("disabled") => "Navigation API commands are disabled",
            _ => "The navigation API rejected the request",
        };
        return Err(message.into());
    }
    Ok(valid)
}

fn check_goal(status: &Value, robot: &str, goal: &str) -> Result<(), String> {
    if status["robot_id"].as_str() != Some(robot) {
        return Err("The navigation API reported a different robot".into());
    }
    let fresh = status["stale"]
        .as_array()
        .is_some_and(|stale| !stale.iter().any(|entry| entry.as_str() == Some("goal")));
    if !fresh
        || status["goal"]["id"].as_str() != Some(goal)
        || status["goal"]["state"].as_str() != Some("ACTIVE")
    {
        return Err("The navigation API could not confirm the active goal".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn cancellation_checks_the_authenticated_robot_and_the_current_goal() {
        let mut status = json!({
            "robot_id": "tracer", "stale": [],
            "goal": {"id": "g1", "state": "ACTIVE"}
        });
        assert!(check_goal(&status, "tracer", "g1").is_ok());
        assert!(check_goal(&status, "hunter", "g1").is_err());
        assert!(check_goal(&status, "tracer", "g2").is_err());
        status["stale"] = json!(["goal"]);
        assert!(check_goal(&status, "tracer", "g1").is_err());
        status["stale"] = json!([]);
        status["goal"]["state"] = json!("SUCCEEDED");
        assert!(check_goal(&status, "tracer", "g1").is_err());
    }

    #[test]
    fn cancellation_queries_status_before_sending_the_goal_id() {
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let endpoint = format!("tcp/127.0.0.1:{port}");
        let key = "navapi/tracer/v1/cmd";
        let mut config = zenoh::Config::default();
        config
            .insert_json5("listen/endpoints", &json!([endpoint]).to_string())
            .unwrap();
        config
            .insert_json5("scouting/multicast/enabled", "false")
            .unwrap();
        let gateway = zenoh::open(config).wait().unwrap();
        let (tx, rx) = mpsc::channel();
        let queryable = gateway
            .declare_queryable(key)
            .callback(move |query| {
                let body: Value =
                    serde_json::from_slice(&query.payload().unwrap().to_bytes()).unwrap();
                tx.send(body.clone()).unwrap();
                let response = json!({"v": 1, "id": body["id"], "cmd": body["cmd"], "ok": true,
                "result": "ok", "status": {"robot_id": "tracer", "stale": [],
                    "goal": {"id": "g1", "state": "ACTIVE"}}});
                query.reply(key, response.to_string()).wait().unwrap();
            })
            .wait()
            .unwrap();
        assert!(cancel(&endpoint, "tracer", "g2", "test-token").is_err());
        let wrong_goal = rx.try_recv().unwrap();
        assert_eq!(wrong_goal["cmd"], "status");
        assert!(rx.try_recv().is_err());

        cancel(&endpoint, "tracer", "g1", "test-token").unwrap();
        let status = rx.try_recv().unwrap();
        let action = rx.try_recv().unwrap();
        assert_eq!(status["cmd"], "status");
        assert_eq!(status["token"], "test-token");
        assert_eq!(action["cmd"], "cancel");
        assert_eq!(action["goal_id"], "g1");
        assert_ne!(status["id"], action["id"]);
        queryable.undeclare().wait().unwrap();
        gateway.close().wait().unwrap();
    }
}
