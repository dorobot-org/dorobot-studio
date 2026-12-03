//! Review regressions for D-03.3, spanning real captures and constructed fixtures.
//!
//! Evidence shape: `studio-real.log` is one real Studio simulation session — a
//! source build of Studio recorded and saved a take while the release package's
//! `dorobot-nano-runtime` (rc.2) ran the graph under `dora-cli 1.0.1` — with the
//! run's `dora.log` sanitised. `dora-json.log` is a real
//! `dora run … --log-format json` capture (dora-cli 1.1.0) of the F-04.1
//! sender/counter example. `failure-role.json` and `plain-mixed.log` are
//! constructed fixtures, shaped after the runtime source and the plain-text
//! edge cases; they are not captured runtime output.

use std::io::{Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};

use dorobot_plugin_diagnostics::runs::{
    discover_runs, export_filtered, export_full_log, filter_lines, parse_lines, read_log_tail,
    LogFilter, LogLevel, LogLine, PreparedFilter, RunStatus, MAX_TAIL_BYTES,
};

fn fixture(name: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("tests")
        .join("fixtures")
        .join(name)
}

fn parse_fixture(name: &str) -> Vec<LogLine> {
    let text = std::fs::read_to_string(fixture(name)).expect("fixture is readable");
    parse_lines(&text.lines().map(str::to_owned).collect::<Vec<_>>())
}

/// A run directory shaped like the ones `SimulationRuntime::start` creates.
fn write_run(root: &Path, name: &str, log: &str) -> PathBuf {
    let dir = root.join(name);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(dir.join("dora.log"), log).unwrap();
    dir
}

#[test]
fn real_dora_log_keeps_stdout_levels_and_node_sources() {
    let fixture_text = std::fs::read_to_string(fixture("dora-json.log")).unwrap();
    assert!(
        !fixture_text.contains("EchoMacData"),
        "the committed fixture must not contain developer paths"
    );
    assert!(
        fixture_text.contains("/opt/dorobot/examples/p03-f04.1-10msg/nodes/target/debug/counter"),
        "sanitised node path is preserved"
    );
    let lines = parse_fixture("dora-json.log");
    assert_eq!(lines.len(), 43, "every fixture line must parse");
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.raw.starts_with('{'))
            .count(),
        39
    );

    let stdout: Vec<&LogLine> = lines
        .iter()
        .filter(|line| line.raw.contains("\"level\":\"stdout\""))
        .collect();
    assert_eq!(stdout.len(), 24);
    assert!(
        stdout.iter().all(|line| line.level == LogLevel::Info),
        "stdout captures are informational, not 'no level'"
    );
    assert!(
        stdout.iter().all(|line| line.source.is_some()),
        "every stdout capture has a node_id"
    );
    assert!(stdout
        .iter()
        .any(|line| line.source.as_deref() == Some("sender")));
    assert!(stdout
        .iter()
        .any(|line| line.source.as_deref() == Some("counter")));

    // node_id wins over target on a normal daemon record.
    let spawned = lines
        .iter()
        .find(|line| line.message == "spawning node" && line.source.as_deref() == Some("counter"))
        .expect("node_id is the source for node records");
    assert_eq!(spawned.level, LogLevel::Debug);

    // Without node_id the tracing target is the next best source.
    let finished = lines
        .iter()
        .find(|line| line.message.starts_with("finished building nodes"))
        .unwrap();
    assert_eq!(finished.source.as_deref(), Some("dora daemon"));

    // Four plain-text lines are mixed into the stream (node prefixes and the
    // daemon's shutdown notices). They stay visible at every threshold.
    let plain: Vec<&LogLine> = lines
        .iter()
        .filter(|line| !line.raw.starts_with('{'))
        .collect();
    assert_eq!(plain.len(), 4);
    // Two node-prefixed lines carry no level; the two daemon notices do.
    assert_eq!(
        plain
            .iter()
            .filter(|line| line.level == LogLevel::Unknown)
            .count(),
        2
    );
    assert!(plain
        .iter()
        .filter(|line| line.raw.contains(" INFO "))
        .all(|line| line.level == LogLevel::Info));

    let error_filter = PreparedFilter::new(&LogFilter {
        min_level: LogLevel::Error,
        ..LogFilter::default()
    });
    let visible = filter_lines(&lines, &error_filter);
    assert_eq!(
        visible.len(),
        2,
        "both unlevelled plain lines must survive the Error threshold"
    );
    assert!(visible
        .iter()
        .all(|line| line.raw.contains("building node")));

    // A panic captured on a node's stdout still has to reach the Error view.
    let panic = LogLine::parse(
        r#"{"node_id":"sim","target":null,"level":"stdout","message":"thread 'main' panicked at src/main.rs:7:9"}"#,
    )
    .unwrap();
    assert_eq!(panic.level, LogLevel::Error);
    assert!(panic.level.passes(LogLevel::Error));
}

#[test]
fn real_studio_simulation_log_keeps_stdout_and_plain_lines_visible() {
    let fixture_text = std::fs::read_to_string(fixture("studio-real.log")).unwrap();
    assert!(
        !fixture_text.contains("EchoMacData"),
        "the committed fixture must not contain developer paths"
    );
    assert!(
        fixture_text.contains(
            "/opt/dorobot/DoRobot Studio.app/Contents/Resources/runtime/bin/dorobot-nano-runtime"
        ),
        "sanitised runtime path is preserved"
    );

    let lines = parse_fixture("studio-real.log");
    assert_eq!(lines.len(), 36, "every fixture line must parse");
    assert_eq!(
        lines
            .iter()
            .filter(|line| line.raw.starts_with('{'))
            .count(),
        30,
        "the capture is 30 JSON records + 6 plain-text lines"
    );

    // The four captured stdout records are the sim backend notice and the
    // recorder's FFmpeg chatter. `stdout` is a channel pseudo-level, not a
    // severity, so they must still be visible at Info.
    let stdout: Vec<&LogLine> = lines
        .iter()
        .filter(|line| line.raw.contains("\"level\":\"stdout\""))
        .collect();
    assert_eq!(stdout.len(), 4);
    assert!(stdout.iter().all(|line| line.level == LogLevel::Info));
    let mut stdout_sources: Vec<&str> = stdout
        .iter()
        .filter_map(|line| line.source.as_deref())
        .collect();
    stdout_sources.sort_unstable();
    stdout_sources.dedup();
    assert_eq!(
        stdout_sources,
        vec!["recorder", "sim"],
        "stdout source comes from node_id"
    );
    assert_eq!(
        stdout
            .iter()
            .filter(|line| line.source.as_deref() == Some("recorder"))
            .count(),
        3
    );
    assert!(stdout
        .iter()
        .any(|line| line.message.contains("backend = native Metal")));

    // The six leading node-prefixed build lines are plain text; the prefixed
    // node name must not be mistaken for a level.
    let plain: Vec<&LogLine> = lines
        .iter()
        .filter(|line| !line.raw.starts_with('{'))
        .collect();
    assert_eq!(plain.len(), 6);
    assert!(plain.iter().all(|line| line.level == LogLevel::Unknown));
    assert!(plain.iter().all(|line| line.source.is_none()));
    for node in ["control", "gamepad", "guard", "preview", "recorder", "sim"] {
        assert!(
            plain
                .iter()
                .any(|line| line.raw.starts_with(&format!("{node}: DEBUG"))),
            "missing plain-text build line for {node}"
        );
    }
    assert!(plain
        .iter()
        .all(|line| line.message.contains("building node")));

    // This session has no panic, but a threshold must never hide a line that
    // carries no level: a launcher error or crash arrives exactly that way.
    let error_filter = PreparedFilter::new(&LogFilter {
        min_level: LogLevel::Error,
        ..LogFilter::default()
    });
    let visible = filter_lines(&lines, &error_filter);
    assert_eq!(
        visible.len(),
        6,
        "the six unlevelled plain lines must survive the Error threshold"
    );
    let launcher = LogLine::parse("launcher: failed to start the runtime").unwrap();
    assert_eq!(launcher.level, LogLevel::Unknown);
    assert!(launcher.level.passes(LogLevel::Error));

    // stdout maps to Info: visible at Info, gone at Warn.
    let info = PreparedFilter::new(&LogFilter {
        min_level: LogLevel::Info,
        ..LogFilter::default()
    });
    let info_visible = filter_lines(&lines, &info);
    assert!(stdout
        .iter()
        .all(|stdout_line| info_visible.iter().any(|line| line.raw == stdout_line.raw)));

    let warn = PreparedFilter::new(&LogFilter {
        min_level: LogLevel::Warn,
        ..LogFilter::default()
    });
    let warn_visible = filter_lines(&lines, &warn);
    assert!(stdout
        .iter()
        .all(|stdout_line| warn_visible.iter().all(|line| line.raw != stdout_line.raw)));
    assert_eq!(
        warn_visible.len(),
        6,
        "at Warn only the unlevelled plain lines remain"
    );
}

#[test]
fn failure_json_is_summarised_instead_of_showing_a_brace() {
    let failure_text = std::fs::read_to_string(fixture("failure-role.json")).unwrap();
    let failure_json: serde_json::Value = serde_json::from_str(&failure_text).unwrap();
    assert_eq!(
        failure_json.as_object().unwrap().len(),
        2,
        "runtime writes only node + error"
    );
    assert!(failure_json.get("node").is_some());
    assert!(failure_json.get("error").is_some());

    let temp = tempfile::tempdir().unwrap();
    let dir = write_run(temp.path(), "studio-1700000000000", "");
    std::fs::copy(fixture("failure-role.json"), dir.join("failure-sim.json")).unwrap();

    let run = &discover_runs(temp.path())[0];
    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(
        run.failure.as_deref(),
        Some("sim: failed to step the simulation: motor timeout while stepping")
    );
    assert!(!run.failure.as_deref().unwrap().starts_with('{'));

    // Legacy text failures from older runtimes keep working.
    let legacy = write_run(temp.path(), "studio-1", "");
    std::fs::write(legacy.join("failure-3.txt"), "guard rejected command").unwrap();
    let legacy_run = discover_runs(temp.path())
        .into_iter()
        .find(|run| run.run_id == "studio-1")
        .unwrap();
    assert_eq!(legacy_run.status, RunStatus::Failed);
    assert_eq!(
        legacy_run.failure.as_deref(),
        Some("guard rejected command")
    );
}

#[test]
fn oversized_log_is_byte_capped_without_looking_empty() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("dora.log");
    // 34 lines of ~1 MiB: the 32 MiB window ends mid-line.
    let long_line = "x".repeat(1024 * 1024);
    let body: String = (0..34).map(|i| format!("{i} {long_line}\n")).collect();
    std::fs::write(&path, &body).unwrap();

    let tail = read_log_tail(&path, 5_000).unwrap();
    assert!(
        tail.byte_capped,
        "the 32 MiB window, not the line cap, stopped the scan"
    );
    assert!(tail.truncated);
    assert_eq!(tail.total_bytes, body.len() as u64);
    assert!(
        !tail.lines.is_empty(),
        "the window holds complete lines; the file is not empty"
    );
    assert!(tail.lines.len() < 34);
    assert!(tail.lines.iter().all(|line| line.ends_with(&long_line)));

    // A sparse file larger than the window with no newline: the window has no
    // complete line at all, but that must still be distinguishable from a
    // missing/empty log.
    let no_newline = temp.path().join("no-newline.log");
    std::fs::File::create(&no_newline)
        .unwrap()
        .set_len(MAX_TAIL_BYTES + 1024 * 1024)
        .unwrap();
    let tail = read_log_tail(&no_newline, 5_000).unwrap();
    assert!(tail.byte_capped);
    assert!(tail.truncated);
    assert!(tail.lines.is_empty());
    assert!(tail.total_bytes > 0);
}

#[test]
fn line_limit_stop_is_not_reported_as_byte_capped() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("dora.log");
    // The last allowed 64 KiB chunk crosses the 32 MiB ceiling *and* supplies
    // the second newline needed for `max_lines = 1`. That stop is a line-count
    // stop, not a byte-cap stop.
    let mut file = std::fs::File::create(&path).unwrap();
    file.set_len(48 * 1024 * 1024).unwrap();
    file.seek(std::io::SeekFrom::Start(16 * 1024 * 1024))
        .unwrap();
    file.write_all(b"\n").unwrap();
    file.seek(std::io::SeekFrom::Start(32 * 1024 * 1024 + 1))
        .unwrap();
    file.write_all(b"\n").unwrap();
    drop(file);

    let tail = read_log_tail(&path, 1).unwrap();
    assert!(tail.truncated);
    assert!(
        !tail.byte_capped,
        "the requested line count was reached; this is not a byte-cap stop"
    );
}

#[test]
fn same_second_exports_are_distinct_and_full_export_reports_real_bytes() {
    let temp = tempfile::tempdir().unwrap();
    let exports = temp.path().join("exports");
    let lines = parse_lines(&["INFO sim: first".to_owned()]);
    let refs: Vec<&LogLine> = lines.iter().collect();

    let first = export_filtered(&refs, "studio-42", &exports, 0).unwrap();
    let second = export_filtered(&refs, "studio-42", &exports, 0).unwrap();
    assert_ne!(first, second);
    assert_eq!(
        first.file_name().unwrap(),
        "run-studio-42-19700101-000000.log"
    );
    assert_eq!(
        second.file_name().unwrap(),
        "run-studio-42-19700101-000000-2.log"
    );
    assert_eq!(
        std::fs::read_to_string(&first).unwrap(),
        std::fs::read_to_string(&second).unwrap()
    );

    // Full export reports the bytes it actually copied, not `RunInfo::log_bytes`
    // captured before the copy.
    let run_dir = write_run(temp.path(), "studio-7", "hello\nworld\n");
    let run = discover_runs(temp.path())
        .into_iter()
        .find(|run| run.run_id == "studio-7")
        .unwrap();
    std::fs::write(run_dir.join("dora.log"), "hello\nworld\n").unwrap();
    let (path, copied) = export_full_log(&run, &exports, 0).unwrap();
    assert_eq!(copied, 12);
    assert_eq!(std::fs::read(&path).unwrap(), b"hello\nworld\n");
    assert_eq!(
        path.file_name().unwrap(),
        "run-studio-7-full-19700101-000000.log"
    );
}

#[test]
fn dataset_requires_a_saved_episode_and_meta_info_json() {
    let temp = tempfile::tempdir().unwrap();
    let run_dir = write_run(temp.path(), "studio-5", "");
    let dataset = temp.path().join("recordings").join("sim-1");
    std::fs::create_dir_all(dataset.join("meta")).unwrap();
    std::fs::write(dataset.join("meta/info.json"), "{}").unwrap();

    // A new take makes phase `recording` again, but saved=1 proves the dataset
    // already contains a finished episode and stays replayable.
    std::fs::write(
        run_dir.join("recording-status.json"),
        serde_json::json!({ "phase": "recording", "saved": 1, "dataset": dataset }).to_string(),
    )
    .unwrap();
    let run = &discover_runs(temp.path())[0];
    assert_eq!(run.recording_phase.as_deref(), Some("recording"));
    assert_eq!(run.saved_episodes, Some(1));
    assert!(
        run.dataset_ready(),
        "a saved episode remains replayable while the next take records"
    );
    assert_eq!(run.dataset_blocker(), None);

    // meta/info.json alone is not enough: LeRobot writes it before any episode
    // is saved.
    std::fs::write(
        run_dir.join("recording-status.json"),
        serde_json::json!({ "phase": "saved", "saved": 0, "dataset": dataset }).to_string(),
    )
    .unwrap();
    let run = &discover_runs(temp.path())[0];
    assert!(!run.dataset_ready());
    let blocker = run.dataset_blocker().unwrap();
    assert!(blocker.contains("saved episodes: 0"), "{blocker}");

    // saved >= 1 without the metadata Replay reads is still not ready.
    std::fs::write(
        run_dir.join("recording-status.json"),
        serde_json::json!({ "phase": "saved", "saved": 1, "dataset": dataset }).to_string(),
    )
    .unwrap();
    std::fs::remove_file(dataset.join("meta/info.json")).unwrap();
    let run = &discover_runs(temp.path())[0];
    assert!(!run.dataset_ready());
    assert!(run
        .dataset_blocker()
        .unwrap()
        .contains("missing meta/info.json"));
}

#[test]
fn fixture_files_contain_no_local_paths() {
    for name in [
        "dora-json.log",
        "studio-real.log",
        "failure-role.json",
        "plain-mixed.log",
        "PROVENANCE.md",
    ] {
        let bytes = std::fs::read(fixture(name)).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        for needle in ["/Volumes", "/Users/"] {
            assert!(
                !text.contains(needle),
                "{name} must not contain local path prefix {needle:?}"
            );
        }
    }
}

#[test]
fn plain_text_boundaries_keep_messages_and_reject_fake_timestamps() {
    let lines = parse_fixture("plain-mixed.log");
    let find = |needle: &str| {
        lines
            .iter()
            .find(|line| line.raw.contains(needle))
            .unwrap_or_else(|| panic!("fixture line containing {needle:?}"))
    };

    // A run id that only looks like an epoch must stay in the message.
    let studio = find("studio-1700000000000 started");
    assert_eq!(studio.ts, None);
    assert_eq!(studio.level, LogLevel::Unknown);
    assert_eq!(studio.message, "studio-1700000000000 started");

    // Lowercase "Info" followed by a word is prose, not a level token.
    let calibration = find("Info about calibration");
    assert_eq!(calibration.level, LogLevel::Unknown);
    assert_eq!(calibration.message, "Info about calibration");

    // A real panic without a level is escalated so the Error view shows it.
    let panic = find("panicked at");
    assert_eq!(panic.level, LogLevel::Error);
    assert!(panic.message.contains("panicked at"), "{panic:?}");

    // Bracketed, `LEVEL:` and uppercase-token forms are still recognised.
    let bracketed = find("[INFO] replay loaded");
    assert_eq!(bracketed.level, LogLevel::Info);
    assert_eq!(bracketed.message, "replay loaded");
    let colon = find("WARN: battery low");
    assert_eq!(colon.level, LogLevel::Warn);
    assert_eq!(colon.message, "battery low");
    let tracing = find("INFO dora_daemon: stop-after");
    assert_eq!(tracing.level, LogLevel::Info);
    assert_eq!(tracing.source.as_deref(), Some("dora_daemon"));

    // 10/13-digit epochs are timestamps; the node-prefixed line is not.
    let epoch = find("1700000000000 epoch");
    assert_eq!(epoch.ts.as_deref(), Some("1700000000000"));
    let node = find("counter: DEBUG");
    assert_eq!(node.level, LogLevel::Unknown);
    assert_eq!(node.message, "counter: DEBUG    building node");
}

#[test]
fn prepared_filter_is_case_insensitive_and_searches_the_raw_line() {
    let lines = parse_lines(&[
        "2026-01-02T03:04:05Z INFO Motion: Frame Ready".to_owned(),
        r#"{"level":"WARN","node_id":"guard","message":"motor LATE"}"#.to_owned(),
    ]);

    let title_case = PreparedFilter::new(&LogFilter {
        min_level: LogLevel::Info,
        keyword: "FRAME".to_owned(),
        source: "MOTION".to_owned(),
    });
    let matched = filter_lines(&lines, &title_case);
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].message, "Frame Ready");

    // Lowercase the keyword once and still match the raw JSON field.
    let raw = PreparedFilter::new(&LogFilter {
        min_level: LogLevel::Trace,
        keyword: "late".to_owned(),
        source: "GUARD".to_owned(),
    });
    let matched = filter_lines(&lines, &raw);
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].source.as_deref(), Some("guard"));

    // The one-off LogFilter convenience keeps the same behaviour.
    assert!(LogFilter {
        min_level: LogLevel::Info,
        keyword: "frame".to_owned(),
        source: "motion".to_owned(),
    }
    .matches(&lines[0]));
}
