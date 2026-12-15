# 多插件的节点状态：范围、共享契约与接线位置

F-07.2（#228）的用户补充要求：**凡是需要看节点状态的插件都要能看**，不是只给
Data collection 一个入口、也不能只留独立的 Node status 页。本文给出逐插件的判定
表、共享订阅契约、实际代码落点，以及本阶段仍未覆盖的部分。

> 状态说明：本阶段的形态是**宿主底部的一个可折叠面板**（D-088/D-089），它对所有
> 页面可见，因此 16 个面板不必各自嵌入控件。下面「接入位置」一列写的是该页面
> 当前依靠什么看到节点状态，不写尚未发生的逐页嵌入。

## 1. 逐插件判定

面板清单来自 `dorobot-flex/src/plugins.rs::builtin_plugins()` 与各插件的
`descriptor()`，逐个读过，不是推测。合计 **8 个插件、16 个面板**。

| 插件 id | 面板 | 需要节点状态 | 判断依据 | 当前实际落点 |
| --- | --- | --- | --- | --- |
| `dorobot.control` | `page_hardware` | 是 | 配置实机时看不清哪块板在跑 | 宿主底部面板（全页可见） |
| `dorobot.control` | `hardware_teleop` | 是 | 遥操断流要先看到是哪个节点死了 | 同上；实测自动报出 `f071_sink` 退出 1 |
| `dorobot.control` | `nexus_setup` | 否 | 设备与场景配置，不跑节点 | — |
| `dorobot.control` | `hardware_live_mirror` | 是 | 镜像直接消费节点输出 | 宿主底部面板 |
| `dorobot.collection` | `page_record` | 是 | 采集运行中节点失败＝这批数据作废 | 同上；实测与遥操共用同一 flow |
| `dorobot.policy` | `nexus_train` | 否 | 训练任务不共用 dora 节点 | — |
| `dorobot.policy` | `nexus_rollout` | 部分 | 推理流要接，尚未逐页绑定 flow | 宿主底部面板（需用户选运行） |
| `dorobot.aisle` | `aisle_task` | 部分 | 配置页，只在所属运行失败时给提示 | 宿主底部面板 |
| `dorobot.aisle` | `aisle_scene` | 部分 | 同上 | 同上 |
| `dorobot.aisle` | `aisle_run` | 是 | 有真实运行 | 同上；实测 ENDED 自动转 |
| `dorobot.aisle` | `aisle_evidence` | 部分 | 证据页，本身不跑节点 | 同上 |
| `dorobot.dviz` | `dviz_view` | 是 | 画面直接消费节点输出 | 宿主底部面板 |
| `dorobot.dviz` | `dviz_nav` | 是 | 导航断流要标出来 | 同上 |
| `dorobot.slam_nav_console` | `slam_nav_console` | 是 | 建图/导航有独立流与设备 | 同上；实测与数采同一 flow |
| `dorobot.diagnostics` | `page_diagnostics` | 是 | 本身就是排障页 | 独立排障页；底部面板「详情」可跳此页 |
| `dorobot.node_status` | `node_status` | 是（详情落点） | 本任务的独立入口与共享数据源 | `plugins/node_status/src/lib.rs` |

按插件数：4 + 1 + 2 + 4 + 2 + 1 + 1 + 1 = 16。

## 2. 传输：Zenoh，不再是裸 TCP 行中继

D-090 把自定义的裸 TCP 行协议**整体换成** Dviz 侧已有的 Zenoh pub/sub 加快照，
不保留双通道，也不自动 fallback。

| 项 | 值 |
| --- | --- |
| 键空间 | `dviz/<robot>/f072/{logs,alive,state,snapshot}` |
| 地址语法 | `[robot@]host[:port]`，端口默认 **7447** |
| PC 侧动作 | 订阅 `logs`/`alive`/`state`，并向 `snapshot` 发一次 query |
| PC 侧发布 | **无**。没有命令通道、没有凭据 |
| 断线恢复 | 重连后先用快照把已有运行铺回来，再收实时消息 |

旧的中继脚本 `live_status.py` 与协议名 `dorobot-live-status/1` 已从产品链路撤下，
脚本本身也已从仓库撤下（在 git 历史里），只保留解析代码用于读历史夹具（见
`docs/NODE_STATUS_LOGS.md` 顶部声明）。产品里没有任何读取裸 TCP 的路径，仓库里
也没有第二个「跑起来就像能用」的入口。

## 3. 共享订阅契约

多页查看同一设备/运行时必须复用一条订阅，不允许每页各连一次板。

1. **以规范化地址为键**。`[robot@]host:port` 规范化后在进程内只有一条会话与一条
   订阅；`tdpi@board` 与 `tdpi@board:7447` 是同一条，`f071@board` 与 `tdpi@board`
   是两条。
2. **两种持有方式，权限不同**。详情面板 `Subscription`（计一份观察者，能真正关掉
   连接）；底部状态条 `Watcher`（只拿 `Weak`，读得到事实但**不能**延长会话寿命）。
   这样详情面板点「断开」时连接真的会断，而不是被状态条悄悄钉住。
3. **只读单向**。PC 不发布、不带凭据，唯一的请求是查一次快照，它不改变板上状态。
4. **归属优先于聚合**。同一批消息里可能同时有好几条 `dataflow_id`：每条单独一个
   `LiveRun`，界面只渲染用户**明确选中**的那条。没选就是「选择运行」，选中的那条
   离开链路就显示「该运行已离开链路」，绝不拿另一条顶上。
5. **数据不复制**。观察者拿到的是同一份快照的只读视图；页面只负责画，不负责解析。
6. **一处真相源**。完整日志与历史仍归 Node status 页与 Run diagnostics；底部面板
   给一行摘要 + 「详情」入口，不新建第二个真相源。

## 4. 底部状态条与「详情」

底部面板是宿主级控件（`dorobot-flex` 的 `node_strip` DSL），不在任何页面里，所以
切页面时连接与运行选择原地不动。

- 收起时：徽标（`LIVE`/`STALLED`/`ENDED`/`Connecting`/`Not connected`/`Choose board`）、
  设备行（`Board tdpi · 192.168.1.100:7447`）、运行短名、失败摘要与一行原文。
- 展开时：运行选择器（最多 4 格）、节点表、日志、地址输入、Connect/Disconnect、
  「详情」。
- 只读三种状态：`LIVE` 仅当链路正在收数据；停滞写 `No data for {n}s · quiet is not
  the same as broken`；断开写清是谁断的（板端宣告结束 / 发布器离开 / 这里断开）。
- 「详情」跳转时**连同选中那条运行的内存快照一起交出**（`DetailsRequest`）。发布者
  已经退出、地址上不再有会话时，详情页直接把这份快照摆上屏并写明不是实时，而不是
  照着地址去重连、换来一句「连不上」。
- 文字随宿主语言切换，明暗主题成对（`strip_lang` 与 `frame::apply_light` 清单）。
  主题变化本身也要算进「这一条要重画」：`apply_light` 只改绘制参数不改文字，只比
  文字模型就会漏掉换主题那一帧，浅色主题下底部条会停在深色底上。
- **侧栏不再有 Node status 一格**（D-091）。底部条是唯一日常入口，未连板、未选
  运行、断开之后都能从这里进详情，进去就能 `Load folder` 导入历史。侧栏少一项，
  插件不少一个：`StudioPlugin::show_in_toolbox()` 默认 `true`，只有节点状态覆写为
  `false`，`PluginDescriptor` 零改动（它是公开契约，加字段会让第三方插件编译失败）。
- 节点行一半是观测数据、一半是界面措辞：`● f071_sink · 失败 · 退出码 1` 里的节点名
  与退出码原样，`失败/退出码/未知/条事件` 随语言走。整行过词典，参数按不透明处理。

## 5. 代码落点

| 层 | 文件 |
| --- | --- |
| 数据层：解析、flow 隔离、节点健康、mismatch 取行 | `crates/dorobot-studio-core/src/live_status/run.rs`、`model.rs` |
| 传输：Zenoh 订阅、快照 query、三态 `state` | `crates/dorobot-studio-core/src/live_status/zen.rs` |
| 连接与多观察者注册表 | `crates/dorobot-studio-core/src/live_status/hub.rs` |
| 状态条会话（连接所有权、运行选择、断线保留、跳转） | `crates/dorobot-studio-core/src/live_status/session.rs` |
| 状态条文字模型（无窗口可测） | `crates/dorobot-studio-core/src/live_status/strip.rs` |
| 独立详情面板 | `plugins/node_status/src/{lib,report,record}.rs` |
| 宿主底部面板接线 | `dorobot-flex/src/bin/dorobot-flex.rs`（`node_strip` DSL + `sync_strip`） |
| 回环自测（真 Zenoh peer 冒充板） | `crates/dorobot-studio-core/tests/live_status_zenoh.rs`、`dorobot-flex/tests/plugins.rs` |
| 板端发布器 | `tools/f072-live-status/zenoh_board.py` |

## 6. 本阶段已落地 / 仍未覆盖

| 项 | 状态 |
| --- | --- |
| Zenoh 订阅 + 快照恢复 + 三态 `state` | 已落地，真板复验通过 |
| 共享订阅注册表（单会话、多观察者、旁观者不延长寿命） | 已落地 |
| 宿主底部状态条（跨页保留连接与选择、明暗与中英） | 已落地 |
| 独立详情页 + 离线导入 | 已落地（离线路径与实时路径互不冒充） |
| 「详情」跨冷启动仍能看那一屏 | 已落地（`DetailsRequest` 携带内存快照） |
| 逐页绑定自己的 flow（页面声明「我这次跑的是哪条」） | **未做**：当前由用户在底部面板显式选择，页面不声明归属 |
| `nexus_rollout` 与其所属 inference 流的绑定 | **未做**，同上 |
| 多插件验收矩阵（入口可用 / 切页不丢故障 / 不同运行不串 / 断线不标实时 / 中英与主题） | 逐页 UI 复验进行中 |

## 7. 已知边界

- 实时链路没有 `pid`/`cpu`/`memory`/`restarts` 的来源，界面写 `unknown`，不编造。
- 只有 daemon 的 `target=daemon` + `ERROR` + `exited with code N` 才算失败；普通
  日志行**不**推导节点在运行。
- 完整日志/历史的最终宿主位置用户尚未定案，暂时保留已经手测可达的入口
  （Node status 页与 Run diagnostics），不新建第二处。
