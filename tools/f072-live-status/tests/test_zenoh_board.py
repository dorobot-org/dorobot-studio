#!/usr/bin/env python3
"""板端发布器的纯逻辑测试：不需要 zenoh、不需要板子。

被测的是「收一条 dora 记录 → 记成什么事实」与「快照长什么样」，因为 PC 侧
`exited with code N` 的判定、运行隔离和原始时间戳都建立在这上面。真实 Zenoh
的 import/open/put/queryable 只能上板验，这里不假装覆盖。

夹具借用 core 的 `preflight-two-flows.ndjson`：那是同一条连接上按顺序抓到的
真实字节，两条 dataflow 一条失败、一条健康，正好能验「不串数据」。

    python3 -m unittest discover -s tools/f072-live-status/tests -v
"""

from __future__ import annotations

import io
import json
import os
import signal
import sys
import threading
import time
import unittest

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, os.path.dirname(HERE))

import zenoh_board as board  # noqa: E402

FIXTURE = os.path.join(
    HERE,
    "..",
    "..",
    "..",
    "crates",
    "dorobot-studio-core",
    "tests",
    "fixtures",
    "live",
    "preflight-two-flows.ndjson",
)
FAILED_FLOW = "01a23afa-d8b9-7c44-84be-5ada96f2f2f3"
HEALTHY_FLOW = "01a23afb-18b6-7a04-ae24-c69b9440edda"


def records():
    """夹具里的 dora 记录（跳过中继信封，那些不是本脚本的输入）。"""
    with open(FIXTURE, encoding="utf-8") as handle:
        for line in handle:
            line = line.strip()
            if not line:
                continue
            value = json.loads(line)
            if isinstance(value, dict) and "level" in value:
                yield value


class BoardSample(unittest.TestCase):
    def setUp(self) -> None:
        self.runs = board.Runs()
        for record in records():
            self.runs.accept(record)

    def test_failure_is_only_the_daemon_exit(self) -> None:
        snapshot = self.runs.snapshot()
        runs = {run["dataflow_id"]: run for run in snapshot["runs"]}
        self.assertEqual(set(runs), {FAILED_FLOW, HEALTHY_FLOW})

        failed = {
            node["node_id"]: node for node in runs[FAILED_FLOW]["nodes"]
        }
        self.assertEqual(failed["f071_sink"]["exit_code"], 1)
        self.assertEqual(failed["f071_sink"]["level"], "ERROR")
        self.assertIn("mismatch on ['correlation_id']", failed["f071_sink"]["message"])
        # 同一条失败运行里的其它节点没有被连坐。
        for name, node in failed.items():
            if name != "f071_sink":
                self.assertIsNone(node["exit_code"], name)

    def test_the_healthy_run_inherits_nothing(self) -> None:
        runs = {run["dataflow_id"]: run for run in self.runs.snapshot()["runs"]}
        for node in runs[HEALTHY_FLOW]["nodes"]:
            self.assertIsNone(node["exit_code"], node["node_id"])
            self.assertIsNone(node["failed_at"], node["node_id"])

    def test_events_are_counted_per_run(self) -> None:
        runs = {run["dataflow_id"]: run for run in self.runs.snapshot()["runs"]}
        self.assertEqual(runs[FAILED_FLOW]["events"], 58)
        self.assertEqual(runs[HEALTHY_FLOW]["events"], 50)

    def test_board_timestamps_are_kept_verbatim(self) -> None:
        runs = {run["dataflow_id"]: run for run in self.runs.snapshot()["runs"]}
        first = runs[FAILED_FLOW]["first_at"]
        self.assertTrue(first.startswith("2026-12-03T"), first)
        self.assertTrue(first.endswith("Z"), first)


class Judgement(unittest.TestCase):
    def test_a_node_printing_error_is_not_a_failure(self) -> None:
        runs = board.Runs()
        runs.accept(
            {
                "level": "stdout",
                "dataflow_id": "flow-a",
                "node_id": "planner",
                "message": "caught RuntimeError, retrying",
                "timestamp": "2026-12-03T08:00:00Z",
            }
        )
        node = runs.snapshot()["runs"][0]["nodes"][0]
        self.assertIsNone(node["exit_code"])
        self.assertIsNone(node["failed_at"])

    def test_a_quiet_node_is_not_a_failure(self) -> None:
        runs = board.Runs()
        runs.accept(
            {
                "level": "DEBUG",
                "dataflow_id": "flow-a",
                "node_id": "planner",
                "message": "spawning node",
                "timestamp": "2026-12-03T08:00:00Z",
            }
        )
        node = runs.snapshot()["runs"][0]["nodes"][0]
        self.assertIsNone(node["exit_code"])

    def test_the_exit_record_needs_the_daemon_target(self) -> None:
        # 同一个正文，但不是 daemon 写的：节点自己在打印，不算退出。
        runs = board.Runs()
        runs.accept(
            {
                "level": "ERROR",
                "dataflow_id": "flow-a",
                "node_id": "planner",
                "target": "planner",
                "message": "exited with code 1 (simulated)",
                "timestamp": "2026-12-03T08:00:00Z",
            }
        )
        node = runs.snapshot()["runs"][0]["nodes"][0]
        self.assertIsNone(node["exit_code"])

    def test_negative_exit_code_parses(self) -> None:
        self.assertEqual(board._exit_code("exited with code -9 with stderr"), -9)
        self.assertEqual(board._exit_code("exited with code 1 with stderr"), 1)

    def test_lines_without_a_dataflow_are_not_a_run(self) -> None:
        runs = board.Runs()
        runs.accept({"level": "DEBUG", "message": "coordinator started"})
        snapshot = runs.snapshot()
        self.assertEqual(snapshot["runs"], [])
        self.assertTrue(snapshot["notices"])


class Wire(unittest.TestCase):
    def test_a_dora_record_becomes_a_dviz_log_envelope(self) -> None:
        payload = board._log_message(
            {
                "level": "ERROR",
                "dataflow_id": FAILED_FLOW,
                "node_id": "f071_sink",
                "target": "daemon",
                "timestamp": "2026-12-03T08:17:29.677432377Z",
                "message": "exited with code 1\n  detail",
            }
        )
        header = json.loads(payload.decode("utf-8"))
        self.assertEqual(header["type"], "log")
        data = header["data"]
        self.assertEqual(data["level"], "ERROR")
        self.assertEqual(data["node_id"], "f071_sink")
        self.assertEqual(data["metadata"]["dataflow_id"], FAILED_FLOW)
        self.assertEqual(data["metadata"]["target"], "daemon")
        # 时间戳原样，不被换成「PC 收到的时间」。
        self.assertEqual(data["metadata"]["timestamp"], "2026-12-03T08:17:29.677432377Z")

    def test_control_characters_are_stripped(self) -> None:
        payload = board._log_message(
            {"level": "INFO", "node_id": "n", "dataflow_id": "f", "message": "\x1b[31mred\x1b[0m"}
        )
        data = json.loads(payload.decode("utf-8"))["data"]
        self.assertNotIn("\x1b", data["message"])
        self.assertIn("red", data["message"])

    def test_a_long_message_is_clipped(self) -> None:
        payload = board._log_message(
            {"level": "INFO", "node_id": "n", "dataflow_id": "f", "message": "x" * 5000}
        )
        data = json.loads(payload.decode("utf-8"))["data"]
        self.assertEqual(len(data["message"]), board.MAX_TEXT)

    def test_the_snapshot_names_its_schema(self) -> None:
        self.assertEqual(board.Runs().snapshot()["schema"], board.SCHEMA)


class FakeQuery:
    def __init__(self) -> None:
        self.replies = []

    def reply(self, key, body) -> None:
        self.replies.append((key, body))


class FakePublisher:
    def __init__(self, app, key: str) -> None:
        self.app, self.key, self.undeclared = app, key, False
        app.published.append(key)

    def put(self, payload: bytes) -> None:
        self.app.puts.append((self.key, payload))

    def undeclare(self) -> None:
        self.undeclared = True


class FakeToken:
    def __init__(self, app, key: str) -> None:
        self.app, self.key, self.undeclared = app, key, False
        app.tokens.append(key)

    def undeclare(self) -> None:
        self.undeclared = True


class FakeQueryable:
    def __init__(self, app, key: str, handler) -> None:
        self.app, self.key, self.handler, self.undeclared = app, key, handler, False
        app.queryables.append(key)

    def undeclare(self) -> None:
        self.undeclared = True

    def ask(self) -> dict:
        query = FakeQuery()
        self.handler(query)
        self.assert_replied = query.replies
        (_key, body), = query.replies
        return json.loads(body.decode("utf-8"))


class FakeLiveliness:
    def __init__(self, app) -> None:
        self.app = app

    def declare_token(self, key: str) -> FakeToken:
        return FakeToken(self.app, key)


class FakeSession:
    def __init__(self, app) -> None:
        self.app = app

    def declare_publisher(self, key: str) -> FakePublisher:
        return FakePublisher(self.app, key)

    def liveliness(self) -> FakeLiveliness:
        return FakeLiveliness(self.app)

    def declare_queryable(self, key: str, handler) -> FakeQueryable:
        return FakeQueryable(self.app, key, handler)

    def close(self) -> None:
        self.app.closed = True


class FakeConfig:
    def __init__(self) -> None:
        self.values = {}

    def insert_json5(self, key, value) -> None:
        self.values[key] = value


class FakeZenoh:
    """只实现本脚本用到的四个动作：Config / open / publisher / queryable。"""

    def __init__(self) -> None:
        self.published: list[str] = []
        self.tokens: list[str] = []
        self.queryables: list[str] = []
        self.puts: list[tuple[str, bytes]] = []
        self.closed = False
        self.config = None

    def Config(self) -> FakeConfig:  # noqa: N802 - mirrors zenoh's API
        return FakeConfig()

    def open(self, config):  # noqa: A003 - mirrors zenoh's API
        self.config = config
        return FakeSession(self)


class Lifecycle(unittest.TestCase):
    """启动 → 转发 → 结束，走的是产品里真的 `serve()`，不是复刻一份。"""

    def _args(self, **changes):
        args = board.parse_args(
            ["--robot", "tdpi", "--listen", "tcp/127.0.0.1:7447", "--linger", "0", "--tick", "0.02"]
        )
        for key, value in changes.items():
            setattr(args, key, value)
        return args

    def test_start_declares_the_public_keys(self) -> None:
        fake = FakeZenoh()
        board.serve(self._args(), fake, io.StringIO(""))
        self.assertEqual(
            fake.published, ["dviz/tdpi/f072/logs", "dviz/tdpi/f072/state"]
        )
        self.assertEqual(fake.tokens, ["dviz/tdpi/f072/alive"])
        self.assertEqual(fake.queryables, ["dviz/tdpi/f072/snapshot"])
        # 监听端点原样进去，没有偷偷改成别的端口。
        self.assertEqual(fake.config.values["listen/endpoints"], '["tcp/127.0.0.1:7447"]')
        self.assertEqual(fake.config.values["mode"], '"peer"')

    def test_records_are_forwarded_and_the_run_ends_on_eof(self) -> None:
        fake = FakeZenoh()
        lines = "".join(
            json.dumps(record) + "\n"
            for record in [
                {
                    "level": "DEBUG",
                    "dataflow_id": HEALTHY_FLOW,
                    "node_id": "f071_echo",
                    "target": "daemon",
                    "message": "spawning node",
                    "timestamp": "2026-12-03T08:17:27.742424574Z",
                },
                {
                    "level": "ERROR",
                    "dataflow_id": FAILED_FLOW,
                    "node_id": "f071_sink",
                    "target": "daemon",
                    "message": "exited with code 1 with stderr output:",
                    "timestamp": "2026-12-03T08:17:29.677432377Z",
                },
            ]
        )
        board.serve(self._args(), fake, io.StringIO(lines))

        logs = [payload for key, payload in fake.puts if key.endswith("/logs")]
        self.assertEqual(len(logs), 2, "两条记录各发一条消息")
        payload = logs[1]
        header = json.loads(payload.decode("utf-8"))
        self.assertEqual(header["data"]["node_id"], "f071_sink")
        self.assertEqual(header["data"]["metadata"]["dataflow_id"], FAILED_FLOW)
        # EOF 之后必须把会话收干净：不留发布者、不留存活令牌。
        self.assertTrue(fake.closed, "Zenoh 会话应已关闭")

    def test_the_state_key_says_streaming_then_ended_then_closed(self) -> None:
        """`.../state` 上必须真的说出这三件事，且顺序是 streaming → ended → closed。

        PC 侧靠这条把「安静」与「结束」分开：stdin EOF 之后本进程还会留着快照
        一段时间，那段安静是正常收尾，不是停悳。少了这条，界面只能去猜。
        """
        fake = FakeZenoh()
        board.serve(self._args(), fake, io.StringIO(""))

        states = [
            json.loads(payload.decode("utf-8"))
            for key, payload in fake.puts
            if key == "dviz/tdpi/f072/state"
        ]
        self.assertEqual(
            [item["state"] for item in states], ["streaming", "ended", "closed"]
        )
        self.assertEqual(states[1]["ended_by"], "upstream ended · stdin EOF")
        # 每一条都带自己的 schema，PC 侧不必靠猜版本。
        self.assertTrue(all(item["schema"] == board.SCHEMA for item in states))
        # `closed` 之后没有别的话要说。
        self.assertNotIn("ended_by", states[2])

    def test_a_stop_signal_is_not_reported_as_a_board_failure(self) -> None:
        """被 Ctrl-C 停下的发布器，`ended_by` 要写明「是我们停的」。

        否则 PC 会把「操作员按了 Ctrl-C」当成板上运行已经结束，甚至当成故障。
        这条走真的信号路径：给一个永不结束的上游，再用 SIGINT 打它。
        """

        class Blocking(io.StringIO):
            """永不 EOF 的上游：模拟「板上还在跑，但操作员要停下发布器」。"""

            def __init__(self) -> None:
                super().__init__("")

            def __iter__(self):
                stop = threading.Event()
                stop.wait(5.0)  # 被 SIGINT 打断的 serve 不会等这么久
                return iter(())

        fake = FakeZenoh()
        timer = threading.Timer(0.2, lambda: os.kill(os.getpid(), signal.SIGINT))
        timer.start()
        try:
            board.serve(self._args(), fake, Blocking())
        finally:
            timer.cancel()
            timer.join()

        states = [
            json.loads(payload.decode("utf-8"))
            for key, payload in fake.puts
            if key == "dviz/tdpi/f072/state"
        ]
        self.assertEqual(states[1]["state"], "ended")
        self.assertEqual(states[1]["ended_by"], "publisher stopped by signal")
        self.assertEqual(states[-1]["state"], "closed")

    def test_a_silent_upstream_does_not_wedge_the_process(self) -> None:
        """stdin 空闲 + SIGTERM：真实子进程，真信号。

        `for line in sys.stdin` 会阻塞在 read 上，信号处理器只 set 标志是打不断的；
        这里用真的管道（永远不写也不关）确认进程会在毫秒级退出，而不是等 linger
        或等下一条日志。
        """
        import subprocess
        import tempfile

        with tempfile.TemporaryDirectory() as tmp:
            # 一个假的 zenoh 包：目录里放 zenoh/__init__.py，--zenoh-path 指过去。
            pkg = os.path.join(tmp, "zenoh")
            os.makedirs(pkg)
            with open(os.path.join(pkg, "__init__.py"), "w", encoding="utf-8") as handle:
                handle.write(
                    "class _Thing:\n"
                    "    def undeclare(self):\n"
                    "        pass\n"
                    "    def put(self, payload):\n"
                    "        pass\n"
                    "    def reply(self, key, body):\n"
                    "        pass\n"
                    "class _Liveliness:\n"
                    "    def declare_token(self, key):\n"
                    "        return _Thing()\n"
                    "class _Session:\n"
                    "    def declare_publisher(self, key):\n"
                    "        return _Thing()\n"
                    "    def liveliness(self):\n"
                    "        return _Liveliness()\n"
                    "    def declare_queryable(self, key, handler):\n"
                    "        return _Thing()\n"
                    "    def close(self):\n"
                    "        pass\n"
                    "class Config:\n"
                    "    def insert_json5(self, key, value):\n"
                    "        pass\n"
                    "def open(config):\n"
                    "    return _Session()\n"
                )
            script = os.path.join(os.path.dirname(HERE), "zenoh_board.py")
            proc = subprocess.Popen(
                [
                    sys.executable,
                    script,
                    "--zenoh-path",
                    tmp,
                    "--listen",
                    "tcp/127.0.0.1:0",
                    "--linger",
                    "120",  # 故意很长：若 SIGTERM 打不断，测试会等满两分钟
                ],
                stdin=subprocess.PIPE,
                stdout=subprocess.PIPE,
                stderr=subprocess.PIPE,
            )
            try:
                time.sleep(1.0)  # 让它进到「等 stdin」的稳定状态
                started = time.monotonic()
                proc.terminate()  # SIGTERM
                code = proc.wait(timeout=10)
                elapsed = time.monotonic() - started
            finally:
                if proc.poll() is None:
                    proc.kill()
                    proc.wait(timeout=10)
                for pipe in (proc.stdin, proc.stdout, proc.stderr):
                    if pipe is not None:
                        pipe.close()
            self.assertEqual(code, 0, "SIGTERM 应以 0 正常退出")
            self.assertLess(elapsed, 5.0, f"SIGTERM 后用了 {elapsed:.1f}s 才退出")


class Projection(unittest.TestCase):
    """快照投影：PC 靠它恢复状态，字段名不能随手改。"""

    def test_the_snapshot_carries_the_failure_with_its_run(self) -> None:
        fake = FakeZenoh()
        args = board.parse_args(["--linger", "0", "--tick", "0.02"])
        stream = io.StringIO(
            json.dumps(
                {
                    "level": "ERROR",
                    "dataflow_id": FAILED_FLOW,
                    "node_id": "f071_sink",
                    "target": "daemon",
                    "message": "exited with code 1 with stderr output:\n mismatch on ['correlation_id']",
                    "timestamp": "2026-12-03T08:17:29.677432377Z",
                }
            )
            + "\n"
        )
        captured = {}

        class Recorder(FakeZenoh):
            def open(self, config):  # noqa: A003
                session = FakeSession(self)
                original = session.declare_queryable

                def declare(key, handler):
                    item = original(key, handler)
                    captured["item"] = item
                    return item

                session.declare_queryable = declare
                return session

        # 在 linger 窗口里问，而不是等 serve 返回之后——返回之后会话已经关闭，
        # 真实 PC 也拿不到那一刻的快照。这里用线程跑 serve，主线程去问。
        args.linger = 1.0
        worker = threading.Thread(target=board.serve, args=(args, Recorder(), stream))
        worker.start()
        for _ in range(200):
            if "item" in captured:
                break
            time.sleep(0.01)
        time.sleep(0.15)  # 让 EOF 与 state=ended 发生，linger 还没结束
        snapshot = captured["item"].ask()
        worker.join(timeout=5)
        self.assertEqual(snapshot["state"], "ended")
        run = snapshot["runs"][0]
        self.assertEqual(run["dataflow_id"], FAILED_FLOW)
        self.assertEqual(run["nodes"][0]["exit_code"], 1)
        self.assertEqual(run["nodes"][0]["level"], "ERROR")


if __name__ == "__main__":
    unittest.main()
