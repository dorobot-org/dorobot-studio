"""F-07.2 四层板端诊断探针、环形历史存储与可选插件组件（由 `zenoh_board.py` 统一挂载）。

本模块本身**不是**独立发布器，也不重复实现 `#67` 的 `dviz/<robot>/f072/*` key、
schema、日志编码或运行快照；所有 `#67` 通道生命周期与运行表均由
[`zenoh_board.py`](zenoh_board.py) 唯一持有，本模块仅提供：

1. 硬件/中间件/驱动只读探针（`npu-smi`、`/proc/meminfo` + `loadavg`、`dora`、`dorobot`、`arp_sdk`）；
2. `dorobot logs` 滑动尾部重叠游标（首次轮询仅建基线不重放旧日志，后续保留合法重复行）；
3. 四层实时诊断指标采样（`robot/<robot>/diagnostics/metrics`）、内存环形历史缓冲区及
   `robot/<robot>/diagnostics/history` queryable（支持 Zenoh 1.x `;` 与 `&` 参数，严格维护
   `count == len(items)` 与环形淘汰边界截断判定）；
4. 仅在显式开启 `--enable-drill-rpc` **且提供非空 `--drill-token`** 时才声明的独立演练端点
   `dviz/<robot>/f072/drill`（fail-closed 令牌校验，通过 `zenoh_board.Publisher` 控制 `#67`
   通道断开/重连，对机器人控制总线 `robot/<robot>/cmd/*` 100% 纯只读）。
"""

from __future__ import annotations

from collections import deque
from datetime import datetime, timezone
import hmac
import importlib
import json
import math
import os
from pathlib import Path
import subprocess
import threading
import time
from typing import Any, Callable

DEFAULT_BOARD_LABEL = "TDPI-V2-Ascend310B1"
DEFAULT_HISTORY_LIMIT = 500
DEFAULT_QUERY_MAX_ITEMS = 200
MAX_FLOW_CURSORS = 32
ALIVE_NODE_STATUSES = frozenset({"running", "active"})
TERMINAL_FLOW_STATUSES = frozenset(
    {"stopped", "failed", "succeeded", "finished", "exited", "aborted"}
)


def utc_iso() -> str:
    return datetime.now(timezone.utc).isoformat().replace("+00:00", "Z")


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
        if "Health" in line or "Bus-Id" in line or "npu-smi" in line:
            continue
        parts = [seg.strip() for seg in line.split("|")]
        if len(parts) < 4:
            continue

        col_chip = parts[1]
        col_health_or_bus = parts[2]
        col_metrics = parts[3]

        chip_tokens = col_chip.split()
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


def normalize_node_status(raw_status: Any) -> str:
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
    """解析 `dora list --format json`（NDJSON 或数组），返回 `(flow_name, flow_uuid, flow_status, node_rows)`。"""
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
            if is_node_alive_status(normalize_node_status(item.get("status"))):
                chosen = item
                break
        if chosen is None:
            chosen = matching[-1]
    else:
        for item in reversed(entries):
            if is_node_alive_status(normalize_node_status(item.get("status"))):
                chosen = item
                break
        if chosen is None:
            chosen = entries[-1]

    flow_name = str(chosen.get("name") or target_flow_name or "").strip() or None
    raw_uuid = chosen.get("uuid") or chosen.get("id")
    flow_uuid = str(raw_uuid).strip() if isinstance(raw_uuid, str) and raw_uuid.strip() else None
    flow_status = normalize_node_status(chosen.get("status"))

    node_rows: list[dict[str, str]] = []
    raw_nodes = chosen.get("nodes")
    if isinstance(raw_nodes, list):
        for node in raw_nodes:
            if isinstance(node, str) and node.strip():
                node_rows.append({"node_id": node.strip(), "status": "Unknown"})
            elif isinstance(node, dict):
                nid = str(node.get("node") or node.get("id") or node.get("node_id") or "").strip()
                if nid:
                    node_rows.append(
                        {"node_id": nid, "status": normalize_node_status(node.get("status"))}
                    )

    return (flow_name, flow_uuid, flow_status, node_rows)


def parse_dora_flows_json(
    raw: str,
    target_flow_name: str = "",
) -> tuple[str | None, str | None, list[str]]:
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
                    rows.append(
                        {"node_id": nid, "status": normalize_node_status(obj.get("status"))}
                    )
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
            rows.append({"node_id": nid, "status": normalize_node_status(item.get("status"))})
    return rows


def probe_dora_middleware(
    target_flow_name: str = "",
    cached_version: str | None = None,
) -> dict[str, Any]:
    """探测本机 `dora --version`、`dora list --format json` 与 `dorobot status --json` 存活节点。"""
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
    level = (
        "ERROR"
        if stream_tok == "stderr"
        else ("INFO" if stream_tok == "stdout" else stream_tok.upper())
    )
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


def compute_tail_suffix_after_cursor(prev_lines: list[str], current_lines: list[str]) -> list[str]:
    """在固定长度 `--tail` 滑动窗口上通过最大后缀-前缀重叠计算本次新增日志后缀。"""
    overlap = 0
    max_k = min(len(prev_lines), len(current_lines))
    for k in range(max_k, 0, -1):
        if prev_lines[-k:] == current_lines[:k]:
            overlap = k
            break
    return current_lines[overlap:]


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


def extract_query_selector(base_key: str, query: Any) -> str:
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
        limit = max(
            1,
            min(DEFAULT_HISTORY_LIMIT, int(params.get("limit", str(DEFAULT_QUERY_MAX_ITEMS)))),
        )
    except ValueError:
        limit = DEFAULT_QUERY_MAX_ITEMS

    return (device_id, start_ts, end_ts, limit)


def validate_drill_token(enable_drill_rpc: bool, drill_token: str | None) -> str | None:
    """开启 `--enable-drill-rpc` 时强制要求非空 `drill_token`，防止未授权 peer 断开实时频道。"""
    cleaned = drill_token.strip() if isinstance(drill_token, str) and drill_token.strip() else None
    if enable_drill_rpc and cleaned is None:
        raise ValueError(
            "--enable-drill-rpc requires a non-empty --drill-token (or ARP_DIAGNOSTICS_DRILL_TOKEN)"
        )
    return cleaned


class DiagnosticsAddon:
    """挂载到单一 `zenoh_board.Publisher` + `zenoh_board.Runs` 的 F-07.2 诊断扩展。

    不自行声明 `#67` 通道，不重复维护运行快照，而是直接复用 `zenoh_board.py` 的单一
    Zenoh 会话、`Publisher` 与 `Runs`。
    """

    def __init__(
        self,
        publisher: Any,
        runs: Any,
        *,
        flow_name: str = "",
        board_label: str = DEFAULT_BOARD_LABEL,
        history_maxlen: int = DEFAULT_HISTORY_LIMIT,
        enable_metrics: bool = True,
        enable_drill_rpc: bool = False,
        drill_token: str | None = None,
        npu_probe: Callable[[], dict[str, Any]] | None = None,
        cpu_mem_probe: Callable[[], dict[str, float]] | None = None,
        middleware_probe: Callable[[str, str | None], dict[str, Any]] | None = None,
        arp_version_probe: Callable[[], str] | None = None,
        clock: Callable[[], float] | None = None,
    ) -> None:
        self._validated_drill_token = validate_drill_token(enable_drill_rpc, drill_token)
        self.publisher = publisher
        self.runs = runs
        self.robot_id = publisher.robot
        self.flow_name = flow_name.strip()
        self.board_label = board_label
        self.enable_metrics = bool(enable_metrics)
        self.enable_drill_rpc = bool(enable_drill_rpc)
        self.drill_token = self._validated_drill_token

        self._npu_probe = npu_probe if npu_probe is not None else probe_npu_smi
        self._cpu_mem_probe = cpu_mem_probe if cpu_mem_probe is not None else probe_cpu_mem
        self._middleware_probe = (
            middleware_probe if middleware_probe is not None else probe_dora_middleware
        )
        self._arp_version_probe = (
            arp_version_probe if arp_version_probe is not None else probe_arp_sdk_version
        )
        self._clock = clock if clock is not None else time.time

        self._lock = threading.Lock()
        self._history_maxlen = max(1, int(history_maxlen))
        self._history: deque[dict[str, Any]] = deque(maxlen=self._history_maxlen)
        self._last_evicted_ts: float | None = None
        self._last_evicted_ts_by_device: dict[str, float] = {}

        self._cached_dora_version: str | None = None
        self._cached_arp_version: str | None = None
        self._robot_state = "IDLE"
        self._executed_counts: dict[str, int] = {}
        self._log_poll_cursors: dict[str, list[str]] = {}

        self._metrics_pub: Any = None
        self._history_qble: Any = None
        self._state_sub: Any = None
        self._drill_qble: Any = None

        self.runs.set_robot_id(self.robot_id)
        if self.flow_name:
            self.runs.set_flow_name(self.flow_name)
        self.runs.enable_active_flow_tracking()

    @property
    def metrics_key(self) -> str:
        return f"robot/{self.robot_id}/diagnostics/metrics"

    @property
    def history_key(self) -> str:
        return f"robot/{self.robot_id}/diagnostics/history"

    @property
    def drill_key(self) -> str:
        return f"{self.publisher.router}/drill"

    def start(self) -> None:
        """在共享 Zenoh 会话上声明诊断扩展句柄（永不触碰 `robot/<id>/cmd/request`）。"""
        session = self.publisher.session
        if self.enable_metrics:
            self._metrics_pub = session.declare_publisher(self.metrics_key)
            self._history_qble = session.declare_queryable(self.history_key, self._on_history_query)
            self._state_sub = session.declare_subscriber(
                f"robot/{self.robot_id}/state",
                self._on_robot_state,
            )
            self.publisher.register_handle(self._metrics_pub)
            self.publisher.register_handle(self._history_qble)
            self.publisher.register_handle(self._state_sub)

        if self.enable_drill_rpc:
            # 双重防线：即使外部直接改了属性也拒绝无 token 启动
            validate_drill_token(True, self.drill_token)
            self._drill_qble = session.declare_queryable(self.drill_key, self._on_drill_query)
            self.publisher.register_handle(self._drill_qble)

    def poll_and_forward_dora_logs(
        self,
        log_poller: Callable[[str], list[str]] = poll_dora_flow_logs,
    ) -> int:
        """基于尾部重叠游标增量抓取真实 `dorobot logs` 新行并通过 `zenoh_board` 单一通道转发。"""
        flow_id = self.runs.active_flow_uuid
        query_target = flow_id or self.flow_name
        if not query_target:
            return 0

        raw_lines = log_poller(query_target)
        current_lines = [raw.strip() for raw in raw_lines if raw and raw.strip()]

        with self._lock:
            eff_flow = self.runs.active_flow_uuid or query_target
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
                return 0

            new_lines = compute_tail_suffix_after_cursor(prev_lines, current_lines)
            self._log_poll_cursors[eff_flow] = current_lines

        forwarded = 0
        for stripped in new_lines:
            if stripped.startswith("{"):
                try:
                    rec = json.loads(stripped)
                except json.JSONDecodeError:
                    rec = None
                if isinstance(rec, dict) and self.publisher.forward_record(self.runs, rec):
                    forwarded += 1
                    continue
            parsed = parse_dora_cli_log_line(stripped)
            if parsed is not None:
                node_id, level, msg = parsed
                record = {
                    "level": level,
                    "dataflow_id": eff_flow,
                    "node_id": node_id,
                    "target": "node",
                    "message": msg,
                    "timestamp": utc_iso(),
                    "stream": "stderr" if level == "ERROR" else "stdout",
                }
                if self.publisher.forward_record(self.runs, record):
                    forwarded += 1
        return forwarded

    def collect_and_publish_metrics(self) -> dict[str, Any]:
        """采集一次四层实时诊断指标，写入环形历史并发布到 `robot/<id>/diagnostics/metrics`。"""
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
        mw_flow_uuid = (
            str(raw_mw_uuid).strip() if isinstance(raw_mw_uuid, str) and raw_mw_uuid.strip() else None
        )
        mw_flow_status = normalize_node_status(mw.get("flow_status"))
        flow_is_terminal = is_flow_terminal_status(mw_flow_status)

        raw_node_rows = mw.get("node_rows")
        if flow_is_terminal:
            normalized_rows: list[dict[str, str]] = []
            alive_nodes: list[str] = []
            nodes_alive = 0
        elif isinstance(raw_node_rows, list):
            normalized_rows = [
                {
                    "node_id": str(r.get("node_id") or r.get("node") or "").strip(),
                    "status": normalize_node_status(r.get("status")),
                }
                for r in raw_node_rows
                if isinstance(r, dict) and str(r.get("node_id") or r.get("node") or "").strip()
            ]
            alive_nodes = [r["node_id"] for r in normalized_rows if is_node_alive_status(r["status"])]
            nodes_alive = len(alive_nodes)
        else:
            alive_nodes = [str(n).strip() for n in (mw.get("nodes") or []) if str(n).strip()]
            raw_alive_cnt = mw.get("nodes_alive")
            nodes_alive = (
                int(raw_alive_cnt) if isinstance(raw_alive_cnt, int) and raw_alive_cnt >= 0 else 0
            )
            normalized_rows = [
                {
                    "node_id": nid,
                    "status": (
                        "Running"
                        if nodes_alive == len(alive_nodes) and nodes_alive > 0
                        else "Unknown"
                    ),
                }
                for nid in alive_nodes
            ]

        resolved_flow_uuid = self.runs.sync_probed_flow(
            mw_flow_uuid,
            mw_flow_status,
            normalized_rows,
        )

        # 早期按 flow_name 建立的日志游标随首次真实 UUID 单向迁移，避免重启前后串游标
        if self.flow_name and resolved_flow_uuid and resolved_flow_uuid != self.flow_name:
            with self._lock:
                if (
                    self.flow_name in self._log_poll_cursors
                    and resolved_flow_uuid not in self._log_poll_cursors
                ):
                    self._log_poll_cursors[resolved_flow_uuid] = self._log_poll_cursors.pop(
                        self.flow_name
                    )

        with self._lock:
            if dora_ver != "unknown":
                self._cached_dora_version = dora_ver
            robot_state = self._robot_state
            executed_counts = dict(self._executed_counts)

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
            "host": self.runs.host,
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
                    "active_channel": f"{self.publisher.router}/*",
                    "live_state": self.runs.state,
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

        if self._metrics_pub is not None:
            self._metrics_pub.put(json.dumps(sample, ensure_ascii=False).encode("utf-8"))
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
        selector = extract_query_selector(self.history_key, query)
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

    def _verify_drill_token(
        self,
        params: dict[str, str],
        payload_obj: dict[str, Any] | None = None,
    ) -> bool:
        """Fail-closed 演练令牌校验：未配置非空 `drill_token` 一律拒绝。"""
        if not self.drill_token:
            return False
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
        """仅在 `--enable-drill-rpc` + 非空 `--drill-token` 时激活：响应 `dviz/<robot>/f072/drill`。"""
        if not self.enable_drill_rpc:
            return
        selector = extract_query_selector(self.drill_key, query)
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
            cur_state = self.runs.state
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
            self.publisher.disconnect_live(
                self.runs,
                reason="controlled F-07.2 disconnect drill",
                final_state="ended",
            )
            body: dict[str, Any] = {
                "ok": True,
                "action": "disconnect",
                "robot_id": self.robot_id,
                "live_active": False,
                "state": self.runs.state,
            }
        elif action == "reconnect":
            self.publisher.reconnect_live(
                self.runs,
                notice="live channel reconnected after controlled disconnect",
            )
            body = {
                "ok": True,
                "action": "reconnect",
                "robot_id": self.robot_id,
                "live_active": True,
                "state": self.runs.state,
            }
        else:
            cur_state = self.runs.state
            body = {
                "ok": False,
                "code": "E_INVALID_ACTION",
                "msg": f"expected action=disconnect|reconnect, got {action!r}",
                "robot_id": self.robot_id,
                "live_active": cur_state == "streaming",
                "state": cur_state,
            }

        query.reply(self.drill_key, json.dumps(body, ensure_ascii=False).encode("utf-8"))
