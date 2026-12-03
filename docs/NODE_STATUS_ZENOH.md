# Node status over Zenoh (F-07.2 / D-090)

接口说明给独立宿主与板端联调用。**状态：等板验。** 本文描述的是本仓库将要交付
的接口；除特别注明外，板端运行结果尚未产生，PC 侧行为以持锁外环用真实故障流
复验为准。旧的自定义 TCP 中继（`tools/f072-live-status/live_status.py`、
`dorobot-live-status/1`）只作历史，不是并行产品入口。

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
| 开始 | 进程启动 | 打开 Zenoh peer session，监听 `--listen`（`tcp/<addr>:<port>` 是 Zenoh 自己的合法 endpoint），声明存活令牌与快照 queryable，随后开始转发 stdin |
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

发布者被信号停下时会写一条 `publisher stopped by signal` 的 notice：PC 侧据此
区分「板上运行结束」与「发布者被人停掉」，后者不算故障。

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

## 5. 判定边界（与 PC 侧同一套规则）

- **失败**只来自 dora 自己写的 `exited with code N`（`target=daemon`、`ERROR`）。
  普通日志里出现 "error"、节点最近没日志、运行「看起来很静止」都不算失败。
- 每条事件按 `dataflow_id` 分桶。同一块板同时跑两条运行时，用户选哪条就看哪条；
  选中的运行消失时显示「未关联」，**不**拿另一条的数据顶上。
- 静默超过阈值显示「无数据」（不是「故障」）；存活令牌消失显示「已结束」并写出
  原因。重连后由快照恢复状态，不重放。

## 6. 已验证与尚未验证

板端联调（由持锁外环在 tdpi 上执行，本仓库侧只记录，不是内环自证）：发布器已
在真板上跑起来，PC 从新 Zenoh 会话查询到了 `state=streaming`、`f071_sink` 的真实
`exit_code=1`，以及实值 `correlation_id`。**双 flow 结束快照仍在进行中。**

尚未验证：

- 板端 `eclipse-zenoh` 的完整 put/queryable 回包细节（import/open/close 已在隔离
  wheel 上通过；`state=streaming` 与快照字段已由上述联调覆盖一部分）。
- 310B、Dora 1.1.0 上真实故障流的端到端时序：故障出现到 PC 显示的延迟、EOF 后
  快照在 `--linger` 窗口内的可用性、断线重连恢复。
- 双运行同时发布时的隔离性，以及跨页保持（这两项在旧传输上验过，换传输后需按
  新提交重验）。

本地可自证的部分（不依赖板、不依赖 Zenoh 运行时）：

```sh
python3 -m unittest discover -s tools/f072-live-status/tests -v
```

覆盖：真实板端夹具的失败判定（只有 daemon 的 `exited with code N` 算失败、健康
flow 不继承、按 flow 计数与时间戳原样）、`log` 信封字段、控制符剥离与 2048 字节
截断、启动声明的三个 key、EOF 后收干净、linger 窗口内的快照投影，以及「stdin
空闲 + 真 SIGTERM」的退出（用真实子进程与管道，能复现旧写法的挂死）。
