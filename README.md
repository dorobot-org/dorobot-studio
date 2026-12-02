# DoRobot Studio

Adora Nano simulation, SO-100/SO-101 LeRobot data collection and dataset review
with the **Makepad** UI framework.

**自有机器人插件：** [机器人管理、G1 训练与装配使用流程](#studio-robotics-plugins) · [当前架构与资源合同](ENGINEERING.md)

**AISLE Studio** · [Nano and G1 simulation workbench, requirements, UX and verification](docs/product/aisle-studio/README.md)

**SO-101 on Linux:** [live follower mirror](#physical-teleop-and-live-follower-mirror) ·
[Nexus collection, training and inference](#leader-driven-nexus-collection-training-and-inference)

**插件开发：[插件开发指南](docs/PLUGINS.md)** · [Rust 插件架构](#rust-插件架构)

**Start here: [Detailed user guide](docs/USER_GUIDE.md)** — installation, first
simulation, controller mappings, camera layouts, recording/replay, real hardware
calibration, Hub transfers and troubleshooting.

Current source builds include a compact **EN / CN** button at the bottom of the
sidebar. It shows the current language; click to switch **English / 简体中文**.
It remembers your choice without stopping
recording or playback. See [language support](docs/I18N.md).

The standalone Nano RC uses Rust for Studio, native Dora nodes, Nexus
simulation, controller/serial control, three-camera recording and dataset
transfer. Its bundle uses native FFmpeg for video. The SO-101 Nexus development
workflow uses an external LeRobot Python environment for collection and policy
jobs. See the [native runtime](runtime/README.md) and
[macOS release guide](tools/release/README.md).

For the current capture workflow, build requirements, verification results and remaining hardware checks, see [the functional review and setup guide](docs/FUNCTIONAL_REVIEW.md). Production mode is the default; use `--demo` for generated fixtures.

This is a standalone Git repository and Cargo workspace. Open this directory
as the project root. The application builds without a sibling Nexus checkout;
its shared UI crate is included in `crates/dorobot-ux`.

### iOS appearance and Makepad JIT

The desktop app uses OctoSense's current Makepad iOS light/dark style sheets,
with blue accents, grouped surfaces and rounded controls. Start it through the
Relax Rust JIT:

```sh
./tools/run_jit.sh
./tools/run_jit.sh --check
./tools/run_jit.sh --dark
```

The first launch builds a pinned runner in your user cache; later launches
reuse it. Rust, Cargo, Git, Python 3 and a platform C compiler are required.
The default JIT launch omits FFmpeg. With FFmpeg installed, use
`./tools/run_jit.sh --video` for video decoding. See [JIT setup and validation](docs/JIT.md)
for runtime versions, source editing and tested limits.

### Adora Nano preview

Nano's Feetech mobile base is also a supported robot in **Robot control → Robot setup → Real robot → Adora Nano**. It has a simulated-bus test mode and an explicit USB connection
for PS4/PS5 control through Dora. See the [driver guide](robots/adora_nano_feetech/README.md)
for setup, supported capabilities and validation. This driver covers the base;
arm and camera hardware drivers are not included in the supplied package.

The Nano URDF and meshes are included in `data/adora_nano`. From this project:

```sh
./tools/run_nano_preview.sh
```

The JIT launcher creates three synthetic joint-motion clips if needed and opens
them in the Play screen. Space plays/pauses; Home returns to the start. These
clips are kinematic previews, not captured data or commands for hardware.
This launcher builds without FFmpeg/video decoding; the standard build below
includes video playback. Model provenance and limits are recorded alongside
the assets.

### Live streaming

For the built-in scene, choose **Robot control → Robot setup → Simulation → Start simulation**.
Studio opens **Operate** when physics and all three cameras are ready. Use
**Record → Stop → Save → Replay** to capture and review a take.

For an existing external Dora source, choose **Robot control → Robot setup → More → External
stream**, enter its local socket path, and click **Connect**. The three Nano cameras, robot
pose and joint signals share one sample clock. Studio displays the measured
preview rate, reports stale input, and reconnects automatically. Disconnecting
the viewer leaves the source recording running.

Operate and Replay retain separate panel layouts and the replay playhead. When a
source finishes, **Open recording** opens its finalized dataset in Replay.
The [native runtime guide](runtime/README.md) describes the built-in Dora producer.
The [Nano room integration guide](tools/aisle-validation/README.md#mobile-nano-in-a-living-room)
retains the original AISLE validation experiments. The recording workflow currently
captures at 5 Hz; the Live mode does not imply 30 fps throughput.

See the [scripted three-cube stream](tools/nano-three-cubes/README.md) for the historical demo using simulator state.

### AISLE 与 Nexus 验证

[Adora Nano／AISLE 验证指南](tools/aisle-validation/README.md)保留可复现的仿真、原始数据导出、LeRobot 转换及 Studio 回放／审阅验证流程。指南同时记录多相机与场景扩展、证据产物和适用范围；应用内的原生 Rust 运行时使用方式见 [运行时指南](runtime/README.md)。

## SO-101 workflows

### Physical teleop and live follower mirror

```mermaid
flowchart LR
    leader["Physical leader"] -->|Joint targets| teleop["Dorobot2 teleop"]
    teleop -->|Motor commands| follower["Physical follower"]
    follower -->|Measured joint positions| publisher["Dorobot2 telemetry publisher"]
    publisher -->|Zenoh joint state| mirror["Studio Live mirror<br/>SO-101 URDF viewer"]
```

The operator moves the physical follower with the leader while Studio mirrors
the follower's measured motion in 3D. Dorobot2 owns both serial connections and
the motor commands. Studio applies named joint readbacks to the URDF viewer as
teleop runs. Use **Robot control → Live mirror** to see the virtual arm track the
physical follower.

**Status.** A 35-second powered teleop run on one Linux PC applied 945 measured
follower poses in Studio over Zenoh TCP loopback. The p95 time from capture to
pose application was 18.2 ms. Same-host peer discovery was verified with
synthetic telemetry. Linux-to-macOS LAN validation is pending.
[Setup and measurement details](docs/SO101_LIVE_MIRROR.md)

### Leader-driven Nexus collection, training and inference

```mermaid
flowchart TD
    leader["Calibrated physical leader"] -->|USB joint positions| worker["Local LeRobot worker"]
    worker -->|Joint targets| capture["Nexus SO-101 follower<br/>Cube and plate scene"]
    capture -->|Front RGB, measured joints and targets| dataset["LeRobot v3 episodes"]
    dataset --> review["Studio Data workspace<br/>Replay and episode exclusions"]
    review --> train["Local LeRobot ACT training"]
    train -->|Checkpoint| policy["ACT policy inference"]
    policy -->|Joint targets| rollout["Nexus SO-101 follower<br/>Same scene in a new run"]
    rollout -->|Front RGB and measured joints| policy
    rollout --> result["Studio evaluation<br/>Video, joint feedback and task result"]
```

Start in **Robot control → SO-101 Nexus** with a calibrated leader and your
local LeRobot environment. In **Data collection → Record**, reset the scene,
wait for confirmation, and record and save a take. The follower is simulated
for both collection and inference. Stop the capture session, then choose
**Robot control → SO-101 Nexus → Open saved episode**. Review the take in
**Data workspace** and select **Use for training**. **Training & inference**
runs ACT locally and loads the resulting checkpoint into a fresh Nexus run.

**Status.** The native Linux desktop workflow was verified with synthetic
leader input. It saved a 25-frame LeRobot v3 episode, trained and reloaded an
ACT checkpoint, and completed 200 closed-loop actions with a saved H.264 video.
Studio reported that the cube placement was incomplete. Desktop video replay
was also verified. A physical-leader run through this Studio workflow is pending.
[Build and workflow steps](docs/PLUGINS.md#so-101-nexus-采集训练和推理)

## Rust 插件架构

本版本注册 **3 个内置 Rust 插件**，分别负责机器人控制、数据采集、训练与推理。数据工作区由 Studio 宿主管理。宿主通过共享 SDK 挂载插件面板并分发事件。

```mermaid
flowchart TB
    subgraph robot["SO-101 实机 · Dorobot2"]
        leader["实体主臂"] -->|目标关节位置| teleop["Dorobot2 遥操作"]
        teleop -->|电机命令| follower["实体从臂"]
        follower -->|实测关节位置| publisher["Dorobot2 Zenoh 发布器"]
    end

    subgraph studio["DoRobot Studio · dorobot-flex"]
        core["共享后端 · dorobot-studio-core<br/>Zenoh 订阅、会话和数据集"]
        control["Robot control<br/>dorobot.control"]
        collection["Data collection<br/>dorobot.collection"]
        policy["Training &amp; inference<br/>dorobot.policy"]
        workspace["Data workspace<br/>宿主内置回放与筛选"]
        core <-->|连接与镜像状态| control
        core <-->|录制操作与预览| collection
        core <-->|训练与推理作业| policy
        core <-->|数据集与片段排除| workspace
    end

    publisher -->|Zenoh 实测关节位置| core
    core <-->|SO-101 Nexus 作业与状态| worker["本机 LeRobot 工作进程"]
    worker <-->|关节目标、观测与 RGB| nexus["Nexus 仿真"]
```

Dorobot2 管理真机串口并驱动实体从臂。Studio 的共享后端订阅 Zenoh，**Robot control → Live mirror** 用实测关节位置更新 URDF 模型。采集和策略插件通过共享后端运行本机 Nexus 工作流。数据工作区可以将所选 LeRobot v3 数据集和片段排除设置交给训练作业。

- **插件 SDK**：`StudioPlugin` 描述插件并注册面板工厂；`PluginPanel` 管理实例、状态同步、事件和停用回调。插件与面板 ID、API 版本在注册时校验。
- **共享核心**：集中提供 `Backend`、Dora 会话、数据格式、回放、控件、主题及国际化。模型解析在后台执行，缓存最近使用的模型；控件更新和 GPU 操作在界面线程执行。
- **宿主组合入口**：`dorobot-flex/src/plugins.rs` 注册插件。侧栏分组和顶部标签从插件清单生成，新增普通面板无需修改旧的 `Screen` 枚举。

侧栏每个插件只显示一个名称，点击后在右侧顶部展开其子功能，并在本次会话中记住上次使用的标签：

| 侧栏入口 | 顶部标签 | 提供方 |
| --- | --- | --- |
| 机器人控制 | 机器人设置、操作、SO-101 Nexus、实时镜像 | `dorobot-plugin-control` |
| 数据采集 | 录制 | `dorobot-plugin-collection` |
| 训练与推理 | 训练、推理与评估 | `dorobot-plugin-policy` |
| 数据工作区 | 数据集、回放、评估 | 宿主内置模块 |

当前插件与宿主**一起编译、静态链接**，新增插件后需要重新构建；尚未提供动态库安装或热卸载。通用工作流工具栏、文件选择器和回放窗口仍由宿主管理。

**开始贡献：[插件开发指南](docs/PLUGINS.md)**，包含接口说明、目录约定、注册步骤、现有插件示例和测试命令。开发流程：

1. 在 `plugins/<name>/` 创建 Rust crate，依赖 `dorobot-studio-plugin`，按需使用 `dorobot-studio-core`。
2. 实现 `StudioPlugin` 和 `PluginPanel`，将 crate 加入工作区及宿主依赖，再在组合入口注册。
3. 为实例独立性、按钮路由和活动任务保护添加测试。

```sh
cargo test --locked -p dorobot-flex --no-default-features --test plugins
cargo run --locked -p dorobot-flex --no-default-features -- --demo
```

## Overview

Dorobot provides tools for visualizing robotics datasets, with a focus on **LeRobot** format datasets:

- **dorobot-flex/**：工作台宿主与插件组合入口。
- **plugins/**：机器人控制、数据采集、训练与推理插件。
- **crates/**：插件 SDK、共享核心、界面库和数据类型。
- **runtime/**：原生 Dora 节点、仿真、硬件控制与录制，使用独立 Cargo 工作区。

## dorobot-flex

The primary application for LeRobot dataset visualization featuring:

- **Multi-camera video playback** with synchronized scrubbing
- **Live Dora streaming** with connection controls, measured preview rate and automatic reconnection
- **3D robot visualization** from URDF models
- **Time series plots** for joint states and sensor data
- **Flexible panel layout** with drag rearrangement, resizing, maximize/restore and local layout recovery
- **Additional native Replay window** sharing the episode and transport, with its own layout
- **Episode browser** with hierarchical task grouping

### Panel Drag-and-Drop

Drag a panel title to rearrange its content. Drag a divider to resize the grid;
use the panel's expand button to maximize it, and Escape to restore the grid.
**Replay → Panels** reopens closed views, changes the arrangement, resets the
layout, or opens a separate native **Replay window**. Both windows share the
selected episode and playback; their panel layouts are independent. The **Speed**
control cycles through 0.25×, 0.5×, 1× and 2× in both windows and survives restart. Closing
the extra window preserves the main task. Layouts and navigation width are
saved locally. Hardware uses the same panel behavior and has **Restore panels**.

Replay provides 3D, the available camera views and tracking error, including
all three cameras in a captured Nano dataset.
Camera panels explain missing media. Record and Hardware keep their controls
visible with setup guidance; recording stays disabled until a profile exists.
See the [functional UX judge loop](docs/ux/functional-review.md) for the workflow
checks, score, and unverified hardware limits.

## Project Structure

```text
dorobot-studio/
├── Cargo.toml                           # 工作区与固定依赖
├── dorobot-flex/
│   ├── src/bin/dorobot-flex.rs           # 窗口、导航、事件分发
│   ├── src/plugins.rs                   # 插件组合入口
│   ├── src/lib.rs                       # 原有库接口的兼容导出
│   ├── resources/                       # 界面资源及翻译目录
│   └── tests/plugins.rs                 # 真实控件与插件集成测试
├── plugins/
│   ├── control/src/                     # 机器人设置、校准与操作
│   └── collection/src/                  # 采集、录制与片段审阅
├── crates/
│   ├── dorobot-studio-plugin/src/       # 插件契约、注册表与面板生命周期
│   ├── dorobot-studio-core/src/
│   │   ├── api/                        # 业务后端、设备与工作流
│   │   ├── data/                       # 数据格式及后台模型加载
│   │   ├── ui/                         # 回放等共享界面
│   │   └── widgets/                    # 相机、时间轴与图表控件
│   ├── dorobot-ux/                      # 共享视觉样式
│   ├── dorobot-types/                   # 共享数据类型
│   └── dorobot-dora-bridge/             # 旧版 Dora 桥接库
├── runtime/                            # 原生 Dora 运行时，独立工作区
├── data/                               # 机器人描述与网格资源
├── vendor/makepad-urdf-player/          # URDF 模型加载与渲染
├── docs/PLUGINS.md                      # 插件开发指南
└── tools/                              # 开发、验证与打包工具
```

## Quick Start

### Prerequisites

- A current stable Rust toolchain
- FFmpeg development libraries (for video decoding)

On macOS:
```bash
brew install ffmpeg
```

On Ubuntu:
```bash
sudo apt install libavcodec-dev libavformat-dev libavutil-dev libswscale-dev
```

### Build and Run

```bash
cd dorobot-studio
cargo run --release -p dorobot-flex
```

### Loading a Dataset

1. Open **Data workspace → Library → Open folder…**
2. Choose a LeRobot dataset directory (containing `meta/info.json`), or a parent library folder
3. Open a dataset and use **Episodes** to select an episode
4. Use playback controls or drag the timeline to scrub

### Keyboard Shortcuts

| Key | Action |
|-----|--------|
| Space | Play/Pause |
| Left/Right | Step frame |
| Home/End | Jump to start/end |

## LeRobot Dataset Format

dorobot-flex expects the standard LeRobot dataset structure:

```
dataset/
├── meta/
│   ├── info.json           # Dataset metadata (fps, robot_type, etc.)
│   ├── episodes.jsonl      # Episode index
│   └── tasks.jsonl         # Task descriptions (optional)
├── data/
│   └── chunk-000/
│       └── episode_000000.parquet  # Frame data
└── videos/
    └── chunk-000/
        ├── observation.images.cam_high/
        │   └── episode_000000.mp4
        └── observation.images.cam_low/
            └── episode_000000.mp4
```

## Dependencies

- **makepad-widgets**: GPU-accelerated UI framework
- **makepad-app-shell**: Flexible panel layout shell
- **makepad-urdf-player**: URDF model loader and renderer
- **ffmpeg-next**: Video decoding
- **parquet/arrow**: Data file parsing

## Studio Robotics Plugins

本节仅适用于新增的 **机器人 / Robots、训练 / Training、装配 / Assembly** 插件。前文原有 Nano、SO-101、硬件、回放和插件说明保持适用；这些入口没有被替换。自有插件的架构、目录和平台边界见 [ENGINEERING.md](ENGINEERING.md)。以下命令均在仓库根执行。

### 准备、构建与启动

先安装并确认 `mise`、Git，以及本平台的 Rust/C/C++ 构建工具链。Windows 使用 x64 Python、MSVC Build Tools 与 Windows SDK；macOS 使用 Xcode Command Line Tools。Linux 的新增第三人称共享 GPU 显示进行中。

```sh
mise --version
mise trust
mise install
mise run robotics:setup
mise run robotics:setup --assets-only
mise run robotics:assets
mise run robotics:native --rl walk
mise run robotics:status
mise exec -- cargo build --locked --release --jobs 1 -p dorobot-flex --no-default-features
mise exec -- cargo run --locked --release --jobs 1 -p dorobot-flex --no-default-features
```

`robotics:setup` 只安装轻量 worker 依赖；`--assets-only` 使用独立 CAD 资产环境；`robotics:assets` 准备固定 G1 资产；`robotics:native --rl walk` 构建物理、显示和行走运行/训练组件。要使用站立示例，再执行 `mise run robotics:native --rl stand`。首次准备需要下载固定版本依赖和上游资产，不能省略为复制一个可执行文件。准备和状态命令不启动常驻服务，只有最后的 `cargo run` 启动 Studio；无需另开 worker 或服务。

上述构建是自有插件可用的无 FFmpeg 宿主构建。需要原有宿主视频解码/回放时，按前文安装 FFmpeg 开发库，再去掉 `--no-default-features` 构建和启动；原项目默认功能开关不变。自有插件仍需要实际支持的 GPU/驱动来运行原生物理与显示，选择 ACT 的 CPU 不会把物理引擎改为 CPU。

ACT 模型推理和训练另需 PyTorch/LeRobot 环境，按所需设备选择其中一种安装方式：

```sh
mise run robotics:setup --training --wheel cpu
# NVIDIA CUDA 环境可改用：mise run robotics:setup --training --wheel cuda
```

`auto` 使用可用 CUDA、MPS、CPU；CUDA wheel 不适用于 macOS。应用内 **Stop / 取消活动作业** 需等作业确认终态；退出 Studio 会关闭其拥有的 worker。普通切页保留后台状态和草稿，不会停止或重启作业。

### 导入机器人描述与配置

1. 打开 **机器人 / Robots → 导入新的机器人**，选择资产包根目录和已导出的 URDF，填写名称、来源与许可证；SRDF 可选。网格等引用需在所选目录包内。
2. 点击 **校验并导入** 并确认。此入口不解压 ZIP、不运行 xacro、不下载资源，也不执行硬件插件。请先在自己的工程中导出 URDF 和资源闭包。
3. 选择导入版本，查看预览与缺失适配提示，再保存固定/浮动基座配置及单主机器人场景。之后从训练或装配选择该场景。

未知机器人当前支持导入与预览，仿真、采集、策略和硬件适配进行中。机器人描述模型与训练出的策略模型是两类资源。

### 下载与导入策略示例

Git clone 获取源程序、模型清单、合同和许可；策略权重通过公开 Hugging Face 模型仓库另行下载，无需 Git LFS。示例清单、文件大小、SHA-256 和固定执行参数见 [示例 manifest](data/robotics_examples/manifest.json)，上游许可见 [licenses](data/robotics_examples/licenses)。

**Hugging Face 模型发布进行中**：当前清单的 `distribution.provider` 为 `huggingface`，`repo_id` 和 `revision` 为 `null`。现在可以先检查本地文件状态；此命令只读、不联网，只需 Python 标准库：

```sh
mise run robotics:models --status
```

公开仓库发布并配置完整的 40 位 commit revision 后，使用以下命令下载全部权重，或只准备一个示例。下载会校验清单中的文件大小和 SHA-256，保存到原 `data/robotics_examples` 目录；已有且校验正确的权重可离线复用，公开模型无需 Hugging Face 账号或 token。

```sh
mise run robotics:models
mise run robotics:models --only g1-walk23
```

缺少权重且发布来源未配置时，命令会明确提示模型发布进行中，不发起下载。下载暂存位于 `.cache/robotics-model-download`；权重保留在本地，不纳入 Git。取得与清单一致的权重后，沿用以下导入命令。这些是最小推理包，不含完整训练状态；保留包内合同、来源和许可文件。

```sh
mise run robotics:import --model data/robotics_examples/g1-walk23/policy.safetensors
mise run robotics:import --model data/robotics_examples/g1-stand23/policy.safetensors
mise run robotics:import --model data/robotics_examples/g1-woodblock-act4002
```

这些命令验证并复制所选文件，打印导入收据和 `model.path`；它们不启动策略，也不自动创建 UI 模型记录。接着在 **训练 → 任务 → 新建 / 导入 / 其它操作** 中创建对应的 **G1 平地行走 RL 示例定义**、**G1 站立 RL 示例定义** 或 **G1 固定木块单案例定义**。这些动作创建本体、场景和任务版本，随后按模型页主按钮加载资源。

进入 **模型 → 导入 / 其它操作**，保留对应任务，填写一个新的稳定模型 ID，并把上述命令输出的 `model.path` 填入模型路径，再点击导入。此路径是当前工作区实际导入结果，不要复制另一台机器的路径。相邻合同、配置和归一化文件必须与权重一起保留；只拿一个不带合同的权重文件无法正确导入。

### 运行和短训 RL 示例

1. 选择与策略一致的站立或行走任务版本。模型页主按钮会按前置条件指向 **加载所选场景 → 加载所选模型 → 测试所选模型**。加载只准备资源，不执行策略。
2. 执行独立测试，等待该作业结束并查看每回合观测与原始评估。站立示例使用零目标速度，行走示例的固定目标为 `0.3 m/s`；成功条件取所选 profile/模型合同。检查实际模拟时长、pass 结果、跌倒和复位记录，不能只看“作业完成”。示例按各自固定 profile 运行。
3. **运行模型** 会持续控制当前场景；使用 **Stop** 并等取消终态。运行页显示当前模拟时间和执行动作计数。
4. 需要短训时进入 **RL**，明确选择 **全新训练 / 权重初始化 / 优化器续训**。全新训练不使用上方所选模型；权重初始化使用所选精确版本的路径。可用 `新增迭代=1`、`计划终点=500` 和显式种子列表开始有限测试；先确认预算再提交。

当前 Native RL 训练显示 **WebGPU · 自动选择 GPU**。`优化器续训` 需要来源声明的完整存档，并沿用原种子、计划终点和剩余预算；这些推理示例不含完整训练存档，不能用于优化器续训。高级 recipe 若与显式方式或来源冲突，需先消除冲突再提交。训练结束产生新模型版本后，重新选择它，独立加载和测试；不能把基模原有结果算到新模型上。

### ACT 固定初态示例、采集与训练

`g1-woodblock-act4002` 是 **固定来源单案例的诊断推理包**，不包含 `trainer.pt`，不支持从该包完整续训。使用范围为固定首例，不作为位置泛化模型。

1. 创建并选择固定 G1 木块单案例任务，加载该确切场景。确认没有活动控制器，并卸载已加载的模型和能力。
2. 在 **模型** 或 **能力** 页点击 **准备任务初态（首个样例）** 并确认，等待初态准备完成。它只把任务的首个固定样例准备好，不执行教师或策略，也不算任务成功。
3. 选择 ACT 示例模型，明确勾选 **固定初态诊断**，选择合同记录的唯一来源回合标签，将 **执行步数 `n_action_steps` 设为 `10`**，选择实际可用的推理设备，再加载。该标签用于来源核对，不要求本机存在原训练回合文件。
4. 做 **1 回合**测试。为从刚准备的当前现场测试，取消“测试每回合显式初始化场景”；需要重新测试时，先停止、卸载资源，再显式准备初态。检查该次观测的任务结果、XY 误差、稳定时长、抬升/释放与穿透等条件；完成和未评估均不能当作成功。

采集自己的数据时，选择正确任务进入 **采集**，设置目标片段数和方法。程序示教会按计划生成并保存片段；手动采集才通过 **开始片段 → 结束并保存片段** 管理回合。等采集结束后进入 **数据**，选择实际 episode，用时间条定位帧，检查三路相机与帧号/模拟时间。录制图像属于所选片段，**回到现场** 才恢复当前第三人称场景。

在数据页选择保留/排除片段，按需清理为新审阅版本，**校验 → 发布** 后再用于 ACT；原始采集“校验通过”不等于已发布训练集。ACT 页先选发布版本，确认新增优化器更新数、有效/微批量和设备。默认预训练 backbone 要求已准备的 ImageNet ResNet18 缓存；干净工作区没有该缓存时，可在高级 recipe 中明确使用 `{"random_backbone":true}` 做全新随机 backbone 训练。两种初始化的质量不能混同，推理示例本身不需要另外下载 ImageNet backbone。

当前 ACT 界面的续训入口是**完整续训**，要求完整 checkpoint、原优化器/RNG、配方与同一发布数据合同；不能对推理示例勾选该选项。采集多个位置、清理数据或完成训练都不会自动升级模型能力；位置泛化必须用独立、未用于拟合的初态分别测试并记录实际结果。

### 装配能力、顺序编排与可选 Agent

**能力**页选择确切任务、本体和模型，保存能力版本，再明确启用。启用只改变可用状态；按主按钮提示加载绑定模型、加载能力资源，最后做单能力测试。已有能力使用它保存的固定模型引用。需要重新准备初态时先卸载能力和模型；装配执行使用当前现场，初始化通过单独动作显式触发。

**编排**页添加并排序已启用的兼容能力，在中心步骤面板选择步骤后编辑同一组参数。主按钮依次是 **保存 → 校验 → 运行**；改动节点或绑定后需重新保存校验。逐步实测结果绑定当前编排和能力版本，需逐项检查。

**Agent 为可选项**，单能力和顺序编排不要求 LLM。需要 Agent 时先准备有限的依赖和运行组件：

```sh
mise run robotics:setup --agent
mise run robotics:native --agent
```

在 Agent 页填写用户自己的兼容 LLM endpoint、模型名和凭据**环境变量名**。密钥保留在启动 Studio 的用户环境中，不填入项目文件；本项目不附带默认服务或密钥。选择确切已启用工具、填写指令，按需转换自然语言条件，检查并采用结构化规则草稿，再保存、校验和测试。只有原始观测中的条件成立才算成功，LLM 回复“完成”不算。**最近执行 / 实测结果** 标明的是该作业结果；查看旧报告不会回放或控制当前场景。

### 作业状态

| 界面状态 | 能确认什么 |
| --- | --- |
| 模型预览 / 未运行 | 资产可显示；尚未开始物理执行 |
| 资源已加载 / 能力已启用 | 前置资源已准备；没有自动执行 |
| 运行中 | 作业或控制器仍在推进；尚不能推断任务完成 |
| 作业完成 | 该操作已结束；还要看任务结果是否被评估 |
| 观测通过 | 该作业、该任务版本和初态满足保存的可观察条件 |
| 未评估 / 失败 / 已取消 | 按原状态处理，不能用旧报告或文字回复补成成功 |

## License

MIT
