# 节点状态与日志（离线导入）

侧栏「Node status」面板用于查看**一次已完成的运行记录**：哪些节点在跑、哪个
节点失败、以及那次采集中记录的日志。数据全部来自用户选定的导出目录，不连接
coordinator，也不订阅实时流。

- 插件 ID：`dorobot.node_status`，面板 ID：`node_status`（工具箱直接打开，无旧页面映射）
- 实现：`plugins/node_status/`（`record.rs` 读取解析、`report.rs` 派生文字、`lib.rs` 面板）
- 上游缺口：D-03.5（#67）的节点/日志上报契约尚未落地，因此本面板**只做离线导入**。
  面板上任何一处读数都属于被导入的那次采集，界面上不会出现“实时”“当前”字样。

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

## 主题与配色

面板自带一对明暗常量，`draw_bg` 与 `draw_text` 读同一个 `light` 实例：

- 深色：页底 `#x141416`、卡片 `#x1E1E22`、主文 `#xF2F2F5`、副文 `#xB0B0B8`
- 浅色：页底 `#xF2F2F7`、卡片 `#xFFFFFF`、主文 `#x1C1C1E`、副文 `#x5B5B63`

`sync_theme()` 每次 sync 读 `frame::light_mode()`，值变化时用 `frame::apply_light`
把 `light` 下发给卡片（Bg）、文字（Text）和按钮（Both）。颜色永远成对来自同一组
常量，所以宿主切到浅色或深色，正文都可读。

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
