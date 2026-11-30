# dora-cli（Component debug）

只读的组件调试面板。它把本机 `dora` CLI 当作子进程调用，观察 **coordinator 上正在
运行**的 dataflow：topic 列表、`topic echo` / `topic hz`、node 列表、`node info`、
param 列表与 `param get`。

- 插件 id：`dorobot.dora-cli`
- 面板 id：`page_dora_cli`
- 标题：`Component debug`
- 依赖：本机 `dora-cli`（不链接 `dora-node-api`）

## 前置条件

1. **能解析到 CLI。** 优先 `DOROBOT_DORA_BIN`，否则 `PATH` 上的 `dora`。

   ```sh
   export DOROBOT_DORA_BIN=/Users/you/.bin/dora
   /Users/you/.bin/dora --version
   ```

   面板顶部会显示实际解析到的路径和 `--version` 输出，因为不同 Dora fork 的
   CLI 参数可能不同，面板不硬编码版本。

2. **dataflow 必须跑在 coordinator 上。** 在终端里：

   ```sh
   dora up
   dora start path/to/dataflow.yaml
   dora list
   ```

   `dora run` 会启动隔离的 coordinator，外部 CLI 查询不到它；本面板也查不到。
   这是使用本面板最常见的空态原因。

3. **topic echo / hz 需要 dataflow 开启 debug inspection。** 二选一：

   - 在 dataflow YAML 中：

     ```yaml
     _unstable_debug:
       enable_debug_inspection: true
     ```

   - 或在启动时加 `dora start path/to/dataflow.yaml --debug`。

   本次 fixture 抓取用的是 `--debug` 形式。

## 使用步骤

1. 打开侧栏 **Component debug**。
2. 顶部核对三行信息：CLI 路径、`--version`、coordinator 状态（`dora list` 的结果）。
   若显示 `not reachable`，按上文启动 `dora up` 与 `dora start`，点
   **Refresh coordinator**。
3. **Topics**：点 **Refresh** 读取 `dora topic list`。`topic list` 的列是
   `Node / Name / Subscribers`，面板把前两列拼成 `node_id/output_id`；Subscribers
   列里的输入映射不会出现在列表里。每页 8 条，超过 8 条时用 **Prev/Next** 翻页，
   状态行显示 `N / M` 与当前区间。只有**第一行表头**会被跳过；名为 `status`、
   `error` 等表头词的节点/输出仍会出现在列表里。
   点击一条 topic，再点 **Echo** 或 **Hz (60 s)**。输出出现在中间卡片。
   - 同一时刻只保留一个流；启动新流会先停掉旧流。
   - **录制中拒绝启动** Echo/Hz：额外订阅会给录制 dataflow 增加 coordinator/Zenoh
     负载；先停止录制再调试。
   - **Echo** 为防遗留进程，带 `--duration 3600`（1 小时后自动结束）；**Stop**
     会先发 SIGTERM，150 ms 后仍未退出再 SIGKILL。
   - 切换页面、关闭面板、关闭主窗口或正常退出 Studio 都会清理流进程组。
4. **Nodes**：点 **Refresh** 读取 `dora node list`；点击一个 node，会执行
   `dora node info <NODE>` 并自动刷新该 node 的 `dora param list <NODE>`。
   列表同样分页；选中项按 **id 字符串**保存，刷新后不会因为下标变化而指向另一个
   node。
5. **Params**：`param list` 的 `Parameters for node ...:` 标题不会被当成参数；
   只有 `key = value` 行的 key 会出现在列表里。点击一个 param 执行
   `dora param get <NODE> <KEY>`，结果显示在下方。
6. 底部命令行日志会记录最近命令、退出码与耗时；流结束时也会记录退出码与持续时间。
   所有一次性命令在后台线程串行执行，面板 `sync` 只轮询结果，不会冻结 UI。

## 实际命令（已用 `dora-cli 1.1.0 --help` 与真实 coordinator 输出核对）

| 面板动作 | 实际 argv |
|---|---|
| 连接 CLI | `dora --version` |
| coordinator 状态 | `dora list` |
| 刷新 Topics | `dora topic list` |
| 刷新 Nodes | `dora node list` |
| 查看 node | `dora node info <NODE>` |
| 刷新 params | `dora param list <NODE>` |
| 查看 param | `dora param get <NODE> <KEY>` |
| Echo | `dora topic echo <NODE>/<OUTPUT> --duration 3600` |
| Hz | `dora topic hz <NODE>/<OUTPUT> --window 10 --duration 60` |

注意：

- `param list` / `param get` 的 node 是**位置参数**，不是 `--node <node>`。
- `topic hz` 在 stdout 不是终端时不启动 TUI，**必须**带 `--duration`；本面板固定
  60 秒，期间可用 **Stop** 提前取消。
- 所有命令都用 argv 数组传给 `Command`，不经过 shell，因此含空格/特殊字符的名字
  不会被拆分。
- 面板未暴露 `-d/--dataflow <UUID_OR_NAME>`；coordinator 上同时跑多个 dataflow 时，
  现有命令可能无法区分，属于已知限制。
- Linux 上流子进程设置了 `PR_SET_PDEATHSIG`（父进程死亡时收到 SIGTERM）；macOS
  没有等价机制，Studio 被 SIGKILL/崩溃时 `echo` 最多还会运行到 `--duration` 的
  1 小时上限。

## 查看结果与空态

- 输出区环形缓冲同时限制 **5000 行 / 16 MiB**；界面显示最新 400 行，显示单行 600
  字符，读取时单行最多保留 8 KiB（超出部分丢弃并标记 `[line truncated]`），避免
  相机/点云 payload 把 Studio 内存吃满。
- topic/node/param 列表按各自的真实格式解析：topic 是 `Node + "/" + Name`（支持
  tabwriter 空格对齐与 JSON Lines），node 取第一列，param 只认 `key = value` 的
  key；解析不到时会直接显示原始输出，避免“看起来为空”。
- 未启动 coordinator、`dora run` 隔离模式、CLI 不可执行、命令超时（一次性命令
  5 秒）都会在面板中显示原因，而不是静默失败。一次性命令在后台串行执行，等待
  期间界面仍可操作；同一命令在队列中只保留一份。

## 只读边界

本面板只实现读取命令。**没有** `param set`、`topic pub`、`node restart`，也不启动/
停止 dataflow，不接 `dora-node-api`，不写任何 dataflow 文件。

## 故障排查

| 现象 | 处理 |
|---|---|
| `CLI: not found` | 设置 `DOROBOT_DORA_BIN` 指向可执行文件，或把 `dora-cli` 加入 `PATH` |
| `cannot connect to coordinator` | 先 `dora up`，再用 `dora start` 启动 dataflow |
| 有 dataflow 但 topic 列表为空 | 确认 dataflow 开了 `_unstable_debug.enable_debug_inspection` |
| Hz 没有持续输出 | 非 TTY 模式只在 60 秒后打印最终统计；这是 CLI 行为 |
| 列表解析为空但命令 exit 0 | 查看卡片里保留的原始输出；表格格式可能随 CLI 版本变化 |
