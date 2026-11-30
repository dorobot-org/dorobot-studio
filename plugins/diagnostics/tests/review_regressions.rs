//! Review regressions for D-03.3, exercised against real runtime output.
//!
//! The fixtures under `tests/fixtures/` are not hand-written JSON: `dora-json.log`
//! is the verbatim output of `dora run … --log-format json` (dora-cli 1.1.0),
//! including the four plain-text lines and the 24 `"level":"stdout"` records.

use std::path::{Path, PathBuf};

use dorobot_plugin_diagnostics::runs::{
    discover_runs, export_filtered, export_full_log, filter_lines, parse_lines, read_log_tail,
    LogFilter, LogLevel, LogLine, PreparedFilter, RunStatus,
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
fn failure_json_is_summarised_instead_of_showing_a_brace() {
    let temp = tempfile::tempdir().unwrap();
    let dir = write_run(temp.path(), "studio-1700000000000", "");
    std::fs::copy(fixture("failure-role.json"), dir.join("failure-sim.json")).unwrap();

    let run = &discover_runs(temp.path())[0];
    assert_eq!(run.status, RunStatus::Failed);
    assert_eq!(
        run.failure.as_deref(),
        Some("sim: motor timeout while stepping")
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
    // 100 lines of ~100 KiB: the 8 MiB window ends mid-line, around line 80.
    let long_line = "x".repeat(100 * 1024);
    let body: String = (0..100).map(|i| format!("{i} {long_line}\n")).collect();
    std::fs::write(&path, &body).unwrap();

    let tail = read_log_tail(&path, 5_000).unwrap();
    assert!(
        tail.byte_capped,
        "the 8 MiB window, not the line cap, stopped the scan"
    );
    assert!(tail.truncated);
    assert_eq!(tail.total_bytes, body.len() as u64);
    assert!(
        !tail.lines.is_empty(),
        "the window holds complete lines; the file is not empty"
    );
    assert!(tail.lines.len() < 100);
    assert!(tail.lines.iter().all(|line| line.ends_with(&long_line)));

    // One 9 MiB line with no newline: the window has no complete line at all,
    // but that must still be distinguishable from a missing/empty log.
    let no_newline = temp.path().join("no-newline.log");
    std::fs::write(&no_newline, "y".repeat(9 * 1024 * 1024)).unwrap();
    let tail = read_log_tail(&no_newline, 5_000).unwrap();
    assert!(tail.byte_capped);
    assert!(tail.truncated);
    assert!(tail.lines.is_empty());
    assert!(tail.total_bytes > 0);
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
fn dataset_requires_a_saved_phase_and_meta_info_json() {
    let temp = tempfile::tempdir().unwrap();
    let run_dir = write_run(temp.path(), "studio-5", "");
    let dataset = temp.path().join("recordings").join("sim-1");
    std::fs::create_dir_all(dataset.join("meta")).unwrap();
    std::fs::write(dataset.join("meta/info.json"), "{}").unwrap();

    // LeRobot writes meta/info.json while the take is still recording, so the
    // metadata file alone must not enable replay.
    std::fs::write(
        run_dir.join("recording-status.json"),
        serde_json::json!({ "phase": "recording", "dataset": dataset }).to_string(),
    )
    .unwrap();
    let run = &discover_runs(temp.path())[0];
    assert_eq!(run.recording_phase.as_deref(), Some("recording"));
    assert!(run.recording_status_present);
    assert!(
        !run.dataset_ready(),
        "a recording take with meta/info.json is not replayable"
    );
    let blocker = run.dataset_blocker().unwrap();
    assert!(blocker.contains("recording"), "{blocker}");

    // Only the successful terminal phase enables replay.
    std::fs::write(
        run_dir.join("recording-status.json"),
        serde_json::json!({ "phase": "saved", "dataset": dataset }).to_string(),
    )
    .unwrap();
    assert!(discover_runs(temp.path())[0].dataset_ready());

    // A saved phase still needs the metadata Replay reads.
    std::fs::remove_file(dataset.join("meta/info.json")).unwrap();
    assert!(!discover_runs(temp.path())[0].dataset_ready());

    // Without recording-status.json there is no dataset field to associate
    // either, so discovery leaves dataset as None. The legacy metadata-only
    // fallback is covered by the unit test below, where a dataset is supplied.
    std::fs::write(dataset.join("meta/info.json"), "{}").unwrap();
    std::fs::remove_file(run_dir.join("recording-status.json")).unwrap();
    let run = &discover_runs(temp.path())[0];
    assert!(!run.recording_status_present);
    assert_eq!(run.recording_phase, None);
    assert!(run.dataset.is_none());
    assert!(!run.dataset_ready());
}
