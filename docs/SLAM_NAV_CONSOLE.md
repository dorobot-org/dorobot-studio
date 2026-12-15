# SLAM Nav Console

Open **SLAM Nav** from Studio’s plugin sidebar for Mapping, Playback, Maps, Navigation, Evaluation, Monitor, Plugins and Settings. **Dviz** provides its own visualization, logs, node graph and navigation panels.

To use the local ROS console, open **Settings → Network & connection → Connect Nav** or set `DOROBOT_NAV_URL=http://127.0.0.1:8000` before launch.

```sh
cargo run --locked -p dorobot-flex --no-default-features -- --demo
```

In **Mapping**, select **Play demo replay** to see a synthetic corridor build up in the embedded 3D view. Use **Follow**, **Orbit**, **Top** and **Fit** to change the camera. The Map, Scan, Path and Grid toggles and point-size slider change the display for this viewport. If you open Navigation during replay, select **Switch to live navigation** to leave replay and access live controls.

## Watch a live Super-LIO run

Attach the optional `dorobot-map-preview` observer to the DORA_NAV mapping flow. It listens to `super_lio/cloud_world` and `super_lio/odom`. Use the observer’s bind address and the configured robot ID in **Mapping → Connect live**. For a Studio PC on the same network, set the observer to bind to the robot’s LAN address on port 7461, and use `tcp/<robot-ip>:7461` in Studio. [Build and configure the mapping preview observer](../runtime/nav-bridge/README.md#live-super-lio-mapping-preview)

The accumulated point cloud grows as the robot explores. The latest scan and the odometry trajectory are separate layers in the mapping frame. The observer serves the existing preview for new clients and reconnects. Super-LIO finalizes the saved PCD through the mapping flow’s normal graceful stop.

## Inspect navigation

In **Navigation**, use the shared DViz connection settings to connect to the robot’s nav bridge. The 2D map handles pose and goal selection. The adjacent 3D pane uses the same map frame and displays the latest available cloud, robot, path and goal. With a PCD configured on the nav bridge, the **Map** toggle also shows the saved 3D point cloud. [DViz connection and navigation commands](DVIZ.md)

For **Cancel goal**, set `DOROBOT_NAV_API_ENDPOINT` to the robot’s configured DORA_NAV v1 gateway and `DOROBOT_NAV_API_TOKEN_FILE` to its local token file before launching Studio. The button becomes actionable when the shared DViz connection has a single robot with a fresh active goal. Studio confirms the same robot and goal through the gateway before requesting cancellation.

Mapping start and stop controls, in-run map saving, the map and bag libraries, evaluation, monitor, extensions and Settings follow the [rollout design](superpowers/specs/2026-11-29-slam-nav-console-design.md).
