# 节点状态与日志（离线导入 + 实时订阅）

> **历史文档。** 本文写的是 D-090 之前的自定义 TCP 行中继（`live_status.py`、
> `dorobot-live-status/1`）与它那套手动联调步骤。那条通道**已从产品里撤掉**：
> 现在的实时订阅走 Zenoh pub/sub，接口见 [`NODE_STATUS_ZENOH.md`](NODE_STATUS_ZENOH.md)。
> 本文保留有两个用途：解释旧记录/回放夹其中的 `dorobot-live-status/1` 行从哪来，
> 以及留存那一轮真板联调的原始步骤作证。文中的徽标（`LIVE · board relay`）、
> 端口（7401）与地址写法都属于旧通道，**不要**据此操作当前版本。
>
> 下文里的 `python3 tools/f072-live-status/live_status.py …` 命令**已不能照抄**：
> 那个脚本已从仓库撤下，只为历史留存而写在本文里。需要读它的源码时用
> `git log -- tools/f072-live-status/live_status.py`。当前版本的板端发布器是
> 同目录的 `zenoh_board.py`，见 [`NODE_STATUS_ZENOH.md`](NODE_STATUS_ZENOH.md)。

侧栏「Node status」面板有两种**互不冒充**的数据来源：

| 来源 | 数据从哪来 | 界面上怎么标 |
| --- | --- | --- |
| **离线导入** | 用户选定的 `dorobot status --export` 目录 | 徽标 `OFFLINE · imported file`，来源行 `Offline export · <目录> · captured …` |
| **实时订阅**（旧） | PC 主动连板端只读中继，读 `dora run --log-format json` 的行流 | 徽标 `LIVE · board relay`；停滞/断开各有明确文字，绝不写 LIVE |

两种来源共用同一套渲染（失败卡片、节点表、日志筛选），所以同一份数据在两边读
起来一致；但来源行与徽标始终写明这一屏的读数属于哪一次运行。

- 插件 ID：`dorobot.node_status`，面板 ID：`node_status`（工具箱直接打开，无旧页面映射）
- 实现：`plugins/node_status/`
  - `record.rs` 读取并解释离线导出
  - `live.rs` 实时流解析、按 flow 隔离、存活判定
  - 面板字段持有连接与订阅状态，在宿主既有定时器的 `sync` 里读 socket 并渲染
  - `report.rs` 派生界面文字
  - `lib.rs` 面板 DSL 与动作
- 上游缺口：D-03.5（#67）的节点/日志上报契约尚未落地。**实时订阅走的是本任务
  自己的临时只读协议 `dorobot-live-status/1`**（板 → PC 单向，见下文），它是诊断
  联调适配，不是 #67 的正式接口，也不声称替代它。缺少 #67 正式接口时，面板不会
  编造任何 #67 才有的数据（例如实时链路上的 `pid`/`cpu`/`memory` 一律显示 `—`）。

## 记录来源

`dorobot status --flow <id> --json --export <dir> --tail 200` 会在 `<dir>` 下写出：

| 文件 | 用途 |
| --- | --- |
| `meta.json` | schema `dorobot-run-record/1`、采集时间、主机、coordinator、flow、tail、代码版本 |
| `summary.json` | `capture_status`、`run_outcome`、失败命令、`complete` |
| `nodes.txt` | `dora node list --format json` 的 NDJSON，每行一个节点 |
| `logs.txt` | `dora logs --all-nodes --tail 200`，形如 `16:29:27 stdout f071_sink: ...` |
| `commands.json` | 每条采集命令的 argv、返回码、是否超时、错误类别 |
| `artifacts.json` | 清单与字节数、校验和 |
| `dora-version.txt` | 采集时的 dora-cli 版本 |

面板使用的两份板验样本来自**测试记录仓 `pilot-1`（单独检出，不随 Studio 仓提供）**，
路径为 `tests/F-07.2/inputs/`：

- `success/`：三个节点全 `Running`，日志尾部 `[sink] complete status=pass`
- `mismatch/`：`f071_sink` 为 `Failed`（`pid` 记作 `0`），12 条日志含
  `[sink] FAIL seq=0 mismatch_on=['correlation_id']` 与对应 traceback

`pilot-1` 是存放板验记录的独立仓，按需单独 clone 到 Studio 仓之外（例如相邻目录）
即可；Studio 仓内没有、也不应嵌套这棵目录。

自己的记录也可以用同样的方式导入：对任意一次已完成的数据流执行
`dorobot status --flow <flow id> --json --export <父目录> --tail 200`。
注意 `--export` 指向的是**父目录**，命令会在其中新建一个记录叶目录，文件名
带时间戳与流水号；面板要选的是那个**内含 `meta.json` 的叶目录**，不是父目录。

## 使用步骤

1. 启动 Studio：`cargo run --locked -p dorobot-flex --no-default-features`
2. 侧栏选 **Node status**。
3. 在顶部输入框粘贴导出目录（就是包含 `meta.json` 的那一层**叶目录**），点 **Load folder**；
   或点 **Choose folder…** 用系统对话框选目录。选中父目录或别的空目录会提示
   `Import failed · No run record in <路径>`。
4. 面板显示：来源行 → 采集状态 → 失败节点卡片 → 节点表 → 日志。
5. **Reload** 重新读取同一目录（板上的导出目录可以被重新覆盖，用于对比）。
6. 换一份记录：直接改输入框再点 **Load folder**，或用 **Choose folder…** 另选目录。
7. 日志区默认聚焦**第一个失败节点**；**Next node** 在节点间轮换，**All nodes** 回到全部。

## 预期显示（故障样本）

- 来源行：`Offline export · <目录> · captured 2026-11-23T08:29:32+00:00 · host tdpi · coordinator 127.0.0.1:6013`
- 采集状态：`Capture ok · run outcome not_evaluated · the exporter captures node/log query output; it never infers a dataflow pass/fail. Read sink.json/logs for the real verdict.`
- 失败节点卡片：
  ```
  ▲ f071_sink failed · pid — · 0 restarts
    16:29:27 stdout f071_sink:   File "/root/dorobot2/dorobot/diagnostics/operators.py", line 297, in on_input
    16:29:27 stdout f071_sink:     raise RuntimeError(f"sink verification failed for seq={seq}: mismatch on {mismatch}")
    16:29:27 stdout f071_sink: RuntimeError: sink verification failed for seq=0: mismatch on ['correlation_id']
  ```
  卡片显示的是该节点**最后 6 行**原始日志；`pid` 为 `0` 时统一显示成 `—`。
- 节点表：`▲ f071_sink   Failed   pid 0 · cpu 0.0% · 0 MB · restarts 0 · 12 log lines`
- 日志区标题：`Logs · f071_sink`，正文为该节点的日志。

成功样本上则是三行 `● … Running`，失败卡片隐藏，日志标题为 `Logs · f071_echo`。

## 状态与错误

| 情况 | 面板表现 |
| --- | --- |
| 没有导入任何目录 | 来源行写明“尚无目录”，三块内容区隐藏，没有假数据 |
| 目录不存在 | `Import failed · Export folder not found · <路径>`，内容区清空 |
| 选中的是文件 | `Import failed · Not a folder · … choose the folder that holds meta.json` |
| 目录里没有记录文件 | `Import failed · No run record in <路径> · expected meta.json, nodes.txt or logs.txt` |
| 记录缺文件 | 能读的照常显示，`Missing: …` 列出缺失项 |
| JSON 损坏 / schema 不符 | 内容照常显示，`notice` 行标注原因（例如 `Unexpected record schema`） |
| 日志行没有 `时间 流 节点:` 前缀 | 原样保留原文，并提示有多少行无法归到节点 |
| 节点表里没有失败节点 | 失败卡片隐藏；`report::failure_text` 明确写“没有任何节点报告失败” |

面板不会把 `run_outcome` 解读成“通过”：导出器写的是 `not_evaluated`，面板原样显示，
判定要读 sink 输出或日志。

## 读取上限

| 项 | 上限 | 超限行为 |
| --- | --- | --- |
| 单个文件 | 4 MiB | 只读前 4 MiB，并在 notice 写明“larger than … showing the first …” |
| 日志行 | 400 行 | 保留最后 400 行（与 `--tail` 同向），提示一共多少行 |
| 节点行 | 100 行 | 只列前 100 行，提示总数 |

目的是选错目录时快速失败，而不是把界面卡住。

## 实时订阅（板端只读中继）

想直接看**正在跑的那一次**运行、而不必先导出记录时，用实时订阅。PC 主动连接板端
一个只读中继，读 `dora run --log-format json` 的行流。

### 为什么不能自动发现

面板没有任何自动发现、扫描或隐藏的默认板地址。地址必须由用户显式输入并点
**Connect**，因为“这一屏的读数属于哪台机器、哪一次运行”必须由人指定，不能猜。
连不上就明确报 `Live connect failed`，不会悄悄退回离线视图假装有数据。

### 板端：启动中继

中继是 `tools/f072-live-status/live_status.py`，**只用 Python 标准库**，不需要在
板上安装任何依赖。它**只从 stdin 读，不启动、不管理任何进程**：故障流由操作人员
在板本地按既有方式自己启动，再把输出接过来。

```sh
# 板本地：先自己启动既有故障流，把 JSON 日志接进中继
dora run --log-format json /path/to/f071.yml | \
  python3 tools/f072-live-status/live_status.py --port 7401 --label tdpi
```

中继只在 stdin 上读，不解析也不执行 PC 发来的任何字节（只用一个 `recv` 探测对端
是否关闭）。所以这条链路没有远程命令入口、没有凭据、也没有任意代码执行面。

可调项：

| 参数 | 默认 | 说明 |
| --- | --- | --- |
| `--bind` | `0.0.0.0` | 监听地址；只让本机访问时填 `127.0.0.1` |
| `--port` | `7401` | 监听端口，面板默认也用它 |
| `--label` | 板的主机名 | 写进 `hello`，面板来源行显示 `host <label>` |
| `--buffer` | `400` | 为新连上的客户端保留多少行历史 |
| `--echo` | 关 | 同时把上游行打印到板本地终端 |

`--buffer` 是为了“晚连也看得到”。故障流常常一秒内就结束，PC 可能晚几秒才连上；
新客户端会先收到 `hello`，再收这段历史（板端时间戳原样保留，所以显示的是故障
真正发生的时刻），然后才是实时流。

**stdin 结束即结束订阅**：中继先发一条 `notice`（`板上源已结束（stdin EOF），
本次共 N 条记录`），0.3 秒后关闭所有客户端连接与监听。这是有意的——只停转发却
继续发心跳，会让面板一直认为链路健康、一直标着实时。

### PC 端：连接

1. 侧栏 **Node status**。
2. 顶部 `Board address` 输入框填 `主机:端口`（只写主机名时用 7401），点 **Connect**。
3. 徽标依次为 `CONNECTING · no data yet` → `LIVE · board relay`。
4. 故障出现后，日志区自动跳到失败节点（`f071_sink`），失败卡片与 mismatch 行随之出现。
5. **Disconnect** 断开：内容保留，徽标变 `DISCONNECTED · not live`。
6. 点 **Load folder** / **Choose folder…** / **Reload** 会交还给离线导入，实时内容清空
   （两种来源不会混在同一屏）。

### 协议 `dorobot-live-status/1`

板 → PC 单向，一行一个 JSON 对象。中继自己的行带 `schema` 字段：

```json
{"schema":"dorobot-live-status/1","kind":"hello","host":"tdpi","source":"dora run --log-format json"}
{"schema":"dorobot-live-status/1","kind":"heartbeat"}
{"schema":"dorobot-live-status/1","kind":"notice","message":"板上源已结束（stdin EOF），本次共 5 条记录"}
```

其余行是 `dora` 自己的日志记录，原样转发（含 `level`、`node_id`、`dataflow_id`、
`timestamp`、`message`）。中继不会把非 JSON 行塞进数据流——SSH 横幅、traceback 之类
会折成一条 `notice`，这样“对端乱发字节不能算实时”的判定才有意义。

这是本任务的诊断联调适配，**不是 #67（D-03.5）的正式上报接口**，也不声称替代它。

### 四条不许含糊的规则

1. **只有有效输入才算实时。** `hello`/`heartbeat`/`notice` 或可解析的日志记录才会把
   `CONNECTING` 推进到 `LIVE`；其它字节既不算实时，也不刷新存活时间。
2. **按 flow 隔离。** 第一条事件确定 `dataflow_id`；之后来自其它 flow 的事件只计数，
   不进入节点表与日志，绝不把另一条运行的事件算给本屏。
3. **不推断状态。** 节点失败只认 daemon 的 `target: "daemon"` + `level: "ERROR"` +
   `exited with code N`。普通日志行不证明节点在运行；实时链路上没有
   `pid`/`cpu`/`memory` 的来源，一律显示 `—`。
4. **断开与静默必须能区分，且都不许再写 LIVE。** 见下表。

### 链路状态

| 状态 | 徽标 | 触发 | 内容 |
| --- | --- | --- | --- |
| `CONNECTING` | `CONNECTING · no data yet` | 已发起连接，还没有有效输入 | 空态 |
| `LIVE` | `LIVE · board relay` | 正在收到有效输入 | 实时更新 |
| `STALLED` | `STALLED · not live` | 15 秒（3 个心跳）没有任何有效输入 | 保留，标明不是当前 |
| `DISCONNECTED` | `DISCONNECTED · not live` | TCP 关闭、读错误、用户点 **Disconnect**、stdin EOF 后中继断链 | 保留断线前内容 |

mid-mismatch 行取的是**带实际字段名**的那一行，不是 traceback 里的源码模板：

```
RuntimeError: sink verification failed for seq=0: mismatch on ['correlation_id']
```

而不是 `raise RuntimeError(f"… mismatch on {mismatch}")`——后者参数根本没填，
显示出来等于什么都没说。

### 实时视图为什么会“读到却不动”（以及怎么修的）

宿主 `dorobot-flex` 的播放定时器只对 `hardware_live_mirror`、`nexus_*`、`page_record`
调 `sync_plugins`，其余面板不会被周期 `sync`；而 widget 自己的事件回调正处在父
`View` 的遍历中间，那时用根 `WidgetRef` 写子控件会静默失败——没有报错，只是什么都
不写。两个原因叠加，实测表现就是：连接已建立、`ss` 显示 socket 在位、数据也收到了，
面板却一直停在 `OFFLINE`。

此前一版把读取放在子 widget（`LivePump`）自带的 `Timer` 里，仍然不动，而且多了一个
死循环式的自我阻塞：`wants_frame` 问的是那个子 widget「有没有待画内容」，而它的
`Timer` 要等面板第一次 `render` 时才 `attach` 启动——`render` 又只在 `wants_frame`
为真时才被宿主调用。于是谁都在等对方先动，屏幕一帧都不更新。

修法是把状态和绘制都放回面板本身：

- `LiveRun`/`LiveLink` 是 `NodeStatusPanel` 的字段（面板长期存在），不再藏在子 widget
  里，也不需要第二个绘制入口；
- 宿主既有的播放定时器调 `sync` → `drive_live()` 读一次 socket（限频 5 次/秒，只读
  不画）→ `render()` 走**与离线导入完全相同的那条根标签路径**写字；
- 面板用 `PluginPanel::wants_frame` 在「有新内容」或「该读 socket 了」时申请这一次
  `sync`；断开并画完之后立刻停止申请，屏幕不空转。这个判断只读面板自己的字段
  （连接句柄、上次读取时刻、已画版本），不依赖任何尚未启动的东西，因此不存在
  「等对方先动」的循环。

还有一处必须一起处理：宿主的 `localize` 每帧都会遍历控件并把上一轮缓存的文字写回
标签。实时面板的标签写的是观测数据（节点名、时间、mismatch 原文），不能交给它，
因此这些路径在 `localize()` 里被列为受保护路径，由面板自己负责这一屏的每一个字。

## 主题与配色

面板自带一对明暗常量，`draw_bg` 与 `draw_text` 读同一个 `light` 实例：

- 深色：页底 `#x141416`、卡片 `#x1E1E22`、主文 `#xF2F2F5`、副文 `#xB0B0B8`
- 浅色：页底 `#xF2F2F7`、卡片 `#xFFFFFF`、主文 `#x1C1C1E`、副文 `#x5B5B63`

`sync_theme()` 每次 sync 读 `frame::light_mode()`，值变化时用 `frame::apply_light`
把 `light` 下发给卡片（Bg）、文字（Text）和按钮（Both）。颜色永远成对来自同一组
常量，所以宿主切到浅色或深色，正文都可读。

## 验证状态（区分实测与待测）

板端程序与板端测试**只由外环在板上执行**；内环沙箱的中继回环测试不计入验收。

「已实测」= 有宿主构建/测试日志或有板端与 PC 两侧同时留下的取证（诊断行 + 截图 +
`board/` 原始输出）。内环沙箱不能编译，因此本表任何一行都不以沙箱结果为依据。

| 项 | 状态 | 证据 |
| --- | --- | --- |
| 离线导入：故障/成功样本、三类目录错误、坏 JSON、截断 | **已实测** | `cargo test -p dorobot-plugin-node-status`、`dorobot-flex --test plugins -- node_status` |
| 实时数据层：解析、flow 隔离、存活判定、mismatch 取行、剥终端转义 | **已实测** | 宿主 `cargo test -p dorobot-plugin-node-status --lib` |
| 板端中继：数据路径与 EOF 路径 | **已实测（板端）** | `tdpi`，一轮转发 58 条记录后按 stdin EOF 正常收束（`evidence/2026-12-03-live/studio-831d25a/board/relay.stderr`） |
| 面板实时显示：显式连板 → `LIVE` → 故障自动呈现 → `DISCONNECTED` | **已实测（三轮）** | 07:57:01/08/10/49Z，flow `01a23ae8-…`（`studio-50e4e53`）；08:00:19/27/28/47Z，flow `01a23aeb-…`（`studio-831d25a`）；08:03:00/10/11/27Z，flow `01a23aed-c175-7d1a-abf3-4e175ec945c2`（`studio-69010d7`）。每轮都有诊断行、三张截图与 `board/` 全套 |
| 板 → PC 真实联验（真 flow、真 sink 失败） | **已实测** | 同上；三轮都是「PC 先连、板上再启动流」，中继各轮均记 `共转发 58 条记录` 后按 stdin EOF 收束 |
| `pid`/`cpu`/`memory`/`restarts` 的未知值与显式 `0` 的口径 | **已实测** | `69010d7`：板 → PC 实时行写 `pid unknown` / `restarts unknown`；同一轮的离线回归把原件的 `"pid": "0"`、`"restarts": "0"` 原样保留。宿主 workspace `478 passed / 0 failed / 2 ignored`，Nexus worker `15 tests OK` |
| 多插件共享订阅与业务页内嵌状态条 | **待做** | 契约与落点见 [多插件的节点状态](PLUGIN_LIVE_STATUS.md) |

## 测试

```sh
cargo test -p dorobot-plugin-node-status         # 解析与派生文字（不需要窗口）
cargo test -p dorobot-flex --no-default-features --test plugins \
  -- node_status                                  # 面板：导入、换源、损坏目录、两种主题
cargo test --workspace --no-default-features
```

`plugins/node_status/tests/record.rs` 覆盖：成功/故障样本、不谎报通过、三类目录错误、
部分导出、坏 JSON 与异 schema、日志行数上限、超大文件截断、缺字段节点。

`dorobot-flex/tests/plugins.rs::node_status_panel_imports_an_export_and_shows_the_failed_node_and_its_logs`
在浅色与深色两种 `light` 值下各渲染一次，断言无脚本错误、`f071_sink` 的 `Failed` 与
`correlation_id` 文本可见、换到成功样本后不残留 `Failed`、损坏目录会清空内容并给出原因。

`plugins/node_status/src/live.rs` 的单元测试（22 条）覆盖：四种真实板端样本的解析、
`mismatch_line` 跳过 traceback 源码模板取实值行、junk 不刷新存活、junk 不推进
`CONNECTING`、其它 flow 的事件被隔离、静默 15 秒降级 `STALLED`、断开保留内容、
日志行数上限保留尾部、真实 TCP 回环的分片/粘包/无换行 EOF、以及地址解析拒绝
含糊的 IPv6 写法。

中继 `tools/f072-live-status/live_status.py` 可在 PC 上用标准库回环自测
（不算板端验收）：

```sh
printf '%s\n' "$(cat plugins/node_status/tests/fixtures/live/sink-stdout.jsonl)" | \
  python3 tools/f072-live-status/live_status.py --bind 127.0.0.1 --port 7401
# 另开一个终端连上去看 hello 与转发结果；stdin 结束时应先收到 notice 再收到 EOF
```

## 手动验证（实时订阅）

故障流只活十几秒，**先启动流再连板**几乎必然错过现场。所以顺序是固定的：
中继先就位并保持 stdin 开着 → PC 连上（此时只有 `host`，没有 `flow`）→ 再从板端
启动流。用文件「闸门」做这件事，而不是用 FIFO：FIFO 方案会让终端 A 永远关不掉
写端（`<&3` 复制的是读写端，连子进程被杀都还留着一个写端），中继就永远等不到
EOF。闸门方案没有额外写端，流结束即 EOF。

一次完整的验收分两端，**板端步骤只由外环在板上执行**。

本手册用的就是归档里那一份真实 YAML（`#228` 第三轮）：
`pilot-1/tests/F-07.2/evidence/2026-12-03-live/studio-69010d7/board/dataflow.yml`。
三个节点 `f071_source` → `f071_echo` → `f071_sink`，源按 2 秒定时输入并注入
mismatch，sink 因此以退出码 1 结束。

### 板端 · 终端 A：准备临时 cwd、改 YAML、起中继与闸门

```sh
# 目录名就是本次的 run id（YAML 里的 F071_RUN_ID 与两个输出路径都用它）
tmp=$(mktemp -d /tmp/f072-demo-XXXXXX)
cd "$tmp"
echo "$PWD"          # ← 把这一行打印的路径抄给终端 B

# 取归档里的真实 YAML，把上一轮的 run id 整体换成本轮的目录名：
# F071_RUN_ID 与 F071_SOURCE_STATE / F071_SINK_OUT 会一起改到 $tmp 下。
cp /path/to/pilot-1/tests/F-07.2/evidence/2026-12-03-live/studio-69010d7/board/dataflow.yml ./dataflow.yml
sed -i "s#f072-demo-l03rhb3B#$(basename "$tmp")#g" dataflow.yml
grep -n "F071_RUN_ID\|F071_SOURCE_STATE\|F071_SINK_OUT" dataflow.yml   # 逐个核对指向 $tmp
```

`F071_SOURCE_STATE` / `F071_SINK_OUT` **必须**指到 `$tmp`：否则节点会去写上一轮
留下的路径，归档时读到的就不是这一次的现场。

然后前台执行下面这一条（不要放后台，也不要另开一个写者）：

```sh
relay=/path/to/dorobot-studio/tools/f072-live-status/live_status.py
( while [ ! -f trigger ]; do sleep 0.2; done
  date -Is > started
  dora run --stop-after 16s --log-format json dataflow.yml 2> board.stderr
  echo $? > run.exit
  date -Is > ended
) | tee board.stdout \
  | python3 "$relay" --bind 192.168.1.100 --port 7401 --label tdpi 2> relay.stderr
```

三件事同时发生：

1. 中继**立刻**监听并打印 `监听 192.168.1.100:7401`，所以 PC 可以马上连；
2. 第一段在 `trigger` 出现之前只睡觉，**不启动任何 Dora 进程**；
3. `--stop-after 16s` 给流一个硬上限——时间到就退出，不必有人去关 fd。

### PC 端：先连上（此时还没有事件）

1. `cargo run --locked -p dorobot-flex --no-default-features`，侧栏 **Node status**。
2. 地址填 `tdpi:7401` 点 **Connect**。预期徽标 `LIVE · board relay`，来源行只有
   `Board relay · tdpi:7401 · host tdpi`——**没有** `flow`；明细行写
   `connected, waiting for the first event`。这就是“连着但还没有事件”。
3. 确认链路已建立：面板显示 `LIVE`，或 PC 上 `ss -tnp | grep 7401` 能看到一条到
   `192.168.1.100:7401` 的 ESTAB。

### 板端 · 终端 B：现在才放行

```sh
cd /tmp/f072-demo-XXXXXX     # 终端 A echo 出来的路径
date -Is > trigger
```

`trigger` 一出现，终端 A 的循环退出，`dora run` 在同一次 0.2 秒内启动。归档里
`trigger`（16:03:09.599）与 `started`（16:03:09.722）相差 0.12 秒，就是这个间隔。

### PC 端：事件到达

4. 通常 1 秒内来源行补上 `flow <id>`，明细行出现 `events … → …`。
5. `f071_sink` 失败后：日志区自动跳到该节点，失败卡片写 `▲ f071_sink failed`，并显示
   `RuntimeError: sink verification failed for seq=0: mismatch on ['correlation_id']`；
   明细行出现 `mismatch · …`。
6. `pid` / `cpu` / `memory` / `restarts` 在实时链路上没有来源，一律写 `unknown`；
   **不要**把它们读成 0。

### 收尾：EOF 与断开

7. 16 秒后 `dora run` 自己退出（chained 管道的上游结束）→ `tee` 写端关闭 → 中继
   读到 stdin EOF，先发 `板上源已结束（stdin EOF），本次共 N 条记录`，0.3 秒后
   关闭连接与监听。PC 侧转为 `DISCONNECTED · not live`，**不会**因为中继还没退
   而继续显示 `LIVE`。
8. 想中途结束就点 **Disconnect**：徽标 `DISCONNECTED · not live`，内容保留、
   不再更新；之后即使流还在跑也不再进面板。
9. 需要交还离线视图：点 **Load folder** 选 `pilot-1/tests/F-07.2/inputs/mismatch`。
   预期实时内容清空，回到 `OFFLINE · imported file` 与离线记录的失败卡片。

### 负向检查（同样重要）

- 地址填一个没有中继的端口：`Live connect failed`，徽标不出现 `LIVE`。
- 地址留空点 Connect：提示先填地址，不发连接。
- **只连、不放行**：一直停在 `LIVE` + `waiting for the first event`，不得凭空出现
  节点；超过 15 秒无输入则降级 `STALLED · not live`。
- 断电/拔网线：PC 侧读错误后转 `DISCONNECTED`，已收到的失败仍然可见。
