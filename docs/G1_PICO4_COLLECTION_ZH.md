# G1 + PICO 4 手柄采集：操作指南

[English guide](G1_PICO4_COLLECTION.md)

本指南写给用 **PICO 4 Ultra** 和它的两个手柄（Quest 3 手柄走同一套代码）在 **宇树 G1-23 + 两个 Dex1-1 夹爪**上采集数据的
QA 测试人员和工程人员：(A1) 在 Isaac Sim 里，(A2) 在真机上。Studio 是安全和控制台。第一部分是操作步骤；第二部分列出
这一版（P5 加松开即停）新增或改变的行为，以及还没有验证的部分。

**对应版本。** 四个分支，各自叠在自己的 P5 PR 上：

| 仓库 | 分支 | PR | 叠在 |
|---|---|---|---|
| dorobot-studio | `feat/studio-stop-on-release` | dorobot-studio#129 | #126 |
| dorobot | `feat/stop-on-release` | dorobot#43 | #40 |
| unitree-g1-dora-node（驱动） | `feat/rnc1-stop-on-release` | unitree-g1-dora-node#3 | #2 |
| dora-isaac-sim-ucx | `feat/g1-stop-on-release` | dora-isaac-sim-ucx#4 | #3 |

> **真机：有约束力的规程是 dorobot 仓库的 `docs/collection/g1-real-qa.md`**（"真机 G1 采集：QA 测试规程"）。
> 本指南不能代替它；两者不一致时，照 `g1-real-qa.md` 做。它**还没有**按松开即停简化（见 [A2](#a2-真机-g1)）。

## 目录

- 第一部分：[A1 Isaac Sim](#a1-isaac-sim) · [A2 真机 G1](#a2-真机-g1) · [通用：头显、按键、HUD 和 Studio](#通用头显按键hud-和-studio)
- 第二部分：[这一版的新行为](#这一版的新行为) · [还没有验证的和已知局限](#还没有验证的和已知局限)

# 第一部分：怎样用

## A1 Isaac Sim

数据流是 dora-isaac-sim-ucx 仓库的 `examples/dataflow-g1-23-dex1-isaac-controllers-record.yml`。它就是手部追踪的 S2
数据流，换成手柄 profile `unitree_g1_23dof_dex1_isaac_controllers`，Isaac 的三路相机送进头显，录制器带采集元数据。
主机准备、端口和启动顺序（cloud → Isaac → stack → Studio）沿用 dorobot 仓库的
`docs/collection/robot_agnostic_collection.md` 和 `docs/collection/s2-isaac-quest.md`。

下面 `$ISAAC` 是 dora-isaac-sim-ucx 检出目录，`$W` 是本次运行的工作目录，`$V` 是采集 venv（两者见上面两份文档）。
dorobot 命令都在 dorobot 仓库根目录执行。

### 一次性准备

1. 按 `robot_agnostic_collection.md` 的"一次性准备"和 `s2-isaac-quest.md` 的"新主机准备"准备主机和采集 venv。
   头显输入要用 televuer。
2. 证书。头显只在 HTTPS 页面上开放 WebXR。二选一：照 `s2-isaac-quest.md`"新主机准备"第 1、2 步（证书和软链到
   `~/.config/xr_teleoperate/`），或者运行 `deploy/laptop/make_cert.sh`（有多个 Wi-Fi 地址时加 `--ip <主机 Wi-Fi IP>`）。
   两种都把证书放在 televuer 查找的位置 `~/.config/xr_teleoperate/{cert,key}.pem`。`make_cert.sh` 会把已有的一对改名为
   `.bak.<时间>` 保留。Wi-Fi IP 变了就要重新生成。
3. 这个数据流的云任务：**还没有文档——问工程人员。**（`s2-isaac-quest.md`"启动命令"第 3 步写了手部追踪数据流的 S2
   任务是怎样建的。）

### 每次

1. 确认端口空闲：

   ```bash
   ss -ltn | grep -E ':(17447|19010|18080|50008|50009|9876)\b' || echo free
   ```

2. **cloud**（单独一个终端）：

   ```bash
   dorobot-cloud serve --host 127.0.0.1 --port 18080 --data-dir <dir> --project s1 --seed-dev-tokens
   ```

3. **Isaac**（单独一个终端）：`cd $ISAAC && tools/run_g1_shelf_sim.sh --play`。第一次运行先用
   `tools/run_g1_shelf_sim.sh --build-only` 生成场景。等到输出
   `G1 shelf ready on UCX port 50008 (cameras on 50009). Waiting for the Dora bridge.`。
   上一个 Isaac 容器退出后，至少等 60 s 再启动。
4. **stack**（单独一个终端）。先设好头显，不设录制器会拒绝每一条录制：

   ```bash
   export DOROBOT_HEADSET=pico4_ultra     # Quest 3 写 quest3
   DOROBOT_CLOUD_TOKEN=dev_robot_device_s1_token \
   env -u PYTHONPATH -u VIRTUAL_ENV PATH="$V/bin:$PATH" $V/bin/python tools/collection/s1_measure.py stack \
     --dataflow $ISAAC/examples/dataflow-g1-23-dex1-isaac-controllers-record.yml --workdir $W/studio \
     --cloud-url http://127.0.0.1:18080
   ```

   这是文档里 S1/S2 的 `stack` 命令，只把 `--dataflow` 换成手柄数据流。**这个组合还没有跑过**；失败就问工程人员。
   起来以后它写 `$W/studio/stack.json`，Studio 要填的值都在里面。
5. **Studio**：`XMODIFIERS=@im=none target/release/dorobot-flex`。进入 **任务编排 / Orchestration**，一直停在这一页。填写：

   | 字段 | 填写 |
   |---|---|
   | `Cloud URL (http://localhost:8080)` | `http://127.0.0.1:18080` |
   | `Cloud Bearer token` | `dev_admin_s1_token` |
   | `Project (optional)` | `s1` |
   | `Device ID` | `g1-shelf-sim`（`stack.json` 的 `device_id`） |
   | `Zenoh endpoint (tcp/localhost:7447)` | `tcp/127.0.0.1:17447`（`zenoh_endpoint`） |
   | `ARP gateway (ws://localhost:9000)` | `ws://127.0.0.1:19010/execution/v1`（`ws_url`） |
   | `ARP Bearer token` | `stack.json` 的 `token`（每次 `stack` 重新生成） |
   | `ARP robot ID (defaults to device ID)` | `g1-shelf-sim`（`robot_id`） |
   | 模式下拉框 | `sim` |
   | `XR source ID (optional)` | 留空 |

6. **头显**：照[进入头显页面](#进入头显页面)打开页面、进入 VR。
7. **Studio**：`Load Tasks` → 选任务 → `Claim / Resume Task` → `Connect Telemetry` → `Connect Robot` → `Claim Control` →
   `Stand / Reset` → 等倒计时结束 → 操作员面朝前方站定、两个 Grip 都松开 → `Calibrate XR` → `Enable Teleop` → 等到 `Following`。
8. 看 `E-Stop` 旁边那一行：应当是 `Release stop: on`（中文界面 `松开即停：开`）。显示 OFF 时，松开 Grip 手臂不会停，照旧走完到最后目标的路。
9. **录制**：短按右 A（或点 `Start Recording`，只在 Following 时能点）。按住 Grip 移动。先同时松开两个 Grip，再短按右 A
   → `Ready for review`。
10. **审核**：短按右 A 或点 `Keep & Upload` 保留（`Uploaded to Cloud`）。进入审核 2 秒以后按住右 B 1 秒，或点
    `Discard & Retry` 丢弃。
11. **停下以后**（左 X、`E-Stop`）：松开所有按键；头显重连过就先重新标定，再点 `Stand / Reset` 和 `Enable Teleop`。
    不需要 Disconnect 或重启。Isaac 里急停以后，松开即停一直是关的，直到这次新的 Enable。
12. **拆除**：Studio 点 `Release Control`；stack 终端按 Ctrl-C（等它打印 JSON 摘要）；bridge 断开后 Isaac 容器约 2 s 内
    自己退出；cloud 终端按 Ctrl-C。
13. **检查和导出**（cloud 还开着）：

    ```bash
    DOROBOT_CLOUD_TOKEN=dev_admin_s1_token python tools/collection/s1_measure.py episodes \
      --cloud-url http://127.0.0.1:18080 --task-id <任务编号> --min-episodes 1 --expect-source-id televuer
    DOROBOT_CLOUD_TOKEN=dev_admin_s1_token python tools/collection/s1_measure.py export \
      --cloud-url http://127.0.0.1:18080 --dataset-id <任务编号> --out <新的导出目录> --min-episodes 1
    ```

## A2 真机 G1

**真机有约束力的安全规程是 dorobot 仓库的 `docs/collection/g1-real-qa.md`。** 打印出来，逐步照做。下表只给顺序和要照做
的章节，不能代替它。

**松开即停还没有改变真机规程。** 真机上操作员继续照 §3.3 的松开规则做：松开的同时说是哪一只（"左手松开了""右手松开了"
或"都松开了"），听到安全员说那只手的"好"（"左手好""右手好"或"都好"）以后才再按它。一直这样做，直到松开即停在真机
G1 上测过、硬件负责人在 `docs/collection/g1-release-stop-measurement.md` 上签字，并且 QA 规程出了新版本、打印替换旧版。
Studio 显示 `Release stop: OFF — current procedure`（中文界面 `松开即停：关——照现行规程`），或者没有这一行时，任何
情况下都照现行规程做。

下面几条不变，本指南别处怎么写都一样：

- 安全员从通电到关机一直拿着**机器人自己的遥控器**。遥控器的阻尼或物理急停是唯一真正的安全停止；`E-Stop` 和左 X
  是软件停止，可能不起作用（速查卡、§3.3）。
- 左 X 可能不起作用，例如手柄在视野外的时候（没有测过，§8.2）。
- `E-Stop` **只用鼠标点**，在 **X11** 会话里，触摸屏关掉（§4.1、§9）。
- §3.2 的四条（包括签了字的可靠近状态）不全部满足，**谁也不进入手臂范围**。停下的手臂仍然带电。

| 步骤 | 做什么 | `g1-real-qa.md` |
|---|---|---|
| 1 | 打印，填速查卡、联系人和签字 | 速查卡、§2、§A.4 |
| 2 | 笔记本一次性安装：系统软件包、`make_cert.sh`、X11 桌面设置、`g1_doctor.py --group preinstall`（`preinstall: 23/23 passed`）、`install.sh` | §4.1 |
| 3 | gate 的口令、有线网络 | §4.2、§4.3 |
| 4 | 每次通电前的检查单 | §3.1 |
| 5 | 通电，在遥控器上让机器人站起来，给手臂拍照 | §5 |
| 6 | 五个终端；每个都设 `export DOROBOT_HEADSET=pico4_ultra`（或 `quest3`）和其他变量 | §6.1 |
| 7 | `date`；`echo $XDG_SESSION_TYPE` 必须是 `x11`；自检；本地云；router；`--group device`（`device: 9/9 passed`） | §6.2 |
| 8 | **只启动一个**数据流：`dora run dora/g1_real_collect_bringup.yml`（首次上电）或 `dora run dora/g1_real_collect.yml`（正式采集）；再 `--group started`（`started: 16/16 passed`） | §6.3 |
| 9 | Studio：`XMODIFIERS=@im=none ~/.local/share/dorobot/bin/dorobot-studio`，填字段，`Connect Robot`，`Claim Control` | §7 |
| 10 | 头显：打开页面，进入 VR，看 XR 状态行 | §8.1 |
| 11 | 第一次 Enable 之前的停止检查（鼠标点 `E-Stop`、快速按 10 次、左 X） | §9 |
| 12 | 首次上电（bring-up），再换到正式采集 | §10、§11 |
| 13 | 标定和 Enable（每次） | §10.2 |
| 14 | 布置场景、录制、审核、两条之间 | §12.1–§12.4 |
| 15 | 任何停止以后：恢复 | §13 |
| 16 | 交还手臂、停数据流、关机 | §14 |
| 17 | 检查和导出 | §12.5 |
| — | `E-Stop` 旁边的文字 | §3.4 |
| — | 排障；Studio 没了或卡住 | §15 |

## 通用：头显、按键、HUD 和 Studio

### 进入头显页面

1. 笔记本（或 Isaac 主机）和头显连同一个 Wi-Fi；两个手柄都打开、拿在手里。打开网页之前，操作员念出头显型号、系统版本
   和浏览器版本，安全员记下。
2. 打开 `make_cert.sh` 最后一行打印的地址（`headset: https://…`）。`?ws=` 那一段不能少：没有它页面能打开，但永远连不上
   websocket。

   ```text
   https://<笔记本 Wi-Fi IP>:8012/?ws=wss://<笔记本 Wi-Fi IP>:8012
   ```

3. 第一次会提示证书不受信任，手动接受。数据流每次重启后，都要重新加载页面。
4. 点页面上进入 VR 的按钮。Quest 3 上以前看到的是 "Enter VR"；**PICO 上的文字还没有看过**，记下来。
5. Studio 的 XR 状态行应当是 `televuer · Ok · …`。还是 `Waiting for XR tracking` 或出现 `Lost`，就重新加载页面，两个手柄
   都放到眼前。

重新加载页面、退出过 VR、断线重连、摘下过头显、重置过视角：都要重新标定，不管 Studio 显示什么。Enable 期间不要重置视角（§8.4）。

### 手柄按键

| 按键 | 作用 | 说明 |
|---|---|---|
| 左 X | 停止 | 按下就停，松开不会恢复。按的同时说"停"。可能不起作用，例如手柄在视野外的时候（没有测过） |
| 左、右 Grip | 离合：按住时同一侧手臂跟随 | 按下的瞬间手臂不会跳。不管有没有在录制，按着就会动。松开以后怎样，见[松开即停](#松开即停) |
| 左、右扳机 | 夹爪，按到底为合上 | 只在同侧 Grip 按住时生效 |
| 右 A，短按 | 开始录制；停止录制；审核时保留并上传 | 按 0.05–0.8 秒，**松开时生效**。按太久不算 |
| 右 B，按住 1 秒 | 丢弃刚录的一条 | 只在审核状态（`REVIEW_READY`）有效，进入审核 2 秒以后按下的才算 |
| 左 Y、摇杆 | 没有功能 | |

夹着东西时，**先**把扳机按到原来的位置，再按 Grip：扳机松着，按下 Grip 的瞬间夹爪就张开。不想丢弃，手指就不要搭在 B 上。
录制状态变化后，等看到新状态再按 A 或 B。

### 头显 HUD 和拒绝提示

正式采集的 profile（Isaac 手柄和 `g1_real_collect.yml`）在头显里显示：中间是头部相机，两侧下方是左右腕相机。左上角四行
`REC`、`GATE`、`PHASE`、`ROBOT`；右上角三行 `A: REC START/STOP`、`HOLD B: DISCARD`、`X: E-STOP`。首次上电的数据流里，
头显里是真实环境，**没有任何文字**，状态全靠安全员念。

提示区最多两行。

| 头显里显示 | 意思 | 怎么做 |
|---|---|---|
| `NOT CALIBRATED: PRESS CALIBRATE XR IN STUDIO` | 这次头显连接还没有标定 | 告诉安全员，重新标定 |
| `RIGHT GRIP REFUSED: OLD ROBOT DATA`（左手是 `LEFT`） | 按下时没有新鲜的机器人测量可用 | 松开再按 |
| `RIGHT GRIP REFUSED: NO LIVE HEAD PICTURE` | 没有实时的头部画面 | 松开，等头部画面回来、上面没有标记，再按 |
| `RIGHT GRIP REFUSED: CONTROLLER JUMPED`，下一行 `RELEASE AND PRESS AGAIN`（两只手是 `LEFT+RIGHT`） | 按着 Grip 时手柄的位置突然跳了 | 松开，再按，从手柄当时的位置开始跟 |
| `RIGHT GRIP REFUSED: RELEASE AND PRESS AGAIN` | 驱动拒绝了对保持中手臂的重按（新） | 松开，再按一次 |
| `RELEASE STOP OFF` | 在 Following，但松开即停不是 on（新） | 松开 Grip 手臂不会停；照现行规程做 |
| `DISCARD REFUSED: PRESSED TOO EARLY` | 进入审核不到 2 秒就按了 B | 松开 B，等 2 秒，再按住 |
| 画面上有 `STALE`、`NO IMAGE`、`NOT LIVE`，或一片红 | 画面旧了或没有 | 马上同时松开两个 Grip（"都松开了"），告诉安全员 |
| `REC ?` 或 `GATE ?` | 没有收到新状态 | 同时松开两个 Grip；不要按 A、B |

真机上，这张表里每一种怎么做，都以 `g1-real-qa.md` §8.2–§8.3 为准（说哪一只、等谁的"好"）。

### Studio 控件

`E-Stop` 固定在 Orchestration 页面最上面，滚动时不动。它右边的文字是机器人的安全状态；真机上照 `g1-real-qa.md` §3.4
的表做。一般提示在页面最下面。

| 控件 | 作用 | 看到什么 |
|---|---|---|
| `Claim Control` / `Release Control` | 取得 / 放弃独占租约 | `Exclusive lease held` / `Connected · no lease` |
| `E-Stop` | **一按下**就停机器人；鼠标移开也收不回 | `Emergency stop active`；三秒内出现以 `Stop confirmed by the robot`（`机器人已确认停止`）开头的一行 |
| `Stand / Reset` | 解除停止、重新开始遥操（**不能**让真机站起来） | `Reset countdown · N s`。停止还没确认时被拒绝：`Emergency stop still active. The robot had not confirmed the stop yet. …` |
| `Calibrate XR` | 标定头显；操作员面朝机器人的方向站定，两个 Grip 都松开 | `televuer · Ok · Active · Calibrated (…)`；括号里的编号每次都变 |
| `Enable Teleop` | 开始遥操 | `Arm mode pending…`，然后 `… · Teleop enabled · Following` |
| `Return arm` → `Confirm return arm` | 把手臂交还机器人自己的控制器；5 秒内确认。只在机器人支持交还时显示 | `Return arm: pending`，然后 `Return arm: done`。**手臂会动。** |
| `Start Recording` / `Stop Recording` | 和右 A 一样 | `Recording · N frames · …` / `Ready for review` |
| `Keep & Upload` | 保留正在审核的一条 | `Uploading from the robot…`，然后 `Uploaded to Cloud` |
| `Discard & Retry` | 丢弃它 | `Ready to record`，以及 `Take discarded, but kept until <日期和时间>. …` 和一条找回命令 |
| `Abandon Wait` | 不再等录制器没有结束的那一条。出现 `The recorder has not ended the take. …` 之前是灰的（停止以后约 5 秒） | `The take isn't confirmed as saved: …` |
| `Retry Recorder Command` | 再向录制器发一次 | |
| 松开即停那一行，在安全状态行下面 | 松开 Grip 手臂停不停 | `Release stop: on`、`Release stop: OFF — current procedure` 或 `Release stop: OFF (pending: <原因>)`；中文界面是 `松开即停：开`、`松开即停：关——照现行规程` 或 `松开即停：关（待定：<原因>）`（原因照 gate 发来的原文） |

确认恢复和停止不是一回事：Studio 显示
`Feedback recovered — click E-Stop (press and let go) to re-confirm, then Stand / Reset` 时，确认要用鼠标在 `E-Stop` 上完整
点一下（在按钮上按下再松开）。键盘和左 X 不能确认。

只有 `Return arm` 会交还手臂。停止、故障、断线、`Stand / Reset`、`Release Control` 都不会交还。真机上每次交还都照
`g1-real-qa.md` §14.1 做。

# 第二部分：预期行为

## 这一版的新行为

### 松开即停

| 你会注意到 | 为什么 |
|---|---|
| 松开 Grip，那只手臂减速（A = 40 rad/s²）、停住并保持，不再走完到最后目标的路 | 操作员已经松手的目标，手臂不应当继续往那里走 |
| 下一次按 Grip，从手臂当前的位置开始跟 | 不再追赶旧目标 |
| 新目标和保持的位置在任何一个关节上差超过 0.1 rad，重按被拒绝，头显显示 `RIGHT GRIP REFUSED: RELEASE AND PRESS AGAIN`（或 `LEFT`） | 离保持的姿势太远就接上，手臂会猛动 |
| Studio 在 `E-Stop` 旁边安全状态行下面显示 `Release stop: on`；否则是 `Release stop: OFF — current procedure` 或 `Release stop: OFF (pending: <原因>)` | 操作员要知道这次会话照哪条规则做 |
| 收到新鲜的 "on" 之前一直显示 OFF（gate 的第一条消息到来之前也是） | 过期的状态绝不能显示成有保护 |
| Following 时，gate 只要没有说 "on"，头显就显示 `RELEASE STOP OFF` | 操作员不看 Studio 也知道 |
| 只对帧里带 xr_teleop 松开字段的会话生效；其他会话照旧 | 旧的发送端保持测过的行为 |
| Isaac：急停以后松开即停一直是关的，直到新的一次 `Enable Teleop` | 急停结束了这个会话，只有新的 Enable 才开始新会话 |
| 左 X 和 `E-Stop` 不变 | 不在这次改动范围里 |
| 录制器保存松开会话的历史和每只手臂的事件；`tools/collection/release_report.py` 从录制里量出每一次停止 | 工程人员事后能核对每一次停止，给现场实测签字 |

**建议，等负责人决定：** 松开 Grip 以后手保持不动，约 0.35 s 内不要再按。HELD 以后不久被接受的重按，会朝手臂还在滞后的
测量位置接上，可能猛动一下。这还不是规则。

### P5 的其他行为

| 你会注意到 | 为什么 |
|---|---|
| `E-Stop` **一按下**就停；确认恢复仍要完整点一下（在按钮上按下再松开） | 停止绝不依赖点完；恢复绝不能来自误触 |
| `E-Stop` 固定在滚动页面之外，旁边的文字说明机器人处于什么状态，例如只有那一次停止有了证据才显示 `Stop confirmed by the robot` | 安全员只看一个地方 |
| 头部画面不是实时的（`RIGHT GRIP REFUSED: NO LIVE HEAD PICTURE`，左手是 `LEFT`），或机器人数据旧了（`RIGHT GRIP REFUSED: OLD ROBOT DATA`），新的 Grip 不生效 | 操作员必须看得到手臂会怎样动 |
| 手柄跳变保护：按着 Grip 时，位姿比上一次有效位姿移动超过 5 cm + 3 m/s × 间隔时间（最多算 40 ms，即最多 17 cm），或转过 60° 以上，这只手臂停止跟随（`CONTROLLER JUMPED`）。阈值在 R1 之前是暂定的 | 头显重新找到手柄或重置视角，不能带动手臂 |
| 真机：驱动的活动范围盒对每只手腕分别判断；盒底在髋平面下 3 cm；被盒挡住过的手臂每个关节最快 0.3 rad/s 追上 | 手腕不会低于能到的底面，放开以后也不会猛冲 |
| 真机：离开允许的运动模式是故障，停止清除不了：`Robot left the allowed motion mode — …`，没有恢复提示 | 机器人自己的控制器已经接管；只有完整重新开始（`g1-real-qa.md` §A.7）是安全的 |
| 只有显式交还：`Return arm`，5 秒内再点 `Confirm return arm` | 不会意外交还 |
| 丢了的停止会重发，最快每 200 ms 一次 | 丢一条消息不能丢掉一次停止 |
| 丢弃的录制保留 7 天，然后删除：`Take discarded, but kept until <日期和时间>. …` | 丢错了可以找回（`python -m dorobot.pipeline.discarded restore <uuid>`） |
| 右 B 只在进入审核 2 秒以后才算（`DISCARD REFUSED: PRESSED TOO EARLY`） | 给上一个状态的按键不会丢掉新录的一条 |
| `The recorder has not ended the take. …` 出现之前 `Abandon Wait` 是灰的（停止以后约 5 秒）；后来又交回的那一条会写明 | 只在录制器没了时才放弃等待 |
| 录下的 `action` 是 gate 转发的目标（`action_definition` 为 `gate_forwarded`）；操作员的 XR 意图在 `meta/dorobot_trace.json` 的 `intent` 里 | 数据和机器人收到的命令一致，意图另外保存 |
| 必须设 `DOROBOT_HEADSET=pico4_ultra` 或 `quest3`；不设，录制器拒绝录制（`collection_meta_invalid:…`） | 每一条都记下是哪种头显录的 |
| 头显新连接、退出 VR 再进入，都会让标定作废（`NOT CALIBRATED: PRESS CALIBRATE XR IN STUDIO`） | 坐标系可能动过 |
| 真机笔记本：`g1_doctor.py` 分 `preinstall`（23 项）、`device`（9 项）、`started`（16 项）三组；X11 会话、触摸屏关掉、不休眠 | `E-Stop` 一直在屏幕上，只用鼠标点 |
| 真机：不设 `G1_FSM_ALLOWLIST`，每次 Enable 都被拒绝（`Arm mode refused (fsm_allowlist_empty)`） | R1 测出允许的模式之前不接管手臂 |

## 还没有验证的和已知局限

- **还没有在真 PICO 4 头显上、带头显的 Isaac 里、或真机 G1 上跑过。** 每一步和屏幕文字都取自代码和软件测试。
- **H0**（每种头显的页面检查，`g1-real-qa.md` §A.5）还没有做，PICO 4 Ultra 和 Quest 3 要分开做。PICO 上进入 VR 的按钮文字
  还没有看过。
- **松开即停还没有在真机 G1 上测过。** `g1-release-stop-measurement.md` 没有签字，所以真机规程不变。上面所有速度和距离都是
  指令值。
- **待决定：HELD 以后不久的重按。** 被接受的重按朝滞后的测量位置接上（指令 0.29–0.60 m/s）。负责人还没有决定怎样改；见上面的建议。
- **晚到帧下的腕部值：** 端到端测试里有晚到帧时，锁存以后腕部多走了 4.76 cm，对应的腕部值是 4.5 cm（关节界守住了）。
  现场实测时测量并决定。
- 手柄没有位姿（在视野外）时，左 X 可能不起作用；没有测过。
- 手柄跳变的阈值在 R1 之前是暂定的。
- 交还时手臂动多少、遥控器阻尼以后手臂会怎样，都还没有测过（`g1-real-qa.md` §A.4、TC-16）。
- A1：手柄数据流还没有用 `s1_measure.py stack` 启动过，它的云任务怎样建也还没有文档。
