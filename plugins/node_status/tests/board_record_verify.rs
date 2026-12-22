//! `dorobot-run-record/1` 7 文件导出目录完整性加载与 `artifacts.json` 字节/SHA-256 核验。
//!
//! - 默认必跑测试 `seven_file_board_run_record_loads_cleanly` 与
//!   `tampered_artifact_size_or_sha256_is_rejected`：**完全独立于外部环境变量**
//!   （绝不读取 `F071_BOARD_RECORD_DIR`），保证任意宿主 shell 环境下 100% 可复现；
//! - 显式跨机校验入口 `verify_external_board_record_dir`（`#[ignore]`）：读取
//!   `F071_BOARD_RECORD_DIR`，调用 [`dorobot_plugin_node_status::record::load`] 并逐文件
//!   核对 `artifacts.json` 登记的 `size_bytes`/`bytes` 与 `sha256` 与磁盘真实文件一致。

use dorobot_plugin_node_status::{
    record::{self, NodeHealth, EXPECTED_FILES, RECORD_SCHEMA},
    report,
};
use serde_json::{json, Map, Value};
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

static FIXTURE_SEQ: AtomicUsize = AtomicUsize::new(0);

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
    let mut padded = Vec::with_capacity(((data.len() + 9 + 63) / 64) * 64);
    padded.extend_from_slice(data);
    padded.push(0x80);
    while (padded.len() % 64) != 56 {
        padded.push(0x00);
    }
    padded.extend_from_slice(&bit_len.to_be_bytes());

    for chunk in padded.chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in chunk.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes([word[0], word[1], word[2], word[3]]);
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

        let payload_files: [(&str, &str); 6] = [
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
                "logs.txt",
                concat!(
                    "12:04:31 stdout sensor_source: [sensor_source] emitted 3-stream frames\n",
                    "12:04:32 stdout sensorsync_align3: [align3] aligned_triples=41 max_skew_ms=7.0\n",
                    "12:04:33 stdout telemetry_sink: [sink] status=ok summary_written=true\n",
                ),
            ),
            (
                "commands.json",
                r#"[
  {"name": "dora-version", "returncode": 0, "timed_out": false, "error_kind": null},
  {"name": "nodes", "returncode": 0, "timed_out": false, "error_kind": null},
  {"name": "logs", "returncode": 0, "timed_out": false, "error_kind": null}
]"#,
            ),
            ("dora-version.txt", "dora-cli 1.1.0\n"),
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
                    "size_bytes": size,
                    "bytes": size,
                    "sha256": digest,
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

/// 逐文件校验 `artifacts.json` 登记的 `size_bytes`/`bytes`（及存在时的 `sha256`）与磁盘真实文件一致。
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

    for (rel_name, entry) in map {
        if rel_name.is_empty()
            || rel_name == "."
            || rel_name == ".."
            || rel_name.contains('/')
            || rel_name.contains('\\')
        {
            return Err(format!("artifacts.json 含非法相对文件名: {rel_name}"));
        }
        let meta = entry
            .as_object()
            .ok_or_else(|| format!("artifacts.json[{rel_name}] 必须是对象"))?;

        let size_bytes_opt = meta.get("size_bytes").and_then(Value::as_u64);
        let bytes_opt = meta.get("bytes").and_then(Value::as_u64);
        let expected_size = match (size_bytes_opt, bytes_opt) {
            (Some(a), Some(b)) if a != b => {
                return Err(format!(
                    "artifacts.json[{rel_name}] size_bytes({a}) 与 bytes({b}) 不一致"
                ));
            }
            (Some(a), _) => a,
            (None, Some(b)) => b,
            (None, None) => {
                return Err(format!(
                    "artifacts.json[{rel_name}] 缺少 size_bytes / bytes 字段"
                ));
            }
        };

        let file_bytes = fs::read(dir.join(rel_name))
            .map_err(|err| format!("读取清单登记文件 {rel_name} 失败: {err}"))?;
        let actual_size = file_bytes.len() as u64;
        if actual_size != expected_size {
            return Err(format!(
                "文件 {rel_name} 字节数不匹配: artifacts.json 登记 {expected_size}, 磁盘实际 {actual_size}"
            ));
        }

        if let Some(sha_val) = meta.get("sha256") {
            let expected_sha = sha_val
                .as_str()
                .ok_or_else(|| format!("artifacts.json[{rel_name}].sha256 必须是字符串"))?;
            let actual_sha = sha256_hex(&file_bytes);
            if !actual_sha.eq_ignore_ascii_case(expected_sha) {
                return Err(format!(
                    "文件 {rel_name} SHA-256 不匹配: artifacts.json 登记 {expected_sha}, 磁盘实际 {actual_sha}"
                ));
            }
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
        return Err(format!("summary.json complete 必须为 true, 实际 {:?}", loaded.complete));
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
}

#[test]
fn tampered_artifact_size_or_sha256_is_rejected() {
    // 1) 同长度篡改文件内容（size 不变、sha256 改变）必须被检出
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

    // 2) 追加内容导致字节数变化必须被检出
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
