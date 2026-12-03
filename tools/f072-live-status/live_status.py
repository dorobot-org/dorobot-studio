#!/usr/bin/env python3
"""【历史】板端只读中继：把 `dora run --log-format json` 的行流单向广播给 PC。

> **这个脚本已不在产品链路上。** D-090 把 Studio 的实时状态改成 Zenoh
> pub/sub + 快照，用 `tools/f072-live-status/zenoh_board.py` 发布，端口 7447，
> 键空间 `dviz/<robot>/f072/{logs,alive,state,snapshot}`。Studio 里没有任何
> 读取本脚本（`dorobot-live-status/1`、端口 7401）的路径。
>
> 保留它是为了两件事：读得懂旧回放夹具里的历史记录，以及解释
> `docs/NODE_STATUS_LOGS.md` 里那几轮旧通道实测是怎么产生的。**不要**据此
> 操作当前版本，也不要把它重新接回产品。

给 Studio 的 Node status 面板用。协议 `dorobot-live-status/1` 只有**板 → PC**
一个方向：本进程接受 TCP 连接，只往套接字里写，从不读取、解析或执行 PC 发来
的任何内容（只用一个 recv 探测对端是否关闭）。因此这里没有远程命令入口，没有
凭据，也没有任意代码执行面。

**本脚本只从 stdin 读，不启动、不管理任何进程。** 故障流由操作人员在板本地按
既有方式启动，再把输出接到本脚本：

    dora run --log-format json /path/to/f071.yml | live_status.py --port 7401

这样做是有意的：中继不该拥有“替人跑流程”的能力，操作员要在板本地自己启动
既有故障流，中继只负责把它的行转发出去。

上游结束（stdin EOF）即**结束订阅**：先给 PC 发一条说明源已结束的 notice，随后
关闭连接与监听。面板读到 EOF 会自己降级为「已断开」，不会因为中继还在发心跳就
一直标着实时。

协议行（都带 `schema`，面板据此判定这是信封而不是日志记录）：

    {"schema":"dorobot-live-status/1","kind":"hello","host":"tdpi",
     "source":"dora run --log-format json"}
    {"schema":"dorobot-live-status/1","kind":"heartbeat"}
    {"schema":"dorobot-live-status/1","kind":"notice","message":"..."}

其余行原样转发：一行一条 `dora` 输出的 JSON 记录（含 `level` 字段）。上游打
出的非 JSON 行（SSH 横幅、Python traceback 之类）不会混进数据流，而是折成一条
`notice`，这样面板那侧“乱发的字节不能算实时”的判定才有意义。

关键点：**先缓存、后转发**。故障流往往一秒内就结束，PC 可能晚几秒才连上来。
本脚本保留最近 `--buffer` 行，新连上的客户端先收 hello，再收这段历史，然后才是
实时流；板端时间戳原样保留，所以面板显示的是故障真正发生的时刻。
"""

from __future__ import annotations

import argparse
import json
import queue
import socket
import sys
import threading
import time
from collections import deque

PROTOCOL = "dorobot-live-status/1"
DEFAULT_PORT = 7401
HEARTBEAT_EVERY = 5.0
# 与面板的 MAX_LOG_LINES 一致：多留的行到那边也会被丢掉。
DEFAULT_BUFFER = 400
# 单个客户端积压上限。超过说明 PC 读得比板子发得慢，丢最旧的并告诉它。
CLIENT_QUEUE_LIMIT = 4000
# 转发上游非 JSON 行时截断，别让一条巨型报错撑爆信封。
NOTICE_LIMIT = 300


class Hub:
    """一份上游流，多个 PC 观看者共用。"""

    def __init__(self, buffer: int) -> None:
        self._lock = threading.Lock()
        self._clients: list[queue.Queue] = []
        self._history: deque[str] = deque(maxlen=buffer)
        self._dropped = 0
        self._closed = False

    def attach(self) -> queue.Queue:
        """新观看者：先拿到历史快照，避免错过已经发生的故障。"""
        box: queue.Queue = queue.Queue()
        with self._lock:
            for line in self._history:
                box.put(line)
            if self._dropped:
                box.put(
                    envelope("notice", f"为控制内存已丢弃更早的 {self._dropped} 行")
                )
            self._clients.append(box)
        return box

    def detach(self, box: queue.Queue) -> None:
        with self._lock:
            if box in self._clients:
                self._clients.remove(box)

    def publish(self, line: str, remember: bool = True) -> None:
        with self._lock:
            if self._closed:
                return
            if remember:
                if len(self._history) == self._history.maxlen:
                    self._dropped += 1
                self._history.append(line)
            for box in self._clients:
                if box.qsize() >= CLIENT_QUEUE_LIMIT:
                    # 慢客户端：丢最旧的，保持“不拖垮板子”。
                    try:
                        box.get_nowait()
                    except queue.Empty:
                        pass
                box.put(line)

    def close(self) -> None:
        with self._lock:
            self._closed = True
            clients, self._clients = self._clients, []
        for box in clients:
            box.put(None)

    def finish(self, message: str) -> None:
        """源结束：先说清原因，再收掉连接。

        只发 notice 继续心跳是不行的——面板看到心跳就会一直认为链路健康。
        关闭 TCP 后它读到 EOF，自己降级为「已断开」，已收到的内容照旧保留。
        """
        self.publish(envelope("notice", message), remember=False)
        # 给发送线程一点时间把最后这条 notice 写出去，再关连接。
        time.sleep(0.3)
        self.close()


def envelope(kind: str, message: str | None = None, **extra: str) -> str:
    body: dict[str, str] = {"schema": PROTOCOL, "kind": kind}
    if message is not None:
        body["message"] = message
    body.update(extra)
    return json.dumps(body, ensure_ascii=False, sort_keys=True)


def clip(text: str, limit: int = NOTICE_LIMIT) -> str:
    text = " ".join(text.strip().split())
    return text if len(text) <= limit else text[:limit] + "…"


def is_log_record(line: str) -> bool:
    """只转发真正的 `dora` 日志记录；其它内容一律降级成 notice。

    判定与面板一致：必须是 JSON 对象且带字符串 `level`。宁可少转发，也不要
    把非协议内容塞进数据流——面板会把它当 junk，等于白费带宽。
    """
    try:
        value = json.loads(line)
    except (ValueError, TypeError):
        return False
    return isinstance(value, dict) and isinstance(value.get("level"), str)


class Relay:
    def __init__(self, hub: Hub, host: str, port: int, label: str, source: str) -> None:
        self.hub = hub
        self.label = label
        self.source = source
        self._server = socket.socket(socket.AF_INET6 if ":" in host else socket.AF_INET,
                                     socket.SOCK_STREAM)
        self._server.setsockopt(socket.SOL_SOCKET, socket.SO_REUSEADDR, 1)
        self._server.bind((host, port))
        self._server.listen(8)
        self._server.settimeout(0.5)
        self._stop = threading.Event()
        self.port = self._server.getsockname()[1]

    def serve_forever(self) -> None:
        threading.Thread(target=self._heartbeat, daemon=True).start()
        while not self._stop.is_set():
            try:
                conn, peer = self._server.accept()
            except socket.timeout:
                continue
            except OSError:
                break
            threading.Thread(target=self._serve, args=(conn, peer), daemon=True).start()

    def _heartbeat(self) -> None:
        # 面板超过 15 秒（3 个心跳）没有有效输入就降级为 Stalled。即使上游已经
        # 结束、只剩历史，也要继续心跳：链路还活着这件事本身就是状态。
        while not self._stop.wait(HEARTBEAT_EVERY):
            self.hub.publish(envelope("heartbeat"), remember=False)

    def _serve(self, conn: socket.socket, peer: tuple) -> None:
        box = self.hub.attach()
        conn.settimeout(0.5)
        sender = threading.Thread(target=self._send, args=(conn, box), daemon=True)
        sender.start()
        try:
            # 只探测关闭：内容一律丢弃，不解析、不执行。
            while not self._stop.is_set():
                try:
                    if not conn.recv(256):
                        break
                except socket.timeout:
                    if not sender.is_alive():
                        break
                except OSError:
                    break
        finally:
            self.hub.detach(box)
            box.put(None)
            try:
                conn.close()
            except OSError:
                pass
            log(f"client {peer[0]} 断开")

    def _send(self, conn: socket.socket, box: queue.Queue) -> None:
        try:
            hello = envelope("hello", host=self.label, source=self.source)
            conn.sendall(hello.encode("utf-8") + b"\n")
            while True:
                item = box.get()
                if item is None:
                    break
                conn.sendall(item.encode("utf-8") + b"\n")
        except OSError:
            pass

    def stop(self) -> None:
        self._stop.set()
        try:
            self._server.close()
        except OSError:
            pass


def log(message: str) -> None:
    stamp = time.strftime("%H:%M:%S")
    print(f"[{stamp}] {message}", file=sys.stderr, flush=True)


def pump_lines(lines, hub: Hub, *, echo: bool) -> int:
    """把上游行流喂给 hub。返回转发的日志记录条数。"""
    forwarded = 0
    for raw in lines:
        line = raw.rstrip("\n").rstrip("\r")
        if not line.strip():
            continue
        if echo:
            print(line, flush=True)
        if is_log_record(line):
            hub.publish(line)
            forwarded += 1
        else:
            # 非 JSON 行（横幅、traceback、dora 的人类可读提示）不能混进数据流。
            hub.publish(envelope("notice", clip(line)))
    return forwarded


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="把 stdin 上的 dora JSON 日志行单向转发给 Studio 的 Node status 面板",
    )
    parser.add_argument("--bind", default="0.0.0.0", help="监听地址（默认 0.0.0.0）")
    parser.add_argument("--port", type=int, default=DEFAULT_PORT,
                        help=f"监听端口（默认 {DEFAULT_PORT}）")
    parser.add_argument("--label", default=socket.gethostname(), help="hello 里的主机名")
    parser.add_argument("--buffer", type=int, default=DEFAULT_BUFFER,
                        help=f"为后到的客户端保留多少行历史（默认 {DEFAULT_BUFFER}）")
    parser.add_argument("--echo", action="store_true", help="同时把上游行打印到本机终端")
    options = parser.parse_args(argv)

    hub = Hub(max(1, options.buffer))
    relay = Relay(hub, options.bind, options.port, options.label,
                  "dora run --log-format json (board stdin)")
    log(f"监听 {options.bind}:{relay.port}（协议 {PROTOCOL}，只读单向）")
    log("把板本地故障流的输出接到本进程的 stdin；stdin 结束即结束订阅")

    outcome = {"forwarded": 0}

    def feed() -> None:
        try:
            outcome["forwarded"] = pump_lines(sys.stdin, hub, echo=options.echo)
        finally:
            forwarded = outcome["forwarded"]
            log(f"stdin 结束，共转发 {forwarded} 条记录；结束订阅")
            # 明确告诉 PC“源没了”，然后关连接让面板降级为已断开。
            hub.finish(f"板上源已结束（stdin EOF），本次共 {forwarded} 条记录")
            relay.stop()

    threading.Thread(target=feed, daemon=True).start()

    try:
        relay.serve_forever()
    except KeyboardInterrupt:
        log("收到 Ctrl-C，结束订阅")
    finally:
        relay.stop()
        hub.close()
    return 0


if __name__ == "__main__":
    sys.exit(main())
