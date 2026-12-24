# 节点状态与日志插件

节点状态的实现：看一次运行里哪些节点在跑、哪个节点失败、以及那次运行的日志。

**入口**（D-091）：它**不在**侧栏。日常入口是宿主底部状态条（D-089）——任何业务
页都在，未连板时也显示；展开后点「详情」打开本插件的面板。侧栏因此从 8 项变 7 项。
插件照旧注册、面板照旧可以创建（`StudioPlugin::show_in_toolbox()` 只关侧栏按钮），
所以缓存详情与离线历史导入都还在。`PluginDescriptor` 没有为此加字段：那是公开结构
体，加必填字段会让既有第三方插件编译失败。

面板有两条**互不冒充**的数据来源：

| 来源 | 数据从哪来 | 界面标识 |
| --- | --- | --- |
| 离线导入 | 用户选定的 `dorobot status --export` 目录 | `OFFLINE · imported file` |
| 实时订阅 | Zenoh 订阅板端 `dviz/<robot>/f072/{logs,alive,state,snapshot}` | `LIVE · board link`，停滞/断开/已结束各有明确文字 |

两种来源共用同一套渲染（失败卡片、节点表、日志筛选），但徽标与来源行始终写明
这一屏的读数属于哪一次运行。协议细节见
[`docs/NODE_STATUS_ZENOH.md`](../../docs/NODE_STATUS_ZENOH.md)；旧的自定义 TCP
中继（`dorobot-live-status/1`）已归历史，产品代码里没有任何读取它的路径。

```text
record.rs   读取并解释离线导出的 meta/summary/nodes/logs/commands/artifacts/version
report.rs   派生界面文字（来源、采集状态、失败节点摘要、节点表、日志、实时徽标）
lib.rs      NodeStatusPlugin + NodeStatusPage DSL + NodeStatusPanel
tests/      record.rs（离线解析）与 fixtures/live/（板上真实样本逐字节拷贝）

传输与数据层不在这里，在 core：
crates/dorobot-studio-core/src/live_status/
  zen.rs                 板端 `#67` key 的订阅、快照 query、dviz 信封 → dora 记录
  diagnostics_history.rs F-07.2 四层实时诊断指标订阅与按设备/时间窗 Zenoh 历史查询客户端（当前仅库/API 层，尚未接入前端 UI 面板）
  run.rs                 一次运行的判定（按 dataflow_id 隔离、失败只认 daemon 退出记录）
  hub.rs                 按地址共享的连接注册表（宿主底部状态条与本面板共用一条连接）
  strip.rs               宿主底部状态条的模型
```

## 实时视图为什么曾经“读到却不动”

宿主的播放定时器只对 `hardware_live_mirror`、`nexus_*`、`page_record` 调
`sync_plugins`，本面板不在其中；而 widget 自己的事件回调处在父 `View` 的遍历中间，
那时用根 `WidgetRef` 写子控件会静默失败（不报错，只是不写）。实测表现：连接已建立、
数据已收到，界面一直停在 `OFFLINE`。

现在连接由 `live_status::hub` 按地址共享持有，`NodeStatusPanel` 只是观察者：宿主
定时器调 `sync` → 取回已到达的消息 → 用与离线导入相同的根标签路径写字。
`wants_frame()` 只在新内容到达时申请这一帧。

另外，宿主的 `localize` 每帧会遍历控件并写回上一轮缓存的文字；实时面板的标签写的是
观测数据，已在 `localize()` 里列为受保护路径，由面板自己负责。

## 本地验证

```sh
cargo test -p dorobot-plugin-node-status            # 离线解析
cargo test -p dorobot-studio-core --lib live_status # 传输层与判定边界
cargo test -p dorobot-flex --no-default-features --test plugins -- node_status
cargo build --locked -p dorobot-flex --no-default-features
```

复验离线导入：

1. `cargo run --locked -p dorobot-flex --no-default-features`
2. 底部状态条 → **Expand** → **Details**（侧栏已经没有这一项了；这条路径在从未
   连板、未选运行的新进程上同样成立）→ 输入框填测试记录仓 `pilot-1`（单独检出）里
   `tests/F-07.2/inputs/mismatch` 的绝对路径（内含 `meta.json` 的那一层叶目录）→ **Load folder**
3. 预期：来源行 `Offline export · …`，采集状态 `Capture ok · run outcome not_evaluated`，
   失败卡片 `▲ f071_sink failed` 与 `mismatch on ['correlation_id']`，日志标题 `Logs · f071_sink`。

复验实时订阅（需要一台跑着发布器的板；板端步骤由外环在板上执行，PC 侧不启动
任何进程）。顺序是「发布器就位 → PC 连上 → 再启动流」：故障流只活十几秒，先起流
再连必然错过现场。

1. 板端：`dora run --log-format json dataflow.yml | python3 zenoh_board.py --robot tdpi --listen tcp/0.0.0.0:7447`
   （或按 `docs/NODE_STATUS_ZENOH.md` 的完整写法，含 `--zenoh-path`）。
2. PC 面板地址填 `tdpi@192.168.1.100`（设备名可省、端口默认 7447）→ **Connect**。
   预期徽标 `LIVE · board link`，来源行 `Board link · tdpi@192.168.1.100:7447 · host tdpi`；
   还没有数据时状态行写 `connected, waiting for the first event`。
3. 板上触发故障流后，失败卡片就地出现（不抢焦点），日志区可筛到 `f071_sink`，
   内容含 `RuntimeError: sink verification failed for seq=0: mismatch on ['correlation_id']`。
4. 板上 `dora run` 结束（stdin EOF）后，**无需切页、无需重连**：徽标自动从 `LIVE`
   转成 `ENDED`，原因写 `upstream ended · stdin EOF`，已有的选择与数据保留。
5. **Disconnect** → `DISCONNECTED · not live`，内容保留、不再更新。

本机回环自测（PC，无需板；不算板端验收）：`crates/dorobot-studio-core/tests/live_status_zenoh.rs`
用真实 Zenoh peer 冒充一块板，覆盖「一个端点两块板只读点名的那块」「多板时不猜、
把候选交出来」「单板自动认领并命名」三种情形。

按卡 #216 的约束，PC 侧不启动 Dora、不连机器人、不写板子：离线导入的输入是已经
板验过的导出目录；实时订阅是用户在面板里显式输入地址后由 PC 主动发起、只读的
订阅，板端不接受任何指令。

## F-07.2 四层实时诊断指标与历史窗口查询（ARP / Zenoh）

> **当前范围边界**：`dorobot_studio_core::live_status::diagnostics_history` 目前为
> **核心库 / API 层能力**（已配单测与 Zenoh 集成测试），**尚未接入 Studio 前端面板 UI**。

在 `#67` 统一实时状态通道（`dviz/<robot_id>/f072/{alive,logs,state,snapshot}`）之外，
`dorobot_studio_core::live_status::diagnostics_history` 提供与板端共享 ARP Zenoh
Router 对接的四层实时运行指标与按设备/时间窗历史查询客户端：

- **四层实时指标订阅**：`subscribe_four_layer_metrics(session, robot_id)` 订阅具体
  key `robot/<robot_id>/diagnostics/metrics`，强类型解码 [`FourLayerMetrics`]：
  1. `layers.hardware`：板型、CPU 1 分钟负载、内存用量与昇腾 NPU（`npu-smi info` 温度、AICore%、显存）；
  2. `layers.middleware`：Dora 版本、活动数据流名/UUID 与存活节点数；
  3. `layers.driver`：`arp_sdk` 版本、机器人控制状态（`HOLDING` / `ESTOPPED` 等）与执行计数；
  4. `layers.task`：`#67` 实时通道前缀与 `streaming` / `ended` 状态。
- **按设备与时间窗历史查询**：`query_diagnostics_history(session, target_robot, filter_device_id, start_ts, end_ts, timeout)`
  通过 Zenoh 1.x 标准 `;` 参数语法 `session.get("robot/<target_robot>/diagnostics/history?device_id=...;start_ts=...;end_ts=...")`
  请求板端环形历史缓冲区，返回 [`DiagnosticsHistoryReply`]（严格保证 `count == items.len()`，并以 `total_matched`、`truncated`
  标明是否触发条数或环形缓冲截断），异设备或时间窗外样本严格过滤为 `0` 条。
- **单一板端发布器（控制总线 100% 纯只读）**：[`tools/f072-live-status/zenoh_board.py`](../../tools/f072-live-status/zenoh_board.py)
  （探针与历史扩展抽离在 [`diagnostics_probes.py`](../../tools/f072-live-status/diagnostics_probes.py)）。
  默认保持既有纯只读 stdin 管道模式；传入 `--diagnostics` 后可通过 `--connect` 接入板端共享 ARP Zenoh Router
  （或 `--listen` 独立监听），在同一会话上同时提供 `dviz/<robot>/f072/*`（仅转发 `--stdin-logs` 或 `--poll-dora-logs`
  增量游标抓取的真实节点日志，不伪造心跳日志，支持 Dora 数据流重启自动切换新 UUID）、
  `robot/<robot>/diagnostics/metrics` 与 `robot/<robot>/diagnostics/history`。
  **对机器人控制总线 100% 纯只读**（永不订阅或写入 `robot/<robot>/cmd/request` 与 `cmd/response`，与 `robot_gate` 零回包竞争）；
  默认不声明任何演练端点，仅当自动化联调显式传入 `--enable-drill-rpc` **且强制携带非空 `--drill-token`**
  （或环境变量 `ARP_DIAGNOSTICS_DRILL_TOKEN`；缺失或为空则启动直接报错退出）时，才在诊断命名空间声明独立
  queryable `dviz/<robot>/f072/drill`（支持 `?action=disconnect|reconnect;token=...`，返回 JSON `{"ok": true, "live_active": ...}`）。

```sh
# 1. 板端单一发布器（原有 + F-07.2 诊断扩展）全量单测与本机真实 zenoh-python 回环测试（无需真板）
python3 -m unittest discover -s tools/f072-live-status/tests -v

# 2. PC 侧本地真实 Zenoh 回环集成测试（四层指标 + 设备/时间窗历史过滤 + #67 断连重连）
cargo test --locked -p dorobot-studio-core --no-default-features --test f072_diagnostics_history_zenoh

# 3a. 跨机真板（Ascend 310B1）纯 F-07.2 真实进程启停断连验证（板端以 zenoh_board.py --diagnostics 启动，无需 --enable-drill-rpc）
#     在等待窗口内在板端对 zenoh_board.py 发送 SIGTERM/SIGINT 停止并重新拉起，验证真实进程退出与重连恢复：
BOARD_E2E_ZENOH_ENDPOINT="tcp/192.168.1.100:17447" \
BOARD_E2E_ROBOT_ID="tdpi-g1-310b1" \
BOARD_E2E_REAL_DISCONNECT_WAIT_S="30" \
BOARD_E2E_REPORT_PATH="/tmp/f072_board_e2e_real_disconnect.json" \
cargo test --locked -p dorobot-studio-core --no-default-features \
  --test f072_diagnostics_history_zenoh -- --ignored --nocapture --test-threads=1

# 3b. 跨机真板纯 F-07.2 自动化断连演练（板端显式以 `python3 zenoh_board.py --robot tdpi-g1-310b1 --connect tcp/127.0.0.1:17447 --diagnostics --enable-drill-rpc --drill-token <token>` 启动；
#     若只需纯被动只读观测而不触发断连，改传 `BOARD_E2E_SKIP_DRILL=1` 即可，板端保持默认无 --enable-drill-rpc）：
BOARD_E2E_ZENOH_ENDPOINT="tcp/192.168.1.100:17447" \
BOARD_E2E_ROBOT_ID="tdpi-g1-310b1" \
BOARD_E2E_DRILL_TOKEN="<token>" \
BOARD_E2E_REPORT_PATH="/tmp/f072_board_e2e_report.json" \
cargo test --locked -p dorobot-studio-core --no-default-features \
  --test f072_diagnostics_history_zenoh -- --ignored --nocapture --test-threads=1

# 4. 板端 dorobot status --export 7 文件导出目录完整性校验入口
F071_BOARD_RECORD_DIR="/tmp/f071_dorobot_run_record" \
cargo test --locked -p dorobot-plugin-node-status \
  --test board_record_verify -- --ignored --nocapture
```

## 数据来源边界

- 实时链路上没有 `pid`/`cpu`/`memory`/`restarts` 的来源，界面写 `unknown`，不编造；
  离线导出里真写了值的（包括 `"pid": "0"`）原样显示，只有空字段才是 `unknown`。
- 节点失败只认 daemon 的 `target: "daemon"` + `level: "ERROR"` + `exited with code N`；
  普通日志行不证明节点在运行。
- 摘要行里的 mismatch 取**实值**那一行（`mismatch on ['correlation_id']`），不是
  traceback 里的源码模板；但失败卡片的日志尾巴与日志区是**原文**，源码行照旧保留，
  用户要能对着原始输出自己判断。
- 发布器本人的 key 前缀 `dviz/<robot>/f072` 与 #67（D-03.5）的正式上报不是同一套
  接口，也不声称替代它。#67 落地后应以正式接口为准。
