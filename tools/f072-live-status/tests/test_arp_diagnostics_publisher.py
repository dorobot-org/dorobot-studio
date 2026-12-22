#!/usr/bin/env python3
"""`arp_diagnostics_publisher.py` 单元测试与本机真实 `zenoh-python` 回环集成测试。"""

from __future__ import annotations

import json
import os
import socket
import sys
import time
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


def _free_tcp_port() -> int:
    with socket.socket(socket.AF_INET, socket.SOCK_STREAM) as sock:
        sock.bind(("127.0.0.1", 0))
        return int(sock.getsockname()[1])


def _import_zenoh_or_skip(test_case: unittest.TestCase) -> Any:
    try:
        import pytest  # type: ignore[import-not-found]
    except ImportError:
        pytest = None  # type: ignore[assignment]
    if pytest is not None:
        try:
            return pytest.importorskip("zenoh")
        except BaseException as exc:  # noqa: BLE001
            test_case.skipTest(str(exc))
    try:
        import zenoh  # type: ignore[import-not-found]

        return zenoh
    except ImportError:
        test_case.skipTest("eclipse-zenoh is not installed in this Python environment")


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
    def __init__(self, selector: str, parameters: Any = None, payload: bytes | None = None) -> None:
        self.selector = selector
        self.parameters = parameters
        self.payload = _FakePayload(payload) if payload is not None else None
        self.replies: list[tuple[str, bytes]] = []

    def reply(self, key: str, payload: bytes) -> None:
        self.replies.append((key, payload))


class _FakeHandle:
    def __init__(
        self,
        on_undeclare: Callable[[], None],
        lock_checker: Callable[[], bool] | None = None,
    ) -> None:
        self.undeclared = False
        self.undeclared_while_locked = False
        self._on_undeclare = on_undeclare
        self._lock_checker = lock_checker

    def undeclare(self) -> None:
        if self._lock_checker is not None and self._lock_checker():
            self.undeclared_while_locked = True
        if not self.undeclared:
            self.undeclared = True
            self._on_undeclare()


class _FakeLiveliness:
    def __init__(self, session: "_FakeZenohSession") -> None:
        self._session = session

    def declare_token(self, key: str) -> _FakeHandle:
        self._session.alive_tokens.add(key)
        handle = _FakeHandle(
            lambda: self._session.alive_tokens.discard(key),
            lock_checker=self._session.lock_checker,
        )
        self._session.handles.append(handle)
        return handle


class _FakeZenohSession:
    def __init__(self) -> None:
        self.puts: list[tuple[str, bytes]] = []
        self.subscribers: dict[str, Callable[[_FakeSample], None]] = {}
        self.queryables: dict[str, Callable[[_FakeQuery], None]] = {}
        self.alive_tokens: set[str] = set()
        self.handles: list[_FakeHandle] = []
        self.lock_checker: Callable[[], bool] | None = None
        self.fail_puts = False
        self.closed = False

    def liveliness(self) -> _FakeLiveliness:
        return _FakeLiveliness(self)

    def put(self, key: str, payload: bytes) -> None:
        if self.fail_puts:
            raise RuntimeError("simulated transport failure on session.put")
        if isinstance(payload, str):
            payload = payload.encode("utf-8")
        self.puts.append((key, payload))

    def declare_subscriber(self, key: str, callback: Callable[[_FakeSample], None]) -> _FakeHandle:
        self.subscribers[key] = callback
        handle = _FakeHandle(
            lambda: self.subscribers.pop(key, None),
            lock_checker=self.lock_checker,
        )
        self.handles.append(handle)
        return handle

    def declare_queryable(self, key: str, callback: Callable[[_FakeQuery], None]) -> _FakeHandle:
        self.queryables[key] = callback
        handle = _FakeHandle(
            lambda: self.queryables.pop(key, None),
            lock_checker=self.lock_checker,
        )
        self.handles.append(handle)
        return handle

    def deliver_pub(self, key: str, obj: Any) -> None:
        cb = self.subscribers.get(key)
        if cb is not None:
            raw = obj if isinstance(obj, bytes) else json.dumps(obj).encode("utf-8")
            cb(_FakeSample(key, raw))

    def query(
        self,
        base_key: str,
        selector: str,
        parameters: Any = None,
        payload: bytes | None = None,
    ) -> dict[str, Any]:
        cb = self.queryables[base_key]
        q = _FakeQuery(selector, parameters=parameters, payload=payload)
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
        failed = pub.parse_npu_smi_output(SAMPLE_NPU_SMI_310B1, returncode=127)
        self.assertFalse(failed["available"])
        self.assertNotIn("chip", failed)

        empty = pub.parse_npu_smi_output("   \n  ", returncode=0)
        self.assertFalse(empty["available"])
        self.assertNotIn("chip", empty)

        banner = pub.parse_npu_smi_output("driver warning | device not initialized\n", returncode=0)
        self.assertFalse(banner["available"])
        self.assertNotIn("chip", banner)
        self.assertNotIn("temp_c", banner)

        alarm = pub.parse_npu_smi_output(SAMPLE_NPU_SMI_ALARM, returncode=0)
        self.assertFalse(alarm["available"])
        self.assertIn("Alarm", alarm["error"])
        self.assertNotIn("chip", alarm)

    def test_parse_meminfo_and_dora_flows(self) -> None:
        cpu_mem = pub.parse_meminfo_and_load(SAMPLE_MEMINFO, 3.1415)
        self.assertEqual(cpu_mem["cpu_load1"], 3.14)
        self.assertAlmostEqual(cpu_mem["mem_total_mb"], 31637.4, places=1)
        self.assertAlmostEqual(cpu_mem["mem_used_mb"], 937.1, places=1)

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

    def test_parse_dora_flows_detail_prefers_latest_running_uuid_on_restart(self) -> None:
        restarted_list = json.dumps(
            [
                {
                    "name": "arp_310b1_live",
                    "uuid": "01a296c5-0000-7000-8000-000000000001",
                    "status": "Succeeded",
                },
                {
                    "name": "arp_310b1_live",
                    "uuid": "01a296c5-0000-7000-8000-000000000002",
                    "status": "Running",
                },
            ]
        )
        flow_name, flow_uuid, flow_status, _rows = pub.parse_dora_flows_detail(
            restarted_list,
            "arp_310b1_live",
        )
        self.assertEqual(flow_name, "arp_310b1_live")
        self.assertEqual(flow_uuid, "01a296c5-0000-7000-8000-000000000002")
        self.assertEqual(flow_status, "Running")

    def test_probe_dora_middleware_unknown_and_exited_nodes_not_counted_alive(self) -> None:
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
        self.current_flow_status: str = "Running"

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
                "flow_status": self.current_flow_status,
                "node_rows": list(self.current_node_rows),
            },
            arp_version_probe=lambda: "0.2.0a2",
            clock=lambda: self.now,
        )
        self.session.lock_checker = engine._lock.locked
        engine.start()
        return engine

    def test_default_read_only_declares_no_drill_and_never_touches_cmd_bus(self) -> None:
        engine = self._make_engine(enable_drill_rpc=False)
        try:
            self.assertNotIn("robot/tdpi-g1-310b1/cmd/request", self.session.subscribers)
            self.assertNotIn("dviz/tdpi-g1-310b1/f072/drill", self.session.queryables)

            sample = engine.collect_and_publish_metrics()
            self.assertEqual(sample["ts_s"], 1000.0)
            self.assertEqual(sample["layers"]["middleware"]["nodes_alive"], 3)
            self.assertEqual(sample["layers"]["driver"]["arp_sdk_version"], "0.2.0a2")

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
            snap_node_ids = [n["node_id"] for n in snap2["runs"][0]["nodes"]]
            self.assertNotIn("telemetry_sink", snap_node_ids)
        finally:
            engine.close()

    def test_real_logs_and_active_dataflow_id_never_split_flow_name_and_uuid(self) -> None:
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

            # 首次轮询仅建立历史尾部基线游标，绝不重放旧历史日志
            self.assertEqual(
                engine.poll_and_forward_dora_logs(
                    lambda _target: ["12:04:30 stdout sensor_source: [old] historical boot line"]
                ),
                0,
            )
            # 后续轮询新增一行，必须转发并归并到当前活跃 UUID
            forwarded = engine.poll_and_forward_dora_logs(
                lambda _target: [
                    "12:04:30 stdout sensor_source: [old] historical boot line",
                    "12:04:37 stdout telemetry_sink: [sink] ack frame 1",
                ]
            )
            self.assertEqual(forwarded, 1)
            # 尾部未变化时返回 0
            self.assertEqual(
                engine.poll_and_forward_dora_logs(
                    lambda _target: [
                        "12:04:30 stdout sensor_source: [old] historical boot line",
                        "12:04:37 stdout telemetry_sink: [sink] ack frame 1",
                    ]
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

    def test_log_poll_cursor_skips_initial_tail_and_forwards_repeated_identical_lines(self) -> None:
        engine = self._make_engine(enable_drill_rpc=False)
        try:
            engine.collect_and_publish_metrics()
            # 1) 首次轮询存在 3 条历史旧尾部（含相同文本）：仅建基线游标，绝不作为实时事件发出
            initial_tail = [
                "12:00:01 stdout sensor_source: [boot] ready",
                "12:00:02 stdout sensor_source: [hb] steady_ok",
                "12:00:02 stdout sensor_source: [hb] steady_ok",
            ]
            self.assertEqual(engine.poll_and_forward_dora_logs(lambda _t: list(initial_tail)), 0)

            snap0 = self.session.query(
                "dviz/tdpi-g1-310b1/f072/snapshot",
                "dviz/tdpi-g1-310b1/f072/snapshot",
            )
            self.assertEqual(snap0["runs"][0]["events"], 0)

            # 2) 基线之后真实追加两条与前文完全相同的重复日志行：必须全部如实转发（2 条）
            tail_step2 = initial_tail + [
                "12:00:02 stdout sensor_source: [hb] steady_ok",
                "12:00:02 stdout sensor_source: [hb] steady_ok",
            ]
            self.assertEqual(engine.poll_and_forward_dora_logs(lambda _t: list(tail_step2)), 2)

            # 3) 模拟固定窗口 --tail 5 滑动挤掉最前面 1 行、末尾再追加 1 条完全相同的日志行：必须精确转发新增的 1 条
            tail_step3 = tail_step2[1:] + ["12:00:02 stdout sensor_source: [hb] steady_ok"]
            self.assertEqual(len(tail_step3), 5)
            self.assertEqual(engine.poll_and_forward_dora_logs(lambda _t: list(tail_step3)), 1)

            snap1 = self.session.query(
                "dviz/tdpi-g1-310b1/f072/snapshot",
                "dviz/tdpi-g1-310b1/f072/snapshot",
            )
            self.assertEqual(snap1["runs"][0]["events"], 3)
        finally:
            engine.close()

    def test_flow_uuid_restart_switches_active_flow_and_marks_old_run_ended(self) -> None:
        uuid_1 = "01a296c5-0000-7000-8000-000000000001"
        uuid_2 = "01a296c5-0000-7000-8000-000000000002"
        uuid_3 = "01a296c5-0000-7000-8000-000000000003"
        self.current_flow_uuid = uuid_1
        engine = self._make_engine(enable_drill_rpc=False)
        try:
            engine.collect_and_publish_metrics()
            self.assertEqual(engine.active_flow_uuid, uuid_1)

            polled_targets: list[str] = []

            def poller_v1(target: str) -> list[str]:
                polled_targets.append(target)
                return ["12:01:00 stdout sensor_source: [run1] baseline"]

            # run1 首次轮询建立基线，随后产生 1 条新日志
            self.assertEqual(engine.poll_and_forward_dora_logs(poller_v1), 0)
            self.assertEqual(polled_targets[-1], uuid_1)
            self.assertEqual(
                engine.poll_and_forward_dora_logs(
                    lambda target: (
                        polled_targets.append(target)
                        or [
                            "12:01:00 stdout sensor_source: [run1] baseline",
                            "12:01:01 stdout sensor_source: [run1] frame=1",
                        ]
                    )
                ),
                1,
            )

            # Dora 重启同一数据流为新 UUID uuid_2：采样必须切换 _active_flow_uuid 并将旧运行标为 ended
            self.current_flow_uuid = uuid_2
            self.now = 1005.0
            metric_after_restart = engine.collect_and_publish_metrics()
            self.assertEqual(metric_after_restart["layers"]["middleware"]["flow_uuid"], uuid_2)
            self.assertEqual(engine.active_flow_uuid, uuid_2)

            # 新一轮日志轮询必须查询 uuid_2（不再查已退出的 uuid_1），且新日志归属到 uuid_2
            self.assertEqual(
                engine.poll_and_forward_dora_logs(
                    lambda target: polled_targets.append(target) or []
                ),
                0,
            )
            self.assertEqual(polled_targets[-1], uuid_2)
            self.assertEqual(
                engine.poll_and_forward_dora_logs(
                    lambda target: (
                        polled_targets.append(target)
                        or ["12:02:01 stdout telemetry_sink: [run2] restarted ok"]
                    )
                ),
                1,
            )
            self.assertEqual(polled_targets[-1], uuid_2)

            # stdin JSON 日志流直接报告第三次重启 uuid_3 时，同样必须即时切换并将 uuid_2 标为 ended
            self.assertTrue(
                engine.accept_dora_json_line(
                    json.dumps(
                        {
                            "dataflow_id": uuid_3,
                            "node_id": "sensor_source",
                            "level": "INFO",
                            "target": "node",
                            "message": "[run3] live from stdin",
                            "timestamp": "2026-12-22T06:00:00Z",
                        }
                    )
                )
            )
            self.assertEqual(engine.active_flow_uuid, uuid_3)

            snap = self.session.query(
                "dviz/tdpi-g1-310b1/f072/snapshot",
                "dviz/tdpi-g1-310b1/f072/snapshot",
            )
            runs_by_id = {r["dataflow_id"]: r for r in snap["runs"]}
            self.assertFalse(runs_by_id[uuid_1]["active"])
            self.assertEqual(runs_by_id[uuid_1]["state"], "ended")
            self.assertEqual(runs_by_id[uuid_1]["events"], 1)

            self.assertFalse(runs_by_id[uuid_2]["active"])
            self.assertEqual(runs_by_id[uuid_2]["state"], "ended")
            self.assertEqual(runs_by_id[uuid_2]["events"], 1)

            self.assertTrue(runs_by_id[uuid_3]["active"])
            self.assertEqual(runs_by_id[uuid_3]["state"], "active")
            self.assertEqual(runs_by_id[uuid_3]["events"], 1)
        finally:
            engine.close()

    def test_history_query_supports_semicolon_and_evicted_older_window_truncation(self) -> None:
        engine = self._make_engine(enable_drill_rpc=False, history_maxlen=4)
        try:
            for ts in (1000.0, 1010.0, 1020.0, 1030.0, 1040.0):
                self.now = ts
                engine.collect_and_publish_metrics()
            # 此时 1000.0 已被环形缓冲区淘汰（_last_evicted_ts == 1000.0 >= 900）

            # 1) Zenoh 1.x 标准 `;` 分隔查询 + limit=1 截断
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

            # 2) 查询窗口 [990, 1045] 跨越淘汰边界
            ring_trunc = self.session.query(
                "robot/tdpi-g1-310b1/diagnostics/history",
                "robot/tdpi-g1-310b1/diagnostics/history?device_id=tdpi-g1-310b1;start_ts=990;end_ts=1045",
            )
            self.assertEqual(ring_trunc["count"], 4)
            self.assertEqual(len(ring_trunc["items"]), 4)
            self.assertTrue(ring_trunc["truncated"])

            # 3) 查询窗口 [0, 500] 整体完全早于 _last_evicted_ts (1000.0)：count == 0 且 truncated 必须为 True！
            older_than_evicted = self.session.query(
                "robot/tdpi-g1-310b1/diagnostics/history",
                "robot/tdpi-g1-310b1/diagnostics/history?device_id=tdpi-g1-310b1;start_ts=0;end_ts=500",
            )
            self.assertEqual(older_than_evicted["count"], 0)
            self.assertEqual(older_than_evicted["items"], [])
            self.assertTrue(older_than_evicted["truncated"])

            older_wildcard = self.session.query(
                "robot/tdpi-g1-310b1/diagnostics/history",
                "robot/tdpi-g1-310b1/diagnostics/history?start_ts=0;end_ts=500",
            )
            self.assertEqual(older_wildcard["count"], 0)
            self.assertTrue(older_wildcard["truncated"])

            # 4) 未来尚未发生的时间窗 [5000, 6000]：count == 0 且 truncated 为 False
            future_win = self.session.query(
                "robot/tdpi-g1-310b1/diagnostics/history",
                "robot/tdpi-g1-310b1/diagnostics/history?device_id=tdpi-g1-310b1;start_ts=5000;end_ts=6000",
            )
            self.assertEqual(future_win["count"], 0)
            self.assertFalse(future_win["truncated"])

            # 5) 兼容 `&` 分隔符与异设备 0 条过滤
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

    def test_opt_in_drill_queryable_never_touches_cmd_request_and_enforces_token(self) -> None:
        engine = self._make_engine(enable_drill_rpc=True, drill_token="secret-drill-42")
        try:
            # 即使开启 --enable-drill-rpc，也绝不订阅 robot/<id>/cmd/request，与 robot_gate 零竞争！
            self.assertNotIn("robot/tdpi-g1-310b1/cmd/request", self.session.subscribers)
            self.assertIn("dviz/tdpi-g1-310b1/f072/drill", self.session.queryables)

            # 1) 缺少或错误 token：拒绝执行，通道保持 streaming
            denied = self.session.query(
                "dviz/tdpi-g1-310b1/f072/drill",
                "dviz/tdpi-g1-310b1/f072/drill?action=disconnect;token=wrong",
            )
            self.assertFalse(denied["ok"])
            self.assertEqual(denied["code"], "E_UNAUTHORIZED")
            self.assertTrue(denied["live_active"])
            self.assertEqual(engine.live_state, "streaming")
            self.assertIn("dviz/tdpi-g1-310b1/f072/alive", self.session.alive_tokens)

            # 2) 携带正确 token 执行断连演练 -> live_active=False, state=ended，撤销存活令牌与快照 queryable
            disc = self.session.query(
                "dviz/tdpi-g1-310b1/f072/drill",
                "dviz/tdpi-g1-310b1/f072/drill?action=disconnect;token=secret-drill-42",
            )
            self.assertTrue(disc["ok"])
            self.assertFalse(disc["live_active"])
            self.assertEqual(engine.live_state, "ended")
            self.assertNotIn("dviz/tdpi-g1-310b1/f072/alive", self.session.alive_tokens)
            self.assertNotIn("dviz/tdpi-g1-310b1/f072/snapshot", self.session.queryables)

            # 3) 携带正确 token 执行重连演练 -> live_active=True, state=streaming，且绝不伪造节点日志
            logs_before = [raw for key, raw in self.session.puts if key == "dviz/tdpi-g1-310b1/f072/logs"]
            recon = self.session.query(
                "dviz/tdpi-g1-310b1/f072/drill",
                "dviz/tdpi-g1-310b1/f072/drill?action=reconnect;token=secret-drill-42",
            )
            self.assertTrue(recon["ok"])
            self.assertTrue(recon["live_active"])
            self.assertEqual(engine.live_state, "streaming")
            self.assertIn("dviz/tdpi-g1-310b1/f072/alive", self.session.alive_tokens)
            self.assertIn("dviz/tdpi-g1-310b1/f072/snapshot", self.session.queryables)
            logs_after = [raw for key, raw in self.session.puts if key == "dviz/tdpi-g1-310b1/f072/logs"]
            self.assertEqual(logs_after, logs_before)

            # 绝不向 cmd/response 发送任何包
            cmd_puts = [key for key, _raw in self.session.puts if key.endswith("/cmd/response")]
            self.assertEqual(cmd_puts, [])
        finally:
            engine.close()

    def test_undeclare_runs_outside_lock_and_close_cleans_up_even_when_put_raises(self) -> None:
        engine = self._make_engine(enable_drill_rpc=True)
        engine.undeclare_live_channel(reason="test unlock")
        engine.declare_live_channel(notice="redeclare")

        # 模拟关闭期间 session.put 抛异常：所有句柄仍须在锁外 undeclare 且 session.close() 必须执行
        self.session.fail_puts = True
        engine.close()

        self.assertTrue(self.session.closed)
        self.assertEqual(self.session.alive_tokens, set())
        self.assertEqual(self.session.queryables, {})
        self.assertEqual(self.session.subscribers, {})
        self.assertTrue(all(h.undeclared for h in self.session.handles))
        self.assertFalse(any(h.undeclared_while_locked for h in self.session.handles))


class RealZenohIntegrationTests(unittest.TestCase):
    def test_real_zenoh_loopback_metrics_history_liveliness_and_drill(self) -> None:
        zenoh = _import_zenoh_or_skip(self)
        port = _free_tcp_port()
        endpoint = f"tcp/127.0.0.1:{port}"
        robot_id = "tdpi-g1-310b1"

        pub_session = pub.open_zenoh_session(zenoh, listen=endpoint, mode="peer")
        cli_session = pub.open_zenoh_session(zenoh, connect=endpoint, mode="peer")
        now_box = [2000.0]

        received_metrics: list[dict[str, Any]] = []
        metrics_sub = cli_session.declare_subscriber(
            f"robot/{robot_id}/diagnostics/metrics",
            lambda sample: received_metrics.append(
                json.loads(sample.payload.to_bytes().decode("utf-8"))
            ),
        )

        engine = pub.ArpDiagnosticsEngine(
            session=pub_session,
            robot_id=robot_id,
            host_label="tdpi",
            flow_name="arp_310b1_live",
            history_maxlen=4,
            enable_drill_rpc=True,
            drill_token="zenoh-real-token",
            npu_probe=lambda: pub.parse_npu_smi_output(SAMPLE_NPU_SMI_310B1, 0),
            cpu_mem_probe=lambda: pub.parse_meminfo_and_load(SAMPLE_MEMINFO, 1.8),
            middleware_probe=lambda flow, cached: {
                "dora_version": cached or "1.1.0",
                "flow_name": flow or "arp_310b1_live",
                "flow_uuid": "01a296c5-b009-7fa5-9ddb-299246015f2c",
                "flow_status": "Running",
                "node_rows": [
                    {"node_id": "sensor_source", "status": "Running"},
                    {"node_id": "telemetry_sink", "status": "Running"},
                ],
            },
            arp_version_probe=lambda: "0.2.0a2",
            clock=lambda: now_box[0],
        )
        try:
            engine.start()

            # 1) 验证真实 liveliness().declare_token() 在对端可查到
            alive_ok = False
            deadline = time.monotonic() + 5.0
            while time.monotonic() < deadline:
                tokens = list(cli_session.liveliness().get(f"dviz/{robot_id}/f072/alive"))
                if any(getattr(r, "ok", None) is not None for r in tokens):
                    alive_ok = True
                    break
                time.sleep(0.05)
            self.assertTrue(alive_ok, "expected live liveliness token over real Zenoh session")

            # 2) 发布 5 条四层指标样本（触发环形缓冲淘汰 2000.0），验证对端实时收到
            for ts in (2000.0, 2010.0, 2020.0, 2030.0, 2040.0):
                now_box[0] = ts
                engine.collect_and_publish_metrics()

            deadline = time.monotonic() + 5.0
            while time.monotonic() < deadline and len(received_metrics) < 1:
                time.sleep(0.05)
            self.assertGreaterEqual(len(received_metrics), 1)
            self.assertEqual(received_metrics[0]["device_id"], robot_id)
            self.assertTrue(received_metrics[0]["layers"]["hardware"]["npu"]["available"])

            # 3) 使用 Zenoh 1.x 标准 `;` 分隔参数向真实 declare_queryable 发起历史窗口查询
            replies = list(
                cli_session.get(
                    f"robot/{robot_id}/diagnostics/history?device_id={robot_id};start_ts=2015;end_ts=2035"
                )
            )
            self.assertEqual(len(replies), 1)
            hist_payload = json.loads(replies[0].ok.payload.to_bytes().decode("utf-8"))
            self.assertEqual(hist_payload["device_id"], robot_id)
            self.assertEqual(hist_payload["count"], 2)
            self.assertFalse(hist_payload["truncated"])
            self.assertEqual([m["ts_s"] for m in hist_payload["items"]], [2020.0, 2030.0])

            # 查询整体早于淘汰边界 [0, 500] -> count == 0 且 truncated == True
            evicted_replies = list(
                cli_session.get(
                    f"robot/{robot_id}/diagnostics/history?device_id={robot_id};start_ts=0;end_ts=500"
                )
            )
            self.assertEqual(len(evicted_replies), 1)
            evicted_payload = json.loads(evicted_replies[0].ok.payload.to_bytes().decode("utf-8"))
            self.assertEqual(evicted_payload["count"], 0)
            self.assertTrue(evicted_payload["truncated"])

            # 4) 通过独立 dviz/<id>/f072/drill queryable 触发可控断连与重连
            disc_replies = list(
                cli_session.get(
                    f"dviz/{robot_id}/f072/drill?action=disconnect;token=zenoh-real-token"
                )
            )
            self.assertEqual(len(disc_replies), 1)
            disc_body = json.loads(disc_replies[0].ok.payload.to_bytes().decode("utf-8"))
            self.assertTrue(disc_body["ok"])
            self.assertFalse(disc_body["live_active"])

            tokens_after_disc = list(cli_session.liveliness().get(f"dviz/{robot_id}/f072/alive"))
            self.assertEqual(
                [r for r in tokens_after_disc if getattr(r, "ok", None) is not None],
                [],
            )

            recon_replies = list(
                cli_session.get(
                    f"dviz/{robot_id}/f072/drill?action=reconnect;token=zenoh-real-token"
                )
            )
            self.assertEqual(len(recon_replies), 1)
            recon_body = json.loads(recon_replies[0].ok.payload.to_bytes().decode("utf-8"))
            self.assertTrue(recon_body["ok"])
            self.assertTrue(recon_body["live_active"])
        finally:
            try:
                metrics_sub.undeclare()
            except Exception:  # noqa: BLE001
                pass
            engine.close()
            try:
                cli_session.close()
            except Exception:  # noqa: BLE001
                pass
            try:
                pub_session.close()
            except Exception:  # noqa: BLE001
                pass


if __name__ == "__main__":
    unittest.main()
