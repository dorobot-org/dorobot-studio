#!/usr/bin/env python3
"""板端只读发布器：把 `dora run --log-format json` 的行流发到 Studio（Zenoh）。

D-090 之后这条链路不再走自定义 TCP 行协议，而是 nav 的 Zenoh：本进程是板侧的
**发布者 + 状态快照 queryable**，PC Studio 是订阅者。应用层只有这一条通道，也
没有自动回退到旧中继的分支。

# 只读输入

**只从 stdin 读**，不启动、不管理任何进程，不接受任何远程指令：

    dora run --log-format json /path/to/flow.yml | zenoh_board.py --robot tdpi \
        --listen tcp/0.0.0.0:7447 --zenoh-path /root/dorobot2/outputs/pilot-1/f072-zenoh-runtime-dOczAC0e

故障流由操作人员在板本地按既有方式启动，再把输出接进来。这样发布器不拥有
「替人跑流程」的能力。

# 发布内容（与 dviz-protocol 同一套信封，PC 侧复用已有解码）

- 存活令牌 `dviz/<robot>/f072/alive`（liveliness）。PC 用它区分「板上没人发」
  与「安静但对端还在」，不再靠猜。
- `dviz/<robot>/f072/logs`：一条 dora 记录一条 `MvizMessage`，`type` 为 `log`。
  `data` 与 `dviz_protocol::LogData` 同形，`metadata` 里带上 PC 判定失败所需的
  原始字段：
      dataflow_id  该行的 dataflow（运行串数据的唯一依据）
      target       dora 的 target（`daemon` 才可能是节点退出的权威记录）
      timestamp    板端 RFC3339 原文，不改成「收到的时间」
      stream       stdout/stderr（节点自己写的行）
- `dviz/<robot>/f072/state`：运行状态，`{"schema","state","ended_by"}`。启动即发
  `streaming`，stdin EOF 发 `ended`（带原因），退出前发 `closed`。PC 靠这条把
  「安静」与「结束了」分清，不必等到超过静默阈值去猜。
- `dviz/<robot>/f072/snapshot`：queryable，返回下文 `snapshot()` 的 JSON。回包
  用**自己声明的那个具体 key**，不读 `query.key_expr`，也不回通配 key。

# 不猜测失败

只有 dora 自己写出的 `exited with code N`（daemon、level=ERROR）才进节点的
`failed` 事实；普通日志行只记「收到过」，状态仍是 Unknown。消息里出现
"error"、或某节点最近没日志，都不构成失败。

# 结束与重连

stdin EOF 表示**上游结束**：快照 `state` 改为 `ended` 并保留 `--linger` 秒
（默认 300），期间新连上的 PC 仍可 query 到故障现场；之后进程退出、存活令牌
消失。发布器不重连上游、不重放历史；快照里只有它真的收到过的节点事实。

# 依赖

- Python 3.9+（板端 3.11/3.12 均可）。**不安装进任何 venv。**
- `eclipse-zenoh==1.10.2`，官方 `manylinux_2_28_aarch64`、`cp39-abi3` wheel，
  SHA256 `d732e89381c1ad28ee587ad11da4ed2d8b12d985f32d0485658c81b125f4ef9b`，
  与本仓库 Rust 侧 `zenoh = "=1.10.2"` 同版本。
- 用 `--zenoh-path <dir>` 指向**已有的解包目录**（该目录里有 `zenoh/` 包）。
  脚本把它插到 `sys.path` 首位，不改 `sys.prefix`、不装包、不碰正式环境。
  `/tmp` 若是 noexec，仍可放本 .py 源文件，扩展库只从 `--zenoh-path` 装载。

未在真板验收：本脚本与 PC 侧的联调要由持锁外环在 310B / Dora 1.1.0 上用真实
故障流跑过才算数。此前所有 TCP 中继的结果只记历史。
"""

from __future__ import annotations

import argparse
import json
import os
import queue
import signal
import sys
import threading
import time
from typing import Any

SCHEMA = "dorobot-live-status/2"
DEFAULT_LINGER = 300.0
# 与 PC 侧 MAX_LOG_LINES / nav-bridge MAX_TEXT 对齐：正文截断到 2048 字节，
# 每条运行最多留这么多条节点事实，避免一条刷屏的节点把内存和快照撑爆。
MAX_TEXT = 2048
MAX_NODES = 64
MAX_NOTICES = 32


def _clip(text: str, limit: int = MAX_TEXT) -> str:
    """按字符截断（不是字节），保证 UTF-8 不被切在中间。"""
    if len(text) <= limit:
        return text
    return text[:limit]


def _plain(text: str) -> str:
    """剥掉终端控制符：daemon 的报错正文会给 TTY 上色，PC 侧要纯文本。"""
    out = []
    for ch in text:
        if ch == "\x1b":
            out.append(" ")
            continue
        if ord(ch) < 0x20 and ch not in "\n\t":
            continue
        out.append(ch)
    return "".join(out)


class Runs:
    """按 dataflow_id 分开记录事实。同一块板同时跑两条运行时不串数据。"""

    def __init__(self) -> None:
        self._lock = threading.Lock()
        self._runs: dict[str, dict[str, Any]] = {}
        self._order: list[str] = []
        self._notices: list[str] = []
        self._state = "streaming"
        self._started = _now()
        self._updated = self._started
        self._host = ""

    def note(self, message: str) -> None:
        with self._lock:
            self._notices.append(message)
            del self._notices[:-MAX_NOTICES]
            self._updated = _now()

    def set_state(self, state: str) -> None:
        with self._lock:
            self._state = state
            self._updated = _now()

    def set_host(self, host: str) -> None:
        with self._lock:
            self._host = host

    def run(self, dataflow_id: str) -> dict[str, Any]:
        """取（必要时新建）一条运行的记录。调用方已持锁。"""
        entry = self._runs.get(dataflow_id)
        if entry is None:
            entry = {
                "dataflow_id": dataflow_id,
                "first_at": None,
                "last_at": None,
                "events": 0,
                "nodes": {},
            }
            self._runs[dataflow_id] = entry
            self._order.append(dataflow_id)
        return entry

    def accept(self, record: dict[str, Any]) -> bool:
        """收一条 dora 记录。返回它是否进了数据流（信封/噪声返回 False）。"""
        level = record.get("level")
        if not isinstance(level, str):
            return False
        dataflow_id = record.get("dataflow_id")
        if not isinstance(dataflow_id, str) or not dataflow_id:
            # daemon 全局行（没有 dataflow_id）：属于整块板，不属于任何运行。
            with self._lock:
                message = _plain(str(record.get("message") or "")).strip()
                if message:
                    self._notices.append(f"{level} · {_clip(message, 200)}")
                    del self._notices[:-MAX_NOTICES]
                    self._updated = _now()
            return False

        stamp = record.get("timestamp")
        stamp = stamp if isinstance(stamp, str) else None
        node_id = record.get("node_id")
        node_id = node_id if isinstance(node_id, str) and node_id else None
        message = _plain(str(record.get("message") or ""))

        with self._lock:
            entry = self.run(dataflow_id)
            entry["events"] += 1
            if stamp:
                if entry["first_at"] is None:
                    entry["first_at"] = stamp
                entry["last_at"] = stamp
            self._updated = _now()
            if node_id is None:
                return True
            node = entry["nodes"].get(node_id)
            if node is None:
                if len(entry["nodes"]) >= MAX_NODES:
                    return True
                node = {
                    "node_id": node_id,
                    "events": 0,
                    "level": None,
                    "exit_code": None,
                    "failed_at": None,
                    "message": None,
                }
                entry["nodes"][node_id] = node
            node["events"] += 1
            node["level"] = level
            if _is_node_exit(record, message):
                node["exit_code"] = _exit_code(message)
                node["failed_at"] = stamp
                node["message"] = _clip(message)
            return True

    def snapshot(self) -> dict[str, Any]:
        with self._lock:
            runs = []
            for dataflow_id in self._order:
                entry = self._runs[dataflow_id]
                runs.append(
                    {
                        "dataflow_id": entry["dataflow_id"],
                        "first_at": entry["first_at"],
                        "last_at": entry["last_at"],
                        "events": entry["events"],
                        "nodes": [entry["nodes"][key] for key in entry["nodes"]],
                    }
                )
            return {
                "schema": SCHEMA,
                "host": self._host,
                "source": "dora run --log-format json (board stdin)",
                "state": self._state,
                "started_at": self._started,
                "updated_at": self._updated,
                "runs": runs,
                "notices": list(self._notices),
            }


def _now() -> str:
    return time.strftime("%Y-%m-%dT%H:%M:%S", time.gmtime()) + "Z"


def _is_node_exit(record: dict[str, Any], message: str) -> bool:
    """daemon 判定节点异常退出的权威记录。

    与 nav-bridge / PC 侧同一条规则：`target == "daemon"`、level=ERROR、
    正文以 `exited with code` 开头。节点自己打印的 stdout 行不算。
    """
    return (
        record.get("target") == "daemon"
        and str(record.get("level") or "").upper() == "ERROR"
        and message.lstrip().startswith("exited with code")
    )


def _exit_code(message: str) -> int | None:
    rest = message.lstrip()[len("exited with code") :].lstrip()
    digits = ""
    for ch in rest:
        if ch.isdigit() or (ch == "-" and not digits):
            digits += ch
        else:
            break
    try:
        return int(digits)
    except ValueError:
        return None


def _log_message(record: dict[str, Any]) -> bytes:
    """一条 dora 记录 → dviz `log` 消息（JSON 信封，无二进制段）。"""
    level = str(record.get("level") or "INFO").upper()
    metadata = {
        "dataflow_id": str(record.get("dataflow_id") or ""),
        "target": str(record.get("target") or ""),
        "timestamp": str(record.get("timestamp") or ""),
        "stream": str(record.get("stream") or ""),
    }
    header = {
        "type": "log",
        "timestamp": None,
        "data": {
            "level": level,
            "message": _clip(_plain(str(record.get("message") or ""))),
            "node_id": str(record.get("node_id") or ""),
            "metadata": {k: v for k, v in metadata.items() if v},
        },
    }
    return json.dumps(header, ensure_ascii=False).encode("utf-8")


def _load_zenoh(path: str | None):
    if path:
        # 已有的解包目录优先；不安装、不写 site-packages、不改 venv。
        sys.path.insert(0, os.path.abspath(path))
    import zenoh  # noqa: PLC0415  (deliberate: import only after sys.path is fixed)

    return zenoh


def _open_session(zenoh, listen: str):
    config = zenoh.Config()
    endpoints = json.dumps([listen])
    for key, value in (
        ("mode", '"peer"'),
        ("listen/endpoints", endpoints),
        ("connect/endpoints", "[]"),
        ("scouting/multicast/enabled", "false"),
        ("transport/shared_memory/enabled", "false"),
    ):
        config.insert_json5(key, value)
    return zenoh.open(config)


def _pump_stdin(stream, out: "queue.Queue[str | None]") -> None:
    """读 stdin 的**专用线程**。

    为什么要有这个线程：`for line in sys.stdin` 会阻塞在 `read` 上，而 Python 的
    信号处理器只会在主线程里跑、也不会打断正在阻塞的系统调用。所以「只 set 一个
    Event」在主线程阻塞读时根本进不去——上游空闲（stdin 没有新行也没 EOF）时，
    用户按 Ctrl-C / `kill` 之后进程会一直挂着，直到下一条日志到达。

    把读放进守护线程、主线程只等队列，阻塞点就变成 `Queue.get(timeout=)`：它
    可被信号打断，主线程每 `--tick` 秒就能看一次停止标志。上游 EOF 时投一个
    `None` 作为哨兵，主线程据此进入「已结束」阶段。
    """
    try:
        for line in stream:
            out.put(line)
    except (OSError, ValueError):
        # stdin 被关掉（例如管道对端撤销）：按 EOF 处理，不当作故障。
        pass
    finally:
        out.put(None)


class Publisher:
    def __init__(self, zenoh_mod, listen: str, robot: str) -> None:
        self._zenoh = zenoh_mod
        self._router = f"dviz/{robot}/f072"
        self._session = _open_session(zenoh_mod, listen)
        self._logs = self._session.declare_publisher(f"{self._router}/logs")
        self._state = self._session.declare_publisher(f"{self._router}/state")
        self._token = self._session.liveliness().declare_token(f"{self._router}/alive")
        self._queryable = None

    def serve_snapshot(self, runs: Runs) -> None:
        """声明快照 queryable。只回一份 JSON，不接受任何写操作。"""
        # 回包用的 key 自己持有：不读 `query.key_expr`，免得依赖 zenoh-python
        # 各小版本里 Query 的属性名与类型。快照是我们自己声明的那个 key。
        key = f"{self._router}/snapshot"

        def handler(query) -> None:
            body = json.dumps(runs.snapshot(), ensure_ascii=False).encode("utf-8")
            query.reply(key, body)

        self._queryable = self._session.declare_queryable(key, handler)

    def put(self, payload: bytes) -> None:
        self._logs.put(payload)

    def announce(self, state: str, ended_by: str | None = None) -> None:
        """在 `.../state` 上说一句：我还在跑 / 我结束了 / 我关掉了。

        与快照里的 `state` 是同一件事的两个出口——订阅者不必先查快照才知道
        板端收工了，晚连上的 PC 也仍能从前一份快照读到同样的结论。
        """
        body: dict[str, Any] = {"schema": SCHEMA, "state": state}
        if ended_by:
            body["ended_by"] = ended_by
        try:
            self._state.put(json.dumps(body, ensure_ascii=False).encode("utf-8"))
        except Exception:  # noqa: BLE001 - 通知失败不该让发布器停下
            pass

    def close(self) -> None:
        for item in (self._queryable, self._logs, self._state, self._token):
            try:
                if item is not None:
                    item.undeclare()
            except Exception:  # noqa: BLE001 - undeclare must never mask the exit
                pass
        try:
            self._session.close()
        except Exception:  # noqa: BLE001
            pass


def parse_args(argv: list[str] | None = None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--robot", default="tdpi", help="device name in the topic")
    parser.add_argument(
        "--listen",
        default="tcp/0.0.0.0:7447",
        help="Zenoh listen endpoint (tcp/<addr>:<port> is a normal Zenoh endpoint)",
    )
    parser.add_argument(
        "--zenoh-path",
        default=None,
        help="directory holding the unpacked eclipse-zenoh package (its zenoh/ dir)",
    )
    parser.add_argument(
        "--linger",
        type=float,
        default=DEFAULT_LINGER,
        help="seconds to keep the snapshot queryable after stdin ends",
    )
    parser.add_argument(
        "--tick",
        type=float,
        default=0.2,
        help="how often the main loop checks for EOF and for a stop signal",
    )
    return parser.parse_args(argv)


def serve(args, zenoh_mod, stream=None) -> int:
    """跑一次发布会话，直到 stdin EOF（加 linger）或收到停止信号。

    拆出来是为了让「启动 → 转发 → 结束」这条路可以在没有 Zenoh、没有板子的
    环境里被测试覆盖：测试传入一个假的 `zenoh_mod` 和一个假的 stdin。
    """
    stream = sys.stdin if stream is None else stream
    runs = Runs()
    runs.set_host(_hostname())
    publisher = Publisher(zenoh_mod, args.listen, args.robot)
    publisher.serve_snapshot(runs)
    # 一上来就说清楚「我在跑」。先发状态再读 stdin：晚连上的 PC 若只在
    # `.../state` 上听，也能立刻知道这块板是活的。
    publisher.announce("streaming")

    stop = threading.Event()

    def on_signal(*_unused) -> None:
        # 这里只 set 标志。真正的退出在主线程的循环里发生，因此不会在信号
        # 处理器里做 undeclare/close 这类可能阻塞的动作。
        stop.set()

    previous = {}
    for name in ("SIGINT", "SIGTERM"):
        signum = getattr(signal, name, None)
        if signum is None:
            continue
        try:
            previous[signum] = signal.signal(signum, on_signal)
        except (ValueError, OSError):
            # 不在主线程（测试里常见）时无法安装处理器：忽略，靠 Event 停。
            pass

    incoming: "queue.Queue[str | None]" = queue.Queue()
    threading.Thread(
        target=_pump_stdin, args=(stream, incoming), name="stdin-pump", daemon=True
    ).start()

    ended_by = None
    try:
        while not stop.is_set():
            try:
                line = incoming.get(timeout=max(0.02, args.tick))
            except queue.Empty:
                continue
            if line is None:
                ended_by = "upstream ended · stdin EOF"
                break
            line = line.strip()
            if not line:
                continue
            try:
                record = json.loads(line)
            except json.JSONDecodeError:
                # SSH 横幅、Python traceback 之类：不进数据流，折成一条提示。
                runs.note(_clip(line, 200))
                continue
            if not isinstance(record, dict):
                continue
            runs.accept(record)
            publisher.put(_log_message(record))

        if ended_by is None:
            # 收到停止信号：上游还在跑，但我们被要求停下。快照明确说这是
            # 我们停的，不是板上运行结束，免得 PC 把「发布者 Ctrl-C」当成故障。
            ended_by = "publisher stopped by signal"
            runs.note(ended_by)
        runs.set_state("ended")
        # 主动宣告，而不是让 PC 靠「多久没消息」去猜：stdin EOF 之后我们还会
        # 留着快照一段时间，那段安静是**正常收尾**，不是停滞。
        publisher.announce("ended", ended_by)

        # 保留快照一段时间，让晚连上的 PC 还能看到故障现场。这一段同样只在
        # 主线程等，信号随时能把它缩短。
        deadline = time.monotonic() + max(0.0, args.linger)
        while not stop.is_set() and time.monotonic() < deadline:
            time.sleep(max(0.02, args.tick))
    finally:
        for signum, handler in previous.items():
            try:
                signal.signal(signum, handler)
            except (ValueError, OSError):
                pass
        runs.set_state("closed")
        publisher.announce("closed")
        publisher.close()
    return 0


def _hostname() -> str:
    try:
        return os.uname().nodename
    except AttributeError:  # 非 Unix
        return os.environ.get("HOSTNAME", "")


def main(argv: list[str] | None = None, stream=None) -> int:
    args = parse_args(argv)
    zenoh_mod = _load_zenoh(args.zenoh_path)
    return serve(args, zenoh_mod, stream)


if __name__ == "__main__":
    raise SystemExit(main())
