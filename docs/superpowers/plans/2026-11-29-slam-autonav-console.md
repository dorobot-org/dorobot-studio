# SLAM & AutoNav Console Implementation Plan

> **For agentic workers:** Use superpowers:subagent-driven-development or superpowers:executing-plans to implement the tasks in order. Each section describes an independently verifiable change.

**Goal** — Ship a native Studio workspace alongside DViz with a growing Super-LIO map and an embedded navigation viewport.

**Architecture** — Register a separate plugin and reuse the shared DViz connection for navigation. Keep 3D scene data separate from the current optional Rerun sink. Publish independent, versioned map telemetry from the mapping flow and consume it in the new workspace.

**Tech stack** — Rust, Makepad at `44d8220`, Dora node API 1.1.0 and Zenoh 1.10.2.

**Spec** — [SLAM & AutoNav Console design](../specs/2026-11-29-slam-autonav-console-design.md).

## Global constraints

- Keep the DViz plugin selectable with its existing panel IDs. New panel ID `slam_autonav_console`, plugin ID `dorobot.slam_autonav_console`.
- Build and test the workspace without the Rerun feature. Keep native UI actions tied to supported backend capabilities.
- Mapping consumes `cloud_world` and `odom` from the Super-LIO mapping flow. It observes runs and replay, and retains scenes by robot and run.
- The approved first release covers Mapping and Navigation. Lifecycle controls, other pages and loop-closure visualization follow the scope in the design.

## Review focus

- Switching among plugin views must preserve the active session. Switching to replay must prevent dispatching live commands from the new console.
- A new mapping run or revision must never display earlier run geometry. A late subscriber must see the existing map.
- Invalid coordinates and sequence gaps must not corrupt a coherent preview. Steady-state memory must stay bounded.
- Navigation should retain clouds while Rerun remains usable. Legacy display toggles must not change the new view’s layers.
- Desktop rendering needs a verified visual result as well as a headless registry test.

### Task 1 — Register the workspace

**Files** — Add `plugins/slam_autonav_console/Cargo.toml` and `src/lib.rs`. Edit the workspace manifest and lockfile, `dorobot-flex/Cargo.toml`, `dorobot-flex/src/plugins.rs` and `dorobot-flex/tests/plugins.rs`.

**Interface** — `SlamAutonavConsolePlugin` implements `StudioPlugin` with one `slam_autonav_console` workspace. The panel owns an active Mapping or Navigation page.

- [x] Add the host test `slam_autonav_console_registers_alongside_dviz` with assertions for both plugin owners, distinct roots and `mapping_tab` / `navigation_tab` controls.
- [x] Run `cargo test --locked -p dorobot-flex --no-default-features --test plugins slam_autonav_console_registers_alongside_dviz` and confirm it fails because the workspace is absent.
- [x] Register the new crate and implement independent navigation between the workspace pages. Put the shared session handle in the new panel without connecting on creation.
- [x] Regenerate the local workspace lockfile and rerun `cargo test --locked -p dorobot-flex --no-default-features --test plugins`.

### Task 2 — Embed navigation and point rendering

**Files** — `plugins/slam_autonav_console/src/{lib,viewport}.rs`, `plugins/dviz/src/{nav_scene,nav_panel,route}.rs` and the Studio plugin test.

**Interfaces** — A Makepad cloud widget accepts shared XYZ point buffers, pose and overlays. The nav panel exposes a constructor variant accepting a 3D widget in its layout so the new workspace can reuse the established command path and independent 2D view state.

- [x] Add a DViz scene test that retains XYZ data for `MapCloud` and `Cloud`, verifies Z is preserved, and verifies a malformed frame leaves the last valid cloud intact.
- [x] Retain validated buffers using `Arc` so a UI snapshot avoids copying point data. Use the existing sink separately.
- [x] Add a rendering test with two points at different Z values and verify camera projection and fit keep them on screen. Implement the color and depth pass, GPU point batching, orbit, top, fit and camera following.
- [x] Mount the cloud widget beside the existing 2D map and wire the new view’s layer controls. Test the registered panel with both views, then verify the app draws the fixture in a Linux desktop session.

### Task 3 — Publish and consume growing mapping data

**Files** — Add a mapping module to `crates/dviz-protocol`, mapping publisher code and a binary in `runtime/nav-bridge`, and a mapping client in the new plugin. Add focused transport and accumulator tests.

**Interfaces** — Mapping stream data carries robot, run, revision, sequence and frame. Delta payloads contain new voxel representatives. Snapshot queries return pages from a consistent revision and identify the sequence up to which each snapshot is current. Use the existing binary XYZ representation for point data. Mapping client yields retained scene snapshots for the viewport.

- [x] Write tests for distinct and duplicate voxels, a revision change when the point budget is reached and invalid input. Implement a bounded accumulator that coarsens the preview and retains later areas.
- [x] Write loopback tests for live updates, joining after the first update, recovering a gap and resetting between runs. Implement incremental publication and snapshot queries without pausing the Dora input stream.
- [x] Add a read-only Dora node consuming `cloud_world` and `odom`, and a deterministic replay source for Studio without hardware. Reset or reject mismatched revisions and frames in the desktop client.
- [x] Bind Mapping’s native viewport to map, scan, trajectory and grid controls and render source, stream age and point count. Add a replay test showing growth and a clean reset.

### Task 4 — Verify rollout behavior

**Files** — Desktop host tests, DViz scene tests, the publisher’s tests and the new plugin’s integration notes.

- [x] Run the plugin, protocol and nav bridge test suites with their checked-in lockfiles.
- [x] Build `dorobot-flex` without default features. Open the native workspace, exercise both views, and switch back to DViz with the same nav session.
- [x] Run the desktop deterministic replay and check that geometry grows. Exercise the 55,000-point navigation workload in Studio and measure the native viewport with the standalone performance fixture.
- [ ] Run the Tracer integration bag and measure odometry overhead on Orin when it is available for offline replay. The live navigation stack was active during this rollout check.
- [x] Document the opt-in mapping input wiring, connection settings and supported controls. Record any steps that require the robot or a graphics backend unavailable to the test session.
