//! `dorobot-run-record/1` 7 文件导出目录完整性加载校验（含外部真板导出目录正式校验入口）。
//!
//! - 默认必跑测试 `seven_file_board_run_record_loads_cleanly`：校验完整的 7 文件
//!   `dorobot status --export` 目录被 [`dorobot_plugin_node_status::record::load`]
//!   无缺失、零告警加载；若环境同时设置了 `F071_BOARD_RECORD_DIR`，一并校验外部真板目录。
//! - 显式跨机校验入口 `verify_external_board_record_dir`（`#[ignore]`）：直接读取
//!   `F071_BOARD_RECORD_DIR` 并打印/写出结构化校验 JSON（`F071_BOARD_RECORD_REPORT_PATH`），
//!   作为 `dorobot-studio` 仓库内置的正式板端导出校验入口。

use dorobot_plugin_node_status::{
    record::{self, NodeHealth, EXPECTED_FILES, RECORD_SCHEMA},
    report,
};
use serde_json::{json, Value};
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

static FIXTURE_SEQ: AtomicUsize = AtomicUsize::new(0);

struct SevenFileFixture(PathBuf);

impl SevenFileFixture {
    fn create_310b1_sample() -> Self {
        let dir = env::temp_dir().join(format!(
            "dorobot-board-record-verify-{}-{}",
            std::process::id(),
            FIXTURE_SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create temp record dir");

        fs::write(
            dir.join("meta.json"),
            r#"{
  "schema": "dorobot-run-record/1",
  "created_at": "2026-12-21T04:04:36+00:00",
  "invocation": ["dorobot", "status", "--flow", "arp_310b1_live", "--json", "--export"],
  "hostname": "tdpi",
  "dora_executable": "/root/arp-studio-test-20261221/.venv/bin/dora",
  "coordinator": { "addr": "127.0.0.1", "port": "6013" },
  "flow": "arp_310b1_live",
  "node": null,
  "tail": 200,
  "code": { "sha": "8f0149a", "dirty": false }
}"#,
        )
        .unwrap();

        fs::write(
            dir.join("summary.json"),
            r#"{
  "capture_status": "ok",
  "run_outcome": "not_evaluated",
  "run_outcome_note": "the exporter captures node/log query output; it never infers a dataflow pass/fail.",
  "failed_commands": [],
  "commands": ["dora-version", "nodes", "logs"],
  "complete": true
}"#,
        )
        .unwrap();

        fs::write(
            dir.join("nodes.txt"),
            concat!(
                r#"{"node":"sensor_source","status":"Running","pid":"237849","cpu":"0.5%","memory":"99 MB","restarts":"0"}"#,
                "\n",
                r#"{"node":"sensorsync_align3","status":"Running","pid":"237851","cpu":"0.8%","memory":"102 MB","restarts":"0"}"#,
                "\n",
                r#"{"node":"telemetry_sink","status":"Running","pid":"237852","cpu":"0.2%","memory":"86 MB","restarts":"0"}"#,
                "\n",
            ),
        )
        .unwrap();

        fs::write(
            dir.join("logs.txt"),
            concat!(
                "12:04:31 stdout sensor_source: [sensor_source] emitted 3-stream frames\n",
                "12:04:32 stdout sensorsync_align3: [align3] aligned_triples=41 max_skew_ms=7.0\n",
                "12:04:33 stdout telemetry_sink: [sink] status=ok summary_written=true\n",
            ),
        )
        .unwrap();

        fs::write(
            dir.join("commands.json"),
            r#"[
  {"name": "dora-version", "returncode": 0, "timed_out": false, "error_kind": null},
  {"name": "nodes", "returncode": 0, "timed_out": false, "error_kind": null},
  {"name": "logs", "returncode": 0, "timed_out": false, "error_kind": null}
]"#,
        )
        .unwrap();

        fs::write(
            dir.join("artifacts.json"),
            r#"{
  "meta.json": {"bytes": 412},
  "summary.json": {"bytes": 280},
  "nodes.txt": {"bytes": 318},
  "logs.txt": {"bytes": 241},
  "commands.json": {"bytes": 258},
  "dora-version.txt": {"bytes": 15}
}"#,
        )
        .unwrap();

        fs::write(dir.join("dora-version.txt"), "dora-cli 1.1.0\n").unwrap();

        Self(dir)
    }

    fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for SevenFileFixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn verify_board_record_dir(dir: &Path) -> Value {
    let loaded = record::load(dir).unwrap_or_else(|err| {
        panic!("加载板端导出目录 {} 失败: {err}", dir.display());
    });
    assert_eq!(
        loaded.schema.as_deref(),
        Some(RECORD_SCHEMA),
        "schema 必须为 {RECORD_SCHEMA}"
    );
    assert_eq!(
        loaded.present.len(),
        EXPECTED_FILES.len(),
        "7 类标准导出文件必须齐全: present={:?}, missing={:?}",
        loaded.present,
        loaded.missing
    );
    assert!(
        loaded.missing.is_empty(),
        "不得缺失任何导出文件: {:?}",
        loaded.missing
    );
    assert!(
        loaded.warnings.is_empty(),
        "板端标准导出目录不得产生解析告警: {:?}",
        loaded.warnings
    );
    assert_eq!(loaded.complete, Some(true));
    assert!(!loaded.nodes.is_empty(), "导出记录至少包含 1 个节点");

    let nodes_json: Vec<Value> = loaded
        .nodes
        .iter()
        .map(|row| {
            json!({
                "node": row.node,
                "status": row.status,
                "health": row.health().label(),
                "pid": row.pid,
                "memory": row.memory,
            })
        })
        .collect();

    json!({
        "studio_record_load_ok": true,
        "schema": loaded.schema,
        "hostname": loaded.hostname,
        "flow": loaded.flow,
        "dora_version": loaded.dora_version,
        "complete": loaded.complete,
        "present_files": loaded.present,
        "missing_files": loaded.missing,
        "warnings": loaded.warnings,
        "parsed_log_lines": loaded.logs.len(),
        "nodes": nodes_json,
    })
}

fn emit_external_verification(dir: &Path) -> Value {
    let summary = verify_board_record_dir(dir);
    if let Ok(report_path) = env::var("F071_BOARD_RECORD_REPORT_PATH") {
        if !report_path.trim().is_empty() {
            fs::write(
                report_path.trim(),
                serde_json::to_string_pretty(&summary).unwrap() + "\n",
            )
            .expect("write F071_BOARD_RECORD_REPORT_PATH");
        }
    }
    println!("STUDIO_RECORD_LOAD_OK\n{}", serde_json::to_string_pretty(&summary).unwrap());
    summary
}

#[test]
fn seven_file_board_run_record_loads_cleanly() {
    let fixture = SevenFileFixture::create_310b1_sample();
    let summary = verify_board_record_dir(fixture.path());
    assert_eq!(summary["studio_record_load_ok"], true);
    assert_eq!(summary["dora_version"], "dora-cli 1.1.0");
    assert_eq!(summary["nodes"].as_array().unwrap().len(), 3);

    let loaded = record::load(fixture.path()).unwrap();
    assert!(loaded
        .nodes
        .iter()
        .all(|n| n.health() == NodeHealth::Running));
    assert!(report::source_line(&loaded).contains("Offline export"));
    assert!(report::failure_text(&loaded).contains("No node reports a failed status"));

    if let Ok(ext_dir) = env::var("F071_BOARD_RECORD_DIR") {
        let trimmed = ext_dir.trim();
        if !trimmed.is_empty() {
            let ext_summary = emit_external_verification(Path::new(trimmed));
            assert_eq!(ext_summary["studio_record_load_ok"], true);
        }
    }
}

#[test]
#[ignore = "requires F071_BOARD_RECORD_DIR pointing to an exported board dorobot-run-record/1 directory"]
fn verify_external_board_record_dir() {
    let raw_dir = env::var("F071_BOARD_RECORD_DIR")
        .expect("set F071_BOARD_RECORD_DIR to the unpacked dorobot status --export directory");
    let summary = emit_external_verification(Path::new(raw_dir.trim()));
    assert_eq!(summary["studio_record_load_ok"], true);
}
