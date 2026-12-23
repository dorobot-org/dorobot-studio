#!/usr/bin/env python3
"""`zenoh_board.py` + `diagnostics_probes.py` F-07.2 诊断扩展单测与本机真实 `zenoh-python` 回环测试。"""

from __future__ import annotations

import contextlib
import io
import json
import os
import socket
import subprocess
import sys
import time
import unittest
from typing import Any, Callable
from unittest import mock

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import diagnostics_probes as probes  # noqa: E402
import zenoh_board as board  # noqa: E402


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


class _FakePublisherHandle(_FakeHandle):
    def __init__(
        self,
        session: "_FakeZenohSession",
        key: str,
        lock_checker: Callable[[], bool] | None = None,
    ) -> None:
        super().__init__(lambda: session.publishers.pop(key, None), lock_checker=lock_checker)
        self._session = session
        self._key = key

    def put(self, payload: bytes) -> None:
        self._session.put(self._key, payload)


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
        self.publishers: dict[str, _FakePublisherHandle] = {}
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

    def declare_publisher(self, key: str) -> _FakePublisherHandle:
        handle = _FakePublisherHandle(self, key, lock_checker=self.lock_checker)
        self.publishers[key] = handle
        self.handles.append(handle)
        return handle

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


class _FakeConfig:
    def __init__(self) -> None:
        self.values: dict[str, Any] = {}

    def insert_json5(self, key: str, value: Any) -> None:
        self.values[key] = value


class _FakeZenohMod:
    def __init__(self, session: _FakeZenohSession) -> None:
        self.session = session
        self.config: _FakeConfig | None = None

    def Config(self) -> _FakeConfig:  # noqa: N802
        return _FakeConfig()

    def open(self, config: _FakeConfig) -> _FakeZenohSession:  # noqa: A003
        self.config = config
        return self.session


class NpuAndMiddlewareHonestyTests(unittest.TestCase):
    def test_parse_npu_smi_310b1_ok_row(self) -> None:
        parsed = probes.parse_npu_smi_output(SAMPLE_NPU_SMI_310B1, returncode=0)
        self.assertTrue(parsed["available"])
        self.assertEqual(parsed["chip"], "Ascend310B1")
        self.assertEqual(parsed["temp_c"], 45.0)
        self.assertEqual(parsed["aicore_pct"], 12.0)
        self.assertEqual(parsed["mem_used_mb"], 605.0)

    def test_parse_npu_smi_rejects_empty_garbage_or_non_ok_health(self) -> None:
        failed = probes.parse_npu_smi_output(SAMPLE_NPU_SMI_310B1, returncode=127)
        self.assertFalse(failed["available"])
        self.assertNotIn("chip", failed)

        empty = probes.parse_npu_smi_output("   \n  ", returncode=0)
        self.assertFalse(empty["available"])
        self.assertNotIn("chip", empty)

        banner = probes.parse_npu_smi_output("driver warning | device not initialized\n", returncode=0)
        self.assertFalse(banner["available"])
        self.assertNotIn("chip", banner)
        self.assertNotIn("temp_c", banner)

        alarm = probes.parse_npu_smi_output(SAMPLE_NPU_SMI_ALARM, returncode=0)
        self.assertFalse(alarm["available"])
        self.assertIn("Alarm", alarm["error"])
        self.assertNotIn("chip", alarm)

    def test_parse_meminfo_and_dora_flows(self) -> None:
        cpu_mem = probes.parse_meminfo_and_load(SAMPLE_MEMINFO, 3.1415)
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
            mw = probes.probe_dora_middleware("arp_310b1_live")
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
        flow_name, flow_uuid, flow_status, _rows = probes.parse_dora_flows_detail(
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
        rows = probes.parse_dorobot_status_nodes(status_json)
        by_id = {r["node_id"]: r["status"] for r in rows}
        self.assertEqual(by_id["mystery_helper"], "Unknown")
        alive = [r["node_id"] for r in rows if probes.is_node_alive_status(r["status"])]
        self.assertEqual(alive, ["sensor_source", "sensorsync_align3"])


class DrillTokenEnforcementTests(unittest.TestCase):
    def test_cli_rejects_enable_drill_rpc_without_nonempty_drill_token(self) -> None:
        with contextlib.redirect_stderr(io.StringIO()):
            with mock.patch.dict(os.environ, {}, clear=False):
                os.environ.pop("ARP_DIAGNOSTICS_DRILL_TOKEN", None)
                with self.assertRaises(SystemExit) as ctx:
                    board.parse_args(["--enable-drill-rpc"])
                self.assertNotEqual(ctx.exception.code, 0)

                with self.assertRaises(SystemExit) as ctx_ws:
                    board.parse_args(["--enable-drill-rpc", "--drill-token", "   "])
                self.assertNotEqual(ctx_ws.exception.code, 0)

            with mock.patch.dict(os.environ, {"ARP_DIAGNOSTICS_DRILL_TOKEN": "  "}):
                with self.assertRaises(SystemExit) as ctx_env_empty:
                    board.parse_args(["--enable-drill-rpc"])
                self.assertNotEqual(ctx_env_empty.exception.code, 0)

            with mock.patch.dict(os.environ, {"ARP_DIAGNOSTICS_DRILL_TOKEN": "env-secret-99"}):
                parsed = board.parse_args(["--enable-drill-rpc"])
                self.assertTrue(parsed.enable_drill_rpc)
                self.assertEqual(parsed.drill_token, "env-secret-99")

    def test_subprocess_exits_nonzero_when_enable_drill_rpc_lacks_token(self) -> None:
        script = os.path.join(os.path.dirname(HERE), "zenoh_board.py")
        env = dict(os.environ)
        env.pop("ARP_DIAGNOSTICS_DRILL_TOKEN", None)
        proc = subprocess.run(
            [sys.executable, script, "--enable-drill-rpc"],
            capture_output=True,
            text=True,
            env=env,
            timeout=10,
            check=False,
        )
        self.assertNotEqual(proc.returncode, 0)
        self.assertIn("--drill-token", proc.stderr)

    def test_addon_and_serve_reject_enable_drill_rpc_without_token_fail_closed(self) -> None:
        session = _FakeZenohSession()
        runs = board.Runs()
        publisher = board.Publisher(None, None, "tdpi-g1-310b1", session=session)
        try:
            with self.assertRaises(ValueError):
                probes.DiagnosticsAddon(publisher, runs, enable_drill_rpc=True, drill_token=None)
            with self.assertRaises(ValueError):
                probes.DiagnosticsAddon(publisher, runs, enable_drill_rpc=True, drill_token="  ")

            # _verify_drill_token 自身亦保持 fail-closed：未配置 token 时一律返回 False
            ro_addon = probes.DiagnosticsAddon(publisher, runs, enable_drill_rpc=False)
            self.assertFalse(ro_addon._verify_drill_token({"action": "disconnect"}))
            self.assertFalse(ro_addon._verify_drill_token({"token": "anything"}))
        finally:
            publisher.close()

        # 即使调用方绕过 parse_args 直接传 Namespace 给 serve()，同样必须拒绝
        bad_args = board.parse_args(["--robot", "tdpi", "--linger", "0"])
        bad_args.enable_drill_rpc = True
        bad_args.drill_token = None
        with self.assertRaises(ValueError):
            board.serve(bad_args, _FakeZenohMod(_FakeZenohSession()), io.StringIO(""))


class DiagnosticsAddonTests(unittest.TestCase):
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

    def _make_stack(
        self,
        *,
        enable_drill_rpc: bool = False,
        drill_token: str | None = None,
        history_maxlen: int = 500,
    ) -> tuple[board.Publisher, board.Runs, probes.DiagnosticsAddon]:
        runs = board.Runs()
        runs.set_host("tdpi")
        publisher = board.Publisher(None, None, "tdpi-g1-310b1", session=self.session)
        publisher.serve_snapshot(runs)
        addon = probes.DiagnosticsAddon(
            publisher,
            runs,
            flow_name="arp_310b1_live",
            history_maxlen=history_maxlen,
            enable_metrics=True,
            enable_drill_rpc=enable_drill_rpc,
            drill_token=drill_token,
            npu_probe=lambda: probes.parse_npu_smi_output(SAMPLE_NPU_SMI_310B1, 0),
            cpu_mem_probe=lambda: probes.parse_meminfo_and_load(SAMPLE_MEMINFO, 2.5),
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
        self.session.lock_checker = lambda: publisher._lock.locked() or addon._lock.locked()
        addon.start()
        publisher.announce("streaming")
        return publisher, runs, addon

    def test_default_read_only_declares_no_drill_and_never_touches_cmd_bus(self) -> None:
        publisher, _runs, addon = self._make_stack(enable_drill_rpc=False)
        try:
            self.assertNotIn("robot/tdpi-g1-310b1/cmd/request", self.session.subscribers)
            self.assertNotIn("dviz/tdpi-g1-310b1/f072/drill", self.session.queryables)

            sample = addon.collect_and_publish_metrics()
            self.assertEqual(sample["ts_s"], 1000.0)
            self.assertEqual(sample["layers"]["middleware"]["nodes_alive"], 3)
            self.assertEqual(sample["layers"]["driver"]["arp_sdk_version"], "0.2.0a2")

            log_puts = [raw for key, raw in self.session.puts if key == "dviz/tdpi-g1-310b1/f072/logs"]
            self.assertEqual(log_puts, [])

            snap = self.session.query(
                "dviz/tdpi-g1-310b1/f072/snapshot",
                "dviz/tdpi-g1-310b1/f072/snapshot",
            )
            self.assertEqual(snap["schema"], board.SCHEMA)
            self.assertEqual(len(snap["runs"]), 1)
            self.assertEqual(snap["runs"][0]["dataflow_id"], "01a296c5-b009-7fa5-9ddb-299246015f2c")
            self.assertEqual(snap["runs"][0]["events"], 0)
            self.assertTrue(all(n["events"] == 0 for n in snap["runs"][0]["nodes"]))

            self.current_node_rows = [
                {"node_id": "sensor_source", "status": "Running"},
                {"node_id": "sensorsync_align3", "status": "Stopped"},
            ]
            self.now = 1001.0
            sample2 = addon.collect_and_publish_metrics()
            self.assertEqual(sample2["layers"]["middleware"]["nodes_alive"], 1)
            self.assertEqual(sample2["layers"]["middleware"]["nodes"], ["sensor_source"])

            snap2 = self.session.query(
                "dviz/tdpi-g1-310b1/f072/snapshot",
                "dviz/tdpi-g1-310b1/f072/snapshot",
            )
            snap_node_ids = [n["node_id"] for n in snap2["runs"][0]["nodes"]]
            self.assertNotIn("telemetry_sink", snap_node_ids)
        finally:
            publisher.close()

    def test_real_logs_and_active_dataflow_id_never_split_flow_name_and_uuid(self) -> None:
        self.current_flow_uuid = None
        self.current_node_rows = []
        publisher, runs, addon = self._make_stack(enable_drill_rpc=False)
        try:
            addon.collect_and_publish_metrics()
            snap_before = self.session.query(
                "dviz/tdpi-g1-310b1/f072/snapshot",
                "dviz/tdpi-g1-310b1/f072/snapshot",
            )
            self.assertEqual(snap_before["runs"], [])

            real_dora_record = {
                "dataflow_id": "01a296c5-b009-7fa5-9ddb-299246015f2c",
                "node_id": "sensor_source",
                "level": "INFO",
                "target": "node",
                "message": "[sensor_source] emitted frame 1",
                "timestamp": "2026-12-21T04:04:36Z",
            }
            self.assertTrue(publisher.forward_record(runs, real_dora_record))

            # 首次轮询仅建立历史尾部基线游标，绝不重放旧历史日志
            self.assertEqual(
                addon.poll_and_forward_dora_logs(
                    lambda _target: ["12:04:30 stdout sensor_source: [old] historical boot line"]
                ),
                0,
            )
            # 后续轮询新增一行，必须转发并归并到当前活跃 UUID
            forwarded = addon.poll_and_forward_dora_logs(
                lambda _target: [
                    "12:04:30 stdout sensor_source: [old] historical boot line",
                    "12:04:37 stdout telemetry_sink: [sink] ack frame 1",
                ]
            )
            self.assertEqual(forwarded, 1)
            # 尾部未变化时返回 0
            self.assertEqual(
                addon.poll_and_forward_dora_logs(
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
            self.assertEqual(
                snap_after["runs"][0]["dataflow_id"],
                "01a296c5-b009-7fa5-9ddb-299246015f2c",
            )
            self.assertEqual(snap_after["runs"][0]["events"], 2)
        finally:
            publisher.close()

    def test_log_poll_cursor_skips_initial_tail_and_forwards_repeated_identical_lines(self) -> None:
        publisher, _runs, addon = self._make_stack(enable_drill_rpc=False)
        try:
            addon.collect_and_publish_metrics()
            initial_tail = [
                "12:00:01 stdout sensor_source: [boot] ready",
                "12:00:02 stdout sensor_source: [hb] steady_ok",
                "12:00:02 stdout sensor_source: [hb] steady_ok",
            ]
            self.assertEqual(addon.poll_and_forward_dora_logs(lambda _t: list(initial_tail)), 0)

            snap0 = self.session.query(
                "dviz/tdpi-g1-310b1/f072/snapshot",
                "dviz/tdpi-g1-310b1/f072/snapshot",
            )
            self.assertEqual(snap0["runs"][0]["events"], 0)

            tail_step2 = initial_tail + [
                "12:00:02 stdout sensor_source: [hb] steady_ok",
                "12:00:02 stdout sensor_source: [hb] steady_ok",
            ]
            self.assertEqual(addon.poll_and_forward_dora_logs(lambda _t: list(tail_step2)), 2)

            tail_step3 = tail_step2[1:] + ["12:00:02 stdout sensor_source: [hb] steady_ok"]
            self.assertEqual(len(tail_step3), 5)
            self.assertEqual(addon.poll_and_forward_dora_logs(lambda _t: list(tail_step3)), 1)

            snap1 = self.session.query(
                "dviz/tdpi-g1-310b1/f072/snapshot",
                "dviz/tdpi-g1-310b1/f072/snapshot",
            )
            self.assertEqual(snap1["runs"][0]["events"], 3)
        finally:
            publisher.close()

    def test_flow_uuid_restart_switches_active_flow_and_marks_old_run_ended(self) -> None:
        uuid_1 = "01a296c5-0000-7000-8000-000000000001"
        uuid_2 = "01a296c5-0000-7000-8000-000000000002"
        uuid_3 = "01a296c5-0000-7000-8000-000000000003"
        self.current_flow_uuid = uuid_1
        publisher, runs, addon = self._make_stack(enable_drill_rpc=False)
        try:
            addon.collect_and_publish_metrics()
            self.assertEqual(runs.active_flow_uuid, uuid_1)

            polled_targets: list[str] = []

            def poller_v1(target: str) -> list[str]:
                polled_targets.append(target)
                return ["12:01:00 stdout sensor_source: [run1] baseline"]

            self.assertEqual(addon.poll_and_forward_dora_logs(poller_v1), 0)
            self.assertEqual(polled_targets[-1], uuid_1)
            self.assertEqual(
                addon.poll_and_forward_dora_logs(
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

            self.current_flow_uuid = uuid_2
            self.now = 1005.0
            metric_after_restart = addon.collect_and_publish_metrics()
            self.assertEqual(metric_after_restart["layers"]["middleware"]["flow_uuid"], uuid_2)
            self.assertEqual(runs.active_flow_uuid, uuid_2)

            self.assertEqual(
                addon.poll_and_forward_dora_logs(lambda target: polled_targets.append(target) or []),
                0,
            )
            self.assertEqual(polled_targets[-1], uuid_2)
            self.assertEqual(
                addon.poll_and_forward_dora_logs(
                    lambda target: (
                        polled_targets.append(target)
                        or ["12:02:01 stdout telemetry_sink: [run2] restarted ok"]
                    )
                ),
                1,
            )
            self.assertEqual(polled_targets[-1], uuid_2)

            self.assertTrue(
                publisher.forward_record(
                    runs,
                    {
                        "dataflow_id": uuid_3,
                        "node_id": "sensor_source",
                        "level": "INFO",
                        "target": "node",
                        "message": "[run3] live from stdin",
                        "timestamp": "2026-12-22T06:00:00Z",
                    },
                )
            )
            self.assertEqual(runs.active_flow_uuid, uuid_3)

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
            publisher.close()

    def test_history_query_supports_semicolon_and_evicted_older_window_truncation(self) -> None:
        publisher, _runs, addon = self._make_stack(enable_drill_rpc=False, history_maxlen=4)
        try:
            for ts in (1000.0, 1010.0, 1020.0, 1030.0, 1040.0):
                self.now = ts
                addon.collect_and_publish_metrics()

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

            ring_trunc = self.session.query(
                "robot/tdpi-g1-310b1/diagnostics/history",
                "robot/tdpi-g1-310b1/diagnostics/history?device_id=tdpi-g1-310b1;start_ts=990;end_ts=1045",
            )
            self.assertEqual(ring_trunc["count"], 4)
            self.assertEqual(len(ring_trunc["items"]), 4)
            self.assertTrue(ring_trunc["truncated"])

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

            future_win = self.session.query(
                "robot/tdpi-g1-310b1/diagnostics/history",
                "robot/tdpi-g1-310b1/diagnostics/history?device_id=tdpi-g1-310b1;start_ts=5000;end_ts=6000",
            )
            self.assertEqual(future_win["count"], 0)
            self.assertFalse(future_win["truncated"])

            other_amp = self.session.query(
                "robot/tdpi-g1-310b1/diagnostics/history",
                "robot/tdpi-g1-310b1/diagnostics/history?device_id=nonexistent-bot&start_ts=0&end_ts=99999",
            )
            self.assertEqual(other_amp["count"], 0)
            self.assertEqual(other_amp["total_matched"], 0)
            self.assertFalse(other_amp["truncated"])
            self.assertEqual(other_amp["items"], [])
        finally:
            publisher.close()

    def test_opt_in_drill_queryable_never_touches_cmd_request_and_enforces_token(self) -> None:
        publisher, runs, _addon = self._make_stack(
            enable_drill_rpc=True,
            drill_token="secret-drill-42",
        )
        try:
            self.assertNotIn("robot/tdpi-g1-310b1/cmd/request", self.session.subscribers)
            self.assertIn("dviz/tdpi-g1-310b1/f072/drill", self.session.queryables)

            denied = self.session.query(
                "dviz/tdpi-g1-310b1/f072/drill",
                "dviz/tdpi-g1-310b1/f072/drill?action=disconnect;token=wrong",
            )
            self.assertFalse(denied["ok"])
            self.assertEqual(denied["code"], "E_UNAUTHORIZED")
            self.assertTrue(denied["live_active"])
            self.assertEqual(runs.state, "streaming")
            self.assertIn("dviz/tdpi-g1-310b1/f072/alive", self.session.alive_tokens)

            disc = self.session.query(
                "dviz/tdpi-g1-310b1/f072/drill",
                "dviz/tdpi-g1-310b1/f072/drill?action=disconnect;token=secret-drill-42",
            )
            self.assertTrue(disc["ok"])
            self.assertFalse(disc["live_active"])
            self.assertEqual(runs.state, "ended")
            self.assertNotIn("dviz/tdpi-g1-310b1/f072/alive", self.session.alive_tokens)
            self.assertNotIn("dviz/tdpi-g1-310b1/f072/snapshot", self.session.queryables)

            logs_before = [raw for key, raw in self.session.puts if key == "dviz/tdpi-g1-310b1/f072/logs"]
            recon = self.session.query(
                "dviz/tdpi-g1-310b1/f072/drill",
                "dviz/tdpi-g1-310b1/f072/drill?action=reconnect;token=secret-drill-42",
            )
            self.assertTrue(recon["ok"])
            self.assertTrue(recon["live_active"])
            self.assertEqual(runs.state, "streaming")
            self.assertIn("dviz/tdpi-g1-310b1/f072/alive", self.session.alive_tokens)
            self.assertIn("dviz/tdpi-g1-310b1/f072/snapshot", self.session.queryables)
            logs_after = [raw for key, raw in self.session.puts if key == "dviz/tdpi-g1-310b1/f072/logs"]
            self.assertEqual(logs_after, logs_before)

            cmd_puts = [key for key, _raw in self.session.puts if key.endswith("/cmd/response")]
            self.assertEqual(cmd_puts, [])
        finally:
            publisher.close()

    def test_undeclare_runs_outside_lock_and_close_cleans_up_even_when_put_raises(self) -> None:
        publisher, runs, _addon = self._make_stack(
            enable_drill_rpc=True,
            drill_token="unlock-token",
        )
        publisher.disconnect_live(runs, reason="test unlock")
        publisher.reconnect_live(runs, notice="redeclare")

        self.session.fail_puts = True
        publisher.announce("closed")
        publisher.close()

        self.assertTrue(self.session.closed)
        self.assertEqual(self.session.alive_tokens, set())
        self.assertEqual(self.session.queryables, {})
        self.assertEqual(self.session.subscribers, {})
        self.assertTrue(all(h.undeclared for h in self.session.handles))
        self.assertFalse(any(h.undeclared_while_locked for h in self.session.handles))

    def test_serve_unified_diagnostics_mode_with_connect_and_stdin(self) -> None:
        fake_session = _FakeZenohSession()
        fake_zenoh = _FakeZenohMod(fake_session)
        args = board.parse_args(
            [
                "--robot-id",
                "tdpi-g1-310b1",
                "--connect",
                "tcp/127.0.0.1:17447",
                "--diagnostics",
                "--stdin-logs",
                "--interval-sec",
                "0.05",
                "--max-sec",
                "0.12",
                "--tick",
                "0.02",
            ]
        )
        self.assertIsNone(args.listen)
        self.assertEqual(args.connect, "tcp/127.0.0.1:17447")

        sample_line = json.dumps(
            {
                "level": "INFO",
                "dataflow_id": "01a296c5-b009-7fa5-9ddb-299246015f2c",
                "node_id": "sensor_source",
                "target": "node",
                "message": "frame=1",
                "timestamp": "2026-12-22T08:00:00Z",
            }
        ) + "\n"
        with (
            mock.patch.object(probes, "probe_npu_smi", return_value={"available": False}),
            mock.patch.object(
                probes,
                "probe_dora_middleware",
                return_value={
                    "dora_version": "1.1.0",
                    "flow_name": None,
                    "flow_uuid": "01a296c5-b009-7fa5-9ddb-299246015f2c",
                    "flow_status": "Running",
                    "node_rows": [{"node_id": "sensor_source", "status": "Running"}],
                },
            ),
        ):
            rc = board.serve(args, fake_zenoh, io.StringIO(sample_line))

        self.assertEqual(rc, 0)
        self.assertEqual(fake_zenoh.config.values["listen/endpoints"], "[]")
        self.assertEqual(fake_zenoh.config.values["connect/endpoints"], '["tcp/127.0.0.1:17447"]')
        self.assertTrue(fake_session.closed)
        metric_puts = [k for k, _ in fake_session.puts if k == "robot/tdpi-g1-310b1/diagnostics/metrics"]
        log_puts = [k for k, _ in fake_session.puts if k == "dviz/tdpi-g1-310b1/f072/logs"]
        self.assertGreaterEqual(len(metric_puts), 1)
        self.assertEqual(len(log_puts), 1)


class RealZenohIntegrationTests(unittest.TestCase):
    def test_real_zenoh_loopback_metrics_history_liveliness_and_drill(self) -> None:
        zenoh = _import_zenoh_or_skip(self)
        port = _free_tcp_port()
        endpoint = f"tcp/127.0.0.1:{port}"
        robot_id = "tdpi-g1-310b1"

        pub_session = board._open_session(zenoh, listen=endpoint, mode="peer")
        cli_session = board._open_session(zenoh, connect=endpoint, mode="peer")
        now_box = [2000.0]

        received_metrics: list[dict[str, Any]] = []
        metrics_sub = cli_session.declare_subscriber(
            f"robot/{robot_id}/diagnostics/metrics",
            lambda sample: received_metrics.append(
                json.loads(sample.payload.to_bytes().decode("utf-8"))
            ),
        )

        runs = board.Runs()
        runs.set_host("tdpi")
        publisher = board.Publisher(zenoh, None, robot_id, session=pub_session)
        publisher.serve_snapshot(runs)
        addon = probes.DiagnosticsAddon(
            publisher,
            runs,
            flow_name="arp_310b1_live",
            history_maxlen=4,
            enable_metrics=True,
            enable_drill_rpc=True,
            drill_token="zenoh-real-token",
            npu_probe=lambda: probes.parse_npu_smi_output(SAMPLE_NPU_SMI_310B1, 0),
            cpu_mem_probe=lambda: probes.parse_meminfo_and_load(SAMPLE_MEMINFO, 1.8),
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
            addon.start()
            publisher.announce("streaming")

            alive_ok = False
            deadline = time.monotonic() + 5.0
            while time.monotonic() < deadline:
                tokens = list(cli_session.liveliness().get(f"dviz/{robot_id}/f072/alive"))
                if any(getattr(r, "ok", None) is not None for r in tokens):
                    alive_ok = True
                    break
                time.sleep(0.05)
            self.assertTrue(alive_ok, "expected live liveliness token over real Zenoh session")

            for ts in (2000.0, 2010.0, 2020.0, 2030.0, 2040.0):
                now_box[0] = ts
                addon.collect_and_publish_metrics()

            deadline = time.monotonic() + 5.0
            while time.monotonic() < deadline and len(received_metrics) < 1:
                time.sleep(0.05)
            self.assertGreaterEqual(len(received_metrics), 1)
            self.assertEqual(received_metrics[0]["device_id"], robot_id)
            self.assertTrue(received_metrics[0]["layers"]["hardware"]["npu"]["available"])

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

            evicted_replies = list(
                cli_session.get(
                    f"robot/{robot_id}/diagnostics/history?device_id={robot_id};start_ts=0;end_ts=500"
                )
            )
            self.assertEqual(len(evicted_replies), 1)
            evicted_payload = json.loads(evicted_replies[0].ok.payload.to_bytes().decode("utf-8"))
            self.assertEqual(evicted_payload["count"], 0)
            self.assertTrue(evicted_payload["truncated"])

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
            publisher.close()
            try:
                cli_session.close()
            except Exception:  # noqa: BLE001
                pass


if __name__ == "__main__":
    unittest.main()
