# 节点状态与日志插件

Studio 侧栏「Node status」的实现：看一次运行里哪些节点在跑、哪个节点失败、以及
那次运行的日志。面板有两条**互不冒充**的数据来源：

| 来源 | 数据从哪来 | 界面标识 |
| --- | --- | --- |
| 离线导入 | 用户选定的 `dorobot status --export` 目录 | `OFFLINE · imported file` |
| 实时订阅 | PC 主动连板端只读中继，读 `dora run --log-format json` 行流 | `LIVE · board relay`，停滞/断开另有明确文字 |

两种来源共用同一套渲染（失败卡片、节点表、日志筛选），但徽标与来源行始终写明
这一屏的读数属于哪一次运行。功能说明、协议、状态表与手动验证步骤见
[`docs/NODE_STATUS_LOGS.md`](../../docs/NODE_STATUS_LOGS.md)。

```text
record.rs   读取并解释离线导出的 meta/summary/nodes/logs/commands/artifacts/version
live.rs     实时流：解析、按 flow 隔离、存活判定、mismatch 取行
report.rs   派生界面文字（来源、采集状态、失败节点摘要、节点表、日志、实时徽标）
lib.rs      NodeStatusPlugin + NodeStatusPage DSL + NodeStatusPanel
tests/      record.rs（离线解析）与 fixtures/live/（板上真实样本逐字节拷贝）
```

## 实时视图为什么曾经“读到却不动”

宿主的播放定时器只对 `hardware_live_mirror`、`nexus_*`、`page_record` 调
`sync_plugins`，本面板不在其中；而 widget 自己的事件回调处在父 `View` 的遍历中间，
那时用根 `WidgetRef` 写子控件会静默失败（不报错，只是不写）。实测表现：连接已建立、
数据已收到、界面一直停在 `OFFLINE`。

现在 `LiveRun`/`LiveLink` 是 `NodeStatusPanel` 的字段：宿主定时器调 `sync` →
`drive_live()` 读一次 socket（限频 5 次/秒，只读）→ `render()` 用与离线导入相同的
根标签路径写字。`wants_frame()` 只在有新内容或该读 socket 时申请这一帧。

另外，宿主的 `localize` 每帧会遍历控件并写回上一轮缓存的文字；实时面板的标签写的是
观测数据，已在 `localize()` 里列为受保护路径，由面板自己负责。

## 本地验证

```sh
cargo test -p dorobot-plugin-node-status            # 离线解析 + 实时数据层，不需要窗口
cargo test -p dorobot-flex --no-default-features --test plugins -- node_status
cargo build --locked -p dorobot-flex --no-default-features
```

复验离线导入：

1. `cargo run --locked -p dorobot-flex --no-default-features`
2. 侧栏 **Node status** → 输入框填测试记录仓 `pilot-1`（单独检出）里
   `tests/F-07.2/inputs/mismatch` 的绝对路径（内含 `meta.json` 的那一层叶目录）→ **Load folder**
3. 预期：来源行 `Offline export · …`，采集状态 `Capture ok · run outcome not_evaluated`，
   失败卡片 `▲ f071_sink failed` 与 `mismatch on ['correlation_id']`，日志标题 `Logs · f071_sink`。

复验实时订阅（需要一台有中继的板，或本机回环）：

故障流只活十几秒，**先起流再连板**必然错过现场；顺序是「中继就位 → PC 连上 →
再启动流」。完整步骤见 `docs/NODE_STATUS_LOGS.md`「手动验证（实时订阅）」，这里
只列要点：

1. 板端终端 A：`tmp=$(mktemp -d /tmp/f072-demo-XXXXXX); cd "$tmp"; echo "$PWD"`，
   把归档里的真实 YAML（`pilot-1/tests/F-07.2/evidence/2026-12-03-live/studio-69010d7/board/dataflow.yml`）
   拷成 `./dataflow.yml`，用 `sed` 把上一轮 run id 换成本轮目录名，使
   `F071_SOURCE_STATE` / `F071_SINK_OUT` 落在 `$tmp`。
2. 同一终端前台跑：
   `( while [ ! -f trigger ]; do sleep 0.2; done; date -Is > started;
   dora run --stop-after 16s --log-format json dataflow.yml 2> board.stderr;
   echo $? > run.exit; date -Is > ended ) | tee board.stdout |
   python3 tools/f072-live-status/live_status.py --bind <板 IP> --port 7401`。
   中继立刻监听，流要等 `trigger`。
3. PC 面板地址填 `tdpi:7401` → **Connect**：预期 `LIVE · board relay` +
   `host tdpi`，此时**还没有** `flow`，明细行写 `waiting for the first event`。
4. 板端终端 B 进入 A 打印的绝对路径后 `date -Is > trigger`，流在 0.2 秒内启动。
   故障后日志区自动跳到 `f071_sink` 并显示
   `RuntimeError: sink verification failed for seq=0: mismatch on ['correlation_id']`。
5. **Disconnect** → `DISCONNECTED · not live`，内容保留、不再更新。
6. 16 秒后流自己退出、`tee` 关掉写端，中继读到真 EOF 后收束，不会停在 `LIVE`。

不要用 FIFO：`exec 3<>run.jsonl` 复制的是读写端，写端永不归零，中继等不到 EOF。

本机回环自测（PC，无需板；不算板端验收）：

```sh
python3 tools/f072-live-status/live_status.py --bind 127.0.0.1 --port 7401
# 另一个终端：python3 -c 'import socket;s=socket.create_connection(("127.0.0.1",7401));\
# print(s.makefile().readline())'
# 向中继的 stdin 粘贴 plugins/node_status/tests/fixtures/live/ 里的样本行，看转发结果
```

按卡 #216 的约束，PC 侧不启动 Dora、不连机器人、不写板子：离线导入的输入是已经
板验过的导出目录；实时订阅是用户在面板里显式输入地址后由 PC 主动发起、只读的
单向连接，板端不接受任何指令。

## 数据来源边界

- 实时链路上没有 `pid`/`cpu`/`memory`/`restarts` 的来源，界面写 `unknown`，不编造；
  离线导出里真写了值的（包括 `"pid": "0"`）原样显示，只有空字段才是 `unknown`。
- 节点失败只认 daemon 的 `target: "daemon"` + `level: "ERROR"` + `exited with code N`；
  普通日志行不证明节点在运行。
- `dorobot-live-status/1` 是本任务的诊断联调适配，**不是** #67（D-03.5）的正式
  上报接口，也不声称替代它。#67 落地后应以正式接口为准。
