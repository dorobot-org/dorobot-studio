# 多插件的节点状态：范围、共享契约与接线位置

F-07.2（#228）的用户补充要求：**凡是需要看节点状态的插件都要能看**，不是只给
Data collection 一个入口、也不能只留独立的 Node status 页。本文给出逐插件的判定
表、共享订阅契约、以及本阶段已落地与待接线的部分。

> 状态说明：本阶段**只有 `dorobot.node_status` 自己接入了实时订阅**。其余面板的
> 接线是同一分支上的后续切片，本文只声明契约与落点，不声称它们已经可用。

## 1. 逐插件判定

面板清单来自 `dorobot-flex/src/plugins.rs::builtin_plugins()` 与各插件的
`descriptor()`，不是推测。

| 插件 id | 面板 | 需要节点状态 | 判断依据 | 接入位置 |
| --- | --- | --- | --- | --- |
| `dorobot.node_status` | `node_status` | **是（已接线）** | 本任务的独立入口与共享数据源 | `plugins/node_status/src/{live,lib}.rs` |
| `dorobot.control` | `hardware_live_mirror` | 是（待接线） | 直接驱动实机镜像，节点挂了必须当场可见 | `plugins/control/src/live_mirror.rs` |
| `dorobot.control` | `hardware_teleop`、`page_hardware` | 是（待接线） | 遥控/硬件页，遥测断流要先能看到是哪个节点死了 | `plugins/control/src/screen.rs` |
| `dorobot.control` | `nexus_setup` | 否 | 只是设备与场景配置，不跑节点 | — |
| `dorobot.collection` | `page_record` | 是（待接线） | 采集运行中节点失败＝这批数据作废，用户明确点名 | `plugins/collection/src/screen.rs` |
| `dorobot.diagnostics` | `page_diagnostics` | 是（待接线，作为详情落点） | 本身就是排障页，是「查看详情」的自然目标 | `plugins/diagnostics/src/panel.rs` |
| `dorobot.dviz` | `dviz_view`、`dviz_nav` | 是（待接线） | 直接消费节点输出，断流/失败要在画面上标出来 | `plugins/dviz/src/nav_panel.rs`、`plugins/dviz/src/graph.rs` |
| `dorobot.slam_nav_console` | `slam_nav_console` | 是（待接线） | 建图/导航有独立流与设备，节点失败需可见 | `plugins/slam_nav_console/src/mapping_panel.rs` |
| `dorobot.aisle` | `aisle_run` | 是（待接线） | 有真实运行，必须接 | `plugins/aisle/src/lib.rs` |
| `dorobot.aisle` | `aisle_task`、`aisle_scene`、`aisle_evidence` | 部分（仅提示 + 跳转） | 配置与证据页，没有自己的运行；只在所属运行失败时给提示与入口 | 同上 |
| `dorobot.policy` | `nexus_rollout` | 部分（待接线） | 跑推理流，需接 | `plugins/policy/src/lib.rs` |
| `dorobot.policy` | `nexus_train` | 否（记录理由） | 训练任务不共用 dora 节点，没有可看的节点状态 | — |

合计 8 个插件、15 个面板；其中 1 个已接线，6 个待接线，2 个部分接（仅提示/跳转），
3 个判定为不需要（`nexus_setup`、`nexus_train` 与 AISLE 的 task/scene/evidence 归入
「部分」的提示路径）。

## 2. 共享订阅契约

多页查看同一设备/运行时必须复用一条订阅，不允许每页各连一次板。契约如下：

1. **以 `host:port` 为键**。同一地址在进程内只有一条 TCP 连接与一个读循环。
2. **引用计数**。面板 attach 时 +1、detach 时 −1；最后一处释放才真正断开。
   一处断开（例如面板被切走）不影响其他页；但若链路本身断了，所有观察者都同时
   看到断开——**不能出现某个页面还在标 LIVE**。
3. **只读单向**。板端中继不接受任何指令，PC 侧也不发；没有远程命令入口。
4. **归属优先于聚合**。每个观察者声明自己绑定的 flow：
   - 声明了 flow：只显示该 flow 的事件，其余计入「隔离」并可展开看数量；
   - 声明「未关联」：显式写「未关联运行」，不猜、不把别的运行当本页状态；
   - 若一条连接里出现第二个 flow，只计数，不混入当前视图。
5. **数据不复制**。观察者拿到的是同一份快照的只读视图；页面只负责画，不负责解析。
6. **一处真相源**。完整日志与历史仍归 Node status 页与 Run diagnostics；业务页只
   给一行摘要 + 「详情」入口，不新建第二个真相源。

## 3. 可嵌入的状态条（待实现）

业务页需要的不是整块面板，而是一行：

```
● f071_sink Failed · 1 failure · LIVE   [详情]
```

- 左侧状态点与文字跟宿主主题的明暗成对，中英双语；
- 只有真在收数据时写 `LIVE`；停滞写 `STALLED`，断开写 `DISCONNECTED`，且都带
  `not live` 字样；
- 「详情」跳到 `page_diagnostics` 或 `node_status` 并带上 flow；
- 归属不明时写「未关联运行」。

本阶段尚未实现该组件；先落地契约，避免各页各自发明一套写法。

## 4. 本阶段已落地 / 待做

| 项 | 状态 |
| --- | --- |
| 实时数据层（解析、flow 隔离、存活判定、mismatch 取行） | 已落地，`plugins/node_status/src/live.rs` |
| 独立面板实时视图（状态在面板字段，`sync` 读、同路径渲染、按需申请宿主帧） | 已落地，`plugins/node_status/src/lib.rs` |
| 板端只读中继（stdin → TCP 单向） | 已落地，`tools/f072-live-status/live_status.py` |
| 共享订阅注册表（引用计数、多观察者） | **待做** |
| 可嵌入状态条 `NodeStatusStrip` | **待做** |
| 上表 6 个「待接线」面板 | **待做**，逐个按实际 flow 归属接 |
| 多插件验收矩阵（入口可用 / 切页不丢故障 / 不同运行不串 / 断线不标实时 / 中英与主题） | **待做** |

## 5. 已知的上游阻塞

- D-03.5（#67）的正式节点上报契约尚未落地。当前实时链路是本任务的临时只读协议
  `dorobot-live-status/1`，**不是** #67 接口，也不替代它；本任务不改动、不标记 #67。
- 实时链路上没有 `pid`/`cpu`/`memory`/`restarts` 的来源，界面显示 `—`，不编造。
- 完整日志/历史的最终宿主位置用户尚未定案，暂时保留已经手测可达的入口
  （Node status 页与 Run diagnostics），不新建第二处。
