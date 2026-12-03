# Studio Robotics Plugins — Engineering

本文只说明本仓库新增的机器人管理、训练和装配插件。原有 Nano、SO-101、采集、回放、硬件控制及宿主功能继续由原有模块和文档说明。安装和操作顺序见 [机器人管理、训练与装配插件使用流程](ROBOTS_TRAINING_ASSEMBLY_GUIDE.md)。

## 代码边界与运行结构

| 层 | 入口 | 职责 |
| --- | --- | --- |
| 宿主与插件组合 | `dorobot-flex/src/plugins.rs`、`crates/dorobot-studio-plugin` | 静态注册插件，挂载面板，分发事件和生命周期 |
| 机器人管理 | `plugins/robot-manager` | 导入 URDF/SRDF 目录包、预览、版本归档、本体配置与单主机器人场景 |
| 训练与装配入口 | `plugins/training-lab`、`plugins/assembly-lab` | 分别创建 `Lab::Training`、`Lab::Assembly`，使用同一共享业务面板 |
| 共享界面 | `crates/dorobot-robotics-ui` | 步骤、表单草稿、选择、主动作、相机和第三人称场景；只读快照并提交 intent |
| 资源与作业服务 | `crates/dorobot-studio-core/src/api/robotics` | 校验版本和合同，持久化资源，管理作业及控制权，监督 worker |
| 业务 worker | `tools/studio_robotics_worker.py`、`tools/g1_workbench/studio_runtime.py` | 执行采集、数据发布、ACT、Native RL、能力、编排及 Agent 请求 |
| 准备入口 | `tools/studio_robotics_setup.py` | 按显式命令准备依赖、资产和原生组件；`models` 子命令调用模型下载器，完成后退出 |
| 模型下载 | `tools/g1_workbench/studio_model_download.py` | 仅用 Python 标准库检查或下载清单锁定的公开模型；不新增依赖，不启动后台服务 |
| 原生组件 | `crates/nexus-sim-runtime`、`crates/nexus-presentation`、`crates/dorobot-octos-runtime` | 物理、显示共享纹理、可选 Agent/Dora 运行支持；分别构建 |

```mermaid
flowchart LR
    UI[机器人 / 训练 / 装配面板] -->|RoboticsIntent| Core[RoboticsService]
    Core -->|只读 RoboticsSnapshot| UI
    Core <-->|私有 stdio JSONL v1| Worker[Studio robotics worker]
    Worker --> Sim[原生仿真 / ACT / RL]
    Worker --> Agent[可选 Agent / Dora]
    UI <-->|显示进程与共享 GPU 纹理| Display[第三人称场景]
```

这些插件与宿主一起编译，没有单独的插件安装包或动态热加载。`RoboticsService` 与原有 SO-101 后端分开。原有后端实例不会立即创建 robotics 服务线程；进入新页面读取快照或提交请求后才启动资源服务。准备依赖、资产和 native 编译统一通过 `tools/studio_robotics_setup.py` 对应的 `mise run robotics:*` 任务；安装脚本不启动 App、HTTP 服务或常驻 worker。Studio 在明确的加载、训练或执行请求后启动并拥有 stdio worker，退出时关闭其子进程。不要手工再启动一个同数据目录的 worker。

## 接口、资源与状态

`ResourceRef` 使用 `{id, version}`，显示名不作为标识。资源选择、绑定、校验和请求都保留确切版本；保存新配置追加版本，不原地重写旧版本。任务保存同时生成对应版本的 `SkillDefinition`。核心实体的区别如下。

| 实体 | 保存的内容 |
| --- | --- |
| `RobotAsset` | 原始机器人描述、网格、来源/许可证、文件哈希与各项适配状态 |
| `DeviceDefinition` / `SceneDefinition` | 本体配置及一个主机器人的场景配置 |
| `TaskDefinition` / `SkillDefinition` | 任务、输入 schema、成功条件、机器人合同及可复用的能力定义 |
| `DatasetRecord` / `ModelRecord` | 数据或策略文件的位置、合同、来源和训练元数据；文件本身另存 |
| `SkillInstance` | 能力定义、本体、固定模型版本、参数及启用状态 |
| `AgentDefinition` / `OrchestrationDefinition` | 固定工具/步骤引用、用户模型配置、可观察规则或顺序绑定 |
| `JobRequest` / `JobRecord` | 冻结的执行请求，以及阶段、进度、实际结果和原始 evidence |

`RobotContract` 核对 robot profile、固定/浮动基座、动作、观测、物理和传感器 schema。已接入的 G1 抓放、站立、行走有不同合同；不能因为张量宽度或机器人外形相近就混用。未知本体当前支持 URDF 导入、元数据保存和预览；仿真、采集、策略和硬件适配进行中。

界面切页只恢复选择和草稿，不隐式加载、卸载、复位或执行。配置存在、能力已启用、资源已加载、控制器在运行、作业已结束、任务观测成功是不同状态。`success: null` 表示未评估；训练作业结果与策略评估结果分别保存。能力停用或删除受加载、活动作业及其它资源引用约束。

作业阶段包括 queued、starting、running、cancelling、completed、failed、cancelled、unavailable。Core 按原请求、作业 ID 和 generation 接收事件，过时事件不能改变当前状态。worker 的 stdin/stdout 只传协议 v1 JSON Lines；诊断走 stderr。请求携带 `runtime_version=studio-robotics-v1`、资源快照和确切引用，支持 submit、control、shutdown。Stop 指向明确的活动作业，必须等终态确认；点历史报告不会取消或重放当前现场。

校验回执绑定主体版本和依赖指纹。Agent 或编排修改工具、节点、参数或绑定后，需要保存并重新校验，不能复用旧回执。控制权按本体/运行所有者管理，避免多个控制器同时写动作。每页操作反馈绑定该页最近提交的请求，历史作业记录独立保存。

## 数据、模型与运行目录

源码运行默认从仓库根解析资源。`DOROBOT_STUDIO_SOURCE_ROOT` 可显式指定源码根；`DOROBOT_ROBOTICS_DATA_ROOT` 可指定用户选择的独立工作区，必须是可写的绝对目录。安装 bundle 的资源只读，不能把会话写回 App 包；bundle 使用者需选定自己的 robotics 数据工作区。

| 相对仓库根的位置 | 用途与保存规则 |
| --- | --- |
| `data/robotics_examples` | 仓库保存模型清单、合同与许可；`robotics:models` 将权重下载到原示例目录，权重留在本地且不纳入 Git |
| `data/g1`、`data/g1_workbench` 等资产目录 | 固定来源的机器人描述、几何和 profile；资产准备会校验来源 |
| `.venv-robotics` | worker 运行依赖；ACT 训练和可选 Agent 依赖按需安装 |
| `.venv-legacy-bracket` | 原有腕部相机支架的固定版本 CAD 环境，与其它机器人 CAD 分开 |
| `.venv-robot-assets` | 独立的离线 CAD/资产准备环境，不是仿真必需的常驻服务 |
| `.cache` | 下载、固定 Git 源、编译工具、原生组件和模型准备缓存；不是资源数据库 |
| `target` | 主程序及独立原生 crate 的构建产物；不作为可移植模型数据 |
| `workbench-data/robotics/state.json` | 资源版本和作业快照；服务以 pending 文件后 rename 保存 |
| `workbench-data/robotics/imports` | 导入收据、模型副本和按内容哈希保存的机器人包 |
| `workbench-data/robotics/runtime` | 各角色的现场运行数据、原始采集、发布数据、训练作业和报告 |
| `workbench-data/robotics/logs`、`worker-status.json` | 当前 worker 日志及生命周期状态 |

改用 `DOROBOT_ROBOTICS_DATA_ROOT` 后，上表 `workbench-data/robotics` 下的路径随之迁移。数据库里的文件引用不等于文件内容已随 JSON 搬迁。可移植导入复制显式选择的文件、校验哈希，并保存导入收据。原始数据清理/排除形成新审阅版本，发布时固定 episode、帧范围和文件闭包；已发布版本不可原地修改。

模型权重不进入 Git；git clone 只获取源码和模型元数据，无需 Git LFS。示例模型发布在 [Hugging Face 仓库](https://huggingface.co/Ace2022/dorobot-studio-robotics-examples)。`manifest.json` 顶层的 `distribution` 指定 `provider: "huggingface"`、公开仓库及完整 40 位 commit revision，各模型的 `files` 固定文件大小与 SHA-256。运行 `mise run robotics:models --status` 只读检查分发配置和本地文件，不联网。

`mise run robotics:models` 按清单锁定的 commit 和 `<模型ID>/<文件名>` 下载并校验权重；`--only g1-walk23` 可只准备一个示例。已有且校验正确的文件可离线复用；已有不同内容不会被覆盖。公开模型无需 Hugging Face 账号或 token，下载器不读取或传送用户凭据。下载暂存仅使用 `.cache/robotics-model-download`，最终权重仍在 `data/robotics_examples`；准备后按[使用流程](ROBOTS_TRAINING_ASSEMBLY_GUIDE.md#examples)执行对应的 `robotics:import` 命令。

原生模型使用策略文件和相邻 JSON 合同。完整优化器续训还需要模型声明的已提交训练存档；只有权重的推理示例不能承诺完整续训。ACT 示例推理目录不含 `trainer.pt`，也不包含完整优化器/RNG 状态。不要把推理文件目录、训练状态存档和数据发布 bundle 当作同一种导入格式。

模型、资产及固定原生训练源的合同校验原始文件字节。根 `.gitattributes` 保留这些文件的换行与内容，避免不同系统检出后改变哈希；上游许可证、补丁上下文和固定生成器不做格式清理。修改相关内容时须重新生成并验证对应合同，不能只改记录中的哈希。

## 物理、显示与观测来源

主场景显示属于当前现场，支持相机操作；头部/腕部图像按同一来源的帧号和模拟时间绑定。录制 episode 的相机展示录制数据，主场景展示当前现场，两者分别标注来源。静态模型预览的 `mode=asset-preview`、`physics_started=false`、`simulated_s=0` 必须显示为未运行。

第三人称显示由 `viewport.rs`、`display_adapter.rs` 与原生 presentation 组件衔接。共享纹理校验显示身份、GPU adapter、slot、尺寸和帧序号，并在窗口消费后确认，避免跨会话或重建后复用旧纹理。物理观测携带模拟时间与 tick，策略执行记录动作计数，显示层使用独立帧序号。纹理重建后以新 slot 接收帧，主场景与传感器分别维护就绪状态。

## 平台与计算配置

- Robotics 的 Python 与宿主 Rust 版本限定在根 `mise.toml` 的 `robotics:*` 任务中，不改变原有 Studio 构建的工具链选择。Nexus 的 Rust-GPU shader 还使用安装脚本固定的 cargo-gpu 和专用 nightly；它们与宿主 Rust 分开，不要求用户手动替换主项目工具链。首次安装需要访问固定的上游依赖和资产，之后是否能离线构建取决于本机缓存是否完整。
- Windows 资产/Agent 二进制依赖要求 x64 Python；Rust 构建需要 MSVC Build Tools 与 Windows SDK。
- macOS 使用原生构建及 Metal 共享显示，不支持 CUDA wheel；macOS Intel 的 Agent 依赖安装进行中。
- Linux 新增第三人称共享 GPU 显示进行中；原有 Nano/SO-101 按各自平台文档使用。
- 当前 Native RL 训练 launch 固定 `KHAL_BACKEND=webgpu`，自动选择实际 GPU；profile 的固定物理、动作/观测合同与训练配方由运行端再次校验。
- ACT 使用 PyTorch。`auto` 依次选择可用 CUDA、MPS、CPU；显式设备不可用会拒绝执行。完整续训核对原设备、优化器/RNG、配方和发布数据。首次随机训练与从已有权重初始化不是质量等价的过程。
- Agent 是可选项。用户自行提供兼容接口、模型名和凭据环境变量名；密钥不进入保存的配置。规则成功来自任务原始观测，不从 LLM 回复文本推断。

## 原生依赖与资源准备

物理运行时与 presentation 共用 `vendor/kiss3d` 的同一份 0.47.0 源码补丁。传感器使用默认着色路径；presentation 单独启用 `ssao-geometry-normals` 和 `presentation-soft-shadows`，不会将显示效果改动自动应用到训练三摄。第三方许可证和补丁来源保留在该目录。

运行网格、材质与生成场景不进入 Git。`data/robotics_assets/manifest.json` 固定公开 HF commit、文件大小和 SHA256；`mise run robotics:assets --download-only` 只下载缺失资源，`--status` 离线检查。已有不同内容会报错并保留，不覆盖。完整 `robotics:assets` 随后准备 G1 profile 和专用几何。

原有腕部相机支架的 STEP 来源没有明确的再分发许可，因此不放入 Git 或 HF。完整资产准备从原发布地址下载固定哈希源文件，并使用独立的 `.venv-legacy-bracket` 生成、逐文件核对原始网格；没有变更 URDF 和示例模型合同。此 CAD 环境由 `robotics:setup --assets-only` 准备。

独立原生 crate 的构建和 CPU 测试由 `.github/workflows/robotics-native.yml` 覆盖；标准 Nexus 路径编译固定 nightly 的 shader，contact 变体可通过 workflow dispatch 显式构建。Python 工作流对完整 unittest 目录执行发现和 CPU 测试，真实 GPU／训练用例仍要求显式选择并独占设备。这些工作流独立于作者原有的 Studio workspace 与 Nexus worker 作业。
