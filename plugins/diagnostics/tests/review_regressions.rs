//! Review regressions for D-03.3, exercised against real runtime output.
//!
//! The fixtures under `tests/fixtures/` are not hand-written JSON: `dora-json.log`
//! is the verbatim output of `dora run … --log-format json` (dora-cli 1.1.0),
//! including the four plain-text lines and the 24 `"level":"stdout"` records.

use std::path::{Path, PathBuf};

use dorobot_plugin_diagnostics::runs::{
    discover_runs, filter_lines, parse_lines, LogFilter, LogLevel, LogLine, RunStatus,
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

    let error_filter = LogFilter {
        min_level: LogLevel::Error,
        ..LogFilter::default()
    };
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
    assert_eq!(legacy_run.failure.as_deref(), Some("guard rejected command"));
}
