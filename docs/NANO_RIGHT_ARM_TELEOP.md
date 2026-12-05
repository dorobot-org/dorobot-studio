# Nano virtual right arm: leader teleop over the Studio Zenoh session

This feature was developed from the `feat/dviz-p2` branch of `dorobot-org/dorobot-studio` at commit [7714b6052c3d116b9bf79c201cb30ff004bab8c7](https://github.com/dorobot-org/dorobot-studio/commit/7714b6052c3d116b9bf79c201cb30ff004bab8c7).

[中文操作指南](NANO_RIGHT_ARM_TELEOP_ZH.md)

The Nano simulation can be driven by a **calibrated SO-101 master arm** or by an
**F710 gamepad**, and only the **right six joints** follow. The base, the left arm
and the head are not touched by teleop. Studio's existing **Operate → Record →
Stop → Save → Replay** wiring is unchanged; the recorded episode contains the
leader-driven motor targets and the measured joint state, exactly like a
gamepad take.

This page is the contract between the sender and the PC. The sender can be
verified on the PC alone (section [Verify without hardware](#verify-without-hardware))
before a real leader arm exists.

## Data path

```text
SO-101 leader (board or PC)                 PC · Studio
  read-only serial, deg → rad               dorobot-nano-runtime sim
        │                                      ▲
        │  Zenoh, dviz/<robot_id>/teleop/right_arm      │ teleop → right-arm targets
        ▼                                      │
  publish.py ──► bridge.py ──► teleop.sock ────┤
                                               ├─ sim → recorder → dataset
  F710 ──► publish.py ──► bridge.py ───────────┘
```

* The **leader** never receives motion commands. The sender only reads the arm
  (`bus.connect()`, never `configure()`), and closing it does not disable torque.
* The Zenoh key, robot-id naming and peer/client session style are the ones
  `runtime/nav-bridge` already uses for `dviz/<robot_id>/<entity>`.
* Recording keeps running when the leader is unplugged: the right arm holds its
  measured pose and the phase string says so.
* The local socket hop is not optional: the runtime binds a Unix datagram socket
  and never opens a Zenoh session of its own, so `bridge.py` always sits between
  Zenoh and the simulation.

## Wire contract

| Item | Value |
|---|---|
| Key expression | `dviz/<robot_id>/teleop/right_arm` |
| `robot_id` | 1–64 chars of `A-Z a-z 0-9 _ - . :`; no `/`, `*`, `?`, `#`, `$` |
| Encoding | UTF-8 JSON, one packet per sample, typically < 400 bytes |
| QoS | drop congestion (a late sample is useless; the newest one wins) |
| Direction | leader → PC only |
| Suggested rate | 30 Hz (50 Hz accepted; the PC samples the newest packet each tick) |

```json
{
  "version": 1,
  "kind": "leader_joints",
  "source": "so101-leader",
  "sequence": 41,
  "stamp_ns": 182000000000,
  "calibration": "so101-leader-v1",
  "joints": [0.02, -0.41, 0.28, -0.90, 0.00, 0.55]
}
```

| Field | Type | Required | Meaning |
|---|---|---|---|
| `version` | number | yes | must be `1` |
| `kind` | string | yes | `"leader_joints"` (absolute pose) or `"right_arm_rates"` (pad rates); anything else is rejected |
| `source` | string | no | free label, echoed into the recording phase and `progress.json` |
| `sequence` | number | yes | strictly increasing per sender session; a lower/equal value is dropped |
| `stamp_ns` | number | no | sender monotonic nanoseconds; **informational only** (no cross-host clock comparison) |
| `calibration` | string | no | free label identifying the leader calibration in force |
| `joints` | number[6] | yes* | radians, leader joint order below (`leader_joints` only) |
| `positions` | object | yes* | alternative to `joints`: `{"shoulder_pan": 0.02, ...}` with all six names |
| `rates` | number[6] | yes† | rad/s, same joint order (`right_arm_rates` only) |
| `enabled` | bool | yes† | `false` is a hold: the sample commands no motion |

\* exactly one of `joints` / `positions` must resolve all six joints.
† required in the rate form, and forbidden in the pose form — a packet mixing the
two is rejected rather than guessed at.
Values must be finite and within ±10 rad; anything else is rejected and logged.
A value inside ±10 rad but outside the Nano limits is legal on the wire; the PC
clamps it after applying the mapping.

### The rate form

A gamepad has no absolute pose to report. `"right_arm_rates"` sends six rates in
rad/s plus an enable flag instead:

```json
{"version": 1, "kind": "right_arm_rates", "source": "f710-pad",
 "sequence": 12, "enabled": true, "rates": [0.0, -0.3, 0.15, 0.0, 0.0, 0.5]}
```

The PC integrates those rates against the targets the simulation currently
holds, so a pad can never drag an arm it never commanded towards zero.
`enabled: false` is a plain hold: the sample issues no motion. A rate is clamped
to ±4 rad/s, the same bound the absolute path uses for its ramp.

**Joint order** (`control::SO101_JOINTS`), identical for the array and the object form:

1. `shoulder_pan` → `right_j1_yaw`
2. `shoulder_lift` → `right_j2_pitch`
3. `elbow_flex` → `right_j3_pitch`
4. `wrist_flex` → `right_j4_pitch`
5. `wrist_roll` → `right_j5_roll`
6. `gripper` → `right_j6_gripper`

The default mapping is identity (`target = gain * q + offset`, gain 1, offset 0)
clamped to the Nano URDF limits. A leader that does not sit at the same zero as
the Nano right arm is trimmed with a mapping file:

```json
{"gains": [1, 1, 1, 1, 1, 1], "offsets": [0.2, 0.0, 0.35, -1.0, 0.0, 0.0]}
```

### Timing, loss and reconnect

* The PC timestamps each packet on arrival with `CLOCK_MONOTONIC`.
* **250 ms** without a packet (`control::TIMEOUT_NS`) ⇒ following stops, the
  right arm holds its last target, phase becomes
  `Preview only · SO-101 leader · Right arm · Hold`, recording continues.
  Letting go of the pad is *not* this: `f710` keeps publishing, so the phase
  shows the pad's own state (`Hold L1 to move`, `L1 held · move a stick or
  D-pad`, …) instead of a timeout.
* A rate packet with `enabled: false` is a hold even while packets keep
  arriving: the right arm stops and the phase reads `… · Hold`, matching the
  `enabled: false` on the same frame of `progress.json`. Only the phase and that
  flag change — `teleop_fresh` and `controller_fresh` keep saying the link is
  alive, because it is.
* Reconnect needs no action: the next valid packet resumes following, and the
  per-joint rate bound (4 rad/s) turns the jump into a ramp from the held pose.
* Out-of-order, duplicate, malformed and out-of-limit packets are counted and
  ignored; they never move the arm.
* A sender that restarts begins again at `sequence` 0. A lower sequence is
  accepted once `now - received_at > 250 ms`, i.e. after the hold the previous
  sample is already dead; before that it is treated as a reordered packet.
* The socket is a Unix datagram path. `bind()` refuses a path that is not a
  socket, and before replacing a socket file it probes it: a live peer accepts
  the probe (a zero-length datagram, which is ignored, never counted), a dead
  file answers `ECONNREFUSED` and is removed.
* **Restarting the simulation moves the default socket.** The default is
  `$TMPDIR/dorobot-teleop-<pid>.sock`, which names the process, so a new run
  binds a new path. `bridge.py` exits on the first failed send and points at the
  new run's `config.json` (`teleop_socket`) or `scene-info.json`
  (`teleop.socket`). Give both sides a fixed `--teleop-socket` and the bridge
  reconnects by itself when the runtime comes back at that path.
* `f710` mode pins the mapper to the right arm and re-baselines only the six
  right joints when the pad is released, so the base, left arm and head keep
  their targets.

## PC side

```sh
runtime/target/release/dorobot-nano-runtime sim \
  --model data/adora_nano/adora_nano.urdf \
  --output /tmp/nano-teleop --socket /tmp/nano-teleop-sim.sock \
  --teleop so101 --teleop-socket /tmp/dorobot-teleop-demo.sock --robot-id nano-pc
```

| Flag | Default | Meaning |
|---|---|---|
| `--teleop off\|f710\|so101` | `off` | `off` keeps today's behaviour; `f710` pins the gamepad to the right arm (no mode cycling); `so101` binds the leader socket |
| `--robot-id` | `nano-pc` | `robot_id` in the key expression |
| `--teleop-socket` | `$TMPDIR/dorobot-teleop-<pid>.sock` | leader datagram path. The default is short on purpose: a Unix socket path is capped at 108 bytes (104 on macOS), and a run directory nested in a checkout pushes `<output>/teleop.sock` past it. Relative paths are resolved against the shell's directory, not the run directory |
| `--teleop-map` | identity | gain/offset file above |

The runtime has **no Zenoh flags**. It binds a Unix datagram socket and never
opens a session, so `bridge.py` owns both ends of the Zenoh hop and the
`tcp/…` endpoints belong to that tool, not to `sim`.

Studio starts the same binary: set `DOROBOT_NANO_TELEOP=so101`, optionally
`DOROBOT_NANO_ROBOT_ID` and `DOROBOT_NANO_TELEOP_MAP` before launching the app,
then **Robot control → Robot setup → Simulation → Start**. Nothing else is read
from the environment. The socket path Studio picks is in the run's
`scene-info.json` (`teleop.socket`) and in `config.json`; pass that path to
`bridge.py --socket`.
Unset variables keep today's gamepad take unchanged.

Recording is the existing flow: **Record → Stop → Save**. `progress.json` in the
run directory carries the live `teleop`, `teleop_fresh`, `teleop_sequence`,
`teleop_source`, `teleop_packets`, `teleop_rejected` and `teleop_error` fields.
The saved dataset's `meta/info.json` is a fixed LeRobot v2.1 header and does
**not** carry a `teleop` field; provenance lives in the take's `scene-info.json`
(`teleop.mode`, `robot_id`, `zenoh_key`, `socket`, `mapping`) and in
`progress.json` next to it.

## Sender

```sh
pip install eclipse-zenoh          # the Python package is `eclipse-zenoh`
pip install 'lerobot' 'evdev==1.7.1'  # only for the so101 / f710 inputs
```

`bridge.py` opens the session and the runtime reads its socket, so one
`robot_id` and one socket path must appear in every command below.

```sh
# term 2 — PC: own the session, forward to the run's socket
#   (the path the simulation reports in scene-info.json `teleop.socket`)
python3 tools/teleop_source/bridge.py --robot-id nano-pc \
  --listen tcp/127.0.0.1:7448 \
  --socket /tmp/dorobot-teleop-demo.sock

# term 3 — sender: join that session
#   scripted stand-in, 30 Hz, no hardware
python3 tools/teleop_source/publish.py --robot-id nano-pc script \
  --mode client --connect tcp/127.0.0.1:7448 --seconds 20

#   F710 on the PC, same mapping as the sim's right-arm mode
python3 tools/teleop_source/publish.py --robot-id nano-pc f710 \
  --mode client --connect tcp/127.0.0.1:7448 --device /dev/input/event5

#   real leader on a board: read-only, no register writes
python3 tools/teleop_source/publish.py --robot-id nano-pc so101 \
  --port /dev/ttyACM0 --id leader1 \
  --calibration-dir ~/.cache/huggingface/lerobot/calibration
```

A board sender omits `--connect` and runs `--mode peer --listen tcp/0.0.0.0:7447`
instead, with `bridge.py --mode client --connect tcp/<board>:7447` on the PC.
Both sides must use the same `robot_id`; a mismatch is a silent zero.

Three inputs, one wire format: `so101` reads `SO101Leader.get_action()` with
`use_degrees=True` in the config; `f710` integrates the sticks into rate packets
(hold LB to move, D-pad for J5, A/B for the gripper, Start to stop); `script`
publishes a deterministic sweep. `--calibration` is a free label echoed into the
recording, and `--teleop-map` on the PC side trims a leader that does not share
the Nano zero.

`so101` never writes to the leader. LeRobot's own `connect()` (with its
calibration checks off) calls `configure()`, which sets torque-enable and
operating mode on every servo, so the tool opens the bus directly:

```python
leader = SO101Leader(SO101LeaderConfig(port=..., id=..., calibration_dir=..., use_degrees=True))
leader.bus.connect()            # no configure(), no register writes
assert leader.is_calibrated     # the saved calibration must match
positions = leader.get_action() # a plain read per sample
leader.bus.disconnect(disable_torque=False)
```

The publisher prints one line per accepted sample at start and a final count, so
a board run and a PC run can be compared line by line.

## Verify without hardware

Three terminals, one `robot_id` (`nano-pc`) and one socket. The socket is **not**
inside the output directory by default — pass the same `--teleop-socket` to the
simulation and `--socket` to the bridge.

```sh
# term 1: simulation, right arm from the leader socket
runtime/target/release/dorobot-nano-runtime sim \
  --model data/adora_nano/adora_nano.urdf \
  --output /tmp/nano-teleop --socket /tmp/nano-teleop-sim.sock \
  --teleop so101 --teleop-socket /tmp/dorobot-teleop-demo.sock --robot-id nano-pc

# term 2: Zenoh session -> that socket
python3 tools/teleop_source/bridge.py --robot-id nano-pc \
  --listen tcp/127.0.0.1:7448 --socket /tmp/dorobot-teleop-demo.sock

# term 3: the scripted leader, as a client of term 2
python3 tools/teleop_source/publish.py --robot-id nano-pc script \
  --mode client --connect tcp/127.0.0.1:7448 --seconds 20
```

Checks, from the run directory:

```sh
jq '.teleop_source, .teleop_sequence, .teleop_fresh' /tmp/nano-teleop/progress.json
jq '.session, .teleop.mode, .teleop.robot_id' /tmp/nano-teleop/scene-info.json
```

Expected: `teleop_sequence` advances, `teleop_fresh` is `true`, `progress.json`
reports `"mode": "Right arm"` because `teleop` owns the arm, and only the
`right_j*` entries of `joints`/`targets` move. The preview phase reads
`Preview only · SO-101 leader · Right arm · Following`; stop the sender and
within 250 ms it becomes `… · Hold` while the right joints stop changing.

Pure software checks (no GPU, no Dora graph):

```sh
cargo +1.97.1 test --manifest-path runtime/Cargo.toml --locked teleop
python3 -m unittest discover -s tools/teleop_source -v
```

## Scope and limits

* Only the right six joints are commanded; the recorded targets prove it
  (`joints[6..]` of the observation stay parked).
* No policy, no autonomous grasp, no hardware follower: the SO-101 leader is
  read, the Nano right arm is simulated.
* A real leader run needs the board (`/dev/ttyACM0`, Feetech bus) and stays
  unverified until measured on that device; the PC path is verified in
  simulation only.
* Dora version provenance: the runtime records the `dora-cli` version it ran
  against (`dora_cli` in `progress.json`); a 1.0.x run must not be reported as a
  1.1.x result.

## Two Dora CLIs on one machine

The native runtime needs `dora-cli` **1.1.0** (it refuses anything else), while
the Python graphs in this repository — `robots/adora_nano_feetech/run.py` and
`tools/aisle-validation/` — pin **1.0.1** and read `dora` from `PATH`. One `PATH`
entry cannot be both, so give the runtime its own binary and leave `PATH` to the
Python side. Both commands are complete; run them in the repository root.

```sh
# A private 1.1.0 CLI, not installed on PATH.
python3 -m venv /tmp/dora-1-1
/tmp/dora-1-1/bin/pip install 'dora-rs-cli==1.1.0'
export DOROBOT_DORA=/tmp/dora-1-1/bin/dora
"$DOROBOT_DORA" --version    # must print: dora-cli 1.1.0

# PATH keeps the 1.0.1 the Python workflows check for.
dora --version               # must print: dora-cli 1.0.1
```

Studio and `dorobot-nano-runtime` use `DOROBOT_DORA`; the Python workflows keep
using `dora` and their own `dora-rs` wheel. Swap the two lines if this machine is
the other way round. If the second `dora --version` is not 1.0.1, install it
there (`uv tool install --with 'dora-rs==1.0.1' 'dora-rs-cli==1.0.1'`) — the
Python runners abort on a mismatch rather than running an untested pair.
