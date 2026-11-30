# 节点状态与日志插件

Studio 侧栏「Node status」的实现。面板只读用户选定的运行导出目录，展示该次
采集的节点状态与日志，不连接 coordinator、不订阅实时流。功能说明、预期界面与
限制见 [`docs/NODE_STATUS_LOGS.md`](../../docs/NODE_STATUS_LOGS.md)。

```text
record.rs   读取并解释 meta/summary/nodes/logs/commands/artifacts/dora-version
report.rs   派生界面文字（来源、采集状态、失败节点摘要、节点表、日志、提示）
lib.rs      NodeStatusPlugin + NodeStatusPage DSL + NodeStatusPanel
```

## 本地验证

```sh
cargo test -p dorobot-plugin-node-status
cargo build --locked -p dorobot-flex --no-default-features
```

复验实际界面：

1. `cargo run --locked -p dorobot-flex --no-default-features`
2. 侧栏 **Node status** → 输入框填测试记录仓 `pilot-1`（单独检出）里
   `tests/F-07.2/inputs/mismatch` 的绝对路径（内含 `meta.json` 的那一层叶目录）→ **Load folder**
3. 预期：来源行出现 `Offline export · …`，采集状态 `Capture ok · run outcome not_evaluated`，
   失败节点卡片显示 `▲ f071_sink failed` 与 traceback 末尾的 `mismatch on ['correlation_id']`，
   节点表该行 `12 log lines`，日志区标题 `Logs · f071_sink`。

同一记录仓的 `tests/F-07.2/inputs/success` 是这批次的成功记录：三个节点全 `Running`，
失败卡片隐藏。自己的记录用 `dorobot status --flow <id> --json --export <父目录> --tail 200`
导出后，同样选那个内含 `meta.json` 的叶目录即可。

按卡 #216 的约束，PC 侧不启动 Dora、不连机器人、不写板子；本插件的输入就是已经
板验过的导出目录，因此复验不需要任何在线设备。
