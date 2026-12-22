#!/usr/bin/env python3
"""`arp_diagnostics_publisher.py` 单元测试：无需真板或真实 Zenoh 网络即可在 CI 100% 通过。"""

from __future__ import annotations

import json
import os
import sys
import unittest
from typing import Any, Callable
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import arp_diagnostics_publisher as pub  # noqa: E402


SAMPLE_NPU_SMI_310B1 = """\
+--------------------------------------------------------------------------------------------------------+
| npu-smi 23.0.0                   Version: 23.0.0                                                       |
+-------------------------------+-----------------+------------------------------------------------------+
| NPU     Name                  | Health          | Power(W)     Temp(C)           Hugepages-Usage(page) |
| Chip    Device                | Bus-Id          | AICore(%)    Memory-Usage(MB)                        |
+===============================+=================+======================================================+
| 0       310B1                 | OK              | 8.2          45                0    / 0              |
| 0       0000:00:00.0          | -               | 12           605  / 7557                             |
+===============================+=================+======================================================+
"""

SAMPLE_NPU_SMI_ALARM = """\
+--------------------------------------------------------------------------------------------------------+
| npu-smi 23.0.0                   Version: 23.0.0                                                       |
+-------------------------------+-----------------+------------------------------------------------------+
| NPU     Name                  | Health          | Power(W)     Temp(C)           Hugepages-Usage(page) |
| Chip    Device                | Bus-Id          | AICore(%)    Memory-Usage(MB)                        |
+===============================+=================+======================================================+
| 0       310B1                 | Alarm           | 8.2          92                0    / 0              |
| 0       0000:00:00.0          | -               | 0            605  / 7557                             |
+===============================+=================+======================================================+
"""

SAMPLE_MEMINFO = """\
MemTotal:       32396696 kB
MemFree:        28100000 kB
MemAvailable:   31437096 kB
"""


class _FakePayload:
    def __init__(self, data: bytes) -> None:
        self._data = data

    def to_bytes(self) -> bytes:
        return self._data


class _FakeSample:
    def __init__(self, key: str, data: bytes) -> None:
        self.key_expr = key
        self.payload = _FakePayload(data)


class _FakeQuery:
    def __init__(self, selector: str, parameters: Any = None) -> None:
        self.selector = selector
        self.parameters = parameters
        self.replies: list[tuple[str, bytes]] = []

    def reply(self, key: str, payload: bytes) -> None:
        self.replies.append((key, payload))


class _FakeHandle:
    def __init__(self, on_undeclare: Callable[[], None]) -> None:
        self.undeclared = False
        self._on_undeclare = on_undeclare

    def undeclare(self) -> None:
        if not self.undeclared:
            self.undeclared = True
            self._on_undeclare()


class _FakeLiveliness:
    def __init__(self, session: "_FakeZenohSession") -> None:
        self._session = session

    def declare_token(self, key: str) -> _FakeHandle:
        self._session.alive_tokens.add(key)
        return _FakeHandle(lambda: self._session.alive_tokens.discard(key))


class _FakeZenohSession:
    def __init__(self) -> None:
        self.puts: list[tuple[str, bytes]] = []
        self.subscribers: dict[str, Callable[[_FakeSample], None]] = {}
        self.queryables: dict[str, Callable[[_FakeQuery], None]] = {}
        self.alive_tokens: set[str] = set()
        self.closed = False

    def liveliness(self) -> _FakeLiveliness:
        return _FakeLiveliness(self)

    def put(self, key: str, payload: bytes) -> None:
        if isinstance(payload, str):
            payload = payload.encode("utf-8")
        self.puts.append((key, payload))

    def declare_subscriber(self, key: str, callback: Callable[[_FakeSample], None]) -> _FakeHandle:
        self.subscribers[key] = callback
        return _FakeHandle(lambda: self.subscribers.pop(key, None))

    def declare_queryable(self, key: str, callback: Callable[[_FakeQuery], None]) -> _FakeHandle:
        self.queryables[key] = callback
        return _FakeHandle(lambda: self.queryables.pop(key, None))

    def deliver_pub(self, key: str, obj: Any) -> None:
        cb = self.subscribers.get(key)
        if cb is not None:
            raw = obj if isinstance(obj, bytes) else json.dumps(obj).encode("utf-8")
            cb(_FakeSample(key, raw))

    def query(self, base_key: str, selector: str, parameters: Any = None) -> dict[str, Any]:
        cb = self.queryables[base_key]
        q = _FakeQuery(selector, parameters=parameters)
        cb(q)
        assert len(q.replies) == 1, f"expected 1 reply for {selector}, got {len(q.replies)}"
        reply_key, raw = q.replies[0]
        assert reply_key == base_key, f"reply key {reply_key} != {base_key}"
        return json.loads(raw.decode("utf-8"))

    def close(self) -> None:
        self.closed = True


class NpuAndMiddlewareHonestyTests(unittest.TestCase):
    def test_parse_npu_smi_310b1_ok_row(self) -> None:
        parsed = pub.parse_npu_smi_output(SAMPLE_NPU_SMI_310B1, returncode=0)
        self.assertTrue(parsed["available"])
        self.assertEqual(parsed["chip"], "Ascend310B1")
        self.assertEqual(parsed["temp_c"], 45.0)
        self.assertEqual(parsed["aicore_pct"], 12.0)
        self.assertEqual(parsed["mem_used_mb"], 605.0)

    def test_parse_npu_smi_rejects_empty_garbage_or_non_ok_health(self) -> None:
        # 非零退出码
        failed = pub.parse_npu_smi_output(SAMPLE_NPU_SMI_310B1, returncode=127)
        self.assertFalse(failed["available"])
        self.assertNotIn("chip", failed)

        # 空输出
        empty = pub.parse_npu_smi_output("   \n  ", returncode=0)
        self.assertFalse(empty["available"])
        self.assertNotIn("chip", empty)

        # 无关横幅或非芯片行：绝不伪造 Ascend310B1 与 0.0
        banner = pub.parse_npu_smi_output("driver warning | device not initialized\n", returncode=0)
        self.assertFalse(banner["available"])
        self.assertNotIn("chip", banner)
        self.assertNotIn("temp_c", banner)

        # 芯片健康列为 Alarm / Warning（非 OK）：必须 available=False
        alarm = pub.parse_npu_smi_output(SAMPLE_NPU_SMI_ALARM, returncode=0)
        self.assertFalse(alarm["available"])
        self.assertIn("Alarm", alarm["error"])
        self.assertNotIn("chip", alarm)

    def test_parse_meminfo_and_dora_flows(self) -> None:
        cpu_mem = pub.parse_meminfo_and_load(SAMPLE_MEMINFO, 3.1415)
        self.assertEqual(cpu_mem["cpu_load1"], 3.14)
        self.assertAlmostEqual(cpu_mem["mem_total_mb"], 31637.4, places=1)
        self.assertAlmostEqual(cpu_mem["mem_used_mb"], 937.1, places=1)

        # 仅有 flow UUID 而无节点列表：nodes_alive 必须为 0（绝不硬编码 1）
        only_uuid = json.dumps(
            {
                "name": "arp_310b1_live",
                "uuid": "01a296c5-b009-7fa5-9ddb-299246015f2c",
                "status": "Running",
            }
        )
        with mock.patch("subprocess.run") as m_run:
            m_run.side_effect = [
                mock.Mock(returncode=0, stdout="dora-cli 1.1.0\n"),
                mock.Mock(returncode=0, stdout=only_uuid),
                mock.Mock(returncode=1, stdout=""),
            ]
            mw = pub.probe_dora_middleware("arp_310b1_live")
        self.assertEqual(mw["dora_version"], "1.1.0")
        self.assertEqual(mw["flow_uuid"], "01a296c5-b009-7fa5-9ddb-299246015f2c")
        self.assertEqual(mw["nodes_alive"], 0)
        self.assertEqual(mw["nodes"], [])

    def test_probe_dora_middleware_unknown_and_exited_nodes_not_counted_alive(self) -> None:
        # 缺失 status 的节点标为 Unknown，Failed/Stopped 也不算 alive，只有 Running/Active 计入 nodes_alive
        status_json = json.dumps(
            {
                "nodes": [
                    {"node": "sensor_source", "status": "Running"},
                    {"node": "sensorsync_align3", "status": "Active"},
                    {"node": "telemetry_sink", "status": "Failed"},
                    {"node": "mystery_helper"},
                ]
            }
        )
        rows = pub.parse_dorobot_status_nodes(status_json)
        by_id = {r["node_id"]: r["status"] for r in rows}
        self.assertEqual(by_id["mystery_helper"], "Unknown")
        alive = [r["node_id"] for r in rows if pub.is_node_alive_status(r["status"])]
        self.assertEqual(alive, ["sensor_source", "sensorsync_align3"])


class DiagnosticsEngineTests(unittest.TestCase):
    def setUp(self) -> None:
        self.session = _FakeZenohSession()
        self.now = 1000.0
        self.current_node_rows = [
            {"node_id": "sensor_source", "status": "Running"},
            {"node_id": "sensorsync_align3", "status": "Running"},
            {"node_id": "telemetry_sink", "status": "Running"},
        ]
        self.current_flow_uuid: str | None = "01a296c5-b009-7fa5-9ddb-299246015f2c"

    def _make_engine(
        self,
        *,
        enable_drill_rpc: bool = False,
        drill_token: str | None = None,
        history_maxlen: int = 500,
    ) -> pub.ArpDiagnosticsEngine:
        engine = pub.ArpDiagnosticsEngine(
            session=self.session,
            robot_id="tdpi-g1-310b1",
            host_label="tdpi",
            flow_name="arp_310b1_live",
            history_maxlen=history_maxlen,
            enable_drill_rpc=enable_drill_rpc,
            drill_token=drill_token,
            npu_probe=lambda: pub.parse_npu_smi_output(SAMPLE_NPU_SMI_310B1, 0),
            cpu_mem_probe=lambda: pub.parse_meminfo_and_load(SAMPLE_MEMINFO, 2.5),
            middleware_probe=lambda flow, cached: {
                "dora_version": cached or "1.1.0",
                "flow_name": flow or "arp_310b1_live",
                "flow_uuid": self.current_flow_uuid,
                "node_rows": list(self.current_node_rows),
            },
            arp_version_probe=lambda: "0.2.0a2",
            clock=lambda: self.now,
        )
        engine.start()
        return engine

    def test_default_read_only_never_subscribes_cmd_and_never_fabricates_logs(self) -> None:
        engine = self._make_engine(enable_drill_rpc=False)
        try:
            # 默认纯只读：绝不订阅 cmd/request
            self.assertNotIn("robot/tdpi-g1-310b1/cmd/request", self.session.subscribers)

            sample = engine.collect_and_publish_metrics()
            self.assertEqual(sample["ts_s"], 1000.0)
            self.assertEqual(sample["layers"]["middleware"]["nodes_alive"], 3)
            self.assertEqual(sample["layers"]["driver"]["arp_sdk_version"], "0.2.0a2")

            # 采集指标绝不伪造任何 dviz/<id>/f072/logs 消息，且快照 events 诚实为 0
            log_puts = [raw for key, raw in self.session.puts if key == "dviz/tdpi-g1-310b1/f072/logs"]
            self.assertEqual(log_puts, [])

            snap = self.session.query(
                "dviz/tdpi-g1-310b1/f072/snapshot",
                "dviz/tdpi-g1-310b1/f072/snapshot",
            )
            self.assertEqual(len(snap["runs"]), 1)
            self.assertEqual(snap["runs"][0]["dataflow_id"], "01a296c5-b009-7fa5-9ddb-299246015f2c")
            self.assertEqual(snap["runs"][0]["events"], 0)
            self.assertTrue(all(n["events"] == 0 for n in snap["runs"][0]["nodes"]))

            # 当节点退出（变成 Stopped / 消失）后，下次采样必须更新 nodes_alive，绝不把已退出节点继续算 alive
            self.current_node_rows = [
                {"node_id": "sensor_source", "status": "Running"},
                {"node_id": "sensorsync_align3", "status": "Stopped"},
            ]
            self.now = 1001.0
            sample2 = engine.collect_and_publish_metrics()
            self.assertEqual(sample2["layers"]["middleware"]["nodes_alive"], 1)
            self.assertEqual(sample2["layers"]["middleware"]["nodes"], ["sensor_source"])

            snap2 = self.session.query(
                "dviz/tdpi-g1-310b1/f072/snapshot",
                "dviz/tdpi-g1-310b1/f072/snapshot",
            )
            # 无日志记录且已消失的 telemetry_sink 不留在活跃节点列表里
            snap_node_ids = [n["node_id"] for n in snap2["runs"][0]["nodes"]]
            self.assertNotIn("telemetry_sink", snap_node_ids)
        finally:
            engine.close()

    def test_real_logs_and_canonical_dataflow_id_never_split_runs(self) -> None:
        # 启动时尚未从 dora list 拿到 UUID，随后真实 JSON 日志带来权威 UUID：不得分裂出 flow_name 与 UUID 两条 run
        self.current_flow_uuid = None
        self.current_node_rows = []
        engine = self._make_engine(enable_drill_rpc=False)
        try:
            engine.collect_and_publish_metrics()
            snap_before = self.session.query(
                "dviz/tdpi-g1-310b1/f072/snapshot",
                "dviz/tdpi-g1-310b1/f072/snapshot",
            )
            self.assertEqual(snap_before["runs"], [])

            real_dora_line = json.dumps(
                {
                    "dataflow_id": "01a296c5-b009-7fa5-9ddb-299246015f2c",
                    "node_id": "sensor_source",
                    "level": "INFO",
                    "target": "node",
                    "message": "[sensor_source] emitted frame 1",
                    "timestamp": "2026-12-21T04:04:36Z",
                }
            )
            self.assertTrue(engine.accept_dora_json_line(real_dora_line))

            # 后续若 poll_dora_logs 用 flow_name 转发，也必须归并到已锁定的权威 UUID
            forwarded = engine.poll_and_forward_dora_logs(
                lambda _target: ["12:04:37 stdout telemetry_sink: [sink] ack frame 1"]
            )
            self.assertEqual(forwarded, 1)
            # 重复抓到同一行不会重复转发
            self.assertEqual(
                engine.poll_and_forward_dora_logs(
                    lambda _target: ["12:04:37 stdout telemetry_sink: [sink] ack frame 1"]
                ),
                0,
            )

            snap_after = self.session.query(
                "dviz/tdpi-g1-310b1/f072/snapshot",
                "dviz/tdpi-g1-310b1/f072/snapshot",
            )
            self.assertEqual(len(snap_after["runs"]), 1)
            self.assertEqual(snap_after["runs"][0]["dataflow_id"], "01a296c5-b009-7fa5-9ddb-299246015f2c")
            self.assertEqual(snap_after["runs"][0]["events"], 2)
        finally:
            engine.close()

    def test_history_query_supports_semicolon_and_ampersand_and_preserves_count_invariant(self) -> None:
        engine = self._make_engine(enable_drill_rpc=False, history_maxlen=4)
        try:
            for ts in (1000.0, 1010.0, 1020.0, 1030.0, 1040.0):
                self.now = ts
                engine.collect_and_publish_metrics()

            # 1) Zenoh 1.x 标准 `;` 分隔查询 + limit=1 截断：count 必须等于 len(items) == 1，total_matched == 2，truncated == True
            hit_semi = self.session.query(
                "robot/tdpi-g1-310b1/diagnostics/history",
                "robot/tdpi-g1-310b1/diagnostics/history?device_id=tdpi-g1-310b1;start_ts=1015;end_ts=1035;limit=1",
            )
            self.assertEqual(hit_semi["device_id"], "tdpi-g1-310b1")
            self.assertEqual(hit_semi["count"], 1)
            self.assertEqual(len(hit_semi["items"]), 1)
            self.assertEqual(hit_semi["total_matched"], 2)
            self.assertTrue(hit_semi["truncated"])
            self.assertEqual(hit_semi["items"][0]["ts_s"], 1030.0)

            # 2) 环形缓冲淘汰边界检测：1000.0 已被淘汰，查询 [990, 1045] 必须标明 truncated=True 且 count == len(items) == 4
            ring_trunc = self.session.query(
                "robot/tdpi-g1-310b1/diagnostics/history",
                "robot/tdpi-g1-310b1/diagnostics/history?device_id=tdpi-g1-310b1;start_ts=990;end_ts=1045",
            )
            self.assertEqual(ring_trunc["count"], 4)
            self.assertEqual(len(ring_trunc["items"]), 4)
            self.assertTrue(ring_trunc["truncated"])

            # 3) 兼容 `&` 分隔符与异设备 0 条过滤
            other_amp = self.session.query(
                "robot/tdpi-g1-310b1/diagnostics/history",
                "robot/tdpi-g1-310b1/diagnostics/history?device_id=nonexistent-bot&start_ts=0&end_ts=99999",
            )
            self.assertEqual(other_amp["count"], 0)
            self.assertEqual(other_amp["total_matched"], 0)
            self.assertFalse(other_amp["truncated"])
            self.assertEqual(other_amp["items"], [])
        finally:
            engine.close()

    def test_opt_in_drill_rpc_enforces_exact_target_token_and_foreign_verb_silence(self) -> None:
        engine = self._make_engine(enable_drill_rpc=True, drill_token="secret-drill-42")
        try:
            def cmd_responses() -> list[dict[str, Any]]:
                return [
                    json.loads(raw.decode("utf-8"))
                    for key, raw in self.session.puts
                    if key == "robot/tdpi-g1-310b1/cmd/response"
                ]

            # 1) 空 target、缺失 target、异设备 target、以及一切非演练 verb 必须 100% 静默忽略、0 回包
            for ignored in (
                {"request_id": "r0", "verb": "diagnostics.disconnect_live", "auth": {"token": "secret-drill-42"}},
                {"request_id": "r1", "target": "", "verb": "diagnostics.disconnect_live", "auth": {"token": "secret-drill-42"}},
                {"request_id": "r2", "target": "other-robot", "verb": "diagnostics.disconnect_live", "auth": {"token": "secret-drill-42"}},
                {"request_id": "r3", "target": "tdpi-g1-310b1", "verb": "lease.claim", "args": {}},
                {"request_id": "r4", "target": "tdpi-g1-310b1", "verb": "estop.trigger", "args": {}},
            ):
                self.session.deliver_pub("robot/tdpi-g1-310b1/cmd/request", ignored)
            self.assertEqual(cmd_responses(), [])
            self.assertIn("dviz/tdpi-g1-310b1/f072/alive", self.session.alive_tokens)

            # 2) target 匹配但缺少/错误 drill_token：拒绝执行，通道保持 streaming
            self.session.deliver_pub(
                "robot/tdpi-g1-310b1/cmd/request",
                {"request_id": "bad-tok", "target": "tdpi-g1-310b1", "verb": "diagnostics.disconnect_live", "args": {"drill_token": "wrong"}},
            )
            resps = cmd_responses()
            self.assertEqual(len(resps), 1)
            self.assertFalse(resps[0]["ok"])
            self.assertEqual(resps[0]["code"], "E_UNAUTHORIZED")
            self.assertEqual(engine.live_state, "streaming")
            self.assertIn("dviz/tdpi-g1-310b1/f072/alive", self.session.alive_tokens)

            # 3) 携带正确 auth.token 执行断连演练 -> ended，撤销存活令牌
            self.session.deliver_pub(
                "robot/tdpi-g1-310b1/cmd/request",
                {
                    "request_id": "disc-ok",
                    "target": "tdpi-g1-310b1",
                    "verb": "diagnostics.disconnect_live",
                    "auth": {"token": "secret-drill-42"},
                },
            )
            self.assertEqual(engine.live_state, "ended")
            self.assertNotIn("dviz/tdpi-g1-310b1/f072/alive", self.session.alive_tokens)

            # 4) 携带正确 args.drill_token 执行重连演练 -> streaming，且绝不伪造节点日志
            logs_before = [raw for key, raw in self.session.puts if key == "dviz/tdpi-g1-310b1/f072/logs"]
            self.session.deliver_pub(
                "robot/tdpi-g1-310b1/cmd/request",
                {
                    "request_id": "rec-ok",
                    "target": "tdpi-g1-310b1",
                    "verb": "diagnostics.reconnect_live",
                    "args": {"drill_token": "secret-drill-42"},
                },
            )
            self.assertEqual(engine.live_state, "streaming")
            self.assertIn("dviz/tdpi-g1-310b1/f072/alive", self.session.alive_tokens)
            logs_after = [raw for key, raw in self.session.puts if key == "dviz/tdpi-g1-310b1/f072/logs"]
            self.assertEqual(logs_after, logs_before)
        finally:
            engine.close()


if __name__ == "__main__":
    unittest.main()
