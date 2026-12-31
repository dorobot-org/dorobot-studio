//! Local mapping is opt-in. Only a child we launched gets a stop request.
use std::{
    io::{self, BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
        Arc,
    },
    thread,
};

const CONFIRMATION: &str = "DOROBOT_MAPPING_LIVE_CONFIRMED";

#[derive(Debug, PartialEq)]
pub(crate) enum Event {
    Ready {
        endpoint: String,
        robot: String,
        run_id: String,
    },
    Status(String),
    Saved(String),
    Failed(String),
}

struct Job {
    // The launcher finalizes its map on STOP or EOF, including if Studio exits.
    control: Option<io::PipeWriter>,
    events: Receiver<Event>,
    status_pending: Arc<AtomicBool>,
}

pub(crate) struct MappingRuntime {
    launcher: Option<PathBuf>,
    job: Option<Job>,
    demo: bool,
}

impl Default for MappingRuntime {
    fn default() -> Self {
        let launcher = std::env::var_os("DOROBOT_MAPPING_LAUNCHER")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.is_file());
        #[cfg(unix)]
        let launcher = launcher.filter(|p| {
            use std::os::unix::fs::PermissionsExt;
            p.metadata()
                .is_ok_and(|m| m.permissions().mode() & 0o111 != 0)
        });
        Self {
            launcher,
            job: None,
            demo: std::env::args_os().any(|arg| arg == "--demo"),
        }
    }
}

impl MappingRuntime {
    pub(crate) fn demo(&self) -> bool {
        self.demo
    }

    pub(crate) fn configured(&self) -> bool {
        self.launcher.is_some()
    }

    pub(crate) fn active(&self) -> bool {
        self.job.is_some()
    }

    pub(crate) fn stopping(&self) -> bool {
        self.job.as_ref().is_some_and(|job| job.control.is_none())
    }

    pub(crate) fn start(
        &mut self,
        algorithm: &str,
        source: &str,
        name: &str,
    ) -> Result<(), String> {
        if self.active() {
            return Err("Mapping is already active".into());
        }
        let launcher = self
            .launcher
            .as_ref()
            .ok_or("No local mapping launcher configured")?;
        if !matches!(algorithm, "fast_lio" | "super_lio") || !matches!(source, "live" | "replay") {
            return Err("Unsupported mapping algorithm or input".into());
        }
        if self.demo && source == "live" {
            return Err("Demo mode only accepts recorded input".into());
        }
        if name.len() > 48
            || !name
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'-'))
        {
            return Err("Use up to 48 letters (A-Z), numbers, _ or - for the map name".into());
        }
        let (input, control) = io::pipe().map_err(|e| e.to_string())?;
        let mut command = Command::new(launcher);
        command
            .args([algorithm, source, name])
            .env_remove(CONFIRMATION)
            .stdin(input)
            .stdout(Stdio::piped());
        if source == "live" {
            command.env(CONFIRMATION, "1");
        }
        // At most one status, one Ready and one completion can queue. Never
        // back-pressure the launcher when another Studio page is visible.
        let (tx, events) = mpsc::channel();
        let status_pending = Arc::new(AtomicBool::new(false));
        let pending = status_pending.clone();
        thread::Builder::new()
            .name("mapping-launcher".into())
            .spawn(move || {
                let result = supervise(command, &tx, &pending);
                let _ = tx.send(match result {
                    Ok(path) => Event::Saved(path),
                    Err(error) => Event::Failed(error),
                });
            })
            .map_err(|e| e.to_string())?;
        self.job = Some(Job {
            control: Some(control),
            events,
            status_pending,
        });
        Ok(())
    }

    pub(crate) fn stop(&mut self) {
        if let Some(mut control) = self.job.as_mut().and_then(|job| job.control.take()) {
            // At most one short message is ever written into this empty pipe.
            let _ = control.write_all(b"STOP\n");
        }
    }

    pub(crate) fn poll(&mut self) -> Option<Event> {
        let job = self.job.as_ref()?;
        let event = match job.events.try_recv() {
            Ok(event) => event,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Event::Failed("Mapping worker disconnected".into()),
        };
        match &event {
            Event::Saved(_) | Event::Failed(_) => self.job = None,
            Event::Status(_) => job.status_pending.store(false, Ordering::Relaxed),
            Event::Ready { .. } => (),
        }
        Some(event)
    }
}

fn supervise(
    mut command: Command,
    tx: &mpsc::Sender<Event>,
    pending: &AtomicBool,
) -> Result<String, String> {
    let mut child = command
        .spawn()
        .map_err(|e| format!("Cannot launch mapper: {e}"))?;
    drop(command);
    let mut reader = BufReader::new(child.stdout.take().expect("piped launcher stdout"));
    let mut saved = None;
    let mut failure = None;
    let mut ready = false;
    // Diagnostic output belongs on stderr. Bound both the input and the UI queue.
    let mut line = Vec::new();
    loop {
        line.clear();
        match reader.by_ref().take(4097).read_until(b'\n', &mut line) {
            Ok(0) => break,
            Ok(_) if line.len() > 4096 || !line.ends_with(b"\n") => {
                if !line.ends_with(b"\n") && reader.skip_until(b'\n').is_err() {
                    break;
                }
                continue;
            }
            Ok(_) => {}
            Err(error) => {
                failure = Some(error.to_string());
                break;
            }
        }
        let Ok(text) = std::str::from_utf8(&line) else {
            continue;
        };
        let Some((tag, value)) = text.trim_end_matches(['\r', '\n']).split_once('\t') else {
            continue;
        };
        match tag {
            "READY" if !ready => {
                let mut fields = value.split('\t');
                if let (Some(endpoint), Some(robot), Some(run_id), None) =
                    (fields.next(), fields.next(), fields.next(), fields.next())
                {
                    ready = true;
                    let _ = tx.send(Event::Ready {
                        endpoint: endpoint.into(),
                        robot: robot.into(),
                        run_id: run_id.into(),
                    });
                }
            }
            "STATUS" if !pending.swap(true, Ordering::Relaxed) => {
                let _ = tx.send(Event::Status(value.into()));
            }
            "SAVED" => saved = Some(value.to_owned()),
            "ERROR" => failure = Some(value.to_owned()),
            _ => {}
        }
    }
    let status = child.wait().map_err(|e| e.to_string())?;
    if let Some(message) = failure {
        return Err(message);
    }
    if !status.success() {
        return Err(format!("Mapping launcher exited with {status}"));
    }
    let path = saved.ok_or("Mapping ended without a save acknowledgement")?;
    let file = Path::new(&path);
    if !file.is_absolute() || !file.metadata().is_ok_and(|m| m.is_file() && m.len() > 0) {
        return Err("Map file is missing or empty".into());
    }
    Ok(path)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        thread,
        time::{Duration, Instant},
    };

    struct Kit(PathBuf);
    impl Kit {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!("mapping-{}-{name}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn launcher(&self, script: &str) -> MappingRuntime {
            let path = self.0.join("run");
            fs::write(
                &path,
                format!("#!/bin/sh\nset -e\ncd \"$(dirname \"$0\")\"\n{script}\n"),
            )
            .unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
            MappingRuntime {
                launcher: Some(path),
                ..Default::default()
            }
        }
    }

    impl Drop for Kit {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn next(ui: &mut MappingRuntime) -> Event {
        let start = Instant::now();
        loop {
            if let Some(event) = ui.poll() {
                return event;
            }
            assert!(start.elapsed() < Duration::from_secs(10), "event timed out");
            thread::sleep(Duration::from_millis(5));
        }
    }

    #[test]
    fn stop_finishes_only_the_session_we_started() {
        let kit = Kit::new("save");
        let mut ui = kit.launcher(
            r#"
            test "$1/$2/$3" = "fast_lio/replay/Hall_2"
            test -z "${DOROBOT_MAPPING_LIVE_CONFIRMED-}"
            printf 'READY\ttcp/127.0.0.1:7461\ta2_max\trun-1\n'
            read -r action; test "$action" = STOP
            echo pcd >map.pcd
            printf 'SAVED\t%s/map.pcd\n' "$PWD"
        "#,
        );
        assert!(ui.configured());
        for (alg, src, name) in [
            ("bad", "live", ""),
            ("fast_lio", "other", ""),
            ("fast_lio", "live", "../path"),
        ] {
            assert!(ui.start(alg, src, name).is_err());
        }
        ui.start("fast_lio", "replay", "Hall_2").unwrap();
        assert!(ui.active());
        assert!(ui.start("super_lio", "live", "").is_err());
        assert_eq!(
            next(&mut ui),
            Event::Ready {
                endpoint: "tcp/127.0.0.1:7461".into(),
                robot: "a2_max".into(),
                run_id: "run-1".into()
            }
        );
        ui.stop();
        ui.stop();
        assert!(ui.stopping());
        assert!(matches!(next(&mut ui),Event::Saved(path) if path.ends_with("/map.pcd")));
        assert!(!ui.active());
    }

    #[test]
    fn missing_or_unconfirmed_maps_are_failures() {
        let kit = Kit::new("failure");
        for script in [
            "exit 0",
            r#"printf 'SAVED\t%s/not-there\n' "$PWD""#,
            r#"echo map >pcd; printf 'SAVED\t%s/pcd\n' "$PWD"; exit 2"#,
            r#"printf 'ERROR\tAlready running\n'"#,
        ] {
            let mut ui = kit.launcher(script);
            ui.start("super_lio", "replay", "").unwrap();
            assert!(matches!(next(&mut ui), Event::Failed(_)));
            assert!(!ui.active());
        }
    }

    #[test]
    fn a_suspended_view_does_not_block_mapper_output() {
        let kit = Kit::new("suspend");
        let mut ui = kit.launcher(
            r#"
            awk 'BEGIN {
                for (i = 0; i < 50; i++) print "STATUS\tStarting";
                print "READY\ttcp/127.0.0.1:7461\ta2_max\trun-2";
                for (i = 0; i < 30000; i++) print "STATUS\tWaiting for sensor input"
            }'
            echo complete >map.pcd
            printf 'SAVED\t%s/map.pcd\n' "$PWD"
        "#,
        );
        ui.start("super_lio", "replay", "").unwrap();
        let start = Instant::now();
        while !kit.0.join("map.pcd").exists() {
            assert!(
                start.elapsed() < Duration::from_secs(10),
                "launcher blocked on output"
            );
            thread::sleep(Duration::from_millis(5));
        }
        assert!(matches!(next(&mut ui), Event::Status(_)));
        assert!(matches!(next(&mut ui), Event::Ready { .. }));
        let mut terminal = next(&mut ui);
        while matches!(terminal, Event::Status(_)) {
            terminal = next(&mut ui);
        }
        assert!(matches!(terminal, Event::Saved(_)));
        assert!(!ui.active());
    }

    #[test]
    fn demo_cannot_start_sensors() {
        let kit = Kit::new("demo");
        let mut ui = kit.launcher("exit 1");
        ui.demo = true;
        assert!(ui.start("fast_lio", "live", "").is_err());
        assert!(!ui.active());
    }

    #[test]
    fn drop_closes_the_control_pipe() {
        let kit = Kit::new("close");
        let mut ui = kit.launcher(
            r#"
            test "$DOROBOT_MAPPING_LIVE_CONFIRMED" = 1
            printf 'STATUS\tStarted\n'
            if ! read -r command; then touch closed; fi
        "#,
        );
        ui.start("super_lio", "live", "").unwrap();
        assert_eq!(next(&mut ui), Event::Status("Started".to_owned()));
        drop(ui);
        let start = Instant::now();
        while !kit.0.join("closed").exists() {
            assert!(start.elapsed() < Duration::from_secs(3));
            thread::sleep(Duration::from_millis(5));
        }
    }
}
