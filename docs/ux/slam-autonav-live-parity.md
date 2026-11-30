# Live AutoNav and Studio workflow comparison

Compared the running AutoNav console at `http://127.0.0.1:8000` with Studio's SLAM & AutoNav plugin. The service identifies itself as AutoNav 0.6.0 on ROS 2 Humble. During the comparison, Gazebo's office world and FAST-LIO2 were running. The service had no saved maps, bags or evaluation records. Its plugin list contained five installed extensions.

Studio's native pages use the AutoNav ROS service when connected. The host can still open the native DViz and Zenoh sources by disconnecting AutoNav. File and command operations use the active service, and Navigation has a separate ROS command path. No server runs are started or stopped when the source changes.

## Menu audit

| Menu | Controls in the live console that Studio was missing | Studio integration |
| --- | --- | --- |
| 01 Mapping | World selection and simulation lifecycle, SLAM profile and parameters, live timing and map statistics, teleop, waypoint loop and map saving | Reads the live WebSocket cloud and trajectory. Imports local SDF or ZIP scenes, selects a world and SLAM profile, edits supported parameters, starts or stops the stacks, drives the Mapping simulator with hold-to-drive controls or preset waypoint routes, and saves named maps. |
| 02 Playback | ROS bag catalogue, upload and recycle bin, SLAM setup, start/end range, pause, rate, raw scans and map saving | Lists service bags, uploads a local rosbag2 folder, recycles and restores bags, configures SLAM, starts playback with a range and rate, pauses and stops, and uses the service's raw-scan and save-map options. |
| 03 Maps | Saved-map catalogue, import, recycle bin, detail and files, paired map views, grid editing and projection | Loads saved maps and their occupancy grid and point cloud, imports YAML and image pairs or PCD files, shows metadata and file totals, recycles and restores maps, edits grid cells with occupied/free/unknown brushes, previews and saves a projected grid, and hands the selected map to Navigation. Grid edits save as a new map. |
| 04 Navigation | Saved-map selection, simulation start/stop/restart, Nav2 start/stop, variants and localizers, costmaps, pose, path, goal, speed, cancellation and waypoint missions | Uses service maps in the native 2D and 3D views. Displays ROS pose, scan and paths and one selected costmap. Exposes Gazebo and Nav2 lifecycle, variant/localizer, drag-to-set pose and goal, speed, Cancel and ordered waypoint editing, save, reload and run. The service toolbar has a dedicated AutoNav E-STOP. |
| 05 Evaluation | Historical runs, filters, detailed metrics, trajectory and error charts, evo evaluation, report export and batch experiments | Reads the actual run history and trajectories, displays supplied metrics and plots, starts evaluation and export jobs, and controls Mapping and Navigation batches. Navigation batches use the saved map's ordered waypoints. |
| Monitor | Managed process group lifecycle and logs, measured and expected topic rates, TF and node status | Displays live ROS process, topic, TF and node data. Starts or stops eligible groups and reads process logs. |
| Plugins | Installed list, enable/disable, rescan, settings, market catalogue and installation, Python package environments | Lists installed plugins, rescans, updates enable state, edits settings and reads the market catalogue. Uses the service to install or update from the market, upload a local ZIP and manage Python dependencies and install logs. |
| Settings | Runtime configuration, storage accounting, backup and restore, network tests and About | Provides AutoNav connection choice, typed configuration editing and reset, storage status, YAML backup and restore, network test and runtime/update data. General appearance uses Studio's controls. |

Background tasks are available while attached. Studio can inspect task state, retry a failed or interrupted task and remove a finished record.

The AutoNav E-STOP discards queued starts and keeps AutoNav controls stopped until the service acknowledges the stop and the operator selects **Enable AutoNav controls**. Navigation restarts wait for the simulation to finish stopping before submitting a new start. Mapping simulator driving requires holding a direction control.

## Remaining workflow gaps

- Separate ground-truth trajectory visualization in Mapping.
- Playback sensor profiles and probing. The native upload and recycle workflows cover directories, recycle and restore.
- Individual map-file rows, additional projection options and permanent trash purge.
- Navigation solid models and scene generation or binding.
- Evaluation run comparisons and run trash management.
- Plugin-specific extension views and uninstall management.

## Verification scope

The comparison inspected the live browser pages and read the local HTTP and WebSocket service. Write paths are checked against isolated test fixtures. Use **SLAM & AutoNav → Settings → Network & connection → Connect AutoNav** to switch sources. The connection field defaults to the local endpoint. To preselect the service when launching Studio, set `DOROBOT_AUTONAV_URL=http://127.0.0.1:8000`.

[Reference console source](https://github.com/Leonhart999/slam-autonav-console)
