#!/usr/bin/env python3
"""`arp_diagnostics_publisher.py` 单元测试：无需真板或真实 Zenoh 网络即可在 CI 100% 通过。"""

from __future__ import annotations

import json
import os
import sys
import unittest
from typing import Any, Callable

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
    def __init__(self, selector: str) -> None:
        self.selector = selector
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

    def query(self, base_key: str, selector: str) -> dict[str, Any]:
        cb = self.queryables[base_key]
        q = _FakeQuery(selector)
        cb(q)
        assert len(q.replies) == 1, f"expected 1 reply for {selector}, got {len(q.replies)}"
        reply_key, raw = q.replies[0]
        assert reply_key == base_key, f"reply key {reply_key} != {base_key}"
        return json.loads(raw.decode("utf-8"))

    def close(self) -> None:
        self.closed = True


class NpuAndSystemParsingTests(unittest.TestCase):
    def test_parse_npu_smi_310b1_output(self) -> None:
        parsed = pub.parse_npu_smi_output(SAMPLE_NPU_SMI_310B1, returncode=0)
        self.assertTrue(parsed["available"])
        self.assertEqual(parsed["chip"], "Ascend310B1")
        self.assertEqual(parsed["temp_c"], 45.0)
        self.assertEqual(parsed["aicore_pct"], 12.0)
        self.assertEqual(parsed["mem_used_mb"], 605.0)

    def test_parse_npu_smi_failure_marks_unavailable(self) -> None:
        parsed = pub.parse_npu_smi_output("", returncode=127)
        self.assertFalse(parsed["available"])
        self.assertIn("127", parsed["error"])

    def test_parse_meminfo_and_dora_list(self) -> None:
        cpu_mem = pub.parse_meminfo_and_load(SAMPLE_MEMINFO, 3.1415)
        self.assertEqual(cpu_mem["cpu_load1"], 3.14)
        self.assertAlmostEqual(cpu_mem["mem_total_mb"], 31637.4, places=1)
        self.assertAlmostEqual(cpu_mem["mem_used_mb"], 937.1, places=1)

        dora_ndjson = json.dumps(
            {
                "name": "arp_310b1_live",
                "uuid": "01a296c5-b009-7fa5-9ddb-299246015f2c",
                "status": "Running",
                "nodes": ["sensor_source", "sensorsync_align3", "telemetry_sink"],
            }
        )
        name, uuid, nodes = pub.parse_dora_flows_json(dora_ndjson, "arp_310b1_live")
        self.assertEqual(name, "arp_310b1_live")
        self.assertEqual(uuid, "01a296c5-b009-7fa5-9ddb-299246015f2c")
        self.assertEqual(nodes, ["sensor_source", "sensorsync_align3", "telemetry_sink"])


class DiagnosticsEngineTests(unittest.TestCase):
    def setUp(self) -> None:
        self.session = _FakeZenohSession()
        self.now = 1000.0
        self.engine = pub.ArpDiagnosticsEngine(
            session=self.session,
            robot_id="tdpi-g1-310b1",
            host_label="tdpi",
            flow_name="arp_310b1_live",
            npu_probe=lambda: pub.parse_npu_smi_output(SAMPLE_NPU_SMI_310B1, 0),
            cpu_mem_probe=lambda: pub.parse_meminfo_and_load(SAMPLE_MEMINFO, 2.5),
            middleware_probe=lambda flow, cached: {
                "dora_version": cached or "1.1.0",
                "flow_name": flow or "arp_310b1_live",
                "flow_uuid": "01a296c5-b009-7fa5-9ddb-299246015f2c",
                "nodes_alive": 3,
                "nodes": ["sensor_source", "sensorsync_align3", "telemetry_sink"],
            },
            arp_version_probe=lambda: "0.2.0a2",
            clock=lambda: self.now,
        )
        self.engine.start()

    def tearDown(self) -> None:
        self.engine.close()

    def test_four_layer_metrics_and_live_snapshot_published(self) -> None:
        self.session.deliver_pub(
            "robot/tdpi-g1-310b1/state",
            {
                "payload": {
                    "state": "HOLDING",
                    "executed_counts": {"motion": 2, "nav": 1, "total": 3},
                }
            },
        )
        sample = self.engine.collect_and_publish_metrics(emit_heartbeat_log=True)

        self.assertEqual(sample["ts_s"], 1000.0)
        self.assertEqual(sample["device_id"], "tdpi-g1-310b1")
        self.assertEqual(sample["host"], "tdpi")

        layers = sample["layers"]
        self.assertTrue(layers["hardware"]["npu"]["available"])
        self.assertEqual(layers["hardware"]["npu"]["temp_c"], 45.0)
        self.assertEqual(layers["middleware"]["dora_version"], "1.1.0")
        self.assertEqual(layers["middleware"]["nodes_alive"], 3)
        self.assertEqual(layers["driver"]["arp_sdk_version"], "0.2.0a2")
        self.assertEqual(layers["driver"]["robot_state"], "HOLDING")
        self.assertEqual(layers["driver"]["executed_counts"]["total"], 3)
        self.assertEqual(layers["task"]["live_state"], "streaming")
        self.assertEqual(layers["task"]["active_channel"], "dviz/tdpi-g1-310b1/f072/*")

        # `#67` 存活令牌与快照同时在线
        self.assertIn("dviz/tdpi-g1-310b1/f072/alive", self.session.alive_tokens)
        snap = self.session.query(
            "dviz/tdpi-g1-310b1/f072/snapshot",
            "dviz/tdpi-g1-310b1/f072/snapshot",
        )
        self.assertEqual(snap["schema"], "dorobot-live-status/2")
        self.assertEqual(snap["host"], "tdpi")
        self.assertEqual(len(snap["runs"]), 1)
        self.assertEqual(snap["runs"][0]["dataflow_id"], "01a296c5-b009-7fa5-9ddb-299246015f2c")
        self.assertEqual(len(snap["runs"][0]["nodes"]), 3)

    def test_history_query_filters_by_device_and_time_window(self) -> None:
        for ts in (1000.0, 1010.0, 1020.0, 1030.0):
            self.now = ts
            self.engine.collect_and_publish_metrics(emit_heartbeat_log=False)

        # 本机 + 时间窗 [1005, 1025] -> 命中 1010 与 1020 共 2 条
        hit = self.session.query(
            "robot/tdpi-g1-310b1/diagnostics/history",
            "robot/tdpi-g1-310b1/diagnostics/history?device_id=tdpi-g1-310b1&start_ts=1005&end_ts=1025",
        )
        self.assertEqual(hit["device_id"], "tdpi-g1-310b1")
        self.assertEqual(hit["count"], 2)
        self.assertEqual([m["ts_s"] for m in hit["items"]], [1010.0, 1020.0])

        # 异设备查询 -> 严格返回 0 条
        other = self.session.query(
            "robot/tdpi-g1-310b1/diagnostics/history",
            "robot/tdpi-g1-310b1/diagnostics/history?device_id=nonexistent-bot&start_ts=0&end_ts=99999",
        )
        self.assertEqual(other["device_id"], "nonexistent-bot")
        self.assertEqual(other["count"], 0)
        self.assertEqual(other["items"], [])

        # 超出时间窗查询 -> 返回 0 条
        out_of_window = self.session.query(
            "robot/tdpi-g1-310b1/diagnostics/history",
            "robot/tdpi-g1-310b1/diagnostics/history?device_id=tdpi-g1-310b1&start_ts=2000&end_ts=3000",
        )
        self.assertEqual(out_of_window["count"], 0)
        self.assertEqual(out_of_window["items"], [])

    def test_disconnect_and_reconnect_commands_and_foreign_verb_silence(self) -> None:
        def cmd_responses() -> list[dict[str, Any]]:
            return [
                json.loads(raw.decode("utf-8"))
                for key, raw in self.session.puts
                if key == "robot/tdpi-g1-310b1/cmd/response"
            ]

        # 1) 非诊断控制 verb（以及其它 target）必须 100% 静默忽略、0 回包
        for foreign in (
            {"request_id": "r1", "target": "tdpi-g1-310b1", "verb": "lease.claim", "args": {}},
            {"request_id": "r2", "target": "tdpi-g1-310b1", "verb": "estop.trigger", "args": {}},
            {"request_id": "r3", "target": "tdpi-g1-310b1", "verb": "f031.submit_waypoint", "args": {}},
            {"request_id": "r4", "target": "other-robot", "verb": "diagnostics.disconnect_live", "args": {}},
        ):
            self.session.deliver_pub("robot/tdpi-g1-310b1/cmd/request", foreign)
        self.session.deliver_pub("robot/tdpi-g1-310b1/cmd/request", b"not-valid-json")
        self.assertEqual(cmd_responses(), [])
        self.assertIn("dviz/tdpi-g1-310b1/f072/alive", self.session.alive_tokens)

        # 2) `diagnostics.disconnect_live` 撤销 #67 存活令牌与快照 queryable，宣告 ended
        self.session.deliver_pub(
            "robot/tdpi-g1-310b1/cmd/request",
            {"request_id": "disc-1", "target": "tdpi-g1-310b1", "verb": "diagnostics.disconnect_live", "args": {}},
        )
        resps = cmd_responses()
        self.assertEqual(len(resps), 1)
        self.assertEqual(resps[0]["request_id"], "disc-1")
        self.assertTrue(resps[0]["ok"])
        self.assertEqual(self.engine.live_state, "ended")
        self.assertNotIn("dviz/tdpi-g1-310b1/f072/alive", self.session.alive_tokens)
        self.assertNotIn("dviz/tdpi-g1-310b1/f072/snapshot", self.session.queryables)

        # 3) `diagnostics.reconnect_live` 恢复 #67 存活令牌与快照 queryable，宣告 streaming
        self.session.deliver_pub(
            "robot/tdpi-g1-310b1/cmd/request",
            {"request_id": "rec-1", "target": "tdpi-g1-310b1", "verb": "diagnostics.reconnect_live", "args": {}},
        )
        resps = cmd_responses()
        self.assertEqual(len(resps), 2)
        self.assertEqual(resps[1]["request_id"], "rec-1")
        self.assertTrue(resps[1]["ok"])
        self.assertEqual(self.engine.live_state, "streaming")
        self.assertIn("dviz/tdpi-g1-310b1/f072/alive", self.session.alive_tokens)
        self.assertIn("dviz/tdpi-g1-310b1/f072/snapshot", self.session.queryables)

        # 4) 兼容别名 `f072.simulate_disconnect` / `f072.simulate_reconnect` 同样工作
        self.session.deliver_pub(
            "robot/tdpi-g1-310b1/cmd/request",
            {"request_id": "disc-2", "target": "tdpi-g1-310b1", "verb": "f072.simulate_disconnect"},
        )
        self.assertEqual(self.engine.live_state, "ended")
        self.session.deliver_pub(
            "robot/tdpi-g1-310b1/cmd/request",
            {"request_id": "rec-2", "target": "tdpi-g1-310b1", "verb": "f072.simulate_reconnect"},
        )
        self.assertEqual(self.engine.live_state, "streaming")
        self.assertEqual(len(cmd_responses()), 4)


if __name__ == "__main__":
    unittest.main()
