# Node status over Zenoh (F-07.2 / D-090)

接口说明给独立宿主与板端联调用。**状态：板端已验（`e9bcdaf`）。** 发布器与 PC
侧在 tdpi 上用真实故障流跑通：连接、故障到达、跨页保持、板上 EOF 自动转
`ENDED` 都已实测（见 §6）。旧的自定义 TCP 中继（`live_status.py`、
`dorobot-live-status/1`）只作历史，不是并行产品入口，产品代码里已没有任何读取
它的路径；脚本本身已从仓库撤下（`git log -- tools/f072-live-status/live_status.py`
仍可读到），放在那里只会让人以为还有第二条可跑的通道。

## 1. 语言与依赖

| 侧 | 语言 | 依赖 |
| --- | --- | --- |
| 板端发布器 | Python 3.9+（板端 3.11 / 3.12 现成） | `eclipse-zenoh==1.10.2`，官方 `cp39-abi3-manylinux_2_28_aarch64` wheel，SHA256 `d732e89381c1ad28ee587ad11da4ed2d8b12d985f32d0485658c81b125f4ef9b` |
| PC Studio | Rust | `zenoh = "=1.10.2"`（`default-features = false, features = ["transport_tcp"]`），与 `dviz-protocol`、nav-bridge 同版本 |

板端**不安装进任何 venv**：`--zenoh-path` 指向一个已解包的目录（其下有 `zenoh/`
包），脚本仅把它插到 `sys.path` 首位。`/tmp` 若为 `noexec`，`.py` 源文件仍可放
在 `/tmp`，扩展库从 `--zenoh-path` 指定的既有目录装载。不在正式环境写入任何文件。

## 2. 只读输入

只有 stdin，没有第二个输入口：

```sh
dora run --log-format json /path/to/flow.yml \
  | python3 zenoh_board.py --robot tdpi --listen tcp/0.0.0.0:7447 \
      --zenoh-path /root/dorobot2/outputs/pilot-1/f072-zenoh-runtime-dOczAC0e
```

每行一条 dora JSON 记录（字段 `level`、`message`、`node_id`、`dataflow_id`、
`target`、`timestamp`、`stream`）。非 JSON 行不进数据流，折成一条 `notices`。
发布器不启动、不停止、不管理任何进程，也没有配置/命令通道：故障流由操作人员
在板本地按既有方式起停。PC 侧不存在任何写入口。

## 3. 启停接口

| 动作 | 条件 | 效果 |
| --- | --- | --- |
| 开始 | 进程启动 | 打开 Zenoh peer session，监听 `--listen`（`tcp/<addr>:<port>` 是 Zenoh 自己的合法 endpoint），声明日志与状态两个 publisher、存活令牌与快照 queryable，发 `state=streaming`，随后开始转发 stdin |
| 停止接收 | stdin EOF | 快照 `state` → `ended`，继续服务 `--linger` 秒（默认 300），之后 `closed` 并退出 |
| 强制停止 | `SIGINT` / `SIGTERM` | 立即退出（`state` 先写 `ended`，再写 `closed`）；存活令牌随之消失 |
| 重连 | 重新拉起同一命令 | 新 session、新令牌；PC 侧据此区分「换了一次发布者」，不把两次的数据连成一条历史 |

停止在**上游空闲时也必须生效**。实现上 stdin 由专用线程读取、主线程只等队列
（`Queue.get(timeout=--tick)`，默认 0.2 s）：`for line in sys.stdin` 会阻塞在
`read` 上，而 Python 的信号处理器不会打断正在阻塞的系统调用，只 set 标志根本
进不去——上游一条日志都不发时，Ctrl-C 之后进程会一直挂着。专用线程 + 队列把
阻塞点换成可被打断的等待，`SIGTERM` 在 1 秒内退出（测试用真实管道 + 真信号
覆盖了这条路径）。信号处理器里只置标志，`undeclare`/`close` 都在主线程的
`finally` 里做，不会在处理器里阻塞。

发布者被信号停下时，`state` 的 `ended_by` 写 `publisher stopped by signal`：PC 侧
据此区分「板上运行结束」与「发布者被人停掉」，后者不算故障。

**为什么要有 `.../state`**：stdin EOF 之后发布器还会在 `--linger` 窗口里留着快照，
这段安静是**正常收尾**。只靠「多久没收到数据」判断的界面会把它说成停滞，而快照
queryable 是被动的——不查就不知道。所以发布器主动说三句：启动 `streaming`、
EOF `ended`（带原因）、退出前 `closed`。PC 收到 `ended` 立刻把徽标从 `LIVE` 转
`ENDED` 并保留已有数据，不需要切页、不需要重连。

## 4. 线上格式

前缀 `dviz/<robot>/f072`。信封与 `dviz-protocol` 完全一致（JSON 头 + 可选二进制
段），因此 PC 侧复用已有解码，不引入第二套协议：

- **`.../alive`** — liveliness 令牌。消失即「板上发布者走了」，PC 明确标成断连，
  不靠静默猜测。
- **`.../logs`** — 一条 dora 记录一条消息，`type: "log"`：

```json
{"type":"log","timestamp":null,
 "data":{"level":"ERROR","message":"exited with code 1 …","node_id":"f071_sink",
         "metadata":{"dataflow_id":"01a23afa-…","target":"daemon",
                     "timestamp":"2026-12-03T08:17:29.677432377Z","stream":"stderr"}}}
```

  `metadata` 是 PC 判定的依据：`dataflow_id` 做运行隔离，`target=daemon` +
  `message` 以 `exited with code` 开头才是节点退出的权威记录，`timestamp` 保留
  板端原文（不是 PC 收到的时间）。

- **`.../state`** — 发布，三态通知，与快照里的 `state` 同义同形：

```json
{"schema":"dorobot-live-status/2","state":"streaming"}
{"schema":"dorobot-live-status/2","state":"ended","ended_by":"upstream ended · stdin EOF"}
{"schema":"dorobot-live-status/2","state":"closed"}
```

  只有 `ended` 带 `ended_by`。订阅者据此在板上 EOF 时**立即**转成「已结束」，
  而不必等静默阈值去猜；晚连上的 PC 仍可从快照读到同一结论。

- **`.../snapshot`** — queryable，一次 query 回一份 JSON：

```json
{"schema":"dorobot-live-status/2","host":"tdpi",
 "source":"dora run --log-format json (board stdin)",
 "state":"streaming|ended|closed",
 "started_at":"2026-12-03T08:17:20Z","updated_at":"2026-12-03T08:17:30Z",
 "runs":[{"dataflow_id":"01a23afa-…","first_at":"…","last_at":"…","events":58,
          "nodes":[{"node_id":"f071_sink","events":12,"level":"ERROR",
                    "exit_code":1,"failed_at":"…","message":"exited with code 1 …"}]}],
 "notices":["DEBUG · spawning node"]}
```

PC 在建立订阅后**先 query 一次快照**再用实时流补齐：晚连上也能看到已经发生的
故障；快照里没有的历史日志不会被补发，界面也不会宣称「完整历史」。

queryable 用**自己声明的那个具体 key** 回包（不读 `query.key_expr`、不回通配
key）；PC 侧校验回复 key 必须等于它问的那个，同机另一台板的摘要不会流进来。

## 5. 判定边界（与 PC 侧同一套规则）

- **失败**只来自 dora 自己写的 `exited with code N`（`target=daemon`、`ERROR`）。
  普通日志里出现 "error"、节点最近没日志、运行「看起来很静止」都不算失败。
- 每条事件按 `dataflow_id` 分桶。同一块板同时跑两条运行时，用户选哪条就看哪条；
  选中的运行消失时显示「未关联」，**不**拿另一条的数据顶上。
- 静默超过阈值显示「无数据」（不是「故障」）；存活令牌消失显示「已结束」并写出
  原因。重连后由快照恢复状态，不重放。

## 6. 已验证与尚未验证

### 入口（D-091）

节点状态只有一个日常入口：**宿主底部状态条**。侧栏的「Node status」条目已撤掉
（`StudioPlugin::show_in_toolbox()` 覆写为 `false`，默认 `true`），其余七个插件仍在
侧栏。没有给 `PluginDescriptor` 加字段：那是公开契约，加必填字段会让既有第三方插件
的初始化代码编译不过。

| 场景 | 从哪里进 | 结果 |
| --- | --- | --- |
| 新启动、从未连板 | 底部条 →「展开」→「详情」 | 详情页照常打开，可直接「Load folder」导入离线记录 |
| 已连板但没选运行 | 同上 | 详情页打开，不带任何被点名的运行；导入离线记录不受影响 |
| 已选运行 | 同上 | 详情页以该运行的内存快照开场，不重新连接 |
| 断开之后 | 同上 | 详情页仍显示断开前那一屏（缓存详情），不换成「连不上」 |

底部条在业务页切换时保持不动；它自己也提供「连接／断开／详情」，所以不必回
侧栏，也不必先打开详情页。

板端联调由持锁外环在 tdpi 上执行，本仓库侧只记录证据，不是内环自证。

**已验（`2c081e2`，证据 `realtime/pilot-1/tests/F-07.2/evidence/2026-12-03-zenoh/studio-2c081e2/`）**：
新进程冷启动侧栏 7 项、未选运行由底部进详情并导入真实离线记录、16 个面板逐页可达、
重连后第二条流单独成条、停掉发布器后详情进的是对的那条健康流缓存快照。**同一次里
浅色主题复现失败**：切回浅色后底栏像素仍是 `(26,26,30)` 而顶栏已是
`(242,242,247)`。原因是换主题那一帧 `sync_appearance` 重装样式表，把 `light` 实例
打回 DSL 默认的 `instance(0.0)`；顶栏每帧都写所以自愈，底栏只在判到主题变化时写一
次，缓存已等于目标值便再也不写。`1fefba9` 改为读控件实际实例值
（`frame::read_light` / `frame::light_needs_apply`），并留一行
`strip theme: light=… applied_before=… toggled=… drifted=… -> rewrite` 供核对。

**已验（`e9bcdaf`，证据 `realtime/multi/evidence/e9bcdaf269b83916f3c3a650ea4422a6d0a72850/`）**：

| 项 | 结果 | 证据 |
| --- | --- | --- |
| 连接与首次数据 | 操作页未连接 → 连接 → 故障在无人操作时自己到达 | `01-operate-not-linked.png`、`03-fault-arrives-without-input.png` |
| 同一连接跨页 | 操作 / 数采 / SLAM 三页同一个 flow、同一份数据 | `05-collection-same-flow.png`、`06-slam-same-flow.png` |
| 失败判定 | `f071_sink` `exit_code=1`、实值 `correlation_id`（不是 traceback 模板行） | `final-state.json`、`04-operate-fault-selected.png` |
| 板上 EOF 自动转结束 | SLAM 页在板上 stdin EOF 后由 `LIVE` 转 `ENDED`，**无需切页、无需重连**，原因 `upstream ended · stdin EOF`，两条流各自的选择与数据保留 | `auto-ended.png`、`auto-state-read.png`、`retained-fault.png` |
| 断开后 socket | 板端 socket 归零，离线期间新 flow 可启动，重连（新源端口）由快照恢复 | `socket-before.txt`、`socket-after.txt`、`two-flows-live.png` |

**仍待验**：

- 310B、Dora 1.1.0 上从故障出现到 PC 显示的**延迟数字**（功能已通，时序未量化）。
- `--linger` 窗口内快照的可用边界（默认 300 s，实测窗口内可查）。
- 浅色主题下底部状态条与各页面的配色（代码路径已接，真板截图未单独留证）。

本地可自证的部分（不依赖板、不依赖 Zenoh 运行时）：

```sh
python3 -m unittest discover -s tools/f072-live-status/tests -v
```

覆盖：真实板端夹具的失败判定（只有 daemon 的 `exited with code N` 算失败、健康
flow 不继承、按 flow 计数与时间戳原样）、`log` 信封字段、控制符剥离与 2048 字节
截断、启动声明的四个 key、`.../state` 三态顺序与 `ended_by` 措辞、EOF 后收干净、
linger 窗口内的快照投影，以及「stdin 空闲 + 真 SIGTERM」「上游不结束 + 真 SIGINT」
两条信号路径（真实子进程与管道，能复现旧写法的挂死）。
