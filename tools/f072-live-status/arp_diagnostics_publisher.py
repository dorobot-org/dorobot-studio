#!/usr/bin/env python3
"""板端全栈诊断与 `#67` 实时状态发布器（Zenoh 统一会话，机器人控制总线 100% 纯只读）。

在单个 Zenoh 会话上接入板端共享 ARP Zenoh Router（`--connect`）或独立监听（`--listen`），
同时为 PC Studio 提供：

1. `#67` 统一实时状态通道 `dviz/<robot_id>/f072/{alive,logs,state,snapshot}`
   （schema `dorobot-live-status/2`）：
   - 仅转发**真实** Dora 日志（来自 `--stdin-logs` 上游 JSON 行流或 `--poll-dora-logs`
     基于尾部重叠游标增量抓取真实 `dora`/`dorobot logs`），首次轮询仅建立历史尾部基线而绝不重放旧日志，
     后续轮询精确识别增量后缀（保留真实重复日志行），**绝不伪造节点日志或虚增节点 `events` 计数**；
   - 支持 Dora 数据流重启自动切换活动 UUID（旧运行标记为 `ended`/`active=False`，新日志与 `dorobot logs`
     轮询自动切向新 UUID）；
   - 无新日志时仅维持 `alive` liveliness 与 `state="streaming"`。
2. 四层实时诊断指标发布 `robot/<robot_id>/diagnostics/metrics`：
   - 硬件层：`/proc/meminfo`、`loadavg`、`/usr/local/bin/npu-smi info`（仅真实解析到芯片健康列
     为 `OK` 时才置 `available=True`，绝不硬编码假芯片名或 `0.0`）；
   - 中间件层：`dora --version`、`dora list --format json` 与 `dorobot status --json`
     （缺失状态统一标 `Unknown`，仅 `Running`/`Active` 节点计入 `nodes_alive`，已退出节点不继续算存活）；
   - 驱动层：`arp_sdk.__version__` 与同会话 `robot/<robot_id>/state` 只读观测；
   - 任务层：`#67` 实时通道状态；
   样本保存在内存环形历史缓冲区。
3. 按设备与时间窗历史查询 `robot/<robot_id>/diagnostics/history` queryable：
   - 同时支持 Zenoh 1.x 标准 `;` 参数分隔与 `&` 兼容分隔（`device_id`、`start_ts`、`end_ts`、`limit`）；
   - 严格保证 `count == len(items)`，并在命中条数超过 `limit` 或 `start_ts <= _last_evicted_ts`（包含查询窗口
     整体早于环形缓冲区淘汰边界的情形）时如实置 `truncated=True`。
4. 机器人控制总线 **100% 纯只读**（永不订阅或写入 `robot/<robot_id>/cmd/request` 与 `cmd/response`，
   与 `robot_gate` 零回包竞争）：
   - 默认不声明任何演练端点；
   - 仅当显式传入 `--enable-drill-rpc` 时，才在诊断命名空间声明独立 Zenoh queryable
     `dviz/<robot_id>/f072/drill`（接受 `?action=disconnect` 或 `?action=reconnect`，支持可选 `--drill-token`
     校验，返回 JSON `{"ok": true, "live_active": ...}`）。
"""

from __future__ import annotations

import argparse
from collections import deque
from datetime import datetime, timezone
import hmac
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
MAX_FLOW_CURSORS = 32
ALIVE_NODE_STATUSES = frozenset({"running", "active"})
TERMINAL_FLOW_STATUSES = frozenset({"stopped", "failed", "succeeded", "finished", "exited", "aborted"})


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
    """解析 `/usr/local/bin/npu-smi info` 输出。

    严格诚实原则：只有进程退出码为 0，且在表格行中真实解析到芯片名与健康列 `OK` 时，
    才返回 `available=True` 与实测读数；空输出、非 `OK` 健康态（如 `Warning`/`Alarm`）
    或未能识别芯片行时一律返回 `available=False`，绝不编造假芯片名或 `0.0`。
    """
    if returncode != 0:
        return {"available": False, "error": f"npu-smi exited with code {returncode}"}
    if not text or not text.strip():
        return {"available": False, "error": "empty npu-smi output"}

    chip: str | None = None
    saw_healthy_chip = False
    observed_bad_health: str | None = None
    temp_c: float | None = None
    aicore_pct: float | None = None
    mem_used_mb: float | None = None

    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line or "|" not in line:
            continue
        # 跳过表头行
        if "Health" in line or "Bus-Id" in line or "npu-smi" in line:
            continue
        parts = [seg.strip() for seg in line.split("|")]
        if len(parts) < 4:
            continue

        col_chip = parts[1]
        col_health_or_bus = parts[2]
        col_metrics = parts[3]

        chip_tokens = col_chip.split()
        # 芯片与健康行：第 1 列形如 "0  310B1"，第 2 列为健康状态（OK / Warning / Alarm 等）
        if (
            len(chip_tokens) >= 2
            and chip_tokens[0].isdigit()
            and ":" not in chip_tokens[1]
            and col_health_or_bus
            and col_health_or_bus != "-"
        ):
            health_token = col_health_or_bus.split()[0].upper()
            raw_name = chip_tokens[-1]
            if health_token == "OK" and raw_name:
                saw_healthy_chip = True
                chip = raw_name if raw_name.startswith("Ascend") else f"Ascend{raw_name}"
                power_temp = col_metrics.split()
                if len(power_temp) >= 2:
                    try:
                        temp_c = float(power_temp[1])
                    except ValueError:
                        pass
            else:
                observed_bad_health = f"{raw_name}:{col_health_or_bus}"
            continue

        # 设备总线与显存行：第 1 列含 PCIe Bus-Id（如 "0000:00:00.0"）或第 3 列含 "used / total"
        if "0000:" in col_chip or "/" in col_metrics:
            tokens = col_metrics.replace("/", " / ").split()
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

    if not saw_healthy_chip or not chip:
        reason = (
            f"npu health not OK ({observed_bad_health})"
            if observed_bad_health
            else "no healthy NPU chip row found in npu-smi output"
        )
        return {"available": False, "error": reason}

    result: dict[str, Any] = {
        "available": True,
        "chip": chip,
    }
    if temp_c is not None:
        result["temp_c"] = temp_c
    if aicore_pct is not None:
        result["aicore_pct"] = aicore_pct
    if mem_used_mb is not None:
        result["mem_used_mb"] = mem_used_mb
    return result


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


def _normalize_node_status(raw_status: Any) -> str:
    """未知或缺失节点状态统一标为 `Unknown`，绝不默认成 `Running`。"""
    if isinstance(raw_status, str):
        cleaned = raw_status.strip()
        if cleaned:
            return cleaned
    return "Unknown"


def is_node_alive_status(status: str) -> bool:
    return status.strip().lower() in ALIVE_NODE_STATUSES


def is_flow_terminal_status(status: str) -> bool:
    return status.strip().lower() in TERMINAL_FLOW_STATUSES


def parse_dora_flows_detail(
    raw: str,
    target_flow_name: str = "",
) -> tuple[str | None, str | None, str, list[dict[str, str]]]:
    """解析 `dora list --format json`（NDJSON 或数组），返回 `(flow_name, flow_uuid, flow_status, node_rows)`。

    注意：
    - 当同名数据流重启产生多条记录时，优先选取最新处于 `Running`/`Active` 的实例（若均已结束则取最后一条）；
    - `flow_uuid` 仅取真实的 `uuid`/`id` 字段，绝不拿 `flow_name` 冒充 UUID。
    """
    entries: list[dict[str, Any]] = []
    stripped = raw.strip()
    if not stripped:
        return (target_flow_name or None, None, "Unknown", [])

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
        return (target_flow_name or None, None, "Unknown", [])

    chosen: dict[str, Any] | None = None
    if target_flow_name:
        matching = [item for item in entries if str(item.get("name") or "") == target_flow_name]
        if not matching:
            return (target_flow_name, None, "Unknown", [])
        for item in reversed(matching):
            if is_node_alive_status(_normalize_node_status(item.get("status"))):
                chosen = item
                break
        if chosen is None:
            chosen = matching[-1]
    else:
        for item in reversed(entries):
            if is_node_alive_status(_normalize_node_status(item.get("status"))):
                chosen = item
                break
        if chosen is None:
            chosen = entries[-1]

    flow_name = str(chosen.get("name") or target_flow_name or "").strip() or None
    raw_uuid = chosen.get("uuid") or chosen.get("id")
    flow_uuid = str(raw_uuid).strip() if isinstance(raw_uuid, str) and raw_uuid.strip() else None
    flow_status = _normalize_node_status(chosen.get("status"))

    node_rows: list[dict[str, str]] = []
    raw_nodes = chosen.get("nodes")
    if isinstance(raw_nodes, list):
        for n in raw_nodes:
            if isinstance(n, str) and n.strip():
                node_rows.append({"node_id": n.strip(), "status": "Unknown"})
            elif isinstance(n, dict):
                nid = str(n.get("node") or n.get("id") or n.get("node_id") or "").strip()
                if nid:
                    node_rows.append({"node_id": nid, "status": _normalize_node_status(n.get("status"))})

    return (flow_name, flow_uuid, flow_status, node_rows)


def parse_dora_flows_json(raw: str, target_flow_name: str = "") -> tuple[str | None, str | None, list[str]]:
    """兼容提取 `(flow_name, flow_uuid, node_ids)`。"""
    flow_name, flow_uuid, _status, rows = parse_dora_flows_detail(raw, target_flow_name)
    return (flow_name, flow_uuid, [r["node_id"] for r in rows])


def parse_dorobot_status_nodes(raw: str) -> list[dict[str, str]]:
    """解析 `dorobot status --flow <target> --json` 输出的节点状态表。缺失状态统一为 `Unknown`。"""
    text = raw.strip()
    if not text:
        return []
    rows: list[dict[str, str]] = []
    try:
        parsed = json.loads(text)
    except json.JSONDecodeError:
        # 兼容 NDJSON 行流
        for line in text.splitlines():
            line = line.strip()
            if not line:
                continue
            try:
                obj = json.loads(line)
            except json.JSONDecodeError:
                continue
            if isinstance(obj, dict):
                nid = str(obj.get("node") or obj.get("id") or obj.get("node_id") or "").strip()
                if nid:
                    rows.append({"node_id": nid, "status": _normalize_node_status(obj.get("status"))})
        return rows

    candidates: list[Any] = []
    if isinstance(parsed, dict):
        if isinstance(parsed.get("nodes"), list):
            candidates = parsed["nodes"]
    elif isinstance(parsed, list):
        candidates = parsed

    for item in candidates:
        if not isinstance(item, dict):
            continue
        nid = str(item.get("node") or item.get("id") or item.get("node_id") or "").strip()
        if nid:
            rows.append({"node_id": nid, "status": _normalize_node_status(item.get("status"))})
    return rows


def probe_dora_middleware(target_flow_name: str = "", cached_version: str | None = None) -> dict[str, Any]:
    """探测本机 `dora --version`、`dora list --format json` 与 `dorobot status --json` 存活节点。

    严格诚实原则：
    - 缺失状态统一为 `Unknown`（绝不默认 `Running`）；
    - 只有状态明确为 `Running` / `Active` 的节点才计入 `nodes_alive`；
    - 仅有 `flow_uuid` 而无节点状态列表时，`nodes_alive = 0`（绝不硬编码 `1`）。
    """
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
    flow_status = "Unknown"
    node_rows: list[dict[str, str]] = []

    try:
        ls_proc = subprocess.run(
            ["dora", "list", "--format", "json"],
            capture_output=True,
            text=True,
            timeout=3.0,
            check=False,
        )
        if ls_proc.returncode == 0 and ls_proc.stdout.strip():
            flow_name, flow_uuid, flow_status, node_rows = parse_dora_flows_detail(
                ls_proc.stdout,
                target_flow_name,
            )
    except Exception:  # noqa: BLE001
        pass

    query_target = (flow_uuid if not is_flow_terminal_status(flow_status) else None) or (
        flow_name if not is_flow_terminal_status(flow_status) else None
    )
    needs_node_status = not node_rows or all(r["status"] == "Unknown" for r in node_rows)
    if query_target and needs_node_status:
        try:
            st_proc = subprocess.run(
                ["dorobot", "status", "--flow", query_target, "--json"],
                capture_output=True,
                text=True,
                timeout=3.0,
                check=False,
            )
            if st_proc.returncode == 0 and st_proc.stdout.strip():
                detailed_rows = parse_dorobot_status_nodes(st_proc.stdout)
                if detailed_rows:
                    node_rows = detailed_rows
        except Exception:  # noqa: BLE001
            pass

    alive_nodes = (
        []
        if is_flow_terminal_status(flow_status)
        else [r["node_id"] for r in node_rows if is_node_alive_status(r["status"])]
    )
    return {
        "dora_version": dora_version,
        "flow_name": flow_name,
        "flow_uuid": flow_uuid,
        "flow_status": flow_status,
        "nodes_alive": len(alive_nodes),
        "nodes": alive_nodes,
        "node_rows": node_rows,
    }


def parse_dora_cli_log_line(raw_line: str) -> tuple[str, str, str] | None:
    """解析 `dorobot logs --all-nodes` 标准输出行 `HH:MM:SS <stream> <node_id>: <message>`。"""
    line = raw_line.rstrip("\r\n")
    if not line.strip():
        return None
    parts = line.split(None, 2)
    if len(parts) < 3 or ":" not in parts[0]:
        return None
    _clock, stream_tok, rest = parts
    if stream_tok not in ("stdout", "stderr", "INFO", "WARN", "ERROR", "DEBUG"):
        return None
    node_part, sep, msg_part = rest.partition(":")
    node_id = node_part.strip()
    if not sep or not node_id:
        return None
    level = "ERROR" if stream_tok == "stderr" else ("INFO" if stream_tok == "stdout" else stream_tok.upper())
    return (node_id, level, msg_part.lstrip())


def poll_dora_flow_logs(flow_target: str, tail: int = 50) -> list[str]:
    """从真实 `dorobot logs` 抓取最近日志行（仅在 `--poll-dora-logs` 启用时调用）。"""
    if not flow_target:
        return []
    try:
        proc = subprocess.run(
            ["dorobot", "logs", "--flow", flow_target, "--all-nodes", "--tail", str(tail)],
            capture_output=True,
            text=True,
            timeout=3.0,
            check=False,
        )
        if proc.returncode == 0 and proc.stdout:
            return proc.stdout.splitlines()
    except Exception:  # noqa: BLE001
        pass
    return []


def parse_selector_params_map(selector: str) -> dict[str, str]:
    """解析 Zenoh selector 查询参数字典，同时支持 Zenoh 1.x 标准 `;` 分隔与 `&` 分隔。"""
    params: dict[str, str] = {}
    if "?" in selector:
        qs = selector.split("?", 1)[1]
    elif "=" in selector and "/" not in selector:
        qs = selector
    else:
        qs = ""
    for part in qs.replace("&", ";").split(";"):
        part = part.strip()
        if "=" in part:
            k, v = part.split("=", 1)
            params[k.strip()] = v.strip()
    return params


def _extract_query_selector(base_key: str, query: Any) -> str:
    selector = str(getattr(query, "selector", ""))
    if "?" not in selector:
        raw_params = getattr(query, "parameters", None)
        if raw_params is not None:
            if hasattr(raw_params, "items"):
                try:
                    joined = ";".join(f"{k}={v}" for k, v in raw_params.items())
                except Exception:  # noqa: BLE001
                    joined = str(raw_params)
            else:
                joined = str(raw_params)
            if joined:
                selector = f"{base_key}?{joined}"
    return selector


def parse_history_query_params(selector: str) -> tuple[str, float, float, int]:
    """从 Zenoh selector 提取过滤条件，同时支持 Zenoh 1.x 标准 `;` 分隔与 `&` 分隔。"""
    params = parse_selector_params_map(selector)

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


def compute_tail_suffix_after_cursor(prev_lines: list[str], current_lines: list[str]) -> list[str]:
    """在固定长度 `--tail` 滑动窗口上通过最大后缀-前缀重叠计算本次新增日志后缀。

    与按原始文本集合去重不同：只要新行出现在上一轮尾部窗口之后，即使相邻日志文本 100% 相同
    （如周期状态输出），也会被如实识别并转发。
    """
    overlap = 0
    max_k = min(len(prev_lines), len(current_lines))
    for k in range(max_k, 0, -1):
        if prev_lines[-k:] == current_lines[:k]:
            overlap = k
            break
    return current_lines[overlap:]


class ArpDiagnosticsEngine:
    """四层诊断采样、内存环形历史过滤、`#67` 实时通道状态与（显式开启下的）独立 queryable 断连演练状态机。"""

    def __init__(
        self,
        session: Any,
        robot_id: str = DEFAULT_ROBOT_ID,
        host_label: str | None = None,
        flow_name: str = "",
        board_label: str = DEFAULT_BOARD_LABEL,
        history_maxlen: int = DEFAULT_HISTORY_LIMIT,
        enable_drill_rpc: bool = False,
        drill_token: str | None = None,
        npu_probe: Callable[[], dict[str, Any]] = probe_npu_smi,
        cpu_mem_probe: Callable[[], dict[str, float]] = probe_cpu_mem,
        middleware_probe: Callable[[str, str | None], dict[str, Any]] = probe_dora_middleware,
        arp_version_probe: Callable[[], str] = probe_arp_sdk_version,
        clock: Callable[[], float] = time.time,
    ) -> None:
        self.session = session
        self.robot_id = robot_id
        self.host_label = host_label or _default_host_label()
        self.flow_name = flow_name.strip()
        self.board_label = board_label
        self.enable_drill_rpc = bool(enable_drill_rpc)
        self.drill_token = drill_token.strip() if isinstance(drill_token, str) and drill_token.strip() else None
        self._npu_probe = npu_probe
        self._cpu_mem_probe = cpu_mem_probe
        self._middleware_probe = middleware_probe
        self._arp_version_probe = arp_version_probe
        self._clock = clock

        self._lock = threading.Lock()
        self._history_maxlen = max(1, int(history_maxlen))
        self._history: deque[dict[str, Any]] = deque(maxlen=self._history_maxlen)
        self._last_evicted_ts: float | None = None
        self._last_evicted_ts_by_device: dict[str, float] = {}

        self._live_state = "streaming"
        self._ended_by: str | None = None
        self._cached_dora_version: str | None = None
        self._cached_arp_version: str | None = None
        self._robot_state = "IDLE"
        self._executed_counts: dict[str, int] = {}

        # 按当前活跃 dataflow_id 跟踪运行，并在 Dora 重启流（产生新 UUID）时自动切换、将旧运行标记为 ended
        self._active_flow_uuid: str | None = None
        self._runs: dict[str, dict[str, Any]] = {}
        self._run_order: list[str] = []
        self._notices: list[str] = []
        # 按 flow_id 维护上次轮询到的尾部行序列基线游标（首次轮询仅建基线，不重放历史旧日志）
        self._log_poll_cursors: dict[str, list[str]] = {}

        self._live_alive_token: Any = None
        self._live_snapshot_qble: Any = None
        self._history_qble: Any = None
        self._drill_qble: Any = None
        self._state_sub: Any = None

    @property
    def dviz_prefix(self) -> str:
        return f"dviz/{self.robot_id}/f072"

    @property
    def drill_key(self) -> str:
        return f"{self.dviz_prefix}/drill"

    @property
    def metrics_key(self) -> str:
        return f"robot/{self.robot_id}/diagnostics/metrics"

    @property
    def history_key(self) -> str:
        return f"robot/{self.robot_id}/diagnostics/history"

    @property
    def live_state(self) -> str:
        with self._lock:
            return self._live_state

    @property
    def active_flow_uuid(self) -> str | None:
        with self._lock:
            return self._active_flow_uuid

    def start(self) -> None:
        """在同一 Zenoh 会话上声明 `#67` 通道、历史查询 queryable 与只读状态订阅。

        永不订阅 `robot/<robot_id>/cmd/request`；仅当 `enable_drill_rpc=True` 时声明独立
        `dviz/<robot_id>/f072/drill` queryable。
        """
        self._history_qble = self.session.declare_queryable(self.history_key, self._on_history_query)
        self._state_sub = self.session.declare_subscriber(
            f"robot/{self.robot_id}/state",
            self._on_robot_state,
        )
        if self.enable_drill_rpc:
            self._drill_qble = self.session.declare_queryable(self.drill_key, self._on_drill_query)
        self.declare_live_channel()

    def close(self) -> None:
        """优雅关闭：即使 `session.put` 抛异常，也保证在锁外释放全部句柄并执行 `session.close()`。"""
        try:
            self.undeclare_live_channel(reason="publisher shutdown", final_state="closed")
        except Exception:  # noqa: BLE001
            pass
        finally:
            with self._lock:
                handles = (
                    self._live_alive_token,
                    self._live_snapshot_qble,
                    self._drill_qble,
                    self._state_sub,
                    self._history_qble,
                )
                self._live_alive_token = None
                self._live_snapshot_qble = None
                self._drill_qble = None
                self._state_sub = None
                self._history_qble = None
            for handle in handles:
                if handle is not None:
                    try:
                        handle.undeclare()
                    except Exception:  # noqa: BLE001
                        pass
            close_fn = getattr(self.session, "close", None)
            if callable(close_fn):
                try:
                    close_fn()
                except Exception:  # noqa: BLE001
                    pass

    def _mark_run_inactive_locked(self, dataflow_id: str) -> None:
        run = self._runs.get(dataflow_id)
        if run is None:
            return
        run["active"] = False
        run["state"] = "ended"
        for node in run["nodes"].values():
            if is_node_alive_status(str(node.get("status") or "")) and node.get("exit_code") is None:
                node["status"] = "Stopped"

    def _ensure_run_locked(self, dataflow_id: str, *, active: bool = True) -> dict[str, Any]:
        run = self._runs.get(dataflow_id)
        if run is None:
            run = {
                "dataflow_id": dataflow_id,
                "active": active,
                "state": "active" if active else "ended",
                "first_at": None,
                "last_at": None,
                "events": 0,
                "nodes": {},
            }
            self._runs[dataflow_id] = run
            self._run_order.append(dataflow_id)
        elif active:
            run["active"] = True
            run["state"] = "active"
        return run

    def _resolve_or_update_flow_id_locked(self, candidate_id: str | None) -> str | None:
        """解析或切换当前活跃流 UUID：

        - 启动早期若仅知 `flow_name`，暂以 `flow_name` 归集，首个真实 UUID 到达时单向合并至该 UUID（不分裂）；
        - 已存在活跃 UUID 后，若再次以别名 `flow_name` 写入，自动映射到当前活跃 UUID；
        - 当 `dora list` 或 stdin JSON 日志报告**新的**真实 UUID 时，将旧 UUID 运行标记为 `ended`/`active=False`，
          并将 `_active_flow_uuid` 切换为新 UUID。
        """
        cleaned = (candidate_id or "").strip()
        if not cleaned:
            return self._active_flow_uuid

        if self.flow_name and cleaned == self.flow_name:
            return self._active_flow_uuid or self.flow_name

        if self._active_flow_uuid is None:
            self._active_flow_uuid = cleaned
            if self.flow_name and self.flow_name in self._runs and self.flow_name != cleaned:
                old = self._runs.pop(self.flow_name)
                if self.flow_name in self._run_order:
                    idx = self._run_order.index(self.flow_name)
                    self._run_order[idx] = cleaned
                old["dataflow_id"] = cleaned
                old["active"] = True
                old["state"] = "active"
                self._runs[cleaned] = old
            if (
                self.flow_name
                and self.flow_name in self._log_poll_cursors
                and cleaned not in self._log_poll_cursors
            ):
                self._log_poll_cursors[cleaned] = self._log_poll_cursors.pop(self.flow_name)
            self._ensure_run_locked(cleaned, active=True)
            return cleaned

        if cleaned != self._active_flow_uuid:
            self._mark_run_inactive_locked(self._active_flow_uuid)
            self._active_flow_uuid = cleaned
            self._ensure_run_locked(cleaned, active=True)
        return self._active_flow_uuid

    def declare_live_channel(self, notice: str | None = None) -> None:
        """启用（或重连恢复）`#67` `dviz/<robot_id>/f072/{alive,state,snapshot}` 实时通道。

        所有 `.undeclare()` 与 Zenoh 声明调用均在 `self._lock` 锁外执行，杜绝与飞行中的 Zenoh 回调死锁。
        """
        prefix = self.dviz_prefix
        with self._lock:
            old_token = self._live_alive_token
            old_qble = self._live_snapshot_qble
            self._live_alive_token = None
            self._live_snapshot_qble = None
            self._live_state = "streaming"
            self._ended_by = None
            self._notices = [notice] if notice else []

        for old_handle in (old_token, old_qble):
            if old_handle is not None:
                try:
                    old_handle.undeclare()
                except Exception:  # noqa: BLE001
                    pass

        def _reply_snapshot(query: Any) -> None:
            body = json.dumps(self.build_snapshot(), ensure_ascii=False).encode("utf-8")
            query.reply(f"{prefix}/snapshot", body)

        new_token = self.session.liveliness().declare_token(f"{prefix}/alive")
        new_qble = self.session.declare_queryable(f"{prefix}/snapshot", _reply_snapshot)

        stale_handles: tuple[Any, ...] = ()
        with self._lock:
            if self._live_state == "streaming" and self._live_alive_token is None and self._live_snapshot_qble is None:
                self._live_alive_token = new_token
                self._live_snapshot_qble = new_qble
            else:
                stale_handles = (new_token, new_qble)

        for handle in stale_handles:
            if handle is not None:
                try:
                    handle.undeclare()
                except Exception:  # noqa: BLE001
                    pass

        if not stale_handles:
            self._publish_state("streaming", None)

    def undeclare_live_channel(
        self,
        reason: str = "controlled diagnostics disconnect",
        final_state: str = "ended",
    ) -> None:
        """可控关闭 `#67` 实时通道：锁内拷贝并清空句柄引用，锁外发状态并执行 `.undeclare()`。"""
        with self._lock:
            self._live_state = final_state
            self._ended_by = reason
            if reason:
                self._notices = [reason]
            token = self._live_alive_token
            qble = self._live_snapshot_qble
            self._live_alive_token = None
            self._live_snapshot_qble = None

        try:
            self._publish_state(final_state, reason)
        except Exception:  # noqa: BLE001
            pass
        finally:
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
        """构建 `#67` 快照：仅反映真实观测到的运行与真实日志事件数（绝不伪造节点或虚增 `events`）。"""
        with self._lock:
            runs_out: list[dict[str, Any]] = []
            for fid in self._run_order:
                entry = self._runs.get(fid)
                if entry is None:
                    continue
                nodes_out: list[dict[str, Any]] = []
                for node in entry["nodes"].values():
                    node_doc: dict[str, Any] = {
                        "node_id": node["node_id"],
                        "events": int(node["events"]),
                    }
                    if node.get("exit_code") is not None:
                        node_doc["exit_code"] = node["exit_code"]
                    if node.get("failed_at"):
                        node_doc["failed_at"] = node["failed_at"]
                    if node.get("message"):
                        node_doc["message"] = node["message"]
                    nodes_out.append(node_doc)
                runs_out.append(
                    {
                        "dataflow_id": entry["dataflow_id"],
                        "active": bool(entry.get("active", fid == self._active_flow_uuid)),
                        "state": str(entry.get("state", "active")),
                        "first_at": entry["first_at"],
                        "last_at": entry["last_at"],
                        "events": int(entry["events"]),
                        "nodes": nodes_out,
                    }
                )
            return {
                "schema": LIVE_SCHEMA,
                "host": self.host_label,
                "robot_id": self.robot_id,
                "active_flow_uuid": self._active_flow_uuid,
                "state": self._live_state,
                "notices": list(self._notices),
                "runs": runs_out,
            }

    def emit_live_log(
        self,
        node_id: str,
        level: str,
        message: str,
        dataflow_id: str,
        target: str = "node",
        timestamp: str | None = None,
    ) -> bool:
        """转发一条**真实** Dora 节点日志到 `#67` `dviz/<robot_id>/f072/logs` 并更新对应运行快照。"""
        clean_node = node_id.strip()
        if not clean_node or not dataflow_id.strip():
            return False
        stamp = timestamp or _utc_iso()
        with self._lock:
            flow_id = self._resolve_or_update_flow_id_locked(dataflow_id)
            if not flow_id:
                return False
            run = self._ensure_run_locked(flow_id, active=(flow_id == self._active_flow_uuid))
            run["events"] = int(run["events"]) + 1
            if run["first_at"] is None:
                run["first_at"] = stamp
            run["last_at"] = stamp

            node_entry = run["nodes"].get(clean_node)
            if node_entry is None:
                node_entry = {
                    "node_id": clean_node,
                    "events": 0,
                    "status": "Unknown",
                    "exit_code": None,
                    "failed_at": None,
                    "message": None,
                }
                run["nodes"][clean_node] = node_entry
            node_entry["events"] = int(node_entry["events"]) + 1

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
                node_entry["status"] = "Failed"

            if self._live_state != "streaming":
                return False

        envelope = {
            "type": "log",
            "timestamp": None,
            "data": {
                "level": level.upper(),
                "message": message[:2048],
                "node_id": clean_node,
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
        """处理上游 `dora run --log-format json` 的单行真实记录并转发到 `#67` 日志流。"""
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
        node_id = str(rec.get("node_id") or "").strip()
        flow_id = str(rec.get("dataflow_id") or "").strip()
        if not node_id or not flow_id:
            return False
        return self.emit_live_log(
            node_id=node_id,
            level=level,
            message=str(rec.get("message") or ""),
            dataflow_id=flow_id,
            target=str(rec.get("target") or "node"),
            timestamp=str(rec.get("timestamp") or "") or None,
        )

    def poll_and_forward_dora_logs(
        self,
        log_poller: Callable[[str], list[str]] = poll_dora_flow_logs,
    ) -> int:
        """基于尾部重叠游标增量抓取真实 `dorobot logs` 新行并转发到 `#67` 日志流。

        - 对每个流 UUID 的**首次**轮询：仅将当前尾部快照记录为基线游标，绝不把历史尾部行冒充实时事件重放；
        - 后续轮询：通过滑动窗口最大后缀-前缀重叠提取新增后缀，真实连续相同日志行同样如实转发；
        - 数据流重启切换到新 UUID 后，自动查询新 UUID 并将新日志归属到新 `dataflow_id`。
        """
        with self._lock:
            flow_id = self._active_flow_uuid
            query_target = flow_id or self.flow_name
        if not query_target:
            return 0

        raw_lines = log_poller(query_target)
        current_lines = [raw.strip() for raw in raw_lines if raw and raw.strip()]

        with self._lock:
            eff_flow = self._active_flow_uuid or query_target
            if eff_flow not in self._log_poll_cursors:
                self._log_poll_cursors[eff_flow] = current_lines
                while len(self._log_poll_cursors) > MAX_FLOW_CURSORS:
                    oldest_key = next(iter(self._log_poll_cursors))
                    if oldest_key == eff_flow:
                        break
                    self._log_poll_cursors.pop(oldest_key, None)
                return 0

            prev_lines = self._log_poll_cursors[eff_flow]
            if not current_lines and prev_lines:
                # 瞬态空输出（如 CLI 超时）保留上一游标，防止恢复后重放旧日志
                return 0

            new_lines = compute_tail_suffix_after_cursor(prev_lines, current_lines)
            self._log_poll_cursors[eff_flow] = current_lines

        forwarded = 0
        for stripped in new_lines:
            if stripped.startswith("{") and self.accept_dora_json_line(stripped):
                forwarded += 1
                continue
            parsed = parse_dora_cli_log_line(stripped)
            if parsed is not None:
                node_id, level, msg = parsed
                if self.emit_live_log(node_id=node_id, level=level, message=msg, dataflow_id=eff_flow):
                    forwarded += 1
        return forwarded

    def collect_and_publish_metrics(self) -> dict[str, Any]:
        """采集一次四层实时诊断指标，写入历史环形缓冲区并发布到 `robot/<id>/diagnostics/metrics`。

        绝不伪造任何节点日志，绝不虚增 `events` 或 `nodes_alive`。
        """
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
        raw_mw_uuid = mw.get("flow_uuid")
        mw_flow_uuid = str(raw_mw_uuid).strip() if isinstance(raw_mw_uuid, str) and raw_mw_uuid.strip() else None
        mw_flow_status = _normalize_node_status(mw.get("flow_status"))
        flow_is_terminal = is_flow_terminal_status(mw_flow_status)

        # 精确计算最新存活节点：优先使用 node_rows 按状态过滤，兼容仅返回已过滤 alive `nodes` 的探测函数
        raw_node_rows = mw.get("node_rows")
        if flow_is_terminal:
            normalized_rows = []
            alive_nodes: list[str] = []
            nodes_alive = 0
        elif isinstance(raw_node_rows, list):
            normalized_rows = [
                {
                    "node_id": str(r.get("node_id") or r.get("node") or "").strip(),
                    "status": _normalize_node_status(r.get("status")),
                }
                for r in raw_node_rows
                if isinstance(r, dict) and str(r.get("node_id") or r.get("node") or "").strip()
            ]
            alive_nodes = [r["node_id"] for r in normalized_rows if is_node_alive_status(r["status"])]
            nodes_alive = len(alive_nodes)
        else:
            alive_nodes = [str(n).strip() for n in (mw.get("nodes") or []) if str(n).strip()]
            raw_alive_cnt = mw.get("nodes_alive")
            nodes_alive = int(raw_alive_cnt) if isinstance(raw_alive_cnt, int) and raw_alive_cnt >= 0 else 0
            normalized_rows = [
                {"node_id": nid, "status": "Running" if nodes_alive == len(alive_nodes) and nodes_alive > 0 else "Unknown"}
                for nid in alive_nodes
            ]

        with self._lock:
            if dora_ver != "unknown":
                self._cached_dora_version = dora_ver

            if flow_is_terminal:
                if mw_flow_uuid:
                    self._mark_run_inactive_locked(mw_flow_uuid)
                if self._active_flow_uuid and (mw_flow_uuid is None or mw_flow_uuid == self._active_flow_uuid):
                    self._mark_run_inactive_locked(self._active_flow_uuid)
                    self._active_flow_uuid = None
                resolved_flow_uuid = self._active_flow_uuid
            else:
                resolved_flow_uuid = self._resolve_or_update_flow_id_locked(mw_flow_uuid)
                if resolved_flow_uuid:
                    run = self._ensure_run_locked(resolved_flow_uuid, active=True)
                    current_ids = {r["node_id"] for r in normalized_rows}
                    # 刷新当前快照节点表：已从最新查询消失且无任何历史日志/退出记录的陈旧节点予以移除；
                    # 新发现节点 events 诚实初始化为 0（绝不填 1）。
                    for stale_id in list(run["nodes"].keys()):
                        existing = run["nodes"][stale_id]
                        if (
                            normalized_rows
                            and stale_id not in current_ids
                            and int(existing.get("events", 0)) == 0
                            and existing.get("exit_code") is None
                        ):
                            del run["nodes"][stale_id]
                    for row in normalized_rows:
                        nid = row["node_id"]
                        st = row["status"]
                        node_entry = run["nodes"].get(nid)
                        if node_entry is None:
                            run["nodes"][nid] = {
                                "node_id": nid,
                                "events": 0,
                                "status": st,
                                "exit_code": None,
                                "failed_at": None,
                                "message": None,
                            }
                        else:
                            node_entry["status"] = st

            robot_state = self._robot_state
            executed_counts = dict(self._executed_counts)
            live_state = self._live_state

        middleware_layer: dict[str, Any] = {
            "dora_version": dora_ver,
            "flow_name": mw_flow_name,
            "flow_uuid": resolved_flow_uuid,
            "nodes_alive": nodes_alive,
        }
        if alive_nodes:
            middleware_layer["nodes"] = alive_nodes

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
            if len(self._history) >= self._history_maxlen:
                evicted = self._history[0]
                ev_ts = float(evicted.get("ts_s", 0.0))
                ev_dev = str(evicted.get("device_id") or "")
                self._last_evicted_ts = ev_ts
                if ev_dev:
                    self._last_evicted_ts_by_device[ev_dev] = ev_ts
            self._history.append(sample)

        self.session.put(
            self.metrics_key,
            json.dumps(sample, ensure_ascii=False).encode("utf-8"),
        )
        return sample

    def query_history(
        self,
        device_id: str = "",
        start_ts: float = 0.0,
        end_ts: float = 99999999999.0,
        limit: int = DEFAULT_QUERY_MAX_ITEMS,
    ) -> dict[str, Any]:
        """按 `device_id` 与 `[start_ts, end_ts]` 时间窗精确过滤历史四层指标。

        不变量：`count == len(items)`；当命中总数超过 `limit` 或请求起点 `start_ts` 早于/等于
        环形缓冲区已淘汰样本时间戳 `_last_evicted_ts`（含整个查询窗口都比淘汰边界更旧的情形）时，
        `total_matched` 与 `truncated=True` 明确告知调用方数据已被淘汰截断。
        """
        dev_filter = device_id.strip()
        eff_limit = max(1, min(self._history_maxlen, int(limit)))
        with self._lock:
            matched = [
                item
                for item in self._history
                if (not dev_filter or dev_filter == "*" or item.get("device_id") == dev_filter)
                and (start_ts <= float(item.get("ts_s", 0.0)) <= end_ts)
            ]
            evicted_ts = (
                self._last_evicted_ts
                if (not dev_filter or dev_filter == "*" or dev_filter == self.robot_id)
                else self._last_evicted_ts_by_device.get(dev_filter)
            )
            truncated_by_eviction = (
                (evicted_ts is not None)
                and (start_ts <= end_ts)
                and (start_ts <= evicted_ts)
            )

        total_matched = len(matched)
        items = matched[-eff_limit:]
        truncated = (total_matched > len(items)) or truncated_by_eviction
        return {
            "device_id": dev_filter or "*",
            "start_ts": start_ts,
            "end_ts": end_ts,
            "count": len(items),
            "total_matched": total_matched,
            "truncated": truncated,
            "items": items,
        }

    def _on_history_query(self, query: Any) -> None:
        selector = _extract_query_selector(self.history_key, query)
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

    def _verify_drill_token(self, params: dict[str, str], payload_obj: dict[str, Any] | None = None) -> bool:
        if self.drill_token is None:
            return True
        candidate: str | None = params.get("token") or params.get("drill_token")
        if candidate is None and isinstance(payload_obj, dict):
            auth = payload_obj.get("auth")
            if isinstance(auth, dict) and isinstance(auth.get("token"), str):
                candidate = auth["token"]
            elif isinstance(payload_obj.get("drill_token"), str):
                candidate = payload_obj["drill_token"]
            elif isinstance(payload_obj.get("token"), str):
                candidate = payload_obj["token"]
        if not isinstance(candidate, str) or not candidate:
            return False
        return hmac.compare_digest(candidate, self.drill_token)

    def _on_drill_query(self, query: Any) -> None:
        """仅在 `--enable-drill-rpc` 显式开启时激活：响应 `dviz/<robot_id>/f072/drill?action=disconnect|reconnect`。"""
        if not self.enable_drill_rpc:
            return
        selector = _extract_query_selector(self.drill_key, query)
        params = parse_selector_params_map(selector)

        payload_obj: dict[str, Any] | None = None
        raw_payload = getattr(query, "payload", None)
        if raw_payload is not None and hasattr(raw_payload, "to_bytes"):
            try:
                decoded = raw_payload.to_bytes().decode("utf-8", errors="replace").strip()
                if decoded:
                    parsed = json.loads(decoded)
                    if isinstance(parsed, dict):
                        payload_obj = parsed
            except Exception:  # noqa: BLE001
                payload_obj = None

        if not self._verify_drill_token(params, payload_obj):
            cur_state = self.live_state
            deny = {
                "ok": False,
                "code": "E_UNAUTHORIZED",
                "msg": "invalid or missing drill_token",
                "robot_id": self.robot_id,
                "live_active": cur_state == "streaming",
                "state": cur_state,
            }
            query.reply(self.drill_key, json.dumps(deny, ensure_ascii=False).encode("utf-8"))
            return

        action = params.get("action", "").strip().lower()
        if not action and isinstance(payload_obj, dict):
            action = str(payload_obj.get("action") or "").strip().lower()

        if action == "disconnect":
            self.undeclare_live_channel(reason="controlled F-07.2 disconnect drill", final_state="ended")
            body: dict[str, Any] = {
                "ok": True,
                "action": "disconnect",
                "robot_id": self.robot_id,
                "live_active": False,
                "state": self.live_state,
            }
        elif action == "reconnect":
            self.declare_live_channel(notice="live channel reconnected after controlled disconnect")
            body = {
                "ok": True,
                "action": "reconnect",
                "robot_id": self.robot_id,
                "live_active": True,
                "state": self.live_state,
            }
        else:
            cur_state = self.live_state
            body = {
                "ok": False,
                "code": "E_INVALID_ACTION",
                "msg": f"expected action=disconnect|reconnect, got {action!r}",
                "robot_id": self.robot_id,
                "live_active": cur_state == "streaming",
                "state": cur_state,
            }

        query.reply(self.drill_key, json.dumps(body, ensure_ascii=False).encode("utf-8"))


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
        help="forward real `dora run --log-format json` lines piped into stdin",
    )
    parser.add_argument(
        "--poll-dora-logs",
        action="store_true",
        help="incrementally poll real `dorobot logs` for the active dataflow (never synthesizes fake logs)",
    )
    parser.add_argument(
        "--enable-drill-rpc",
        action="store_true",
        help="opt-in to declare dviz/<robot_id>/f072/drill queryable for disconnect/reconnect drills (off by default; never touches cmd/request)",
    )
    parser.add_argument(
        "--drill-token",
        default=os.environ.get("ARP_DIAGNOSTICS_DRILL_TOKEN"),
        help="optional shared token required in ?token=... when --enable-drill-rpc is enabled",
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
        enable_drill_rpc=bool(args.enable_drill_rpc),
        drill_token=args.drill_token,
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
        engine.collect_and_publish_metrics()
        if args.poll_dora_logs:
            engine.poll_and_forward_dora_logs()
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
                engine.collect_and_publish_metrics()
                if args.poll_dora_logs:
                    engine.poll_and_forward_dora_logs()
                next_sample_at = now_mono + interval

            sleep_for = min(0.05, max(0.01, next_sample_at - time.monotonic()))
            time.sleep(sleep_for)
    finally:
        for signum, handler in previous_handlers.items():
            try:
                signal.signal(signum, handler)
            except (ValueError, OSError):
                pass
        try:
            engine.close()
        finally:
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
