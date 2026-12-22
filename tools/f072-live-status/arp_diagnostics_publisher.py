#!/usr/bin/env python3
"""板端全栈诊断与 `#67` 实时状态发布器（Zenoh 统一会话）。

在单个 Zenoh 会话上接入板端共享 ARP Zenoh Router（`--connect`）或独立监听（`--listen`），
同时为 PC Studio 提供：

1. `#67` 统一实时状态通道 `dviz/<robot_id>/f072/{alive,logs,state,snapshot}`
   （schema `dorobot-live-status/2`，采集运行中 Dora 流节点快照或上游 JSON 日志流）；
2. 四层实时诊断指标发布 `robot/<robot_id>/diagnostics/metrics`（硬件 `/proc/meminfo` +
   `loadavg` + `/usr/local/bin/npu-smi info`、中间件 `dora --version` + `dora list`、
   驱动 `arp_sdk.__version__` + `robot/<robot_id>/state` 观测、任务层 `#67` 实时通道状态），
   并写入内存环形历史缓冲区；
3. 按设备与时间窗历史查询 `robot/<robot_id>/diagnostics/history` queryable
   （支持 `device_id`、`start_ts`、`end_ts` 精确过滤）；
4. 可控断连/恢复演练监听 `robot/<robot_id>/cmd/request`：**仅响应**
   `diagnostics.disconnect_live` / `diagnostics.reconnect_live`（及兼容别名
   `f072.simulate_disconnect` / `f072.simulate_reconnect`），**对其他所有控制 verb
   静默忽略、绝不回包**，避免与同会话上的 `robot_gate` 冲突。
"""

from __future__ import annotations

import argparse
from collections import deque
from datetime import datetime, timezone
import importlib
import json
import math
import os
from pathlib import Path
import queue
import signal
import socket
import subprocess
import sys
import threading
import time
from typing import Any, Callable

LIVE_SCHEMA = "dorobot-live-status/2"
DEFAULT_ROBOT_ID = "tdpi-g1-310b1"
DEFAULT_BOARD_LABEL = "TDPI-V2-Ascend310B1"
DEFAULT_HISTORY_LIMIT = 500
DEFAULT_QUERY_MAX_ITEMS = 200

DISCONNECT_VERBS = frozenset({"diagnostics.disconnect_live", "f072.simulate_disconnect"})
RECONNECT_VERBS = frozenset({"diagnostics.reconnect_live", "f072.simulate_reconnect"})


def _utc_iso() -> str:
    return datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")


def _default_host_label() -> str:
    try:
        name = os.uname().nodename
        if name:
            return name
    except AttributeError:
        pass
    return socket.gethostname() or "board"


def parse_npu_smi_output(text: str, returncode: int = 0) -> dict[str, Any]:
    """解析 `/usr/local/bin/npu-smi info` 输出，提取昇腾 NPU 温度、AICore 与显存占用。"""
    if returncode != 0:
        return {"available": False, "error": f"npu-smi exited with code {returncode}"}

    chip = "Ascend310B1"
    saw_chip = False
    temp_c = 0.0
    aicore_pct = 0.0
    mem_used_mb = 0.0

    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or "|" not in line:
            continue
        parts = [seg.strip() for seg in line.split("|")]
        # 芯片与健康行，例如：| 0     310B1               | OK   | 8.2   45                ... |
        if any(tag in line for tag in ("310B", "Ascend", "910")) and "OK" in line:
            saw_chip = True
            if len(parts) >= 2:
                tokens_name = parts[1].split()
                if len(tokens_name) >= 2:
                    raw_name = tokens_name[-1]
                    chip = raw_name if raw_name.startswith("Ascend") else f"Ascend{raw_name}"
            if len(parts) >= 4:
                tokens_power_temp = parts[3].split()
                if len(tokens_power_temp) >= 2:
                    try:
                        temp_c = float(tokens_power_temp[1])
                    except ValueError:
                        pass
        # 总线与显存行，例如：| 0       0000:00:00.0  | 0           605 / 7557         |
        elif "0000:" in line or "/" in (parts[3] if len(parts) >= 4 else ""):
            if len(parts) >= 4:
                tokens = parts[3].replace("/", " / ").split()
                if tokens:
                    try:
                        aicore_pct = float(tokens[0])
                    except ValueError:
                        pass
                if "/" in tokens:
                    slash_idx = tokens.index("/")
                    if slash_idx >= 1:
                        try:
                            mem_used_mb = float(tokens[slash_idx - 1])
                        except ValueError:
                            pass

    if not saw_chip and not text.strip():
        return {"available": False, "error": "empty npu-smi output"}

    return {
        "available": True,
        "chip": chip,
        "temp_c": temp_c,
        "aicore_pct": aicore_pct,
        "mem_used_mb": mem_used_mb,
    }


def probe_npu_smi(binary: str = "/usr/local/bin/npu-smi") -> dict[str, Any]:
    """调用 `npu-smi info`；非昇腾环境或命令不存在时诚实返回 `available=False`。"""
    candidates = [binary, "npu-smi"] if binary != "npu-smi" else ["npu-smi"]
    last_err = "npu-smi not found"
    for cmd in candidates:
        try:
            proc = subprocess.run(
                [cmd, "info"],
                capture_output=True,
                text=True,
                timeout=2.0,
                check=False,
            )
            return parse_npu_smi_output(proc.stdout, proc.returncode)
        except FileNotFoundError as exc:
            last_err = str(exc)
        except Exception as exc:  # noqa: BLE001
            return {"available": False, "error": str(exc)}
    return {"available": False, "error": last_err}


def parse_meminfo_and_load(meminfo_text: str, load1: float) -> dict[str, float]:
    """解析 `/proc/meminfo` 文本与 1 分钟平均负载。"""
    kv: dict[str, int] = {}
    for line in meminfo_text.splitlines():
        key, sep, rest = line.partition(":")
        if not sep:
            continue
        parts = rest.strip().split()
        if parts:
            try:
                kv[key.strip()] = int(parts[0])
            except ValueError:
                continue
    total_mb = kv.get("MemTotal", 0) / 1024.0
    avail_mb = kv.get("MemAvailable", kv.get("MemFree", 0)) / 1024.0
    used_mb = max(0.0, total_mb - avail_mb)
    return {
        "cpu_load1": round(float(load1), 2),
        "mem_used_mb": round(used_mb, 1),
        "mem_total_mb": round(total_mb, 1),
    }


def probe_cpu_mem() -> dict[str, float]:
    try:
        meminfo = Path("/proc/meminfo").read_text(encoding="utf-8")
        load1 = os.getloadavg()[0]
        return parse_meminfo_and_load(meminfo, load1)
    except Exception:  # noqa: BLE001
        return {"cpu_load1": 0.0, "mem_used_mb": 0.0, "mem_total_mb": 0.0}


def probe_arp_sdk_version() -> str:
    try:
        mod = importlib.import_module("arp_sdk")
        return str(getattr(mod, "__version__", "unknown"))
    except Exception:  # noqa: BLE001
        return "unavailable"


def parse_dora_version_output(raw: str) -> str:
    text = raw.strip()
    if not text:
        return "unknown"
    tokens = text.split()
    return tokens[-1] if len(tokens) >= 2 and tokens[0].startswith("dora") else text


def parse_dora_flows_json(raw: str, target_flow_name: str = "") -> tuple[str | None, str | None, list[str]]:
    """解析 `dora list --format json`（支持 NDJSON 或 JSON 数组），返回 `(flow_name, flow_uuid, nodes)`。"""
    entries: list[dict[str, Any]] = []
    stripped = raw.strip()
    if not stripped:
        return (target_flow_name or None, None, [])

    try:
        parsed = json.loads(stripped)
        if isinstance(parsed, list):
            entries.extend(item for item in parsed if isinstance(item, dict))
        elif isinstance(parsed, dict):
            entries.append(parsed)
    except json.JSONDecodeError:
        for line in stripped.splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                item = json.loads(line)
                if isinstance(item, dict):
                    entries.append(item)
            except json.JSONDecodeError:
                continue

    if not entries:
        return (target_flow_name or None, None, [])

    chosen: dict[str, Any] | None = None
    if target_flow_name:
        for item in entries:
            if str(item.get("name") or "") == target_flow_name:
                chosen = item
                break
    if chosen is None:
        # 优先选择 Running 状态的数据流
        for item in entries:
            status = str(item.get("status") or "").lower()
            if "run" in status or not status:
                chosen = item
                break
    if chosen is None:
        chosen = entries[-1]

    flow_name = str(chosen.get("name") or target_flow_name or "") or None
    flow_uuid = str(chosen.get("uuid") or chosen.get("id") or flow_name or "") or None
    raw_nodes = chosen.get("nodes")
    nodes: list[str] = []
    if isinstance(raw_nodes, list):
        for n in raw_nodes:
            if isinstance(n, str) and n:
                nodes.append(n)
            elif isinstance(n, dict):
                nid = str(n.get("node") or n.get("id") or n.get("node_id") or "")
                if nid:
                    nodes.append(nid)
    return (flow_name, flow_uuid, nodes)


def probe_dora_middleware(target_flow_name: str = "", cached_version: str | None = None) -> dict[str, Any]:
    """探测本机 `dora --version`、`dora list --format json` 与可选 `dorobot status` 存活节点。"""
    dora_version = cached_version or "unknown"
    if dora_version == "unknown":
        try:
            ver_proc = subprocess.run(
                ["dora", "--version"],
                capture_output=True,
                text=True,
                timeout=2.0,
                check=False,
            )
            if ver_proc.returncode == 0 and ver_proc.stdout.strip():
                dora_version = parse_dora_version_output(ver_proc.stdout)
        except Exception:  # noqa: BLE001
            pass

    flow_name: str | None = target_flow_name or None
    flow_uuid: str | None = None
    nodes: list[str] = []
    nodes_alive = 0

    try:
        ls_proc = subprocess.run(
            ["dora", "list", "--format", "json"],
            capture_output=True,
            text=True,
            timeout=3.0,
            check=False,
        )
        if ls_proc.returncode == 0 and ls_proc.stdout.strip():
            flow_name, flow_uuid, nodes = parse_dora_flows_json(ls_proc.stdout, target_flow_name)
    except Exception:  # noqa: BLE001
        pass

    # 若 `dorobot status --json` 可用，进一步提取该 flow 精确的 Running 节点列表
    query_target = flow_name or flow_uuid
    if query_target and not nodes:
        try:
            st_proc = subprocess.run(
                ["dorobot", "status", "--flow", query_target, "--json"],
                capture_output=True,
                text=True,
                timeout=3.0,
                check=False,
            )
            if st_proc.returncode == 0 and st_proc.stdout.strip():
                st_obj = json.loads(st_proc.stdout)
                raw_rows = st_obj.get("nodes") if isinstance(st_obj, dict) else None
                if isinstance(raw_rows, list):
                    for row in raw_rows:
                        if not isinstance(row, dict):
                            continue
                        nid = str(row.get("node") or row.get("id") or "")
                        status = str(row.get("status") or "Running").lower()
                        if nid:
                            nodes.append(nid)
                            if status == "running":
                                nodes_alive += 1
        except Exception:  # noqa: BLE001
            pass

    if nodes and nodes_alive == 0:
        nodes_alive = len(nodes)
    elif flow_uuid and nodes_alive == 0:
        nodes_alive = 1

    return {
        "dora_version": dora_version,
        "flow_name": flow_name,
        "flow_uuid": flow_uuid,
        "nodes_alive": nodes_alive,
        "nodes": nodes,
    }


def parse_history_query_params(selector: str) -> tuple[str, float, float, int]:
    """从 Zenoh selector（`robot/<id>/diagnostics/history?device_id=...&start_ts=...&end_ts=...`）提取过滤条件。"""
    params: dict[str, str] = {}
    if "?" in selector:
        qs = selector.split("?", 1)[1]
        for part in qs.split("&"):
            if "=" in part:
                k, v = part.split("=", 1)
                params[k.strip()] = v.strip()

    device_id = params.get("device_id", "")
    try:
        start_ts = float(params.get("start_ts", "0"))
        if math.isnan(start_ts):
            start_ts = 0.0
    except ValueError:
        start_ts = 0.0

    try:
        end_ts = float(params.get("end_ts", "99999999999"))
        if math.isnan(end_ts):
            end_ts = 99999999999.0
    except ValueError:
        end_ts = 99999999999.0

    try:
        limit = max(1, min(DEFAULT_HISTORY_LIMIT, int(params.get("limit", str(DEFAULT_QUERY_MAX_ITEMS)))))
    except ValueError:
        limit = DEFAULT_QUERY_MAX_ITEMS

    return (device_id, start_ts, end_ts, limit)


class ArpDiagnosticsEngine:
    """四层诊断采样、内存环形历史过滤、`#67` 实时通道状态与可控断连/重连核心状态机。"""

    def __init__(
        self,
        session: Any,
        robot_id: str = DEFAULT_ROBOT_ID,
        host_label: str | None = None,
        flow_name: str = "",
        board_label: str = DEFAULT_BOARD_LABEL,
        history_maxlen: int = DEFAULT_HISTORY_LIMIT,
        npu_probe: Callable[[], dict[str, Any]] = probe_npu_smi,
        cpu_mem_probe: Callable[[], dict[str, float]] = probe_cpu_mem,
        middleware_probe: Callable[[str, str | None], dict[str, Any]] = probe_dora_middleware,
        arp_version_probe: Callable[[], str] = probe_arp_sdk_version,
        clock: Callable[[], float] = time.time,
    ) -> None:
        self.session = session
        self.robot_id = robot_id
        self.host_label = host_label or _default_host_label()
        self.flow_name = flow_name
        self.board_label = board_label
        self._npu_probe = npu_probe
        self._cpu_mem_probe = cpu_mem_probe
        self._middleware_probe = middleware_probe
        self._arp_version_probe = arp_version_probe
        self._clock = clock

        self._lock = threading.Lock()
        self._history: deque[dict[str, Any]] = deque(maxlen=history_maxlen)
        self._live_state = "streaming"
        self._ended_by: str | None = None
        self._cached_dora_version: str | None = None
        self._cached_arp_version: str | None = None
        self._robot_state = "IDLE"
        self._executed_counts: dict[str, int] = {}
        self._flow_uuid = flow_name or f"{robot_id}-live"
        self._known_nodes: dict[str, dict[str, Any]] = {}
        self._live_events_count = 0
        self._notices: list[str] = []

        self._live_alive_token: Any = None
        self._live_snapshot_qble: Any = None
        self._history_qble: Any = None
        self._cmd_sub: Any = None
        self._state_sub: Any = None

    @property
    def dviz_prefix(self) -> str:
        return f"dviz/{self.robot_id}/f072"

    @property
    def metrics_key(self) -> str:
        return f"robot/{self.robot_id}/diagnostics/metrics"

    @property
    def history_key(self) -> str:
        return f"robot/{self.robot_id}/diagnostics/history"

    @property
    def cmd_request_key(self) -> str:
        return f"robot/{self.robot_id}/cmd/request"

    @property
    def cmd_response_key(self) -> str:
        return f"robot/{self.robot_id}/cmd/response"

    @property
    def live_state(self) -> str:
        with self._lock:
            return self._live_state

    def start(self) -> None:
        """在同一 Zenoh 会话上声明 `#67` 通道、历史查询 queryable、状态观察订阅与断连演练命令订阅。"""
        self._history_qble = self.session.declare_queryable(self.history_key, self._on_history_query)
        self._cmd_sub = self.session.declare_subscriber(self.cmd_request_key, self._on_cmd_request)
        self._state_sub = self.session.declare_subscriber(
            f"robot/{self.robot_id}/state",
            self._on_robot_state,
        )
        self.declare_live_channel()

    def close(self) -> None:
        self.undeclare_live_channel(reason="publisher shutdown", final_state="closed")
        for handle in (self._cmd_sub, self._state_sub, self._history_qble):
            if handle is not None:
                try:
                    handle.undeclare()
                except Exception:  # noqa: BLE001
                    pass
        self._cmd_sub = None
        self._state_sub = None
        self._history_qble = None

    def declare_live_channel(self) -> None:
        """启用（或重连恢复）`#67` `dviz/<robot_id>/f072/{alive,state,snapshot}` 实时通道。"""
        prefix = self.dviz_prefix
        with self._lock:
            if self._live_alive_token is not None:
                try:
                    self._live_alive_token.undeclare()
                except Exception:  # noqa: BLE001
                    pass
            if self._live_snapshot_qble is not None:
                try:
                    self._live_snapshot_qble.undeclare()
                except Exception:  # noqa: BLE001
                    pass
            self._live_state = "streaming"
            self._ended_by = None
            self._notices = []
            self._live_alive_token = self.session.liveliness().declare_token(f"{prefix}/alive")

            def _reply_snapshot(query: Any) -> None:
                body = json.dumps(self.build_snapshot(), ensure_ascii=False).encode("utf-8")
                query.reply(f"{prefix}/snapshot", body)

            self._live_snapshot_qble = self.session.declare_queryable(f"{prefix}/snapshot", _reply_snapshot)

        self._publish_state("streaming", None)

    def undeclare_live_channel(
        self,
        reason: str = "controlled diagnostics disconnect",
        final_state: str = "ended",
    ) -> None:
        """可控关闭 `#67` 实时通道：发 `ended`/`closed` 状态并撤销存活令牌与快照 queryable。"""
        self._publish_state(final_state, reason)
        with self._lock:
            self._live_state = final_state
            self._ended_by = reason
            if reason:
                self._notices = [reason]
            token = self._live_alive_token
            qble = self._live_snapshot_qble
            self._live_alive_token = None
            self._live_snapshot_qble = None

        for handle in (token, qble):
            if handle is not None:
                try:
                    handle.undeclare()
                except Exception:  # noqa: BLE001
                    pass

    def _publish_state(self, state: str, ended_by: str | None) -> None:
        payload: dict[str, Any] = {
            "schema": LIVE_SCHEMA,
            "state": state,
            "host": self.host_label,
        }
        if ended_by:
            payload["ended_by"] = ended_by
        self.session.put(
            f"{self.dviz_prefix}/state",
            json.dumps(payload, ensure_ascii=False).encode("utf-8"),
        )

    def build_snapshot(self) -> dict[str, Any]:
        with self._lock:
            nodes_list = list(self._known_nodes.values())
            if not nodes_list:
                nodes_list = [{"node_id": "diagnostics_publisher", "events": max(self._live_events_count, 1)}]
            return {
                "schema": LIVE_SCHEMA,
                "host": self.host_label,
                "robot_id": self.robot_id,
                "state": self._live_state,
                "notices": list(self._notices),
                "runs": [
                    {
                        "dataflow_id": self._flow_uuid,
                        "events": max(self._live_events_count, len(nodes_list)),
                        "nodes": nodes_list,
                    }
                ],
            }

    def emit_live_log(
        self,
        node_id: str,
        level: str,
        message: str,
        target: str = "node",
        timestamp: str | None = None,
        dataflow_id: str | None = None,
    ) -> bool:
        """在 `#67` 通道处于 `streaming` 时发布一条 dviz `log` 信封，并同步更新快照计数。"""
        stamp = timestamp or _utc_iso()
        with self._lock:
            flow_id = dataflow_id or self._flow_uuid
            self._flow_uuid = flow_id
            self._live_events_count += 1
            node_entry = self._known_nodes.get(node_id)
            if node_entry is None:
                node_entry = {"node_id": node_id, "events": 0}
                self._known_nodes[node_id] = node_entry
            node_entry["events"] = int(node_entry.get("events", 0)) + 1
            if target == "daemon" and level.upper() == "ERROR" and message.lstrip().startswith("exited with code"):
                rest = message.lstrip()[len("exited with code") :].lstrip()
                digits = ""
                for ch in rest:
                    if ch.isdigit() or (ch == "-" and not digits):
                        digits += ch
                    else:
                        break
                try:
                    node_entry["exit_code"] = int(digits)
                except ValueError:
                    node_entry["exit_code"] = 1
                node_entry["failed_at"] = stamp
                node_entry["message"] = message[:2048]
            if self._live_state != "streaming":
                return False

        envelope = {
            "type": "log",
            "timestamp": None,
            "data": {
                "level": level.upper(),
                "message": message[:2048],
                "node_id": node_id,
                "metadata": {
                    "dataflow_id": flow_id,
                    "target": target,
                    "timestamp": stamp,
                    "stream": "stderr" if level.upper() == "ERROR" else "stdout",
                },
            },
        }
        self.session.put(
            f"{self.dviz_prefix}/logs",
            json.dumps(envelope, ensure_ascii=False).encode("utf-8"),
        )
        return True

    def accept_dora_json_line(self, line: str) -> bool:
        """处理上游 `dora run --log-format json` 的单行输出并转发到 `#67` 日志流。"""
        text = line.strip()
        if not text:
            return False
        try:
            rec = json.loads(text)
        except json.JSONDecodeError:
            return False
        if not isinstance(rec, dict):
            return False
        level = str(rec.get("level") or "INFO")
        node_id = str(rec.get("node_id") or "")
        flow_id = str(rec.get("dataflow_id") or "")
        if not node_id or not flow_id:
            return False
        return self.emit_live_log(
            node_id=node_id,
            level=level,
            message=str(rec.get("message") or ""),
            target=str(rec.get("target") or "node"),
            timestamp=str(rec.get("timestamp") or "") or None,
            dataflow_id=flow_id,
        )

    def collect_and_publish_metrics(self, emit_heartbeat_log: bool = True) -> dict[str, Any]:
        """采集一次四层实时诊断指标，写入历史环形缓冲区并发布到 `robot/<id>/diagnostics/metrics`。"""
        now_s = round(float(self._clock()), 3)
        npu = self._npu_probe()
        cpu_mem = self._cpu_mem_probe()

        with self._lock:
            cached_dora = self._cached_dora_version
            if self._cached_arp_version is None:
                self._cached_arp_version = self._arp_version_probe()
            arp_ver = self._cached_arp_version

        mw = self._middleware_probe(self.flow_name, cached_dora)
        dora_ver = str(mw.get("dora_version") or "unknown")
        mw_flow_name = mw.get("flow_name") or (self.flow_name or None)
        mw_flow_uuid = mw.get("flow_uuid")
        mw_nodes: list[str] = list(mw.get("nodes") or [])
        nodes_alive = int(mw.get("nodes_alive") or 0)

        with self._lock:
            if dora_ver != "unknown":
                self._cached_dora_version = dora_ver
            if mw_flow_uuid:
                self._flow_uuid = str(mw_flow_uuid)
            for nid in mw_nodes:
                if nid not in self._known_nodes:
                    self._known_nodes[nid] = {"node_id": nid, "events": 1}
            if nodes_alive == 0 and self._known_nodes:
                nodes_alive = len(self._known_nodes)
            flow_uuid_final = self._flow_uuid
            robot_state = self._robot_state
            executed_counts = dict(self._executed_counts)
            live_state = self._live_state

        middleware_layer: dict[str, Any] = {
            "dora_version": dora_ver,
            "flow_name": mw_flow_name,
            "flow_uuid": flow_uuid_final,
            "nodes_alive": nodes_alive,
        }
        if mw_nodes:
            middleware_layer["nodes"] = mw_nodes

        sample: dict[str, Any] = {
            "ts_s": now_s,
            "device_id": self.robot_id,
            "host": self.host_label,
            "layers": {
                "hardware": {
                    "board": self.board_label,
                    "npu": npu,
                    **cpu_mem,
                },
                "middleware": middleware_layer,
                "driver": {
                    "arp_sdk_version": arp_ver,
                    "robot_state": robot_state,
                    "executed_counts": executed_counts,
                },
                "task": {
                    "active_channel": f"{self.dviz_prefix}/*",
                    "live_state": live_state,
                },
            },
        }

        with self._lock:
            self._history.append(sample)

        self.session.put(
            self.metrics_key,
            json.dumps(sample, ensure_ascii=False).encode("utf-8"),
        )

        if emit_heartbeat_log and live_state == "streaming":
            hb_node = mw_nodes[-1] if mw_nodes else "diagnostics_publisher"
            self.emit_live_log(
                node_id=hb_node,
                level="INFO",
                message=f"diagnostics heartbeat host={self.host_label} flow={flow_uuid_final} nodes_alive={nodes_alive}",
            )

        return sample

    def query_history(
        self,
        device_id: str = "",
        start_ts: float = 0.0,
        end_ts: float = 99999999999.0,
        limit: int = DEFAULT_QUERY_MAX_ITEMS,
    ) -> dict[str, Any]:
        """按 `device_id` 与 `[start_ts, end_ts]` 时间窗精确过滤历史四层指标。"""
        dev_filter = device_id.strip()
        with self._lock:
            matched = [
                item
                for item in self._history
                if (not dev_filter or dev_filter == "*" or item.get("device_id") == dev_filter)
                and (start_ts <= float(item.get("ts_s", 0.0)) <= end_ts)
            ]
        return {
            "device_id": dev_filter or "*",
            "start_ts": start_ts,
            "end_ts": end_ts,
            "count": len(matched),
            "items": matched[-limit:],
        }

    def _on_history_query(self, query: Any) -> None:
        selector = str(getattr(query, "selector", ""))
        if "?" not in selector:
            raw_params = str(getattr(query, "parameters", "") or "")
            if raw_params:
                selector = f"{self.history_key}?{raw_params}"
        dev, start_ts, end_ts, limit = parse_history_query_params(selector)
        reply = self.query_history(dev, start_ts, end_ts, limit)
        query.reply(self.history_key, json.dumps(reply, ensure_ascii=False).encode("utf-8"))

    def _on_robot_state(self, sample: Any) -> None:
        """只读跟踪同会话 `robot/<robot_id>/state` 上的驱动层状态与指令计数。"""
        try:
            raw = sample.payload.to_bytes().decode("utf-8", errors="replace")
            obj = json.loads(raw)
        except Exception:  # noqa: BLE001
            return
        if not isinstance(obj, dict):
            return
        # 支持 stream_envelope (`payload` / `data`) 或平铺状态对象
        inner = obj.get("payload") if isinstance(obj.get("payload"), dict) else obj.get("data")
        source = inner if isinstance(inner, dict) else obj
        state = source.get("state") or source.get("mode")
        counts = source.get("executed_counts")
        with self._lock:
            if isinstance(state, str) and state.strip():
                self._robot_state = state.strip()
            if isinstance(counts, dict):
                self._executed_counts = {
                    str(k): int(v)
                    for k, v in counts.items()
                    if isinstance(v, (int, float)) and not isinstance(v, bool)
                }

    def _on_cmd_request(self, sample: Any) -> None:
        """仅处理 `diagnostics.{disconnect,reconnect}_live`（及兼容别名）；其余所有 verb 静默忽略！"""
        try:
            raw = sample.payload.to_bytes().decode("utf-8", errors="replace")
            req = json.loads(raw)
        except Exception:  # noqa: BLE001
            return
        if not isinstance(req, dict):
            return

        target = str(req.get("target") or "").strip()
        if target and target != self.robot_id:
            return

        verb = str(req.get("verb") or "").strip()
        if verb not in DISCONNECT_VERBS and verb not in RECONNECT_VERBS:
            # 严禁对任何非自身 verb 回包，以免干扰同会话的 robot_gate
            return

        request_id = str(req.get("request_id") or req.get("id") or "")
        if verb in DISCONNECT_VERBS:
            self.undeclare_live_channel(reason="controlled F-07.2 disconnect drill", final_state="ended")
            data: dict[str, Any] = {"disconnected": True, "state": self.live_state, "verb": verb}
        else:
            self.declare_live_channel()
            self.emit_live_log(
                node_id="diagnostics_publisher",
                level="INFO",
                message="[F-07.2] live channel reconnected after controlled disconnect",
            )
            data = {"reconnected": True, "state": self.live_state, "verb": verb}

        response = {
            "envelope_version": str(req.get("envelope_version") or "1.0"),
            "spec_version": str(req.get("spec_version") or "1.0.0"),
            "request_id": request_id,
            "target": self.robot_id,
            "verb": verb,
            "ok": True,
            "code": "OK",
            "msg": "ok",
            "data": data,
            "ts_utc": _utc_iso(),
        }
        self.session.put(
            self.cmd_response_key,
            json.dumps(response, ensure_ascii=False).encode("utf-8"),
        )


def _load_zenoh(zenoh_path: str | None) -> Any:
    if zenoh_path:
        sys.path.insert(0, os.path.abspath(zenoh_path))
    import zenoh  # noqa: PLC0415

    return zenoh


def open_zenoh_session(
    zenoh_mod: Any,
    listen: str | None = None,
    connect: str | None = None,
    mode: str = "peer",
) -> Any:
    """按 `--listen` 或 `--connect` 打开单条 Zenoh 会话（禁组播与共享内存防串流）。"""
    if not listen and not connect:
        connect = "tcp/127.0.0.1:17447"
    listen_eps = [listen] if listen else []
    connect_eps = [connect] if connect else []
    config = zenoh_mod.Config()
    for key, value in (
        ("mode", json.dumps(mode)),
        ("listen/endpoints", json.dumps(listen_eps)),
        ("connect/endpoints", json.dumps(connect_eps)),
        ("scouting/multicast/enabled", "false"),
        ("transport/shared_memory/enabled", "false"),
    ):
        config.insert_json5(key, value)
    return zenoh_mod.open(config)


def _pump_stdin(stream: Any, out: "queue.Queue[str | None]") -> None:
    try:
        for line in stream:
            out.put(line)
    except (OSError, ValueError):
        pass
    finally:
        out.put(None)


def parse_args(argv: list[str] | None = None) -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--robot-id", default=DEFAULT_ROBOT_ID, help="robot/device identifier")
    parser.add_argument("--host-label", default=None, help="board hostname label (defaults to system hostname)")
    parser.add_argument("--board-label", default=DEFAULT_BOARD_LABEL, help="hardware board model label")
    parser.add_argument("--listen", default=None, help="Zenoh listen endpoint (e.g. tcp/0.0.0.0:17447)")
    parser.add_argument(
        "--connect",
        default=None,
        help="Zenoh connect endpoint for joining shared ARP Zenoh Router (e.g. tcp/127.0.0.1:17447)",
    )
    parser.add_argument("--mode", choices=("peer", "client", "router"), default="peer", help="Zenoh session mode")
    parser.add_argument("--zenoh-path", default=None, help="optional directory holding unpacked eclipse-zenoh")
    parser.add_argument("--flow-name", default="", help="target Dora dataflow name to monitor")
    parser.add_argument("--interval-sec", type=float, default=0.5, help="metrics sampling period in seconds")
    parser.add_argument("--stop-file", default=None, help="path to stop flag file for graceful shutdown")
    parser.add_argument("--max-sec", type=float, default=None, help="optional maximum run duration in seconds")
    parser.add_argument(
        "--stdin-logs",
        action="store_true",
        help="also forward `dora run --log-format json` lines piped into stdin",
    )
    return parser.parse_args(argv)


def serve(args: argparse.Namespace, zenoh_mod: Any, stream: Any = None) -> int:
    session = open_zenoh_session(zenoh_mod, listen=args.listen, connect=args.connect, mode=args.mode)
    engine = ArpDiagnosticsEngine(
        session=session,
        robot_id=args.robot_id,
        host_label=args.host_label,
        flow_name=args.flow_name,
        board_label=args.board_label,
    )
    engine.start()

    stop_event = threading.Event()

    def _on_signal(*_unused: Any) -> None:
        stop_event.set()

    previous_handlers: dict[int, Any] = {}
    for sig_name in ("SIGINT", "SIGTERM"):
        signum = getattr(signal, sig_name, None)
        if signum is None:
            continue
        try:
            previous_handlers[signum] = signal.signal(signum, _on_signal)
        except (ValueError, OSError):
            pass

    stdin_queue: "queue.Queue[str | None] | None" = None
    if args.stdin_logs or stream is not None:
        stdin_queue = queue.Queue()
        threading.Thread(
            target=_pump_stdin,
            args=(sys.stdin if stream is None else stream, stdin_queue),
            name="f072-stdin-pump",
            daemon=True,
        ).start()

    stop_path = Path(args.stop_file) if args.stop_file else None
    interval = max(0.05, float(args.interval_sec))
    deadline = (
        time.monotonic() + float(args.max_sec)
        if args.max_sec is not None and float(args.max_sec) > 0
        else None
    )

    try:
        # 启动后立即采样一次，确保 Studio 连上即可查到最新四层指标与历史样本
        engine.collect_and_publish_metrics(emit_heartbeat_log=True)
        next_sample_at = time.monotonic() + interval

        while not stop_event.is_set():
            if stop_path is not None and stop_path.exists():
                break
            if deadline is not None and time.monotonic() >= deadline:
                break

            if stdin_queue is not None:
                while True:
                    try:
                        line = stdin_queue.get_nowait()
                    except queue.Empty:
                        break
                    if line is None:
                        stdin_queue = None
                        break
                    engine.accept_dora_json_line(line)

            now_mono = time.monotonic()
            if now_mono >= next_sample_at:
                engine.collect_and_publish_metrics(emit_heartbeat_log=True)
                next_sample_at = now_mono + interval

            sleep_for = min(0.05, max(0.01, next_sample_at - time.monotonic()))
            time.sleep(sleep_for)
    finally:
        for signum, handler in previous_handlers.items():
            try:
                signal.signal(signum, handler)
            except (ValueError, OSError):
                pass
        engine.close()
        try:
            session.close()
        except Exception:  # noqa: BLE001
            pass
    return 0


def main(argv: list[str] | None = None, stream: Any = None) -> int:
    args = parse_args(argv)
    zenoh_mod = _load_zenoh(args.zenoh_path)
    return serve(args, zenoh_mod, stream=stream)


if __name__ == "__main__":
    raise SystemExit(main())
