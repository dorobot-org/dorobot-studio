//! 导出目录的读取与解释，不依赖窗口。
//!
//! 内联 fixture 与测试记录仓 `pilot-1`（单独检出）`tests/F-07.2/inputs/` 里
//! 两份板验导出同形：
//! `success` 三个节点全 Running，`mismatch` 里 `f071_sink` 为 Failed 且日志
//! 尾部有 `correlation_id` mismatch 的 traceback。fixture 内联写出，测试不依赖
//! 那份记录仓是否已经检出。

use dorobot_plugin_node_status::{
    record::{self, LoadError, NodeHealth, MAX_LOG_LINES, MAX_NODE_ROWS},
    report,
};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

static COUNTER: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn empty() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "dorobot-node-status-{}-{}",
            std::process::id(),
            COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }
    fn path(&self) -> &Path {
        &self.0
    }
    fn write(&self, name: &str, body: &str) -> &Self {
        fs::write(self.0.join(name), body).unwrap();
        self
    }
    fn success(&self) -> &Self {
        self.write(
            "meta.json",
            r#"{
  "schema": "dorobot-run-record/1",
  "created_at": "2026-11-23T08:29:18+00:00",
  "invocation": ["/root/dorobot2/.venv/bin/dorobot", "status", "--flow", "f071_success-20261123T082911Z-e9000c", "--json"],
  "hostname": "tdpi",
  "dora_executable": "/root/dorobot2/.venv/bin/dora",
  "coordinator": { "addr": "127.0.0.1", "port": "6013" },
  "flow": "f071_success-20261123T082911Z-e9000c",
  "node": null,
  "tail": 200,
  "code": { "sha": "dc186fc435bbdcc74a774a76d3fab27f970fe78a", "dirty": false }
}"#,
        )
        .write(
            "summary.json",
            r#"{
  "capture_status": "ok",
  "run_outcome": "not_evaluated",
  "run_outcome_note": "the exporter captures node/log query output; it never infers a dataflow pass/fail.",
  "failed_commands": [],
  "commands": ["dora-version", "nodes", "logs"],
  "complete": true
}"#,
        )
        .write(
            "nodes.txt",
            concat!(
                r#"{"node":"f071_echo","status":"Running","pid":"227103","cpu":"0.0%","memory":"135 MB","restarts":"0"}"#,
                "\n",
                r#"{"node":"f071_sink","status":"Running","pid":"227105","cpu":"0.0%","memory":"136 MB","restarts":"0"}"#,
                "\n",
                r#"{"node":"f071_source","status":"Running","pid":"227106","cpu":"1.0%","memory":"135 MB","restarts":"0"}"#,
                "\n",
            ),
        )
        .write(
            "logs.txt",
            concat!(
                "16:29:12 stdout f071_echo: [echo] run_id=success inject_mismatch=False\n",
                "16:29:12 stdout f071_sink: [sink] run_id=success expect=10 out=/tmp/evidence/sink.json\n",
                "16:29:13 stdout f071_echo: [echo] relayed seq=0 hop=1\n",
                "16:29:13 stdout f071_sink: [sink] complete status=pass received=10\n",
                "16:29:16 stdout f071_source: [source] alive ticks=80 pending=0\n",
            ),
        )
        .write(
            "commands.json",
            r#"[
  {"name": "dora-version", "returncode": 0, "timed_out": false, "error_kind": null},
  {"name": "nodes", "returncode": 0, "timed_out": false, "error_kind": null}
]"#,
        )
        .write("artifacts.json", r#"{ "logs.txt": {"bytes": 2595}, "nodes.txt": {"bytes": 297} }"#)
        .write("dora-version.txt", "dora-cli 1.1.0\n")
    }
    fn mismatch(&self) -> &Self {
        self.write(
            "meta.json",
            r#"{
  "schema": "dorobot-run-record/1",
  "created_at": "2026-11-23T08:29:32+00:00",
  "hostname": "tdpi",
  "coordinator": { "addr": "127.0.0.1", "port": "6013" },
  "flow": "f071_mismatch-20261123T082925Z-984a9f",
  "tail": 200,
  "code": { "sha": "dc186fc435bbdcc74a774a76d3fab27f970fe78a", "dirty": false }
}"#,
        )
        .write(
            "summary.json",
            r#"{
  "capture_status": "ok",
  "run_outcome": "not_evaluated",
  "run_outcome_note": "the exporter captures node/log query output; it never infers a dataflow pass/fail. Read sink.json/logs for the real verdict.",
  "failed_commands": [],
  "commands": ["dora-version", "nodes", "logs"],
  "complete": true
}"#,
        )
        .write(
            "nodes.txt",
            concat!(
                r#"{"node":"f071_echo","status":"Running","pid":"229277","cpu":"0.0%","memory":"136 MB","restarts":"0"}"#,
                "\n",
                r#"{"node":"f071_sink","status":"Failed","pid":"0","cpu":"0.0%","memory":"0 MB","restarts":"0"}"#,
                "\n",
                r#"{"node":"f071_source","status":"Running","pid":"229280","cpu":"1.5%","memory":"135 MB","restarts":"0"}"#,
                "\n",
            ),
        )
        .write(
            "logs.txt",
            concat!(
                "16:29:27 stdout f071_echo: [echo] relayed seq=9 hop=1\n",
                "16:29:27 stdout f071_sink: [sink] FAIL seq=0 mismatch_on=['correlation_id']\n",
                "16:29:27 stdout f071_sink: [sink] stop status=fail received=1 acks=0\n",
                "16:29:27 stdout f071_sink: Traceback (most recent call last):\n",
                "16:29:27 stdout f071_sink: RuntimeError: sink verification failed for seq=0: mismatch on ['correlation_id']\n",
                "16:29:29 stdout f071_source: [source] alive ticks=40 pending=10\n",
            ),
        )
        .write("commands.json", "[]")
        .write("artifacts.json", r#"{ "logs.txt": {"bytes": 2595} }"#)
        .write("dora-version.txt", "dora-cli 1.1.0\n")
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn success_export_lists_three_running_nodes_with_their_logs() {
    let fixture = Fixture::empty();
    fixture.success();
    let record = record::load(fixture.path()).unwrap();

    assert_eq!(record.schema.as_deref(), Some(record::RECORD_SCHEMA));
    assert_eq!(record.nodes.len(), 3);
    assert!(record.nodes.iter().all(|row| row.health() == NodeHealth::Running));
    assert_eq!(record.failed_nodes().count(), 0);
    assert_eq!(record.logs.len(), 5);
    assert_eq!(record.log_count_for("f071_sink"), 2);
    assert!(record.warnings.is_empty(), "{:?}", record.warnings);
    assert!(record.missing.is_empty(), "{:?}", record.missing);
    assert_eq!(record.dora_version.as_deref(), Some("dora-cli 1.1.0"));
    assert!(report::failure_text(&record).contains("No node reports a failed status"));
}

#[test]
fn mismatch_export_surfaces_the_failed_node_and_its_error_logs() {
    let fixture = Fixture::empty();
    fixture.mismatch();
    let record = record::load(fixture.path()).unwrap();

    let failed: Vec<_> = record.failed_nodes().map(|row| row.node.as_str()).collect();
    assert_eq!(failed, ["f071_sink"]);
    // 节点表里必须能看到 Failed 与原始状态字符串。
    let nodes = report::node_text(&record);
    assert!(nodes.contains("f071_sink"), "{nodes}");
    assert!(nodes.contains("Failed"), "{nodes}");
    // 故障摘要要带着 sink 的错误行，用户打开面板即可读到原因。
    let failure = report::failure_text(&record);
    assert!(failure.contains("▲ f071_sink failed"), "{failure}");
    assert!(failure.contains("correlation_id"), "{failure}");
    assert!(failure.contains("RuntimeError"), "{failure}");
    // 只看 sink 的日志视图也要有 tracerow，不是空占位。
    let sink_logs = report::log_text(&record, Some("f071_sink"));
    assert!(sink_logs.contains("[sink] FAIL seq=0"), "{sink_logs}");
    assert!(sink_logs.contains("Traceback"), "{sink_logs}");
    assert!(!sink_logs.contains("f071_source"), "{sink_logs}");
}

#[test]
fn capture_line_never_claims_the_dataflow_passed() {
    let fixture = Fixture::empty();
    fixture.mismatch();
    let record = record::load(fixture.path()).unwrap();
    let line = report::capture_line(&record);
    assert!(line.contains("Capture ok"), "{line}");
    assert!(line.contains("not_evaluated"), "{line}");
    assert!(line.contains("never infers a dataflow pass/fail"), "{line}");
    // 面板标题旁的标记必须说明这是离线文件。
    assert!(report::offline_badge().contains("OFFLINE"));
    assert!(report::source_line(&record).contains("Offline export"));
    // flow 属于详情行（来源行只写目录、采集时间、主机、coordinator）。
    assert!(report::detail_line(&record).contains("flow f071_mismatch"));
}

#[test]
fn missing_folder_and_non_record_folders_report_distinct_reasons() {
    let fixture = Fixture::empty();
    let absent = fixture.path().join("does-not-exist");
    let error = record::load(&absent).unwrap_err();
    assert!(matches!(error, LoadError::NotFound(_)), "{error:?}");
    assert!(error.to_string().contains("Export folder not found"));

    // 空目录：不是导出，而不是「导出里没有数据」。
    let error = record::load(fixture.path()).unwrap_err();
    assert!(matches!(error, LoadError::NoRecordFiles(_)), "{error:?}");
    assert!(error.to_string().contains("No run record"));

    // 选中文件而非目录。
    fixture.write("meta.json", "{}");
    let file = fixture.path().join("meta.json");
    assert!(matches!(
        record::load(&file),
        Err(LoadError::NotADirectory(_))
    ));
}

#[test]
fn partial_export_keeps_what_it_has_and_names_what_is_missing() {
    let fixture = Fixture::empty();
    fixture
        .write(
            "nodes.txt",
            "{\"node\":\"f071_sink\",\"status\":\"Failed\",\"pid\":\"0\",\"cpu\":\"0.0%\",\"memory\":\"0 MB\",\"restarts\":\"0\"}\n",
        )
        .write("logs.txt", "not a structured line\n");
    let record = record::load(fixture.path()).unwrap();

    assert_eq!(record.nodes.len(), 1);
    assert_eq!(record.failed_nodes().count(), 1);
    assert!(record.missing.contains(&"meta.json".to_string()));
    assert!(record.missing.contains(&"summary.json".to_string()));
    let notice = report::notice_text(&record);
    assert!(notice.contains("Missing: "), "{notice}");
    assert!(notice.contains("meta.json"), "{notice}");
    // 无前缀的日志行原样保留，且被标注为无法解析，而不是丢掉或猜测节点。
    assert!(record.logs[0].raw.contains("not a structured line"));
    assert!(record.logs[0].node.is_none());
    assert!(notice.contains("without a `time stream node:` prefix"), "{notice}");
    // 没有 meta 时来源行仍然写出目录，不编造采集时间。
    let source = report::source_line(&record);
    assert!(source.contains("Offline export"), "{source}");
    assert!(!source.contains("captured"), "{source}");
}

#[test]
fn unknown_schema_and_broken_json_are_reported_without_dropping_data() {
    let fixture = Fixture::empty();
    fixture
        .write("meta.json", r#"{"schema":"dorobot-run-record/0","flow":"old"}"#)
        .write("nodes.txt", "{\"node\":\"a\",\"status\":\"Running\"}\n{bad json}\n")
        .write("summary.json", "{not json")
        .write("logs.txt", "");
    let record = record::load(fixture.path()).unwrap();

    assert_eq!(record.schema.as_deref(), Some("dorobot-run-record/0"));
    assert!(record
        .warnings
        .iter()
        .any(|w| w.contains("Unexpected record schema")));
    assert!(record.warnings.iter().any(|w| w.contains("summary.json is not valid")));
    assert!(record.warnings.iter().any(|w| w.contains("nodes.txt · 1 line(s) ignored")));
    // 能读的节点仍然显示。
    assert_eq!(record.nodes.len(), 1);
    // 空 logs.txt 是「没有日志」，要明确说出来。
    assert_eq!(report::log_text(&record, None), "No log lines in this record.");
}

#[test]
fn log_view_is_bounded_and_keeps_the_end_of_the_record() {
    let fixture = Fixture::empty();
    let mut logs = String::new();
    for index in 0..(MAX_LOG_LINES + 25) {
        logs.push_str(&format!("16:29:27 stdout n: line {index}\n"));
    }
    fixture
        .write("nodes.txt", "{\"node\":\"n\",\"status\":\"Running\"}\n")
        .write("logs.txt", &logs);
    let record = record::load(fixture.path()).unwrap();

    assert_eq!(record.logs.len(), MAX_LOG_LINES);
    assert!(record.logs.last().unwrap().raw.ends_with("line 424"));
    assert!(record.warnings.iter().any(|w| w.contains("showing the last")));
    let shown = report::log_text(&record, None);
    assert!(shown.lines().count() <= MAX_LOG_LINES);
    assert!(shown.ends_with("line 424"));
}

#[test]
fn oversize_file_is_truncated_rather_than_read_whole() {
    let fixture = Fixture::empty();
    let filler = "x".repeat(64);
    let mut logs = String::with_capacity(record::MAX_FILE_BYTES as usize + filler.len());
    while (logs.len() as u64) < record::MAX_FILE_BYTES + filler.len() as u64 {
        logs.push_str("16:29:27 stdout n: ");
        logs.push_str(&filler);
        logs.push('\n');
    }
    fixture
        .write("nodes.txt", "{\"node\":\"n\",\"status\":\"Running\"}\n")
        .write("logs.txt", &logs);
    let record = record::load(fixture.path()).unwrap();

    assert!(
        record.warnings.iter().any(|w| w.contains("larger than")),
        "{:?}",
        record.warnings
    );
    assert!(record.nodes.len() == 1);
}

#[test]
fn node_rows_without_the_expected_fields_still_display_their_status() {
    let fixture = Fixture::empty();
    fixture
        .write(
            "nodes.txt",
            concat!(
                "{\"node\":\"a\"}\n",
                "{\"node\":\"b\",\"status\":\"Failed\"}\n",
                "{\"status\":\"Running\"}\n",
            ),
        )
        .write("logs.txt", "16:29:27 stdout b: boom\n");
    let record = record::load(fixture.path()).unwrap();

    assert_eq!(record.nodes.len(), 2, "缺节点名的行被忽略");
    assert_eq!(record.nodes[0].health(), NodeHealth::Unknown);
    assert_eq!(record.nodes[1].health(), NodeHealth::Failed);
    let text = report::node_text(&record);
    assert!(text.contains("? a   unknown"), "{text}");
    // 缺失的读数写 unknown：不写 0（会被读成「观测到 0」），也不写 `—`
    // （像排版符号，读者不知道它是空值还是省略）。
    assert!(text.contains("pid unknown · cpu unknown · unknown · restarts unknown"), "{text}");
    assert!(!text.contains("restarts 0"), "{text}");
}

#[test]
fn an_exported_zero_is_a_reading_and_survives_as_zero() {
    // 板端上报 pid 0 / restarts 0 是真实读数（例如节点起不来、pid 还没分配），
    // 不能因为「看起来像缺省值」就改写成 unknown。只有空字段才是 unknown。
    let fixture = Fixture::empty();
    fixture
        .write(
            "nodes.txt",
            concat!(
                "{\"node\":\"f071_sink\",\"status\":\"Failed\",\"pid\":\"0\",",
                "\"cpu\":\"0.0%\",\"memory\":\"0 MB\",\"restarts\":\"0\"}\n",
            ),
        )
        .write("logs.txt", "16:29:27 stdout f071_sink: boom\n");
    let record = record::load(fixture.path()).unwrap();

    let table = report::node_text(&record);
    assert!(table.contains("pid 0"), "显式的 0 要原样显示：{table}");
    assert!(table.contains("restarts 0"), "{table}");

    let failure = report::failure_text(&record);
    assert!(failure.contains("pid 0"), "故障卡与节点表口径一致：{failure}");
    assert!(failure.contains("restarts 0"), "{failure}");
    assert!(!failure.contains("unknown"), "有值时不得说 unknown：{failure}");
}

#[test]
fn a_live_run_projects_unknown_readings_instead_of_zeros() {
    // 实时链路只转发日志：没有 pid、cpu、内存、重启次数。投影出来必须是
    // 「unknown」，不能写成 0——`0` 会被读成「观测到 0 次」，那是另一件事。
    //
    // 用的行照抄外环抓到的真实双流输入（失败那条运行的 sink 退出记录）。
    use dorobot_studio_core::live_status::LiveRun;
    use std::time::Instant;

    let now = Instant::now();
    let mut run = LiveRun::new();
    run.begin("tdpi:7401", now);
    run.accept_line(
        r#"{"schema":"dorobot-live-status/1","kind":"hello","host":"tdpi","source":"dora run --log-format json (board stdin)"}"#,
        now,
    );
    run.accept_line(
        r#"{"dataflow_id":"01a23afa-d8b9-7c44-84be-5ada96f2f2f3","node_id":"f071_sink","level":"stdout","message":"[sink] FAIL seq=0 mismatch_on=['correlation_id']","timestamp":"2026-12-03T07:29:10.264414367Z"}"#,
        now,
    );
    run.accept_line(
        r#"{"dataflow_id":"01a23afa-d8b9-7c44-84be-5ada96f2f2f3","node_id":"f071_sink","level":"ERROR","target":"daemon","message":"exited with code 1 with stderr output:\nRuntimeError: sink verification failed for seq=0: mismatch on ['correlation_id']\n","timestamp":"2026-12-03T07:29:10.472Z"}"#,
        now,
    );

    let record = record::from_live(&run);
    assert_eq!(record.flow.as_deref(), Some("01a23afa-d8b9-7c44-84be-5ada96f2f2f3"));
    assert_eq!(record.hostname.as_deref(), Some("tdpi"));
    assert_eq!(record.nodes.len(), 1);
    assert_eq!(record.nodes[0].health(), NodeHealth::Failed);

    let table = report::node_text(&record);
    assert!(table.contains("pid unknown"), "{table}");
    assert!(table.contains("restarts unknown"), "{table}");
    assert!(!table.contains("pid 0"), "没观测到的读数不能写成 0：{table}");
    assert!(!table.contains("restarts 0"), "没观测到的读数不能写成 0：{table}");

    let failure = report::failure_text(&record);
    assert!(failure.contains("f071_sink"), "{failure}");
    assert!(failure.contains("correlation_id"), "{failure}");
    assert!(!failure.contains("pid 0"), "{failure}");
}

#[test]
fn large_log_file_keeps_the_tail_where_the_crash_is() {
    let fixture = Fixture::empty();
    // 超过读取上限的日志：开头是无关行，崩溃现场在最后几行。读开头会让失败
    // 现场整段消失，面板却写着「showing the last N」。
    let filler = "16:29:27 stdout n: filler filler filler filler filler filler filler filler\n";
    let mut logs = String::new();
    while (logs.len() as u64) < record::MAX_FILE_BYTES + 4096 {
        logs.push_str(filler);
    }
    logs.push_str("16:29:27 stdout n: [crash] RuntimeError: boom\n");
    logs.push_str("16:29:28 stdout n: [crash] last line\n");
    fixture
        .write("nodes.txt", "{\"node\":\"n\",\"status\":\"Failed\"}\n")
        .write("logs.txt", &logs);
    let record = record::load(fixture.path()).unwrap();

    // 最后一行就是文件最后一行，没有被换成文件中间的内容。
    assert_eq!(
        record.logs.last().unwrap().raw,
        "16:29:28 stdout n: [crash] last line"
    );
    assert!(report::log_text(&record, None).contains("[crash] RuntimeError: boom"));
    // 首行必须是完整行：从中间截断时残行要丢掉，不能显示半截 filler。
    let first = &record.logs.first().unwrap().raw;
    assert!(first.starts_with("16:29:27 stdout n: "), "{first}");
    assert!(report::failure_text(&record).contains("[crash] last line"));
    // 两条提示分别说清楚：文件大于上限、显示的是尾部。
    assert!(
        record.warnings.iter().any(|w| w.contains("larger than")),
        "{:?}",
        record.warnings
    );
    assert!(
        record.warnings.iter().any(|w| w.contains("showing the last")),
        "{:?}",
        record.warnings
    );
}

#[test]
fn failed_node_past_the_table_cap_still_surfaces_with_its_logs() {
    let fixture = Fixture::empty();
    let mut nodes = String::new();
    for index in 0..(MAX_NODE_ROWS + 20) {
        let status = if index == MAX_NODE_ROWS + 10 {
            "Failed"
        } else {
            "Running"
        };
        nodes.push_str(&format!(
            "{{\"node\":\"node{index:03}\",\"status\":\"{status}\",\"pid\":\"1\",\"cpu\":\"0.0%\",\"memory\":\"1 MB\",\"restarts\":\"0\"}}\n"
        ));
    }
    let late = format!("node{:03}", MAX_NODE_ROWS + 10);
    fixture
        .write("nodes.txt", &nodes)
        .write("logs.txt", &format!("16:29:27 stdout {late}: boom at the end\n"));
    let record = record::load(fixture.path()).unwrap();

    // 数据不被截断：排在表尾之后的失败节点必须仍被统计到。
    assert_eq!(record.nodes.len(), MAX_NODE_ROWS + 20);
    let failed: Vec<_> = record.failed_nodes().map(|row| row.node.clone()).collect();
    assert_eq!(failed, vec![late.clone()], "排在表尾之后的失败节点不能消失");
    let failure = report::failure_text(&record);
    assert!(failure.contains(&late), "{failure}");
    assert!(failure.contains("boom at the end"), "{failure}");
    // 表格只显示前 MAX_NODE_ROWS 行，并说明还有多少没列出。
    let table = report::node_text(&record);
    assert!(!table.contains(&format!("● {late}")), "{table}");
    assert!(table.contains("20 more node(s) not listed here"), "{table}");
    // 它的日志仍然可以按节点读到。
    assert!(report::log_text(&record, Some(&late)).contains("boom at the end"));
}

#[cfg(unix)]
#[test]
fn unreadable_record_folder_reports_permissions_not_a_missing_record() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::empty();
    fixture
        .write("meta.json", r#"{"schema":"dorobot-run-record/1"}"#)
        .write("nodes.txt", "{\"node\":\"n\",\"status\":\"Running\"}\n")
        .write("logs.txt", "16:29:27 stdout n: hi\n");
    let sample = fixture.path().join("meta.json");
    // 权限位不生效的身份（root、容器、部分文件系统）下这个用例没有判别力：
    // 以「实际读失败了吗」为准，不靠猜 UID，免在 macOS root 或容器里误报。
    if fs::set_permissions(fixture.path(), fs::Permissions::from_mode(0o000)).is_err()
        || fs::File::open(&sample).is_ok()
    {
        fs::set_permissions(fixture.path(), fs::Permissions::from_mode(0o755)).ok();
        eprintln!("skipping: this user can still read a 000 folder, permission bits are not enforced");
        return;
    }
    let result = record::load(fixture.path());
    // 先恢复权限，Drop 才能删掉目录。
    fs::set_permissions(fixture.path(), fs::Permissions::from_mode(0o755)).unwrap();

    let error = result.expect_err("不可读目录不能当成功");
    assert!(matches!(error, LoadError::Unreadable(_, _)), "{error:?}");
    let text = error.to_string();
    assert!(text.contains("Cannot read the run record"), "{text}");
    assert!(text.contains("permission"), "{text}");
    // 关键：不能再说成「找不到 / 没有记录」，那会把用户引向错误方向。
    assert!(!text.contains("No run record"), "{text}");
    assert!(!text.contains("Export folder not found"), "{text}");
}

#[test]
fn ui_node_text_omits_unobserved_live_metrics_and_hides_stale_snapshot_notice() {
    use dorobot_studio_core::live_status::{parse_snapshot, LiveEvent, LiveRun};
    use std::time::Instant;

    let fixture = Fixture::empty();
    fixture
        .write("nodes.txt", "{\"node\":\"g1_status\",\"status\":\"Unknown\"}\n")
        .write("logs.txt", "03:38:17 stdout g1_status: seq=1\n");
    let live_like = record::load(fixture.path()).unwrap();
    let zh_live = report::node_text_for_ui(&live_like, true, true);
    assert!(zh_live.contains("g1_status"), "{zh_live}");
    assert!(zh_live.contains("仅日志"), "{zh_live}");
    assert!(zh_live.contains("1 条日志"), "{zh_live}");
    assert!(!zh_live.contains("unknown"), "{zh_live}");
    let en_live = report::node_text_for_ui(&live_like, true, false);
    assert!(en_live.contains("Log only"), "{en_live}");

    let offline_fixture = Fixture::empty();
    offline_fixture
        .write(
            "nodes.txt",
            "{\"node\":\"g1_status\",\"status\":\"Running\",\"pid\":589530,\"cpu\":\"31.9%\",\"memory\":\"162 MB\",\"restarts\":0}\n",
        )
        .write("logs.txt", "03:38:17 stdout g1_status: seq=1\n");
    let offline = record::load(offline_fixture.path()).unwrap();
    let zh_off = report::node_text_for_ui(&offline, false, true);
    assert!(zh_off.contains("运行中"), "{zh_off}");
    assert!(zh_off.contains("PID 589530"), "{zh_off}");
    assert!(zh_off.contains("CPU 31.9%"), "{zh_off}");
    assert!(zh_off.contains("162 MB"), "{zh_off}");
    assert!(zh_off.contains("重启 0 次"), "{zh_off}");

    // 快照恢复提示：没有日志正文时保留；收到实时日志后自动过滤。
    let snap = parse_snapshot(
        r#"{"schema":"dorobot-live-status/2","host":"tdpi","state":"streaming","runs":[{"dataflow_id":"flow-1","events":10,"nodes":[{"node_id":"g1_status","events":10}]}]}"#,
    )
    .unwrap();
    let mut run = LiveRun::new();
    let now = Instant::now();
    run.begin("robot-g1-01@192.168.1.100:7447", now);
    run.seed(&snap.runs[0], false, now);
    assert!(
        report::live_notice_text_for_ui(&run, true).contains("只有节点摘要，没有日志正文"),
        "expected snapshot-only notice before logs arrive"
    );
    run.feed_event(
        LiveEvent {
            dataflow_id: Some("flow-1".into()),
            node_id: Some("g1_status".into()),
            level: "STDOUT".into(),
            timestamp: Some("2026-12-31T03:38:17Z".into()),
            target: None,
            message: "seq=1".into(),
        },
        now,
    );
    assert!(
        !report::live_notice_text_for_ui(&run, true).contains("只有节点摘要，没有日志正文"),
        "stale snapshot notice must disappear once live logs arrive"
    );
}

#[test]
fn ui_live_node_text_distinguishes_coordinator_running_stopped_and_stdin_log_only() {
    use dorobot_studio_core::live_status::{parse_snapshot, LiveRun};
    use std::time::Instant;

    let now = Instant::now();
    // Coordinator mode: Running -> Stopped via periodic refresh without stale snapshot notice.
    let coord_running = parse_snapshot(
        r#"{"schema":"dorobot-live-status/2","host":"tdpi","state":"streaming","runs":[{"dataflow_id":"flow-coord","events":2,"nodes":[{"node_id":"g1_status","events":2,"status":"Running"}]}]}"#,
    )
    .unwrap();
    let mut coord_run = LiveRun::new();
    coord_run.begin("robot-g1-01@192.168.1.100:7447", now);
    coord_run.refresh_snapshot_run(&coord_running.runs[0], now);

    let rec_running = record::from_live(&coord_run);
    let zh_running = report::node_text_for_ui(&rec_running, true, true);
    assert!(zh_running.contains("● g1_status"), "{zh_running}");
    assert!(zh_running.contains("运行中"), "{zh_running}");
    assert!(report::live_notice_text_for_ui(&coord_run, true).is_empty());

    let coord_stopped = parse_snapshot(
        r#"{"schema":"dorobot-live-status/2","host":"tdpi","state":"streaming","runs":[{"dataflow_id":"flow-coord","events":2,"nodes":[{"node_id":"g1_status","events":2,"status":"Stopped"}]}]}"#,
    )
    .unwrap();
    coord_run.refresh_snapshot_run(&coord_stopped.runs[0], now);
    let rec_stopped = record::from_live(&coord_run);
    let zh_stopped = report::node_text_for_ui(&rec_stopped, true, true);
    assert!(zh_stopped.contains("○ g1_status"), "{zh_stopped}");
    assert!(zh_stopped.contains("已停止"), "{zh_stopped}");
    assert!(report::live_notice_text_for_ui(&coord_run, true).is_empty());

    // Stdin-only mode: no status field -> Unknown -> · 仅日志 / Log only.
    let stdin_snap = parse_snapshot(
        r#"{"schema":"dorobot-live-status/2","host":"tdpi","state":"streaming","runs":[{"dataflow_id":"flow-stdin","events":5,"nodes":[{"node_id":"g1_status","events":5}]}]}"#,
    )
    .unwrap();
    let mut stdin_run = LiveRun::new();
    stdin_run.begin("robot-g1-01@192.168.1.100:7447", now);
    stdin_run.refresh_snapshot_run(&stdin_snap.runs[0], now);
    let rec_stdin = record::from_live(&stdin_run);
    let zh_stdin = report::node_text_for_ui(&rec_stdin, true, true);
    let en_stdin = report::node_text_for_ui(&rec_stdin, true, false);
    assert!(zh_stdin.contains("· g1_status"), "{zh_stdin}");
    assert!(zh_stdin.contains("仅日志"), "{zh_stdin}");
    assert!(en_stdin.contains("Log only"), "{en_stdin}");
}

#[test]
fn ui_live_node_text_shows_rate_and_queue_backlog_honestly() {
    use dorobot_studio_core::live_status::{parse_snapshot, LiveRun};
    use std::time::Instant;

    let now = Instant::now();
    // Coordinator mode with real rate & pending_messages=4
    let coord_snap = parse_snapshot(
        r#"{"schema":"dorobot-live-status/2","host":"tdpi","state":"streaming","runs":[{"dataflow_id":"flow-coord","events":20,"nodes":[{"node_id":"g1_status","events":20,"status":"Running","input_rate_hz":10.0,"pending_messages":4}]}]}"#,
    )
    .unwrap();
    let mut coord_run = LiveRun::new();
    coord_run.begin("robot-g1-01@192.168.1.100:7447", now);
    coord_run.refresh_snapshot_run(&coord_snap.runs[0], now);

    let rec_coord = record::from_live(&coord_run);
    let zh_coord = report::node_text_for_ui(&rec_coord, true, true);
    let en_coord = report::node_text_for_ui(&rec_coord, true, false);
    assert!(zh_coord.contains("速率 10.0/s"), "{zh_coord}");
    assert!(zh_coord.contains("积压 4"), "{zh_coord}");
    assert!(en_coord.contains("rate 10.0/s"), "{en_coord}");
    assert!(en_coord.contains("queue 4"), "{en_coord}");

    // Stdin-only mode: rate present, pending_messages absent -> honestly renders 积压 — / queue —
    let stdin_snap = parse_snapshot(
        r#"{"schema":"dorobot-live-status/2","host":"tdpi","state":"streaming","runs":[{"dataflow_id":"flow-stdin","events":20,"nodes":[{"node_id":"g1_status","events":20,"input_rate_hz":9.8}]}]}"#,
    )
    .unwrap();
    let mut stdin_run = LiveRun::new();
    stdin_run.begin("robot-g1-01@192.168.1.100:7447", now);
    stdin_run.refresh_snapshot_run(&stdin_snap.runs[0], now);

    let rec_stdin = record::from_live(&stdin_run);
    let zh_stdin = report::node_text_for_ui(&rec_stdin, true, true);
    let en_stdin = report::node_text_for_ui(&rec_stdin, true, false);
    assert!(zh_stdin.contains("速率 9.8/s"), "{zh_stdin}");
    assert!(zh_stdin.contains("积压 —"), "{zh_stdin}");
    assert!(en_stdin.contains("rate 9.8/s"), "{en_stdin}");
    assert!(en_stdin.contains("queue —"), "{en_stdin}");
}
