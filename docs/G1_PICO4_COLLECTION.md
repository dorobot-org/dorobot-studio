# G1 + PICO 4 controller collection: operator guide

[中文操作指南](G1_PICO4_COLLECTION_ZH.md)

This guide is for QA operators and engineers who collect data with a **PICO 4 Ultra** and its two
controllers (Quest 3 controllers use the same code) on the **Unitree G1-23 with two Dex1-1 grippers**,
(A1) in Isaac Sim and (A2) on the real robot. Studio is the safety and control console. Part 1 gives the
steps. Part 2 lists what is new in this version (P5 plus stop on Grip release) and what has not been
verified yet.

**Version described.** Four branches, each stacked on its P5 pull request:

| Repository | Branch | Pull request | Stacked on |
|---|---|---|---|
| dorobot-studio | `feat/studio-stop-on-release` | dorobot-studio#129 | #126 |
| dorobot | `feat/stop-on-release` | dorobot#43 | #40 |
| unitree-g1-dora-node (driver) | `feat/rnc1-stop-on-release` | unitree-g1-dora-node#3 | #2 |
| dora-isaac-sim-ucx | `feat/g1-stop-on-release` | dora-isaac-sim-ucx#4 | #3 |

> **Real robot: the binding procedure is `docs/collection/g1-real-qa.md` in the dorobot repository**
> (Chinese, "真机 G1 采集：QA 测试规程"). This guide does not replace it. Where they differ, follow
> `g1-real-qa.md`. It has **not** been shortened for stop on Grip release yet (see [A2](#a2-real-g1)).

## Contents

- Part 1: [A1 Isaac Sim](#a1-isaac-sim) · [A2 Real G1](#a2-real-g1) · [Shared: headset, buttons, HUD and Studio](#shared-headset-buttons-hud-and-studio)
- Part 2: [What is new in this version](#what-is-new-in-this-version) · [Not verified yet and known limits](#not-verified-yet-and-known-limits)

# Part 1: How to use it

## A1 Isaac Sim

The dataflow is `examples/dataflow-g1-23-dex1-isaac-controllers-record.yml` in the dora-isaac-sim-ucx
repository. It is the hand-tracking S2 dataflow with the controller profile
`unitree_g1_23dof_dex1_isaac_controllers`, the three Isaac camera streams sent into the headset, and the
collection metadata on the recorder. Host setup, ports and the start order (cloud → Isaac → stack →
Studio) are the ones in `docs/collection/robot_agnostic_collection.md` and
`docs/collection/s2-isaac-quest.md` (dorobot repository).

Below, `$ISAAC` is the dora-isaac-sim-ucx checkout, `$W` the working directory of this run and `$V` the
collection venv (see those two documents for both). Run dorobot commands from the dorobot repository root.

### One-time preparation

1. Prepare the host and the collection venv as in `robot_agnostic_collection.md` ("一次性准备") and
   `s2-isaac-quest.md` ("新主机准备"). The venv needs televuer for headset input.
2. Certificate. The headset only gets WebXR on an HTTPS page. Either follow `s2-isaac-quest.md`
   "新主机准备" steps 1–2 (certificate and symlinks into `~/.config/xr_teleoperate/`), or run
   `deploy/laptop/make_cert.sh` (add `--ip <host Wi-Fi IP>` when there are several Wi-Fi addresses). Both put
   the pair where televuer looks: `~/.config/xr_teleoperate/{cert,key}.pem`. `make_cert.sh` keeps an
   existing pair as `.bak.<time>`. Regenerate when the Wi-Fi IP changes.
3. Cloud task for this dataflow: **Not documented yet — ask the engineer.** (`s2-isaac-quest.md` "启动命令"
   step 3 shows how the S2 task was created for the hand-tracking dataflow.)

### Each session

1. Check that the ports are free:

   ```bash
   ss -ltn | grep -E ':(17447|19010|18080|50008|50009|9876)\b' || echo free
   ```

2. **Cloud** (own terminal):

   ```bash
   dorobot-cloud serve --host 127.0.0.1 --port 18080 --data-dir <dir> --project s1 --seed-dev-tokens
   ```

3. **Isaac** (own terminal): `cd $ISAAC && tools/run_g1_shelf_sim.sh --play`. On the first run, build the
   scene first with `tools/run_g1_shelf_sim.sh --build-only`. Wait for
   `G1 shelf ready on UCX port 50008 (cameras on 50009). Waiting for the Dora bridge.`
   After an Isaac container exits, wait at least 60 s before starting it again.
4. **Stack** (own terminal). Set the headset first; without it the recorder refuses every episode:

   ```bash
   export DOROBOT_HEADSET=pico4_ultra     # quest3 for a Quest 3
   DOROBOT_CLOUD_TOKEN=dev_robot_device_s1_token \
   env -u PYTHONPATH -u VIRTUAL_ENV PATH="$V/bin:$PATH" $V/bin/python tools/collection/s1_measure.py stack \
     --dataflow $ISAAC/examples/dataflow-g1-23-dex1-isaac-controllers-record.yml --workdir $W/studio \
     --cloud-url http://127.0.0.1:18080
   ```

   This is the documented S1/S2 `stack` command with the controllers dataflow put in its `--dataflow`
   argument. **That combination has not been run yet**; if it fails, ask the engineer. When the stack is up
   it writes `$W/studio/stack.json`, which holds the values Studio needs.
5. **Studio**: `XMODIFIERS=@im=none target/release/dorobot-flex`. Open **任务编排 / Orchestration** and stay
   on it. Fill in:

   | Field | Value |
   |---|---|
   | `Cloud URL (http://localhost:8080)` | `http://127.0.0.1:18080` |
   | `Cloud Bearer token` | `dev_admin_s1_token` |
   | `Project (optional)` | `s1` |
   | `Device ID` | `g1-shelf-sim` (`device_id` in `stack.json`) |
   | `Zenoh endpoint (tcp/localhost:7447)` | `tcp/127.0.0.1:17447` (`zenoh_endpoint`) |
   | `ARP gateway (ws://localhost:9000)` | `ws://127.0.0.1:19010/execution/v1` (`ws_url`) |
   | `ARP Bearer token` | `token` in `stack.json` (new for every `stack`) |
   | `ARP robot ID (defaults to device ID)` | `g1-shelf-sim` (`robot_id`) |
   | Mode list | `sim` |
   | `XR source ID (optional)` | empty |

6. **Headset**: open the page and enter VR as in [Headset page access](#headset-page-access).
7. **Studio**: `Load Tasks` → pick the task → `Claim / Resume Task` → `Connect Telemetry` → `Connect Robot`
   → `Claim Control` → `Stand / Reset` → wait for the countdown → operator stands still, facing forward, both
   Grips released → `Calibrate XR` → `Enable Teleop` → wait for `Following`.
8. Check the line beside `E-Stop`: it should read `Release stop: on` (Chinese UI: `松开即停：开`). If it reads OFF, the arm does not stop
   when Grip is let go: it finishes the way to its last target, as before.
9. **Record**: short press right A (or `Start Recording`, only clickable in Following). Hold Grip to move.
   Release both Grips, then short press right A again → `Ready for review`.
10. **Review**: right A short press or `Keep & Upload` keeps it (`Uploaded to Cloud`). Right B held 1 s (from
    2 s after review began) or `Discard & Retry` discards it.
11. **After a stop** (left X, `E-Stop`): release all buttons, recalibrate if the headset reconnected, then
    `Stand / Reset` and `Enable Teleop` again. No Disconnect or restart is needed. In Isaac, stop on Grip
    release stays off after an estop until this new Enable.
12. **Tear down**: `Release Control` in Studio; Ctrl-C in the stack terminal (wait for its JSON summary); the
    Isaac container exits on its own about 2 s after the bridge disconnects; Ctrl-C in the cloud terminal.
13. **Check and export** (cloud still running):

    ```bash
    DOROBOT_CLOUD_TOKEN=dev_admin_s1_token python tools/collection/s1_measure.py episodes \
      --cloud-url http://127.0.0.1:18080 --task-id <task id> --min-episodes 1 --expect-source-id televuer
    DOROBOT_CLOUD_TOKEN=dev_admin_s1_token python tools/collection/s1_measure.py export \
      --cloud-url http://127.0.0.1:18080 --dataset-id <task id> --out <new export dir> --min-episodes 1
    ```

## A2 Real G1

**`docs/collection/g1-real-qa.md` (dorobot repository) is the binding safety procedure for the real robot.**
Print it and follow it step by step. The list below only gives the order and the section to follow; it is
not a substitute.

**Stop on Grip release does not change the real-robot procedure yet.** On the real robot the operator keeps
following the release rule of §3.3: say which hand was released ("左手松开了", "右手松开了" or "都松开了"),
and press that Grip again only after the safety officer's "OK" for that hand ("左手好", "右手好" or "都好").
This stays so until the release stop has been measured on the real G1 and the hardware owner has signed
`docs/collection/g1-release-stop-measurement.md`, and a new version of the QA procedure is printed. When
Studio shows `Release stop: OFF — current procedure` (or no such line), the current procedure applies in
every case.

Rules that do not change, whatever this guide says elsewhere:

- The safety officer holds **the robot's own remote** from power-on until the robot is off. Damping on the
  remote, or the physical emergency stop, is the only real safety stop. `E-Stop` and left X are software
  stops and may not work (quick card, §3.3).
- Left X may not work, for example when the controller is out of view (untested, §8.2).
- `E-Stop` is clicked **with the mouse only**, on an **X11** session with the touchscreen off (§4.1, §9).
- **No one enters arm reach** unless all four conditions of §3.2 hold, including the signed approach state.
  A stopped arm is still powered.

| Step | What | `g1-real-qa.md` |
|---|---|---|
| 1 | Print, fill in the quick card, contacts and signatures | Quick card, §2, §A.4 |
| 2 | One-time laptop install: system packages, `make_cert.sh`, X11 desktop setup, `g1_doctor.py --group preinstall` (`preinstall: 23/23 passed`), `install.sh` | §4.1 |
| 3 | Gate token, wired network | §4.2, §4.3 |
| 4 | Checklist before every power-on | §3.1 |
| 5 | Power on, stand up on the remote, take the arm photo | §5 |
| 6 | Five terminals; in each: `export DOROBOT_HEADSET=pico4_ultra` (or `quest3`) and the other variables | §6.1 |
| 7 | `date`; `echo $XDG_SESSION_TYPE` must be `x11`; doctor; cloud; router; `--group device` (`device: 9/9 passed`) | §6.2 |
| 8 | Start **one** dataflow: `dora run dora/g1_real_collect_bringup.yml` (first power-on) or `dora run dora/g1_real_collect.yml` (formal); then `--group started` (`started: 16/16 passed`) | §6.3 |
| 9 | Studio: `XMODIFIERS=@im=none ~/.local/share/dorobot/bin/dorobot-studio`, fields, `Connect Robot`, `Claim Control` | §7 |
| 10 | Headset: page, Enter VR, check the XR line | §8.1 |
| 11 | Stop check before the first Enable (`E-Stop` with the mouse, 10 quick presses, left X) | §9 |
| 12 | First power-on (bring-up), then switch to formal collection | §10, §11 |
| 13 | Calibrate and Enable (every time) | §10.2 |
| 14 | Scene, record, review, between takes | §12.1–§12.4 |
| 15 | After any stop: recovery | §13 |
| 16 | Hand back the arm, stop the dataflow, shut down | §14 |
| 17 | Check and export | §12.5 |
| — | Text beside `E-Stop` | §3.4 |
| — | Troubleshooting; Studio gone or frozen | §15 |

## Shared: headset, buttons, HUD and Studio

### Headset page access

1. Laptop (or Isaac host) and headset on the same Wi-Fi; both controllers on and in hand. Before opening the
   page, read out the headset model, system version and browser version; the safety officer writes them down.
2. Open the address printed on the last line of `make_cert.sh` (`headset: https://…`). The `?ws=` part is
   required: without it the page loads but never opens its websocket.

   ```text
   https://<laptop Wi-Fi IP>:8012/?ws=wss://<laptop Wi-Fi IP>:8012
   ```

3. The first time, the browser says the certificate is not trusted: accept it manually. Reload the page
   after every dataflow restart.
4. Press the page's button to enter VR. On Quest 3 it was seen as "Enter VR". **On PICO the label has not
   been seen yet**: write down what it says.
5. In Studio, the XR status line should read `televuer · Ok · …`. If it stays `Waiting for XR tracking` or
   shows `Lost`, reload the page and bring both controllers in front of the eyes.

Recalibrate after any of these, whatever Studio shows: page reloaded, VR left, reconnect, headset taken
off, view reset. Do not reset the view while enabled (§8.4).

### Controller buttons

| Button | Action | Notes |
|---|---|---|
| Left X | Stop | Stops on press; letting go does not resume. Say "停" while pressing. May not work, e.g. when the controller is out of view (untested) |
| Left / right Grip | Clutch: while held, the arm on that side follows | No jump at the press. While held, it moves whether or not recording runs. What happens on release: see [stop on Grip release](#stop-on-grip-release) |
| Left / right trigger | Gripper; fully pressed = closed | Only while the Grip on that side is held |
| Right A, short press | Start recording; stop recording; keep and upload during review | Press 0.05–0.8 s; acts **on release**. A longer press does not count |
| Right B, hold 1 s | Discard the take just recorded | Only in review (`REVIEW_READY`), pressed at least 2 s after review began |
| Left Y, sticks | No function | |

Holding an object: press the trigger back to where it was **before** pressing Grip again; with the trigger
released, the gripper opens the moment Grip is pressed. Keep fingers off B unless you mean to discard. After a
recording state change, wait to see the new state before pressing A or B.

### Headset HUD and refusal messages

With the formal profiles (Isaac controllers and `g1_real_collect.yml`) the headset shows the head camera in
the middle and the left and right wrist cameras low on each side. Top left: four lines `REC`, `GATE`,
`PHASE`, `ROBOT`. Top right: `A: REC START/STOP`, `HOLD B: DISCARD`, `X: E-STOP`. The first-power-on dataflow
shows the real surroundings and **no text**: the safety officer reads the states out.

The HUD message area holds at most two lines.

| Shown | Meaning | What to do |
|---|---|---|
| `NOT CALIBRATED: PRESS CALIBRATE XR IN STUDIO` | No calibration for this headset connection | Tell the safety officer; recalibrate |
| `RIGHT GRIP REFUSED: OLD ROBOT DATA` (`LEFT` for the left hand) | The press had no fresh robot measurement to start from | Release and press again |
| `RIGHT GRIP REFUSED: NO LIVE HEAD PICTURE` | No live head camera picture | Release; press again when the head picture is back with no marker |
| `RIGHT GRIP REFUSED: CONTROLLER JUMPED`, next line `RELEASE AND PRESS AGAIN` (`LEFT+RIGHT` for both) | The controller pose jumped while Grip was held | Release; press again; the arm follows from where the controller is then |
| `RIGHT GRIP REFUSED: RELEASE AND PRESS AGAIN` | The driver refused a re-press of a held arm (new) | Release, then press again |
| `RELEASE STOP OFF` | Following, but the release stop is not on (new) | The arm does not stop on Grip release; follow the current procedure |
| `DISCARD REFUSED: PRESSED TOO EARLY` | B pressed less than 2 s after review began | Let go of B, wait 2 s, hold it again |
| `STALE`, `NO IMAGE`, `NOT LIVE`, or all red on a picture | The picture is old or missing | Release both Grips at once ("都松开了"); tell the safety officer |
| `REC ?` or `GATE ?` | No fresh status | Release both Grips at once; do not press A or B |

On the real robot, every action in this table is bound by `g1-real-qa.md` §8.2–§8.3 (which hand to name,
whose "OK" to wait for).

### Studio controls

`E-Stop` is pinned at the top of the Orchestration page and does not scroll. The text to its right is the
robot's safety state; on the real robot, act on it with the table in `g1-real-qa.md` §3.4. General messages
appear at the bottom of the page.

| Control | What it does | What you see |
|---|---|---|
| `Claim Control` / `Release Control` | Take / give up the exclusive lease | `Exclusive lease held` / `Connected · no lease` |
| `E-Stop` | Stops the robot **when pressed**; moving the mouse away does not take it back | `Emergency stop active`; within three seconds a line starting `Stop confirmed by the robot` |
| `Stand / Reset` | Clears the stop and restarts teleop (it does **not** stand the real robot up) | `Reset countdown · N s`. Refused while the stop is unconfirmed: `Emergency stop still active. The robot had not confirmed the stop yet. …` |
| `Calibrate XR` | Calibrates the headset; operator stands still facing the robot's direction, both Grips released | `televuer · Ok · Active · Calibrated (…)`; the number in brackets changes each time |
| `Enable Teleop` | Starts teleop | `Arm mode pending…`, then `… · Teleop enabled · Following` |
| `Return arm` → `Confirm return arm` | Hands the arm back to the robot's own controller; confirm within 5 s. Shown only when the robot supports hand-back | `Return arm: pending`, then `Return arm: done`. **The arm moves.** |
| `Start Recording` / `Stop Recording` | Same as right A | `Recording · N frames · …` / `Ready for review` |
| `Keep & Upload` | Keep the take under review | `Uploading from the robot…`, then `Uploaded to Cloud` |
| `Discard & Retry` | Discard it | `Ready to record` and `Take discarded, but kept until <date and time>. …` with a recover command |
| `Abandon Wait` | Go on without a take the recorder never ended. Grey until the hint `The recorder has not ended the take. …` appears (about 5 s after the stop) | `The take isn't confirmed as saved: …` |
| `Retry Recorder Command` | Ask the recorder again | |
| Release-stop line, under the safety line | Whether the arm stops on Grip release | `Release stop: on`, `Release stop: OFF — current procedure` or `Release stop: OFF (pending: <reason>)`; Chinese UI `松开即停：开`, `松开即停：关——照现行规程` or `松开即停：关（待定：<reason>）` (the reason stays as the gate sends it) |

Confirming a recovery is different from stopping: when Studio shows
`Feedback recovered — click E-Stop (press and let go) to re-confirm, then Stand / Reset`, the confirmation is
a full mouse click on `E-Stop` (press and release on the button). The keyboard and left X cannot confirm.

Only `Return arm` hands the arm back. Stop, fault, disconnect, `Stand / Reset` and `Release Control` never do.
On the real robot, follow `g1-real-qa.md` §14.1 for every hand-back.

# Part 2: Expected behaviours

## What is new in this version

### Stop on Grip release

| What you will notice | Why |
|---|---|
| Letting go of Grip makes that arm slow down (A = 40 rad/s²), stop and hold, instead of finishing the way to its last target | A released arm should not keep moving on a target the operator has let go of |
| The next Grip press follows from where the arm is | No catch-up to the old target |
| A re-press is refused, and the headset shows `RIGHT GRIP REFUSED: RELEASE AND PRESS AGAIN` (or `LEFT`), when the new target is more than 0.1 rad from the held position on any joint | Re-engaging far from the held pose would jerk the arm |
| Studio shows `Release stop: on` under the safety line beside `E-Stop`; otherwise `Release stop: OFF — current procedure` or `Release stop: OFF (pending: <reason>)` | The operator must know which rule applies to this session |
| The line shows OFF until a fresh "on" arrives (also before the gate's first message) | A stale status must never read as protected |
| While Following, the headset shows `RELEASE STOP OFF` whenever the gate does not say "on" | The operator sees it without looking at Studio |
| It applies only to sessions whose frames carry xr_teleop's release keys; any other session behaves as before | Older senders keep their tested behaviour |
| Isaac: after an estop the release stop stays off until a new `Enable Teleop` | The estop retires the session; only a new Enable starts one |
| Left X and `E-Stop` are unchanged | They were not part of this change |
| The recorder keeps the release session history and each arm's events; `tools/collection/release_report.py` measures each stop from a recording | Engineers can check every stop afterwards and sign the field measurement |

**Recommendation, pending the owner's decision:** after releasing a Grip, keep the hand still and wait about
0.35 s before pressing again. An accepted re-press soon after the arm holds re-engages towards the arm's
lagging measured position, which can give a quick jerk. This is not a rule yet.

### Other P5 behaviours

| What you will notice | Why |
|---|---|
| `E-Stop` stops on **press**; a recovery confirmation still needs a full click (press and let go on the button) | A stop must never depend on finishing a click; a recovery must never come from a slip |
| `E-Stop` is pinned outside the scrolling page, and the text beside it says what state the robot is in, e.g. `Stop confirmed by the robot` only on evidence of that stop | The safety officer reads one place |
| No new Grip while the head picture is not live (`RIGHT GRIP REFUSED: NO LIVE HEAD PICTURE`, `LEFT` for the left hand) or the robot data is old (`RIGHT GRIP REFUSED: OLD ROBOT DATA`) | The operator must see what the arm will do |
| Controller-jump guard: while Grip is held, a pose that moves more than 5 cm + 3 m/s × the time since the last valid pose (at most 40 ms counted, so at most 17 cm), or turns more than 60°, stops that arm following (`CONTROLLER JUMPED`). Thresholds are provisional until R1 | A controller found again by the headset cameras or a re-centred view must not move the arm |
| Real G1: each wrist is held by the driver's workspace box on its own; the box floor lies 3 cm below the hip plane; an arm the box held catches up at most 0.3 rad/s per joint | No wrist below the reachable floor, and no lunge when the arm is freed |
| Real G1: leaving the allowed motion mode is a fault that a stop cannot clear: `Robot left the allowed motion mode — …`, no recovery prompt | The robot's own controller has taken over; only a full restart (`g1-real-qa.md` §A.7) is safe |
| Hand-back is explicit only: `Return arm` then `Confirm return arm` within 5 s | No hand-back by surprise |
| A lost stop is sent again, at most every 200 ms | One dropped message must not lose a stop |
| Discarded takes are kept 7 days, then deleted: `Take discarded, but kept until <date and time>. …` | A wrong discard can be recovered (`python -m dorobot.pipeline.discarded restore <uuid>`) |
| Right B counts only from 2 s after review began (`DISCARD REFUSED: PRESSED TOO EARLY`) | A press meant for the previous state does not discard the new take |
| `Abandon Wait` is grey until `The recorder has not ended the take. …` appears (about 5 s after stop); a take that comes back says so | Abandoning is for a lost recorder only |
| The recorded `action` is the gate-forwarded target (`action_definition` `gate_forwarded`); the operator's XR intent is in `meta/dorobot_trace.json` under `intent` | Data matches what the robot was told; intent is kept separately |
| `DOROBOT_HEADSET=pico4_ultra` or `quest3` is required; unset, the recorder refuses episodes (`collection_meta_invalid:…`) | Each episode records which headset made it |
| A new headset connection, or leaving and re-entering VR, ends the calibration (`NOT CALIBRATED: PRESS CALIBRATE XR IN STUDIO`) | The coordinate frame may have moved |
| Real G1 laptop: `g1_doctor.py` groups `preinstall` (23 checks), `device` (9) and `started` (16); X11 session, touchscreen off, no sleep | `E-Stop` stays on screen and is clicked with the mouse |
| Real G1: without `G1_FSM_ALLOWLIST`, every Enable is refused (`Arm mode refused (fsm_allowlist_empty)`) | No takeover before R1 has measured the allowed modes |

## Not verified yet and known limits

- **Nothing has run on a real PICO 4 headset, in Isaac with a headset, or on the real G1.** Every step and
  screen text comes from code and software tests.
- **H0** (the headset page check per device, `g1-real-qa.md` §A.5) is still to do, separately for PICO 4
  Ultra and Quest 3. PICO's "Enter VR" label has not been seen.
- **The release stop has not been measured on the real G1.** `g1-release-stop-measurement.md` is unsigned,
  so the real-robot procedure is unchanged. Every speed and distance above is a command value.
- **Open decision: re-press soon after hold.** An accepted re-press re-engages towards the lagging measured
  position (command 0.29–0.60 m/s). The owner has not decided the fix; see the recommendation above.
- **Wrist value under late frames:** in an end-to-end test with late frames, the wrist moved 4.76 cm after
  the latch, against a 4.5 cm wrist value (the joint bound held). To be measured and decided in the field.
- Left X may not work when the controller has no pose (out of view); untested.
- The controller-jump thresholds are provisional until R1.
- How far the arm moves on hand-back, and what it does after damping on the remote, have not been measured
  (`g1-real-qa.md` §A.4, TC-16).
- A1: the Isaac controllers dataflow has not been launched with `s1_measure.py stack`, and its cloud task
  setup is not documented yet.
