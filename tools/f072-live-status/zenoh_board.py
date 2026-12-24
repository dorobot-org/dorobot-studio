#!/usr/bin/env python3
"""板端单一 `#67` 只读发布器：把 `dora run --log-format json` 与可选 F-07.2 四层诊断发到 Studio（Zenoh）。

D-090 之后这条链路不再走自定义 TCP 行协议，而是 Zenoh：本进程是板侧唯一的
**`#67` 发布者 + 状态快照 queryable**（并可通过 `--diagnostics` / `--poll-dora-logs` /
`--enable-drill-rpc --drill-token ...` 在同一会话上挂载 F-07.2 四层诊断指标、历史窗口查询、
真实 `dorobot logs` 增量游标轮询与带令牌保护的断连演练）。PC Studio 是订阅者，
应用层只有这一条通道，也没有自动回退到旧中继的分支。

# 默认只读管道模式（100% 保持既有行为）

默认**只从 stdin 读**，不启动、不管理任何进程，不接受任何远程指令：

    dora run --log-format json /path/to/flow.yml | zenoh_board.py --robot tdpi \
        --listen tcp/0.0.0.0:7447 --zenoh-path /root/dorobot2/outputs/pilot-1/f072-zenoh-runtime-dOczAC0e

故障流由操作人员在板本地按既有方式启动，再把输出接进来。这样发布器不拥有
「替人跑流程」的能力。

# 可选 F-07.2 全栈诊断扩展（同会话、机器人控制总线 100% 纯只读）

附加 `--diagnostics`（可配合 `--connect tcp/127.0.0.1:17447` 接入板端共享 ARP Zenoh
Router、`--flow-name <name>`、`--poll-dora-logs` 或 `--stdin-logs`）后，本进程在
**同一条 Zenoh 会话**上额外提供：

- `robot/<robot>/diagnostics/metrics`：四层实时运行指标（硬件 CPU/内存/`npu-smi`、
  中间件 `dora`/`dorobot` 存活节点、驱动 `arp_sdk` 与只读 `robot/<robot>/state`、任务层
  `#67` 状态），样本写入内存环形历史缓冲区；
- `robot/<robot>/diagnostics/history`：按 `device_id`、`start_ts`、`end_ts`、`limit`
  精确过滤的 queryable（支持 Zenoh 1.x `;` 与 `&` 参数，严格保证 `count == len(items)`
  与环形淘汰截断标识）；
- 可选断连演练（默认关闭）：仅当同时传入 `--enable-drill-rpc` **与非空 `--drill-token`**
  （或环境变量 `ARP_DIAGNOSTICS_DRILL_TOKEN`）时才声明独立 queryable
  `dviz/<robot>/f072/drill`（支持 `?action=disconnect|reconnect;token=...`）。
  **永不订阅或写入 `robot/<robot>/cmd/request` 与 `cmd/response`。**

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

默认模式下 stdin EOF 表示**上游结束**：快照 `state` 改为 `ended` 并保留 `--linger` 秒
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
"""

from __future__ import annotations

import argparse
import json
import os
from pathlib import Path
import queue
import signal
import sys
import threading
import time
from typing import Any

# 支持作为脚本直接运行或从其它目录导入
_HERE = os.path.dirname(os.path.abspath(__file__))
if _HERE not in sys.path:
    sys.path.insert(0, _HERE)

from diagnostics_probes import (  # noqa: E402
    DEFAULT_BOARD_LABEL,
    DEFAULT_HISTORY_LIMIT,
    DiagnosticsAddon,
    is_flow_terminal_status,
    is_node_alive_status,
    validate_drill_token,
)

SCHEMA = "dorobot-live-status/2"
DEFAULT_LISTEN = "tcp/0.0.0.0:7447"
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
        self._robot_id: str | None = None
        self._flow_name: str = ""
        self._active_flow_uuid: str | None = None
        self._track_active_flow = False

    @property
    def state(self) -> str:
        with self._lock:
            return self._state

    @property
    def host(self) -> str:
        with self._lock:
            return self._host

    @property
    def active_flow_uuid(self) -> str | None:
        with self._lock:
            return self._active_flow_uuid

    def enable_active_flow_tracking(self) -> None:
        with self._lock:
            self._track_active_flow = True

    def set_robot_id(self, robot_id: str) -> None:
        with self._lock:
            self._robot_id = robot_id.strip() or None

    def set_flow_name(self, flow_name: str) -> None:
        with self._lock:
            self._flow_name = flow_name.strip()
            if self._flow_name:
                self._track_active_flow = True

    def note(self, message: str) -> None:
        with self._lock:
            self._notices.append(message)
            del self._notices[:-MAX_NOTICES]
            self._updated = _now()

    def set_notices(self, notices: list[str]) -> None:
        with self._lock:
            self._notices = list(notices)[-MAX_NOTICES:]
            self._updated = _now()

    def set_state(self, state: str) -> None:
        with self._lock:
            self._state = state
            self._updated = _now()

    def set_host(self, host: str) -> None:
        with self._lock:
            self._host = host

    def run(self, dataflow_id: str, *, active: bool = True) -> dict[str, Any]:
        """取（必要时新建）一条运行的记录。调用方已持锁。"""
        entry = self._runs.get(dataflow_id)
        if entry is None:
            entry = {
                "dataflow_id": dataflow_id,
                "active": active,
                "state": "active" if active else "ended",
                "first_at": None,
                "last_at": None,
                "events": 0,
                "nodes": {},
            }
            self._runs[dataflow_id] = entry
            self._order.append(dataflow_id)
        elif active:
            entry["active"] = True
            entry["state"] = "active"
        return entry

    def _mark_run_inactive_locked(self, dataflow_id: str) -> None:
        entry = self._runs.get(dataflow_id)
        if entry is None:
            return
        entry["active"] = False
        entry["state"] = "ended"
        for node in entry["nodes"].values():
            if is_node_alive_status(str(node.get("status") or "")) and node.get("exit_code") is None:
                node["status"] = "Stopped"

    def _resolve_or_update_flow_id_locked(self, candidate_id: str | None) -> str | None:
        """在启用活跃流跟踪时，解析或切换当前活跃流 UUID（不分裂、重启自动切换）。"""
        cleaned = (candidate_id or "").strip()
        if not cleaned:
            return self._active_flow_uuid

        if self._flow_name and cleaned == self._flow_name:
            return self._active_flow_uuid or self._flow_name

        if self._active_flow_uuid is None:
            self._active_flow_uuid = cleaned
            if self._flow_name and self._flow_name in self._runs and self._flow_name != cleaned:
                old = self._runs.pop(self._flow_name)
                if self._flow_name in self._order:
                    idx = self._order.index(self._flow_name)
                    self._order[idx] = cleaned
                old["dataflow_id"] = cleaned
                old["active"] = True
                old["state"] = "active"
                self._runs[cleaned] = old
            self.run(cleaned, active=True)
            return cleaned

        if cleaned != self._active_flow_uuid:
            self._mark_run_inactive_locked(self._active_flow_uuid)
            self._active_flow_uuid = cleaned
            self.run(cleaned, active=True)
        return self._active_flow_uuid

    def sync_probed_flow(
        self,
        flow_uuid: str | None,
        flow_status: str,
        node_rows: list[dict[str, str]],
    ) -> str | None:
        """同步中间件探测到的活动流 UUID 与节点状态（新发现节点 `events` 诚实初始化为 0）。"""
        flow_is_terminal = is_flow_terminal_status(flow_status)
        with self._lock:
            self._track_active_flow = True
            if flow_is_terminal:
                if flow_uuid:
                    self._mark_run_inactive_locked(flow_uuid)
                if self._active_flow_uuid and (
                    flow_uuid is None or flow_uuid == self._active_flow_uuid
                ):
                    self._mark_run_inactive_locked(self._active_flow_uuid)
                    self._active_flow_uuid = None
                self._updated = _now()
                return self._active_flow_uuid

            resolved = self._resolve_or_update_flow_id_locked(flow_uuid)
            if resolved:
                entry = self.run(resolved, active=True)
                current_ids = {row["node_id"] for row in node_rows}
                for stale_id in list(entry["nodes"].keys()):
                    existing = entry["nodes"][stale_id]
                    if (
                        node_rows
                        and stale_id not in current_ids
                        and int(existing.get("events", 0)) == 0
                        and existing.get("exit_code") is None
                    ):
                        del entry["nodes"][stale_id]
                for row in node_rows:
                    nid = row["node_id"]
                    st = row["status"]
                    node = entry["nodes"].get(nid)
                    if node is None:
                        if len(entry["nodes"]) >= MAX_NODES:
                            continue
                        entry["nodes"][nid] = {
                            "node_id": nid,
                            "events": 0,
                            "level": None,
                            "status": st,
                            "exit_code": None,
                            "failed_at": None,
                            "message": None,
                        }
                    else:
                        node["status"] = st
                self._updated = _now()
            return resolved

    def accept(self, record: dict[str, Any]) -> bool:
        """收一条 dora 记录。返回它是否进了数据流（信封/噪声返回 False）。"""
        level = record.get("level")
        if not isinstance(level, str):
            return False
        raw_dataflow_id = record.get("dataflow_id")
        if not isinstance(raw_dataflow_id, str) or not raw_dataflow_id.strip():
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
            if self._track_active_flow:
                dataflow_id = self._resolve_or_update_flow_id_locked(raw_dataflow_id)
                if not dataflow_id:
                    return False
                entry = self.run(dataflow_id, active=(dataflow_id == self._active_flow_uuid))
            else:
                dataflow_id = raw_dataflow_id
                entry = self.run(dataflow_id, active=True)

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
                node["status"] = "Failed"
            return True

    def snapshot(self) -> dict[str, Any]:
        with self._lock:
            runs = []
            for dataflow_id in self._order:
                entry = self._runs[dataflow_id]
                run_doc: dict[str, Any] = {
                    "dataflow_id": entry["dataflow_id"],
                    "first_at": entry["first_at"],
                    "last_at": entry["last_at"],
                    "events": entry["events"],
                    "nodes": [dict(entry["nodes"][key]) for key in entry["nodes"]],
                }
                if self._track_active_flow:
                    run_doc["active"] = bool(entry.get("active", dataflow_id == self._active_flow_uuid))
                    run_doc["state"] = str(entry.get("state", "active"))
                runs.append(run_doc)
            snap: dict[str, Any] = {
                "schema": SCHEMA,
                "host": self._host,
                "source": "dora run --log-format json (board stdin)",
                "state": self._state,
                "started_at": self._started,
                "updated_at": self._updated,
                "runs": runs,
                "notices": list(self._notices),
            }
            if self._robot_id is not None:
                snap["robot_id"] = self._robot_id
            if self._track_active_flow:
                snap["active_flow_uuid"] = self._active_flow_uuid
            return snap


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


def _open_session(
    zenoh,
    listen: str | None = None,
    *,
    connect: str | None = None,
    mode: str = "peer",
):
    if not listen and not connect:
        listen = DEFAULT_LISTEN
    listen_eps = [listen] if listen else []
    connect_eps = [connect] if connect else []
    config = zenoh.Config()
    for key, value in (
        ("mode", json.dumps(mode)),
        ("listen/endpoints", json.dumps(listen_eps)),
        ("connect/endpoints", json.dumps(connect_eps)),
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
    """单一 `#67` Zenoh 发布器：持有会话、`logs`/`state`/`alive`/`snapshot` 与可选扩展句柄。"""

    def __init__(
        self,
        zenoh_mod,
        listen: str | None,
        robot: str,
        *,
        connect: str | None = None,
        mode: str = "peer",
        session: Any = None,
    ) -> None:
        self._zenoh = zenoh_mod
        self._robot = robot
        self._router = f"dviz/{robot}/f072"
        self._lock = threading.Lock()
        self._session = (
            session
            if session is not None
            else _open_session(zenoh_mod, listen, connect=connect, mode=mode)
        )
        self._logs = self._session.declare_publisher(f"{self._router}/logs")
        self._state = self._session.declare_publisher(f"{self._router}/state")
        self._token = self._session.liveliness().declare_token(f"{self._router}/alive")
        self._queryable: Any = None
        self._runs: Runs | None = None
        self._live_active = True
        self._extra_handles: list[Any] = []

    @property
    def session(self) -> Any:
        return self._session

    @property
    def robot(self) -> str:
        return self._robot

    @property
    def router(self) -> str:
        return self._router

    def register_handle(self, handle: Any) -> None:
        if handle is None:
            return
        with self._lock:
            self._extra_handles.append(handle)

    def _make_snapshot_handler(self, runs: Runs):
        key = f"{self._router}/snapshot"

        def handler(query) -> None:
            body = json.dumps(runs.snapshot(), ensure_ascii=False).encode("utf-8")
            query.reply(key, body)

        return key, handler

    def serve_snapshot(self, runs: Runs) -> None:
        """声明快照 queryable。只回一份 JSON，不接受任何写操作。"""
        # 回包用的 key 自己持有：不读 `query.key_expr`，免得依赖 zenoh-python
        # 各小版本里 Query 的属性名与类型。快照是我们自己声明的那个 key。
        key, handler = self._make_snapshot_handler(runs)
        qble = self._session.declare_queryable(key, handler)
        with self._lock:
            self._runs = runs
            old_qble = self._queryable
            self._queryable = qble
        if old_qble is not None:
            try:
                old_qble.undeclare()
            except Exception:  # noqa: BLE001
                pass

    def put(self, payload: bytes) -> None:
        self._logs.put(payload)

    def forward_record(self, runs: Runs, record: dict[str, Any]) -> bool:
        """写入 `Runs` 并在 `#67` 实时通道活跃时转发一条 `log` 消息。"""
        accepted = runs.accept(record)
        if not accepted:
            return False
        if runs.state != "streaming":
            return False
        # 若 Runs 已把 flow_name 归一化为真实 active_flow_uuid，日志信封同步带真实 UUID
        eff_record = record
        if (
            runs.active_flow_uuid
            and record.get("dataflow_id")
            and record.get("dataflow_id") != runs.active_flow_uuid
            and runs._flow_name
            and record.get("dataflow_id") == runs._flow_name
        ):
            eff_record = dict(record)
            eff_record["dataflow_id"] = runs.active_flow_uuid
        self.put(_log_message(eff_record))
        return True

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

    def disconnect_live(
        self,
        runs: Runs | None = None,
        reason: str = "controlled diagnostics disconnect",
        final_state: str = "ended",
    ) -> None:
        """可控断开 `#67` 实时通道：锁内摘除句柄引用，锁外发布状态并 `.undeclare()`。"""
        target_runs = runs or self._runs
        if target_runs is not None:
            target_runs.set_state(final_state)
            if reason:
                target_runs.set_notices([reason])

        with self._lock:
            self._live_active = False
            token = self._token
            qble = self._queryable
            self._token = None
            self._queryable = None

        try:
            self.announce(final_state, reason)
        finally:
            for item in (qble, token):
                if item is not None:
                    try:
                        item.undeclare()
                    except Exception:  # noqa: BLE001
                        pass

    def reconnect_live(
        self,
        runs: Runs | None = None,
        notice: str | None = None,
    ) -> None:
        """重新声明 `#67` 存活令牌与快照 queryable；所有 Zenoh 调用均在锁外执行。"""
        target_runs = runs or self._runs
        if target_runs is not None:
            target_runs.set_state("streaming")
            target_runs.set_notices([notice] if notice else [])

        with self._lock:
            self._live_active = True
            old_token = self._token
            old_qble = self._queryable
            self._token = None
            self._queryable = None
            if target_runs is not None:
                self._runs = target_runs

        for old_item in (old_qble, old_token):
            if old_item is not None:
                try:
                    old_item.undeclare()
                except Exception:  # noqa: BLE001
                    pass

        new_token = self._session.liveliness().declare_token(f"{self._router}/alive")
        new_qble = None
        if target_runs is not None:
            key, handler = self._make_snapshot_handler(target_runs)
            new_qble = self._session.declare_queryable(key, handler)

        stale: tuple[Any, ...] = ()
        with self._lock:
            if self._live_active and self._token is None and self._queryable is None:
                self._token = new_token
                self._queryable = new_qble
            else:
                stale = (new_qble, new_token)

        for item in stale:
            if item is not None:
                try:
                    item.undeclare()
                except Exception:  # noqa: BLE001
                    pass

        if not stale:
            self.announce("streaming")

    def close(self) -> None:
        """优雅关闭：锁外释放所有 `#67` 及诊断扩展句柄，并保证始终执行 `session.close()`。"""
        with self._lock:
            self._live_active = False
            handles = (
                self._queryable,
                self._logs,
                self._state,
                self._token,
                *self._extra_handles,
            )
            self._queryable = None
            self._logs = None
            self._state = None
            self._token = None
            self._extra_handles = []
        try:
            for item in handles:
                try:
                    if item is not None:
                        item.undeclare()
                except Exception:  # noqa: BLE001 - undeclare must never mask the exit
                    pass
        finally:
            try:
                self._session.close()
            except Exception:  # noqa: BLE001
                pass


def parse_args(argv: list[str] | None = None):
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument(
        "--robot",
        "--robot-id",
        dest="robot",
        default="tdpi",
        help="device name in the topic (alias: --robot-id)",
    )
    parser.add_argument(
        "--listen",
        default=None,
        help="Zenoh listen endpoint (default tcp/0.0.0.0:7447 unless --connect is used)",
    )
    parser.add_argument(
        "--connect",
        default=None,
        help="Zenoh connect endpoint for joining a shared ARP Zenoh Router (e.g. tcp/127.0.0.1:17447)",
    )
    parser.add_argument(
        "--mode",
        choices=("peer", "client", "router"),
        default="peer",
        help="Zenoh session mode",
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
    parser.add_argument(
        "--diagnostics",
        action="store_true",
        help="enable F-07.2 4-layer diagnostics metrics publisher & history queryable on the same Zenoh session",
    )
    parser.add_argument(
        "--host-label",
        default=None,
        help="override board hostname label in snapshots & metrics",
    )
    parser.add_argument(
        "--board-label",
        default=DEFAULT_BOARD_LABEL,
        help="hardware board model label used in 4-layer diagnostics metrics",
    )
    parser.add_argument(
        "--flow-name",
        default="",
        help="target Dora dataflow name to monitor when --diagnostics or --poll-dora-logs is enabled",
    )
    parser.add_argument(
        "--interval-sec",
        type=float,
        default=0.5,
        help="diagnostics metrics / log polling period in seconds",
    )
    parser.add_argument(
        "--history-limit",
        type=int,
        default=DEFAULT_HISTORY_LIMIT,
        help="in-memory diagnostics history ring-buffer capacity",
    )
    parser.add_argument(
        "--stop-file",
        default=None,
        help="optional stop flag file path for graceful shutdown",
    )
    parser.add_argument(
        "--max-sec",
        type=float,
        default=None,
        help="optional maximum run duration in seconds",
    )
    parser.add_argument(
        "--stdin-logs",
        action="store_true",
        help="forward real `dora run --log-format json` lines piped into stdin alongside --diagnostics",
    )
    parser.add_argument(
        "--poll-dora-logs",
        action="store_true",
        help="incrementally poll real `dorobot logs` for the active dataflow (never synthesizes fake logs)",
    )
    parser.add_argument(
        "--enable-drill-rpc",
        action="store_true",
        help="opt-in to declare dviz/<robot>/f072/drill queryable (requires non-empty --drill-token; never touches cmd/request)",
    )
    parser.add_argument(
        "--drill-token",
        default=os.environ.get("ARP_DIAGNOSTICS_DRILL_TOKEN"),
        help="required shared token in ?token=... when --enable-drill-rpc is enabled",
    )
    args = parser.parse_args(argv)

    if args.listen is None and not args.connect:
        args.listen = DEFAULT_LISTEN

    try:
        args.drill_token = validate_drill_token(bool(args.enable_drill_rpc), args.drill_token)
    except ValueError as exc:
        parser.error(str(exc))

    return args


def _accept_stdin_line(runs: Runs, publisher: Publisher, line: str) -> None:
    line = line.strip()
    if not line:
        return
    try:
        record = json.loads(line)
    except json.JSONDecodeError:
        # SSH 横幅、Python traceback 之类：不进数据流，折成一条提示。
        runs.note(_clip(line, 200))
        return
    if not isinstance(record, dict):
        return
    accepted = runs.accept(record)
    if accepted and runs.state == "streaming":
        publisher.put(_log_message(record))
    elif not accepted:
        # 保留既有行为：即使没有 dataflow_id（如 daemon 全局行），仍原样转发到 logs 流
        if runs.state == "streaming":
            publisher.put(_log_message(record))


def serve(args, zenoh_mod, stream=None) -> int:
    """跑一次发布会话，直到 stdin EOF（加 linger）或收到停止信号。

    拆出来是为了让「启动 → 转发 → 结束」这条路可以在没有 Zenoh、没有板子的
    环境里被测试覆盖：测试传入一个假的 `zenoh_mod` 和一个假的 stdin。
    """
    enable_diagnostics = bool(getattr(args, "diagnostics", False))
    poll_dora_logs = bool(getattr(args, "poll_dora_logs", False))
    enable_drill_rpc = bool(getattr(args, "enable_drill_rpc", False))
    drill_token = validate_drill_token(enable_drill_rpc, getattr(args, "drill_token", None))
    stdin_logs = bool(getattr(args, "stdin_logs", False))
    connect = getattr(args, "connect", None)
    mode = getattr(args, "mode", "peer")
    host_label = getattr(args, "host_label", None) or _hostname()
    board_label = getattr(args, "board_label", DEFAULT_BOARD_LABEL)
    flow_name = getattr(args, "flow_name", "")
    interval_sec = max(0.05, float(getattr(args, "interval_sec", 0.5)))
    history_limit = int(getattr(args, "history_limit", DEFAULT_HISTORY_LIMIT))
    stop_file = getattr(args, "stop_file", None)
    max_sec = getattr(args, "max_sec", None)

    runs = Runs()
    runs.set_host(host_label)
    publisher = Publisher(
        zenoh_mod,
        args.listen,
        args.robot,
        connect=connect,
        mode=mode,
    )
    publisher.serve_snapshot(runs)

    addon: DiagnosticsAddon | None = None
    if enable_diagnostics or poll_dora_logs or enable_drill_rpc:
        addon = DiagnosticsAddon(
            publisher,
            runs,
            flow_name=flow_name,
            board_label=board_label,
            history_maxlen=history_limit,
            enable_metrics=enable_diagnostics,
            enable_drill_rpc=enable_drill_rpc,
            drill_token=drill_token,
        )
        addon.start()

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

    daemon_mode = enable_diagnostics or poll_dora_logs
    use_stdin = (not daemon_mode) or stdin_logs or (stream is not None)
    incoming: "queue.Queue[str | None] | None" = None
    if use_stdin:
        actual_stream = sys.stdin if stream is None else stream
        incoming = queue.Queue()
        threading.Thread(
            target=_pump_stdin, args=(actual_stream, incoming), name="stdin-pump", daemon=True
        ).start()

    stop_path = Path(stop_file) if stop_file else None
    run_deadline = (
        time.monotonic() + float(max_sec)
        if max_sec is not None and float(max_sec) > 0
        else None
    )

    ended_by = None
    try:
        if addon is not None:
            if enable_diagnostics:
                addon.collect_and_publish_metrics()
            if poll_dora_logs:
                addon.poll_and_forward_dora_logs()
        next_sample_at = time.monotonic() + interval_sec

        while not stop.is_set():
            if stop_path is not None and stop_path.exists():
                ended_by = "publisher stopped by stop-file"
                break
            if run_deadline is not None and time.monotonic() >= run_deadline:
                ended_by = "publisher reached max-sec"
                break

            if not daemon_mode:
                assert incoming is not None
                try:
                    line = incoming.get(timeout=max(0.02, args.tick))
                except queue.Empty:
                    continue
                if line is None:
                    ended_by = "upstream ended · stdin EOF"
                    break
                _accept_stdin_line(runs, publisher, line)
            else:
                if incoming is not None:
                    while True:
                        try:
                            line = incoming.get_nowait()
                        except queue.Empty:
                            break
                        if line is None:
                            incoming = None
                            break
                        _accept_stdin_line(runs, publisher, line)

                now_mono = time.monotonic()
                if addon is not None and now_mono >= next_sample_at:
                    if enable_diagnostics:
                        addon.collect_and_publish_metrics()
                    if poll_dora_logs:
                        addon.poll_and_forward_dora_logs()
                    next_sample_at = now_mono + interval_sec

                sleep_for = min(
                    max(0.01, args.tick),
                    max(0.01, next_sample_at - time.monotonic()),
                )
                time.sleep(sleep_for)

        if ended_by is None:
            # 收到停止信号：上游还在跑，但我们被要求停下。快照明确说这是
            # 我们停的，不是板上运行结束，免得 PC 把「发布者 Ctrl-C」当成故障。
            ended_by = "publisher stopped by signal"
            runs.note(ended_by)
        runs.set_state("ended")
        # 主动宣告，而不是让 PC 靠「多久没消息」去猜：stdin EOF 之后我们还会
        # 留着快照一段时间，那段安静是**正常收尾**，不是停滞。
        publisher.announce("ended", ended_by)

        # 默认管道模式下保留快照一段时间，让晚连上的 PC 还能看到故障现场。
        # 这一段同样只在主线程等，信号随时能把它缩短。
        if not daemon_mode:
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
