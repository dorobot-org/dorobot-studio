# SLAM & AutoNav Console

## Intent

Add a native SLAM & AutoNav Console plugin to DoRobot Studio. Operators should be able to watch a map grow while Super-LIO runs on Orin, inspect the latest scan against that map, and use the reference console’s navigation and debugging workflows from the desktop. The new plugin appears alongside DViz during rollout. Each plugin owns its own pages and view preferences, and both use Studio’s navigation connection and commands.

The reference is [SLAM and AutoNav Console v0.6.0](https://github.com/Leonhart999/slam-autonav-console/tree/be6a5c27890f0fe268c326c7952c3ce8c0c84c78). Use its page order, control labels and underlying interactions as the parity baseline. The control audit covers the core console, Settings and bundled extensions. The source revision above defines the reference when the online demo or marketplace changes.

## Approaches

| Approach | Tradeoff |
| --- | --- |
| Separate native Studio plugin | Selected. Operators can try the new workspace and return to DViz from the Studio sidebar. The plugins can share the robot connection while evolving their interfaces independently. |
| Replace DViz pages in place | Uses fewer sidebar entries. Every change to the page layout reaches existing DViz users immediately, which makes side-by-side comparison during rollout harder. |

Use Makepad’s offscreen color and depth passes for the embedded LiDAR view. Studio’s vendored URDF widget provides a working example of compositing a 3D pass into a widget inside the desktop window. A `wgpu` or `three-d` renderer would require a separate graphics interop path. Revisit that choice if the native implementation misses measured rendering targets. [Existing Studio render pass](../../../vendor/makepad-urdf-player/src/robot_view.rs)

## Plugin and desktop layout

Register a Rust `StudioPlugin` in `dorobot-flex` with the proposed descriptor ID `dorobot.slam_autonav_console`, display name **SLAM & AutoNav Console**, and one workspace panel. The workspace has an internal sidebar with Mapping, Playback, Maps, Navigation, Evaluation, Monitor and Plugins. Settings opens its own section menu. Keep camera and page state while switching within the workspace. Use Studio’s current theme, localization, native file dialogs and keyboard handling. Reuse Makepad’s layout conventions for the central viewport, the inspector on the right and the status strip.

Ship Mapping and Navigation as the initial release. Add other destinations as their workflows become usable. The reference control audit is the parity checklist for the full rollout, including optional capabilities gated by the selected source. The first release focuses on growing-map inspection and the current navigation actions. Loop-closure correction visualization is out of scope.

### Mapping

The main viewport displays the accumulated, height-colored map with separate toggles for live scan, estimated path and grid. Add Follow, Orbit, Top, Fit and point size controls. Show run state, source, cloud and odometry rates, map size and last update. Render a source-provided reference trajectory when available. The right inspector shows the active Super-LIO profile and mapping state.

The first release observes an existing live mapping run or a replay. The mapping launcher passes the run ID, profile and frame to the publisher. The publisher reports its active configuration identity, source rates and stream health. Studio shows the last observed metadata with a stale indicator when the stream ends. A later integration adds explicit mapping start, stop, saved artifact discovery and save through a DORA_NAV lifecycle service. On Orin, graceful stop currently finalizes the PCD. The reference’s in-run Save map action requires a snapshot or export operation with an acknowledgement from the mapping service.

### Navigation

Show the 2D occupancy map with costmap, robot, path, scan and goal on the left. Show the embedded 3D cloud with grid, current scan, robot and paths on the right. The 2D pane owns initial-pose and goal selection. Keep E-STOP, Disarm, connection and command acknowledgement easy to reach. Bind motion commands to the existing DViz command policy. The inspector shows robot and localization state, command results and applicable layer toggles. Wire Cancel to an explicitly configured DORA_NAV v1 gateway after an authenticated status query identifies the same robot. Local costmap, configured planner choices, waypoint missions and simulation controls each require the corresponding source capability. [DViz navigation panel](../../../plugins/dviz/src/nav_panel.rs)

## Connection and state

Reuse the process-wide `DvizSession` for nav data, logs, graph and command receipts. Connection settings are shared between the two plugins. Explicit Connect or Disconnect applies to that shared connection, and switching pages or plugins leaves the connection active. Use Studio-owned view state for layer toggles and cameras so toggling a layer in the new console does not affect the legacy viewer. Rendering both interfaces must preserve the Rerun sink when it is active. Feed the new renderer from retained, validated scene snapshots rather than replacing the sink. [DViz session API](../../../plugins/dviz/src/session.rs)

Keep rendering state keyed by selected robot, connection generation and, for mapping, run ID. The new workspace shows one source at a time. Live uses the shared DViz session. Replay uses an isolated preview source and exposes read-only scene controls. In Live, current DViz rules still govern command routing. Pose, goal and Cancel require a single unambiguous robot and valid status. E-STOP and Disarm retain their existing broadcast to robots on the shared live connection. Clear the prior scene when the operator selects another source or the robot begins another mapping run. Show a disconnected or stale state while data is unavailable. Graphics work belongs on the Makepad thread and transport I/O stays on its existing background path.

## Live map stream

Implement the publisher under Studio’s `runtime/` workspace, where Studio already owns the protocol and nav bridge. DORA_NAV’s generated mapping flow wires it in as an opt-in observer. Use the Tracer Mini profile on AGX Orin at DORA_NAV revision `fd2441126d87b9b65d5d805af220b47cb69f52a9` as the initial integration baseline. Pair the new desktop with the new publisher for live mapping. Older nav bridges continue to provide their supported nav layers to either plugin.

The publisher consumes Super-LIO’s `cloud_world` and `odom`. The first is a registered scan in the mapping frame and the second is the associated robot pose. Maintain a voxelized preview on Orin. Send new voxel batches, current scan and trajectory updates over versioned Zenoh topics. Keep the display representation bounded with a configurable voxel size and point budget. When the budget is reached, consolidate to a coarser preview and publish a new map revision, so later areas can still appear. Start desktop stress testing at 100,000 preview points and adjust based on measurements.

The publisher identifies the robot, run, map revision, frame, and update sequence. Serve paged snapshots for mid-run joins, reconnects and missing updates. A snapshot identifies its sequence and revision. Studio applies buffered updates newer than that sequence for the same run and revision, and requests another snapshot when continuity cannot be restored. Use the current binary XYZ point encoding where applicable. Show the displayed point budget and stream age alongside status. Keep registered scans and trajectories in their source frame. Navigation’s saved-map frame may differ and does not imply an alignment between runs.

In Makepad, display the latest scene as depth-tested, batched point sprites, plus a simple grid and optional robot, goal and path geometry. Reuse unchanged point buffers on camera movement. Redraw on camera or scene changes and release widget resources when its view is suspended. Begin with an automated replay and confirm behavior with Orin’s mapping publisher after the desktop path works.

## Remaining workflow parity

| Destination | Behavior and integration |
| --- | --- |
| Playback | Bag discovery and import, sensor setup, time ranges, speed, transport, raw scan capture and recorded mapping. Use a replay runner that emits the same scene contract as live mapping. |
| Maps | Map catalogue, occupancy and PCD import, paired previews, grid editing, regridding, metadata, trash and navigation handoff. Treat derived maps as separate versions. |
| Evaluation | Run selection, batch workflows, trajectory comparison, charts, results, export and trash. Back these actions with recorded runs, jobs and artifact storage. |
| Monitor | Node graph, logs, topic rates, frame health and process status. Adapt the DViz telemetry, then add source-specific diagnostics and lifecycle controls. |
| Plugins | Installed tools, catalogue, settings, install history and the five bundled extensions’ workflows. Port each extension against its own services. |
| Settings | General, Data & storage, Experiment defaults, Teleop & safety, Network & connection, and About. Report supported profile values and capabilities from the active backend. |

## Acceptance

Use the current Linux Studio PC with its NVIDIA GeForce RTX 5090 for the desktop benchmark and the AGX Orin for integration. CI uses a small deterministic synthetic replay for scene growth and snapshot recovery. Use the existing Tracer bag `map_20261121_211128` on Orin to exercise Super-LIO and the publisher end to end. The bag is already the default for the nav replay runner. [Nav replay runner](../../../runtime/nav-bridge/tests/replay/run_replay.sh)

1. Studio opens the new plugin and both existing DViz pages from its sidebar. Switching views preserves the shared connection and keeps each pane’s preferences independent. The new view works with a Studio build that omits the Rerun feature.
2. On the desktop PC, a known replay grows the map over time. Live scan, path and camera controls respond while updates arrive. An operator joining halfway through sees previously mapped areas. Disconnect, reconnect and a restarted mapping run each show coherent state.
3. The embedded 2D and 3D navigation overlays align in a recorded run. Existing pose and goal requests, E-STOP, and Disarm retain their established behavior in the command simulator. Validate Cancel with the matching DORA_NAV gateway before enabling it in the panel.
4. Measure frame time, memory and point count with 50,000 nav map points and 5,000 live points at 5 Hz. Aim for a 95th-percentile desktop frame time of 33 ms or less while orbiting. Run the same measurements with mapping at the preview budget and through a revision change. Compare steady-state memory before and after reconnects and mapping resets to verify that old scenes are released.
5. Compare Orin’s odometry rate with and without the publisher against the same recorded input. Use a 5% rate-drop ceiling as the provisional budget. After the desktop replay check, repeat live-map observation while the operator runs mapping and check frame alignment, scene growth and snapshot recovery.
