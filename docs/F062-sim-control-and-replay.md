# F-06.2 — Simulation Process Control, Multi-View Camera & `seek(t)` Replay (`pilot-1#20`)

Implements and verifies `TC-F06-03` simulation control, viewport camera
management, and deterministic trajectory replay with arbitrary `seek(t)` /
single-step / speed controls in DoRobot Studio (`tools/g1_workbench`).

## Scope & Added Capabilities

- **`RecordedPlayback` (`tools/g1_workbench/observation.py`)**
  - `seek(sim_time)`: `O(log N)` bisect lookup with finite-number validation and boundary clamping to `[start_time, end_time]`.
  - `seek_index(index)` & `step(delta)`: exact frame jumping and forward/backward single-stepping with synchronized `play_time`.
  - `set_speed(speed)`: validated playback speed multiplier in `[0.1, 8.0]` applied cleanly in `advance(dt)`.
- **`Runtime` & Workspace Guards (`tools/g1_workbench/runtime.py`, `business_workspaces.py`)**
  - Exposes `replay/seek` (`{"time": <float>}` or `{"index": <int>}`), `replay/step` (`{"delta": <int>}`, auto-pausing continuous playback), and `replay/speed` (`{"speed": <float>}`) over Studio's loopback HTTP API (`/api/replay/seek`, `/api/replay/step`, `/api/replay/speed`) for both `manipulation` and `rl` workspaces.
  - Supports both floating-base `RecordedPlayback` observers and fixed-base control-sequence `self.replay`.
- **Verification Suite (`tools/g1_workbench/test_f06_2_control_replay.py`)**
  - Auto-discovered by `.github/workflows/robotics-python.yml`.
  - Verifies start/pause/resume/reset (`run`/`pause`/`home`), camera orbit/follow/appearance/grid/atomic invalid rejection (`view`), repeated `seek(t)` bit-identical state restoration, forward/backward `step`, speed scaling, and workspace guards.

## Quick Verification Commands

```bash
python -m unittest tools/g1_workbench/test_f06_2_control_replay.py tools/g1_workbench/test_camera_follow.py -v
```

## What Is NOT Proven

- Unit tests validate Studio's Python runtime state machine, `RecordedPlayback` math, and camera/replay API contracts using a mock renderer.
- Live GPU/WebGPU interactive desktop GUI rendering FPS and native Rust window UI widgets require manual/GUI verification after Studio PR #111 merges.
