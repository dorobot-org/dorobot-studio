# Native Studio runtime

Studio launches `dorobot-nano-runtime` for Nano. The executable supervises a native Dora
1.1.0 graph; it does not invoke Python, uv, OpenCV or the AISLE Python package.

Simulation graph:

```text
gamepad → control → guard → Nexus simulation → recorder
                                   └───────→ preview → Studio
```

The room, nominal camera mounts and control behavior are ported from Studio's
AISLE Nano integration. The GPU physics/rendering engine is the same pinned
Dimforge Nexus revision used by RC.1. Source provenance and licenses are under
`vendor/` and `notices/`. The small pinned source subset avoids fetching upstream
media and keeps shader build dependencies consistent. Physics engine source is
unchanged except for a read-only contact-plan buffer accessor used by the active
contact audit; vendor workspace membership and local dependency patches are adjusted.

Studio and the Nano runtime use Rust for the application, nodes, serial
control and recording. Video codecs use dynamically linked FFmpeg. On macOS
the app also uses Metal and AVFoundation.

For Nano right-arm control and recording from a calibrated leader or F710, see the [right-arm teleoperation guide](../docs/NANO_RIGHT_ARM_TELEOP.md).

## Build

Requires Rust, cargo-gpu 0.10.0, Xcode command-line tools, pkg-config and FFmpeg
8.0.3 headers/libraries built with `tools/release/build_ffmpeg.sh`. The pinned
SPIR-V 0.10 shader compiler uses nightly-2026-07-03 with rustc-dev, rust-src and
llvm-tools. Install its build toolchain before an offline release build:

```sh
cargo install cargo-gpu --version 0.10.0 --locked --no-default-features
cargo gpu install --shader-crate runtime/vendor/vortx/vortx-shaders \
  --auto-install-rust-toolchain
PKG_CONFIG_PATH=/tmp/dorobot-rc-ffmpeg/lib/pkgconfig \
  cargo build --manifest-path runtime/Cargo.toml --release --locked
```

The runtime has its own Cargo workspace so Nexus/GPU dependencies do not change
Makepad's JIT dependency pins. Development Studio finds
`runtime/target/release/dorobot-nano-runtime`; `DOROBOT_NATIVE_RUNTIME` overrides
that location. Put native `dora` beside the executable, on PATH, or select it
with `DOROBOT_DORA`. Installed Studio resolves both inside its relocated bundle.

The CLI must report exactly `dora-cli 1.1.0` (`protocol::DORA_CLI`); the
supervisor refuses anything else, because a mismatched CLI fails on the node
protocol while the run still looks like it started. The Python workflows here
(`robots/adora_nano_feetech/run.py`, `tools/aisle-validation/`) pin their own
Dora 1.0.1 and read `PATH`, so a machine running both needs `DOROBOT_DORA`
pointing at the 1.1.0 binary rather than a single `dora` that satisfies one side.

The SO-101 workflow uses the separate `dorobot-so101-session` binary from the
same runtime workspace. It loads the SO-101 URDF and the cube-to-plate scene on
Nexus. It samples the front RGB camera, joint targets and measured positions
every five physics ticks. The Studio backend starts this runner via the local
LeRobot worker in `tools/nexus_workflow/`. Development Studio looks in
`runtime/target/release`; set `DOROBOT_SO101_RUNTIME` when using another target
directory. See the [Studio workflow](../docs/PLUGINS.md#so-101-nexus-采集训练和推理).

```sh
runtime/target/release/dorobot-nano-runtime sim \
  --model data/adora_nano/adora_nano.urdf \
  --output /tmp/new-nano-session --socket /tmp/new-nano.sock
```

`base --mock --self-test` exercises the same byte-level Feetech packet and ACK
handling as the real base without opening a serial device. Self-test is rejected
for a real base. Real Nano support remains limited to the supplied wheel driver;
no arm/head feedback or physical Nano camera implementation is fabricated.

## Data and shutdown

Preview sends the existing length-prefixed JSON/BGRA protocol over a local Unix
socket. Its bounded latest-frame slot may drop preview frames. The independent
recorder validates a contiguous sequence and waits for the producer's final
frame count before committing the dataset.

A saved episode contains three MPEG-4 videos, measured 17-joint state and motor
targets, scene transforms, and lossless NPZ RGB/depth/segmentation/pose samples.
Camera sampling remains 5 Hz of simulation time. Raw samples retain their source
physics clock. Manual task success is explicitly unevaluated.

## AISLE autonomous Nano experiments

The `aisle-node` subcommand is an experimental simulator adapter launched by
AISLE's native `aisle-nano rollout` supervisor. It loads a supplied furnished
scene and connects typed Arrow RGB/depth, camera transforms and measured joint
state to AISLE's Rust perception/IK policy. A separate guard supplies the only
motion input; an independent judge receives object/contact truth. The complete
robot rollout uses Rust and Dora 1.1.0.

Use AISLE's `feat/nano-rust-indoor` branch and its `docs/nano-native.md` guide.
Supply this checkout's `data/adora_nano/adora_nano.urdf`, the built native runtime,
and Dora CLI 1.1.0 to the AISLE launcher. `aisle-node` itself expects the generated
Dora environment and is not a standalone command to drive physical hardware.

Each observation waits for a guarded command and judge acknowledgement. Missing
messages retry the immutable observation without another physics step. The
adapter applies URDF effort limits, bounds arm position-target lead to 0.10 rad,
and resets wheel targets to measured angles each observation so stalled commands
cannot accumulate. Contact auditing uses active GPU slots only; both-finger
contact must occur in the same physics step.

Each run exposes `preview.sock` and saves a Studio-compatible `dataset/` with all
three cameras. `capture-result.json` reports capture completion, with task success
left null. AISLE adds `meta/aisle-result.json` and provenance after checking the
independent judgment, capture acknowledgement and normal Dora exit. The root
`rollout.json` is the authoritative combined outcome. Self-collision remains
disabled; the symmetric arm model and camera calibration are simulation assumptions.

L1 release, disconnected/stale input and reordered commands are guarded. A
physical Feetech worker has a separate watchdog thread, Studio lease and process
heartbeat. Every write requires a valid ACK; stopping attempts zero-speed and
torque-disable on all three motors even when one fails. SO-100/101 capture also
has a separate follower watchdog and stores the limited action actually sent.

Build and acceptance scripts may use the builder's Python; no Python executable,
package or source is included in the application bundle. The relocated bundle
acceptance test explicitly denies Python execution.
