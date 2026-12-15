//! Versioned JSON-lines transport for Studio's own local worker, never the Nexus GUI.
use super::*;
use std::{
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{atomic::AtomicBool, mpsc},
};

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkerRequest {
    pub protocol_version: u32,
    pub runtime_version: String,
    pub request_id: String,
    pub job_id: String,
    pub generation: u64,
    pub data_root: PathBuf,
    pub request: JobRequest,
    pub resources: ResourceStore,
    #[serde(default)]
    pub validation: Option<ValidationContext>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkerEvent {
    pub protocol_version: u32,
    pub request_id: String,
    pub job_id: String,
    pub generation: u64,
    #[serde(flatten)]
    pub payload: WorkerPayload,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "command", rename_all = "snake_case")]
pub enum WorkerCommand {
    Submit {
        request: WorkerRequest,
    },
    Control {
        protocol_version: u32,
        request_id: String,
        job_id: String,
        generation: u64,
        control: JobControl,
    },
    Shutdown {
        protocol_version: u32,
    },
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum WorkerPayload {
    Started {
        message: String,
    },
    Progress {
        progress: Option<f64>,
        message: String,
    },
    ControlRejected {
        message: String,
    },
    Frame {
        frame: FrameDescriptor,
    },
    Model {
        model: ModelRecord,
    },
    Dataset {
        dataset: DatasetRecord,
    },
    SceneLoaded {
        scene: ResourceRef,
    },
    ModelLoaded {
        model: ResourceRef,
    },
    SkillLoaded {
        skill: ResourceRef,
        model: Option<ResourceRef>,
    },
    SkillUnloaded {
        skill: ResourceRef,
    },
    Validated {
        receipt: ValidationReceipt,
    },
    Unloaded {
        scene: bool,
        model: Option<ResourceRef>,
    },
    Completed {
        success: Option<bool>,
        evidence: Value,
        message: String,
    },
    Failed {
        message: String,
        #[serde(default)]
        evidence: Value,
    },
    Cancelled {
        message: String,
        #[serde(default)]
        evidence: Value,
    },
}

/// Providers may implement native frame production independently of policy engines.
pub trait FrameProvider: Send {
    fn next_frame(&mut self) -> Result<Option<FrameDescriptor>, String>;
}
pub trait TrainingProvider: Send {
    fn execute(
        &mut self,
        request: WorkerRequest,
        emit: &mut dyn FnMut(WorkerEvent),
        cancelled: &AtomicBool,
    ) -> Result<(), String>;
}

/// A single explicitly requested native runtime survives page switches and finite jobs.
pub(super) struct Supervisor {
    child: Child,
    input: ChildStdin,
    lines: mpsc::Receiver<Result<String, std::io::Error>>,
    shutdown_grace_s: u64,
    closed: bool,
    data_root: PathBuf,
    started_at: std::time::SystemTime,
}
impl Supervisor {
    pub fn start(config: &RuntimeConfig) -> Result<Self, String> {
        let program = config
            .worker_program
            .as_ref()
            .ok_or("Worker program is not configured")?;
        std::fs::create_dir_all(config.data_root.join("logs")).map_err(|e| e.to_string())?;
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(config.data_root.join("logs/runtime.log"))
            .map_err(|e| e.to_string())?;
        let mut command = Command::new(program);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        let started_at = std::time::SystemTime::now();
        let mut child = command
            .args(&config.worker_args)
            .current_dir(&config.worker_root)
            .env("DOROBOT_ROBOTICS_DATA_ROOT", &config.data_root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::from(log))
            .spawn()
            .map_err(|e| e.to_string())?;
        let input = child.stdin.take().ok_or("Missing worker stdin")?;
        let output = child.stdout.take().ok_or("Missing worker stdout")?;
        let (tx, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in BufReader::new(output).lines() {
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Self {
            child,
            input,
            lines,
            shutdown_grace_s: config.shutdown_grace_s.clamp(1, 120),
            closed: false,
            data_root: config.data_root.clone(),
            started_at,
        })
    }
    pub fn shutdown_confirmed(&mut self) -> bool {
        // Parent exit alone does not acknowledge the resident controller stop.
        // The worker writes this status only after Owner.close() has returned.
        let path = self.data_root.join("worker-status.json");
        let written_at = std::fs::metadata(&path)
            .and_then(|metadata| metadata.modified())
            .ok();
        self.child.try_wait().is_ok_and(|status| status.is_some())
            && std::fs::read(path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
                .is_some_and(|status| {
                    owner_shutdown_status_matches(
                        &status,
                        self.child.id(),
                        &self.data_root,
                        written_at,
                        self.started_at,
                    )
                })
    }
    pub fn send(&mut self, command: &WorkerCommand) -> Result<(), String> {
        serde_json::to_writer(&mut self.input, command).map_err(|e| e.to_string())?;
        self.input
            .write_all(b"\n")
            .and_then(|()| self.input.flush())
            .map_err(|e| e.to_string())
    }
    fn drain_events(&mut self) -> Result<Vec<WorkerEvent>, String> {
        let mut updates = Vec::new();
        while let Ok(line) = self.lines.try_recv() {
            let line = line.map_err(|e| e.to_string())?;
            let update: WorkerEvent =
                serde_json::from_str(&line).map_err(|e| format!("Invalid worker JSON: {e}"))?;
            if update.protocol_version != PROTOCOL_VERSION {
                return Err("Unsupported worker protocol".into());
            }
            updates.push(update);
        }
        Ok(updates)
    }
    pub fn poll(&mut self) -> Result<(Vec<WorkerEvent>, Option<String>), String> {
        let mut updates = self.drain_events()?;
        let exit = self
            .child
            .try_wait()
            .map_err(|e| e.to_string())?
            .map(|status| {
                format!("Studio simulation runtime exited ({status}); scene and models unloaded")
            });
        if exit.is_some() {
            while let Ok(line) = self
                .lines
                .recv_timeout(std::time::Duration::from_millis(100))
            {
                let line = line.map_err(|e| e.to_string())?;
                let event: WorkerEvent = serde_json::from_str(&line).map_err(|e| e.to_string())?;
                if event.protocol_version != PROTOCOL_VERSION {
                    return Err("Unsupported exit worker protocol".into());
                }
                updates.push(event);
            }
            self.closed = true;
        }
        Ok((updates, exit))
    }
    pub fn close(&mut self) -> (Vec<WorkerEvent>, Option<String>) {
        if self.closed {
            return (Vec::new(), None);
        }
        let mut error = self
            .send(&WorkerCommand::Shutdown {
                protocol_version: PROTOCOL_VERSION,
            })
            .err();
        let deadline =
            std::time::Instant::now() + std::time::Duration::from_secs(self.shutdown_grace_s);
        let mut events = Vec::new();
        while std::time::Instant::now() < deadline {
            match self.drain_events() {
                Ok(updates) => events.extend(updates),
                Err(reason) => {
                    error = Some(reason);
                }
            }
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    // Reap stdout through EOF so a final checkpoint receipt cannot lose
                    // a race against the reader thread after process exit.
                    while let Ok(line) = self
                        .lines
                        .recv_timeout(std::time::Duration::from_millis(100))
                    {
                        match line.map_err(|e| e.to_string()).and_then(|line| {
                            serde_json::from_str::<WorkerEvent>(&line).map_err(|e| e.to_string())
                        }) {
                            Ok(update) if update.protocol_version == PROTOCOL_VERSION => {
                                events.push(update)
                            }
                            Ok(_) => error = Some("Unsupported shutdown worker protocol".into()),
                            Err(reason) => error = Some(reason),
                        }
                    }
                    if !status.success() {
                        error = Some(format!("Runtime shutdown exit: {status}"));
                    }
                    self.closed = true;
                    return (events, error);
                }
                Err(reason) => {
                    error = Some(reason.to_string());
                    break;
                }
                Ok(None) => {}
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        self.closed = true;
        (events, Some(error.unwrap_or_else(||format!("Runtime exceeded {}s shutdown grace; forced stop may have interrupted checkpoint saving", self.shutdown_grace_s))))
    }
}
impl Drop for Supervisor {
    fn drop(&mut self) {
        let _ = self.close();
    }
}

fn owner_shutdown_status_matches(
    status: &Value,
    pid: u32,
    data_root: &std::path::Path,
    written_at: Option<std::time::SystemTime>,
    started_at: std::time::SystemTime,
) -> bool {
    written_at.is_some_and(|time| time >= started_at)
        && status["phase"] == "stopped"
        && status["pid"].as_u64().is_some_and(|actual| {
            let valid_pid = |value: u64| value > 0 && value <= u64::from(u32::MAX);
            if !valid_pid(actual) { return false; }
            let direct = actual == u64::from(pid);
            match status.get("parent_pid") {
                // Existing direct-interpreter receipts remain compatible.
                None => direct,
                Some(parent) => parent.as_u64().is_some_and(|parent| {
                    valid_pid(parent) && parent != actual
                        && (direct || parent == u64::from(pid))
                }),
            }
        })
        && status["runtime_version"].as_str() == Some("studio-robotics-v1")
        && status["data_root"]
            .as_str()
            .is_some_and(|path| std::path::Path::new(path) == data_root)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delegated_owner_shutdown_requires_one_exact_valid_launch_parent() {
        let root = PathBuf::from("fixture/robotics");
        let started = std::time::UNIX_EPOCH + std::time::Duration::from_secs(100);
        let written = Some(started + std::time::Duration::from_secs(1));
        let status = serde_json::json!({"phase":"stopped","pid":124,"parent_pid":123,
            "runtime_version":"studio-robotics-v1","data_root":root});
        assert!(owner_shutdown_status_matches(&status,123,&root,written,started));
        for (field, value) in [
            ("parent_pid",Value::Null),("parent_pid",serde_json::json!(0)),
            ("parent_pid",serde_json::json!(124)),("parent_pid",serde_json::json!(999)),
            ("parent_pid",serde_json::json!(4294967296_u64)),
            ("pid",Value::Null),("pid",serde_json::json!(0)),
            ("pid",serde_json::json!(123)),("pid",serde_json::json!(4294967296_u64)),
            ("phase",serde_json::json!("resident")),("runtime_version",serde_json::json!("other")),
            ("data_root",serde_json::json!("other-root")),
        ] {
            let mut invalid=status.clone();invalid[field]=value;
            assert!(!owner_shutdown_status_matches(&invalid,123,&root,written,started),"Invalid {field}: {invalid}");
        }
        assert!(!owner_shutdown_status_matches(&status,123,&root,Some(started-std::time::Duration::from_secs(1)),started));
        assert!(!owner_shutdown_status_matches(&status,123,&root,None,started));
        assert!(!owner_shutdown_status_matches(&Value::Null,123,&root,written,started));
    }

    #[test]
    fn owner_shutdown_requires_matching_stopped_status() {
        let root = PathBuf::from("fixture/robotics");
        let started = std::time::UNIX_EPOCH + std::time::Duration::from_secs(100);
        let written = Some(started + std::time::Duration::from_secs(1));
        let status = serde_json::json!({"phase":"stopped","pid":123,"runtime_version":"studio-robotics-v1","data_root":root});
        assert!(owner_shutdown_status_matches(
            &status, 123, &root, written, started
        ));
        assert!(!owner_shutdown_status_matches(
            &status, 456, &root, written, started
        ));
        assert!(!owner_shutdown_status_matches(
            &status,
            123,
            std::path::Path::new("other"),
            written,
            started
        ));
        assert!(!owner_shutdown_status_matches(
            &status,
            123,
            &root,
            Some(started - std::time::Duration::from_secs(1)),
            started
        ));
        assert!(!owner_shutdown_status_matches(
            &status, 123, &root, None, started
        ));
        let mut resident = status;
        resident["phase"] = Value::String("resident".into());
        assert!(!owner_shutdown_status_matches(
            &resident, 123, &root, written, started
        ));
        assert!(!owner_shutdown_status_matches(
            &Value::Null,
            123,
            &root,
            written,
            started
        ));
    }
}
