//! `dorobot-run-record/1` 7 文件导出目录完整性加载与 `artifacts.json` 全量兄弟文件字节/SHA-256 核验。
//!
//! 对齐 `dorobot status --export`（`dorobot/diagnostics/cli.py`）正式写出格式：
//! `artifacts.json` 为最后写出的 JSON 对象，将目录内每个兄弟文件（必选 6 文件
//! `commands.json`、`dora-version.txt`、`logs.txt`、`meta.json`、`nodes.txt`、`summary.json`，
//! 以及可选 `*.err`）映射为 `{"sha256": "<64位十六进制摘要>", "bytes": <精确字节长度>}`。
//!
//! - 默认必跑测试（无 `#[ignore]`）：**完全独立于外部环境变量**（绝不读取 `F071_BOARD_RECORD_DIR`），
//!   覆盖 7 文件真实摘要/长度正向校验、缺项（如 `artifacts.json` 漏记 `logs.txt` 或仅 1 项）
//!   完整性拒绝、以及 1 字节内容篡改 / `bytes` 失配反向拒绝；
//! - 显式跨机校验入口 `verify_external_board_record_dir`（`#[ignore]`）：读取
//!   `F071_BOARD_RECORD_DIR`，调用 [`dorobot_plugin_node_status::record::load`] 并对
//!   `artifacts.json` 执行全量完整性、字节长度与 SHA-256 核验。

use dorobot_plugin_node_status::{
    record::{self, NodeHealth, EXPECTED_FILES, RECORD_SCHEMA},
    report,
};
use serde_json::{json, Map, Value};
use std::{
    collections::BTreeSet,
    env, fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

static FIXTURE_SEQ: AtomicUsize = AtomicUsize::new(0);

/// `dorobot-run-record/1` 除 `artifacts.json` 自身外必须在 `artifacts.json` 中完整登记的 6 个必选兄弟文件。
const REQUIRED_MANIFEST_SIBLINGS: [&str; 6] = [
    "commands.json",
    "dora-version.txt",
    "logs.txt",
    "meta.json",
    "nodes.txt",
    "summary.json",
];

/// 纯 Rust 标准 FIPS 180-4 SHA-256 实现（仅用于测试核验 `artifacts.json`，零第三方依赖变更）。
fn sha256_hex(data: &[u8]) -> String {
    const K: [u32; 64] = [
        0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
        0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
        0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
        0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
        0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
        0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
        0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
        0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
        0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
        0xc67178f2,
    ];

    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];

    let bit_len = (data.len() as u64) * 8;
    let mut padded = Vec::with_capacity((data.len() + 9).div_ceil(64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.as_chunks::<64>().0 {
        let mut w = [0u32; 64];
        for (i, &word) in chunk.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(word);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let mut a = h[0];
        let mut b = h[1];
        let mut c = h[2];
        let mut d = h[3];
        let mut e = h[4];
        let mut f = h[5];
        let mut g = h[6];
        let mut hh = h[7];

        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = hh
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            hh = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        h[0] = h[0].wrapping_add(a);
        h[1] = h[1].wrapping_add(b);
        h[2] = h[2].wrapping_add(c);
        h[3] = h[3].wrapping_add(d);
        h[4] = h[4].wrapping_add(e);
        h[5] = h[5].wrapping_add(f);
        h[6] = h[6].wrapping_add(g);
        h[7] = h[7].wrapping_add(hh);
    }

    let mut out = String::with_capacity(64);
    for word in h {
        use std::fmt::Write;
        let _ = write!(&mut out, "{word:08x}");
    }
    out
}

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

        // 按文件名顺序写入 6 个兄弟文件，最后生成精确匹配 `dorobot-run-record/1`
        // (`{"sha256": "<64-char hex>", "bytes": <u64>}`) 的 `artifacts.json`。
        let payload_files: [(&str, &str); 6] = [
            (
                "commands.json",
                r#"[
  {"name": "dora-version", "returncode": 0, "timed_out": false, "error_kind": null},
  {"name": "nodes", "returncode": 0, "timed_out": false, "error_kind": null},
  {"name": "logs", "returncode": 0, "timed_out": false, "error_kind": null}
]"#,
            ),
            ("dora-version.txt", "dora-cli 1.1.0\n"),
            (
                "logs.txt",
                concat!(
                    "12:04:31 stdout sensor_source: [sensor_source] emitted 3-stream frames\n",
                    "12:04:32 stdout sensorsync_align3: [align3] aligned_triples=41 max_skew_ms=7.0\n",
                    "12:04:33 stdout telemetry_sink: [sink] status=ok summary_written=true\n",
                ),
            ),
            (
                "meta.json",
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
            ),
            (
                "nodes.txt",
                concat!(
                    r#"{"node":"sensor_source","status":"Running","pid":"237849","cpu":"0.5%","memory":"99 MB","restarts":"0"}"#,
                    "\n",
                    r#"{"node":"sensorsync_align3","status":"Running","pid":"237851","cpu":"0.8%","memory":"102 MB","restarts":"0"}"#,
                    "\n",
                    r#"{"node":"telemetry_sink","status":"Running","pid":"237852","cpu":"0.2%","memory":"86 MB","restarts":"0"}"#,
                    "\n",
                ),
            ),
            (
                "summary.json",
                r#"{
  "capture_status": "ok",
  "run_outcome": "not_evaluated",
  "run_outcome_note": "the exporter captures node/log query output; it never infers a dataflow pass/fail.",
  "failed_commands": [],
  "commands": ["dora-version", "nodes", "logs"],
  "complete": true
}"#,
            ),
        ];

        let mut artifacts_manifest = Map::new();
        for (name, content) in payload_files {
            let bytes = content.as_bytes();
            fs::write(dir.join(name), bytes).unwrap();
            let size = bytes.len() as u64;
            let digest = sha256_hex(bytes);
            artifacts_manifest.insert(
                name.to_string(),
                json!({
                    "sha256": digest,
                    "bytes": size,
                }),
            );
        }

        fs::write(
            dir.join("artifacts.json"),
            serde_json::to_string_pretty(&Value::Object(artifacts_manifest)).unwrap() + "\n",
        )
        .unwrap();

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

/// 严格核验 `dorobot-run-record/1` 的 `artifacts.json` 清单完整性与每个条目的真实字节长度、SHA-256 摘要：
///
/// 1. 完整性（completeness）：6 个必选兄弟文件（`commands.json`、`dora-version.txt`、`logs.txt`、
///    `meta.json`、`nodes.txt`、`summary.json`）以及目录内所有实际存在的兄弟常规文件（如可选 `*.err`，
///    除 `artifacts.json` 自身外）都必须完整出现在 `artifacts.json` 中；漏记任一文件或单条目残缺清单立即失败。
/// 2. 精确度（authenticity）：每个条目必须提供与磁盘实际字节数一致的 `bytes`（兼容 `size_bytes` 回退；
///    若两者并存则必须相等）以及 64 位十六进制 `sha256`，并与磁盘文件重新计算的 SHA-256 完全一致。
fn verify_artifacts_manifest(dir: &Path) -> Result<usize, String> {
    let manifest_path = dir.join("artifacts.json");
    let raw = fs::read_to_string(&manifest_path)
        .map_err(|err| format!("读取 artifacts.json 失败: {err}"))?;
    let parsed: Value = serde_json::from_str(&raw)
        .map_err(|err| format!("解析 artifacts.json 失败: {err}"))?;
    let map = parsed
        .as_object()
        .ok_or_else(|| "artifacts.json 顶层必须是 JSON 对象".to_string())?;
    if map.is_empty() {
        return Err("artifacts.json 不得为空".to_string());
    }

    let missing_required: Vec<&str> = REQUIRED_MANIFEST_SIBLINGS
        .iter()
        .copied()
        .filter(|req| !map.contains_key(*req))
        .collect();
    if !missing_required.is_empty() {
        return Err(format!(
            "artifacts.json 完整性校验失败，缺少必选兄弟文件条目: {missing_required:?}"
        ));
    }

    let mut disk_siblings = BTreeSet::new();
    let entries = fs::read_dir(dir).map_err(|err| format!("遍历导出目录失败: {err}"))?;
    for entry in entries {
        let entry = entry.map_err(|err| format!("读取目录项失败: {err}"))?;
        let file_type = entry
            .file_type()
            .map_err(|err| format!("读取目录项类型失败: {err}"))?;
        if !file_type.is_file() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name == "artifacts.json" {
            continue;
        }
        disk_siblings.insert(name);
    }
    let unlisted_siblings: Vec<String> = disk_siblings
        .into_iter()
        .filter(|sib| !map.contains_key(sib))
        .collect();
    if !unlisted_siblings.is_empty() {
        return Err(format!(
            "artifacts.json 完整性校验失败，磁盘存在未登记的兄弟文件: {unlisted_siblings:?}"
        ));
    }

    for (rel_name, entry) in map {
        if rel_name.is_empty()
            || rel_name == "."
            || rel_name == ".."
            || rel_name == "artifacts.json"
            || rel_name.contains('/')
            || rel_name.contains('\\')
        {
            return Err(format!("artifacts.json 含非法相对文件名: {rel_name}"));
        }
        let meta = entry
            .as_object()
            .ok_or_else(|| format!("artifacts.json[{rel_name}] 必须是对象"))?;

        let bytes_opt = meta.get("bytes").and_then(Value::as_u64);
        let size_bytes_opt = meta.get("size_bytes").and_then(Value::as_u64);
        let expected_size = match (bytes_opt, size_bytes_opt) {
            (Some(b), Some(s)) if b != s => {
                return Err(format!(
                    "artifacts.json[{rel_name}] bytes({b}) 与 size_bytes({s}) 不一致"
                ));
            }
            (Some(b), _) => b,
            (None, Some(s)) => s,
            (None, None) => {
                return Err(format!(
                    "artifacts.json[{rel_name}] 缺少 bytes（或兼容 size_bytes）整数字段"
                ));
            }
        };

        let expected_sha = meta
            .get("sha256")
            .and_then(Value::as_str)
            .ok_or_else(|| format!("artifacts.json[{rel_name}] 缺少字符串字段 sha256"))?;
        if expected_sha.len() != 64 || !expected_sha.chars().all(|ch| ch.is_ascii_hexdigit()) {
            return Err(format!(
                "artifacts.json[{rel_name}].sha256 不是合法的 64 位十六进制摘要: {expected_sha}"
            ));
        }

        let file_bytes = fs::read(dir.join(rel_name))
            .map_err(|err| format!("读取清单登记文件 {rel_name} 失败: {err}"))?;
        let actual_size = file_bytes.len() as u64;
        if actual_size != expected_size {
            return Err(format!(
                "文件 {rel_name} 字节数不匹配: artifacts.json 登记 {expected_size}, 磁盘实际 {actual_size}"
            ));
        }

        let actual_sha = sha256_hex(&file_bytes);
        if !actual_sha.eq_ignore_ascii_case(expected_sha) {
            return Err(format!(
                "文件 {rel_name} SHA-256 不匹配: artifacts.json 登记 {expected_sha}, 磁盘实际 {actual_sha}"
            ));
        }
    }

    Ok(map.len())
}

fn verify_board_record_dir(dir: &Path) -> Result<Value, String> {
    let loaded =
        record::load(dir).map_err(|err| format!("加载板端导出目录 {} 失败: {err}", dir.display()))?;
    if loaded.schema.as_deref() != Some(RECORD_SCHEMA) {
        return Err(format!(
            "schema 必须为 {RECORD_SCHEMA}, 实际为 {:?}",
            loaded.schema
        ));
    }
    if loaded.present.len() != EXPECTED_FILES.len() || !loaded.missing.is_empty() {
        return Err(format!(
            "7 类标准导出文件不齐全: present={:?}, missing={:?}",
            loaded.present, loaded.missing
        ));
    }
    if !loaded.warnings.is_empty() {
        return Err(format!(
            "板端标准导出目录产生了意外解析告警: {:?}",
            loaded.warnings
        ));
    }
    if loaded.complete != Some(true) {
        return Err(format!(
            "summary.json complete 必须为 true, 实际 {:?}",
            loaded.complete
        ));
    }
    if loaded.nodes.is_empty() {
        return Err("导出记录至少应包含 1 个节点".to_string());
    }

    let verified_artifacts = verify_artifacts_manifest(dir)?;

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

    Ok(json!({
        "studio_record_load_ok": true,
        "schema": loaded.schema,
        "hostname": loaded.hostname,
        "flow": loaded.flow,
        "dora_version": loaded.dora_version,
        "complete": loaded.complete,
        "present_files": loaded.present,
        "missing_files": loaded.missing,
        "warnings": loaded.warnings,
        "verified_artifact_entries": verified_artifacts,
        "parsed_log_lines": loaded.logs.len(),
        "nodes": nodes_json,
    }))
}

#[test]
fn sha256_matches_nist_vectors() {
    assert_eq!(
        sha256_hex(b""),
        "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
    );
    assert_eq!(
        sha256_hex(b"abc"),
        "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
    );
}

#[test]
fn seven_file_board_run_record_loads_cleanly() {
    // 默认必跑测试完全隔离于外部环境变量（不读取 F071_BOARD_RECORD_DIR）
    let fixture = SevenFileFixture::create_310b1_sample();
    let raw_manifest: Value =
        serde_json::from_str(&fs::read_to_string(fixture.path().join("artifacts.json")).unwrap())
            .unwrap();
    for sibling in REQUIRED_MANIFEST_SIBLINGS {
        let entry = raw_manifest[sibling]
            .as_object()
            .expect("manifest sibling object");
        assert!(
            entry.contains_key("bytes") && entry.contains_key("sha256"),
            "fixture must follow dorobot-run-record/1 {{sha256, bytes}} schema for {sibling}"
        );
        assert!(
            !entry.contains_key("size_bytes"),
            "primary dorobot-run-record/1 fixture uses `bytes`, not `size_bytes`"
        );
    }

    let summary = verify_board_record_dir(fixture.path()).expect("7-file fixture must verify");
    assert_eq!(summary["studio_record_load_ok"], true);
    assert_eq!(summary["dora_version"], "dora-cli 1.1.0");
    assert_eq!(summary["verified_artifact_entries"], 6);
    assert_eq!(summary["nodes"].as_array().unwrap().len(), 3);

    let loaded = record::load(fixture.path()).unwrap();
    assert!(loaded
        .nodes
        .iter()
        .all(|n| n.health() == NodeHealth::Running));
    assert!(report::source_line(&loaded).contains("Offline export"));
    assert!(report::failure_text(&loaded).contains("No node reports a failed status"));

    // 当目录中带可选 `*.err` 兄弟文件且已在 artifacts.json 中如实登记时，同样应校验通过
    let err_bytes = b"stderr warning: coordinator slow response\n";
    fs::write(fixture.path().join("logs.err"), err_bytes).unwrap();
    let mut extended = raw_manifest.as_object().unwrap().clone();
    extended.insert(
        "logs.err".to_string(),
        json!({
            "sha256": sha256_hex(err_bytes),
            "bytes": err_bytes.len() as u64,
        }),
    );
    fs::write(
        fixture.path().join("artifacts.json"),
        serde_json::to_string_pretty(&Value::Object(extended)).unwrap() + "\n",
    )
    .unwrap();
    let summary_with_err =
        verify_board_record_dir(fixture.path()).expect("7-file + listed logs.err must verify");
    assert_eq!(summary_with_err["verified_artifact_entries"], 7);
}

#[test]
fn incomplete_artifacts_manifest_missing_logs_txt_is_rejected() {
    // (i) 磁盘上 7 个文件都在，但 artifacts.json 漏记了 logs.txt -> 必须触发完整性校验失败
    let fixture_missing_logs = SevenFileFixture::create_310b1_sample();
    let manifest_path = fixture_missing_logs.path().join("artifacts.json");
    let mut manifest: Map<String, Value> =
        serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    manifest.remove("logs.txt");
    fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&Value::Object(manifest)).unwrap() + "\n",
    )
    .unwrap();

    let err = verify_board_record_dir(fixture_missing_logs.path()).unwrap_err();
    assert!(
        err.contains("完整性校验失败") && err.contains("logs.txt"),
        "missing logs.txt in artifacts.json must fail completeness check, got: {err}"
    );

    // 单条目残缺 artifacts.json（仅登记 dora-version.txt）同样必须失败
    let fixture_single = SevenFileFixture::create_310b1_sample();
    let single_manifest_path = fixture_single.path().join("artifacts.json");
    let full_map: Map<String, Value> =
        serde_json::from_str(&fs::read_to_string(&single_manifest_path).unwrap()).unwrap();
    let mut one_entry = Map::new();
    one_entry.insert(
        "dora-version.txt".to_string(),
        full_map["dora-version.txt"].clone(),
    );
    fs::write(
        &single_manifest_path,
        serde_json::to_string_pretty(&Value::Object(one_entry)).unwrap() + "\n",
    )
    .unwrap();
    let err_single = verify_board_record_dir(fixture_single.path()).unwrap_err();
    assert!(
        err_single.contains("完整性校验失败"),
        "1-entry manifest must fail completeness check, got: {err_single}"
    );

    // 磁盘存在未在 artifacts.json 登记的兄弟文件（例如未登记的 nodes.err）同样必须拒绝
    let fixture_unlisted = SevenFileFixture::create_310b1_sample();
    fs::write(fixture_unlisted.path().join("nodes.err"), b"unlisted stderr\n").unwrap();
    let err_unlisted = verify_board_record_dir(fixture_unlisted.path()).unwrap_err();
    assert!(
        err_unlisted.contains("未登记的兄弟文件") && err_unlisted.contains("nodes.err"),
        "unlisted sibling file on disk must fail completeness check, got: {err_unlisted}"
    );
}

#[test]
fn tampered_artifact_size_or_sha256_is_rejected() {
    // (ii-a) 1 字节同长度篡改文件内容（bytes 不变、sha256 改变）必须被检出
    let fixture_sha = SevenFileFixture::create_310b1_sample();
    let orig = fs::read(fixture_sha.path().join("dora-version.txt")).unwrap();
    let mut mutated = orig.clone();
    mutated[0] ^= 0x01;
    fs::write(fixture_sha.path().join("dora-version.txt"), &mutated).unwrap();
    let err_sha = verify_board_record_dir(fixture_sha.path()).unwrap_err();
    assert!(
        err_sha.contains("SHA-256 不匹配"),
        "expected SHA-256 mismatch error, got: {err_sha}"
    );

    // (ii-b) artifacts.json 登记了错误的 bytes 数值（文件内容未改，bytes + 1）必须被检出
    let fixture_wrong_bytes = SevenFileFixture::create_310b1_sample();
    let manifest_path = fixture_wrong_bytes.path().join("artifacts.json");
    let mut manifest: Map<String, Value> =
        serde_json::from_str(&fs::read_to_string(&manifest_path).unwrap()).unwrap();
    let orig_bytes = manifest["logs.txt"]["bytes"].as_u64().unwrap();
    manifest["logs.txt"]["bytes"] = json!(orig_bytes + 1);
    fs::write(
        &manifest_path,
        serde_json::to_string_pretty(&Value::Object(manifest)).unwrap() + "\n",
    )
    .unwrap();
    let err_wrong_bytes = verify_board_record_dir(fixture_wrong_bytes.path()).unwrap_err();
    assert!(
        err_wrong_bytes.contains("字节数不匹配") && err_wrong_bytes.contains("logs.txt"),
        "expected byte count mismatch for logs.txt, got: {err_wrong_bytes}"
    );

    // (ii-c) 磁盘文件追加内容导致实际字节数变化必须被检出
    let fixture_size = SevenFileFixture::create_310b1_sample();
    fs::write(
        fixture_size.path().join("dora-version.txt"),
        "dora-cli 1.1.0\nextra\n",
    )
    .unwrap();
    let err_size = verify_board_record_dir(fixture_size.path()).unwrap_err();
    assert!(
        err_size.contains("字节数不匹配"),
        "expected byte length mismatch error, got: {err_size}"
    );

    // (ii-d) 清单条目缺失 sha256 字段不得静默跳过，必须报错
    let fixture_no_sha = SevenFileFixture::create_310b1_sample();
    let no_sha_path = fixture_no_sha.path().join("artifacts.json");
    let mut no_sha_map: Map<String, Value> =
        serde_json::from_str(&fs::read_to_string(&no_sha_path).unwrap()).unwrap();
    no_sha_map["meta.json"]
        .as_object_mut()
        .unwrap()
        .remove("sha256");
    fs::write(
        &no_sha_path,
        serde_json::to_string_pretty(&Value::Object(no_sha_map)).unwrap() + "\n",
    )
    .unwrap();
    let err_no_sha = verify_board_record_dir(fixture_no_sha.path()).unwrap_err();
    assert!(
        err_no_sha.contains("缺少字符串字段 sha256"),
        "missing sha256 field must fail verification, got: {err_no_sha}"
    );
}

#[test]
#[ignore = "requires F071_BOARD_RECORD_DIR pointing to an exported board dorobot-run-record/1 directory"]
fn verify_external_board_record_dir() {
    let raw_dir = env::var("F071_BOARD_RECORD_DIR")
        .expect("set F071_BOARD_RECORD_DIR to the unpacked dorobot status --export directory");
    let summary = verify_board_record_dir(Path::new(raw_dir.trim()))
        .unwrap_or_else(|err| panic!("外部板端导出目录校验未通过: {err}"));
    if let Ok(report_path) = env::var("F071_BOARD_RECORD_REPORT_PATH") {
        if !report_path.trim().is_empty() {
            fs::write(
                report_path.trim(),
                serde_json::to_string_pretty(&summary).unwrap() + "\n",
            )
            .expect("write F071_BOARD_RECORD_REPORT_PATH");
        }
    }
    println!(
        "STUDIO_RECORD_LOAD_OK\n{}",
        serde_json::to_string_pretty(&summary).unwrap()
    );
    assert_eq!(summary["studio_record_load_ok"], true);
}
