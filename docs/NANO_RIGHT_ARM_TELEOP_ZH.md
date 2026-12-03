# Nano 虚拟右臂遥操与数采

**开发基线**：本功能基于 `dorobot-org/dorobot-studio` 的 `feat/dviz-p2` 分支，起点提交为 [7714b6052c3d116b9bf79c201cb30ff004bab8c7](https://github.com/dorobot-org/dorobot-studio/commit/7714b6052c3d116b9bf79c201cb30ff004bab8c7)。

本指南适用于 Linux 上带单右臂遥操功能的 DoRobot Studio。可以把 Logitech F710 直接接到 PC，也可以把已标定的 SO-101 主臂或 F710 接到板上，通过 Zenoh 控制 PC 中的 Nano 虚拟右臂。录制保存仿真目标、仿真关节反馈和仿真相机画面。

## 准备 Studio

在本分支的 Studio 仓库根目录执行命令。Studio 界面和 Nano runtime 各有独立的 Cargo 工程。先按[运行时构建说明](../runtime/README.md#build)准备 GPU、着色器工具链及 FFmpeg，再构建两个程序。节点库要求 `dora-cli` **1.1.0**，而本仓库的 Python 工作流（`robots/adora_nano_feetech/run.py`、`tools/aisle-validation/`）锁定 **1.0.1** 并从 `PATH` 取 `dora`。同一条 `PATH` 无法同时满足两者，因此给 runtime 单独指定一个 1.1.0 可执行文件，`PATH` 留给 Python 侧。

```bash
# 一个不装进 PATH 的 1.1.0 CLI
python3 -m venv /tmp/dora-1-1
/tmp/dora-1-1/bin/pip install 'dora-rs-cli==1.1.0'
export DOROBOT_DORA=/tmp/dora-1-1/bin/dora
"$DOROBOT_DORA" --version   # 应输出 dora-cli 1.1.0

# PATH 保持 Python 工作流需要的 1.0.1
dora --version              # 应输出 dora-cli 1.0.1

cargo build --locked --release -p dorobot-flex --features video
cargo build --locked --release --manifest-path runtime/Cargo.toml --bin dorobot-nano-runtime
export DOROBOT_NATIVE_RUNTIME="$PWD/runtime/target/release/dorobot-nano-runtime"
```

Studio 与 `dorobot-nano-runtime` 使用 `DOROBOT_DORA`；Python 工作流继续用 `PATH` 里的 `dora` 和自带的 `dora-rs`。若本机恰好相反（`PATH` 里已是 1.1.0），把两组命令对调即可。若第二条 `dora --version` 不是 1.0.1，请先装上（`uv tool install --with 'dora-rs==1.0.1' 'dora-rs-cli==1.0.1'`）——Python 脚本会在版本不符时直接报错退出，不会用未验证的组合继续运行。

## F710 直连 PC

1. 插入 F710 接收器，把手柄背面的开关拨到 **X**。启动 Studio：
   ```bash
   DOROBOT_NANO_TELEOP=f710 ./target/release/dorobot-flex
   ```
2. 打开 **Robot control → Robot setup → Simulation → Start simulation**，等画面出现后进入 **Operate**。
3. 摇杆先回中、松开按键，再按住 **LB** 并拨动摇杆。左摇杆控制右臂 J1/J2，右摇杆控制 J3/J4，方向键左右控制 J5，A/B 控制夹爪。松开 LB 后右臂保持。观察右腕画面和 3D 关节面板，确认目标与反馈随操作变化。

## 主臂或 F710 接在板上

下面示例让板端监听 TCP 7448，PC 主动连接，沿用 nav 的 Zenoh 连接方向。两端需安装 Python 包 `eclipse-zenoh`（联验版本 1.10.2）；板上主臂使用已有 LeRobot 0.7 环境及标定，板上手柄使用 evdev。将下列串口、设备路径、主臂 ID、标定目录和板端 IP 换成现场值。

**板端**在含 `tools/teleop_source` 的源码目录中任选一种输入启动。主臂的标定文件名须与 `--id` 一致，如下例中的 `leader.json`。

```bash
# 已标定的 SO-101 主臂
python3 tools/teleop_source/publish.py so101 --robot-id nano-pc \
  --port /dev/serial/by-id/REPLACE_WITH_LEADER --id leader \
  --calibration-dir /path/to/calibration --listen tcp/0.0.0.0:7448

# 或使用板上的 F710
python3 tools/teleop_source/publish.py f710 --robot-id nano-pc \
  --device /dev/input/by-id/REPLACE_WITH_F710_EVENT --listen tcp/0.0.0.0:7448
```

**PC 终端一**启动 Studio，按上节步骤开始 Simulation。远端 F710 和主臂共用网络输入入口，此处两者均选 `so101`。两端的 `robot_id` 必须相同。

```bash
DOROBOT_NANO_TELEOP=so101 DOROBOT_NANO_ROBOT_ID=nano-pc ./target/release/dorobot-flex
```

**PC 终端二**打开本次新建的 `tools/aisle-validation/runs/studio-*/config.json`，读取 `teleop_socket` 的实际路径。将它传给桥接器；同一配置里的 `socket` 用于 Studio 预览。重开仿真后需选择新会话的 `teleop_socket`。

```bash
python3 tools/teleop_source/bridge.py --robot-id nano-pc --mode client \
  --connect tcp/REPLACE_WITH_BOARD_IP:7448 --socket /path/from/config/teleop.sock
```

观察桥接器输出的接收计数。移动主臂或使能 F710 后，Operate 页应显示右臂响应。也可用 `publish.py script` 替代板端设备输入，以合成轨迹验证链路。主臂角度、夹爪开度及可选映射文件见[协议与单位说明](NANO_RIGHT_ARM_TELEOP.md)。

状态行会跟随实际输入：主臂停发超过 250 ms 时右臂保持在最后目标上，状态显示 `保持`；发送端持续发来 `enabled: false` 的速率包时同样显示 `保持`，并且同一帧 `progress.json` 的 `enabled` 为 `false`，而 `teleop_fresh` 仍为 `true`（链路正常，只是发送端要求保持）。F710 松开 LB 时状态显示手柄自己的提示，例如 `按住 L1 开始控制`。

## 录制、保存与回放

1. **Data collection → Record**：填好任务描述和保存目录，点 **Record**，确认帧数开始增长，再操作右臂。
2. 点 **Stop recording**，进入审阅状态。点 **Save episode** 后，运行目录的 `recording-status.json` 应显示 `phase: saved`；`dataset` 给出实际数据集路径。
3. 在 **Data workspace → Replay** 打开刚保存的 episode，查看 3D 模型、头部和左右腕相机。需要核对控制效果时，比较同一帧的 `action` 与 `observation.state`。
4. 数据沿用 Studio 的 LeRobot v2.1 格式。`meta/info.json` 中两个关节字段各有 17 个具名维度；本模式只控制 `right_j1_yaw` 至 `right_j6_gripper` 六轴，其余 11 轴目标保持。三路视频各自的解码帧数应与 Parquet 行数相等。

![Studio 录制中的 Nano 虚拟右臂、关节角度和三个相机视角](images/nano-right-arm-record.png)

截图取自 PC 仿真联验。截图时录到了第 12 帧，停止并保存后共 14 帧。

## 验证范围与日志

Linux PC 上已用 Dora 1.1.0、真实 Zenoh TCP 和合成输入验证主臂格式与 F710 事件两条路径。通过 Studio 界面完成的一次录制保存了 14 帧，三路视频各解码出 14 帧，数据集已在 Replay 打开。实体主臂、真实 F710 的手感与方向，以及板到 PC 的现场网络仍待验证。

运行目录中的 `dora.log` 用于排查节点启动，`progress.json` 记录输入与仿真状态，`recording-status.json` 记录保存结果。复测命令见[测试说明](../tools/teleop_source/README.md)。
