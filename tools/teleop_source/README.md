# Nano right-arm input and verification

Run the commands below from the Studio repository root. The [right-arm guide](../../docs/NANO_RIGHT_ARM_TELEOP.md) gives the publisher, bridge, simulator and Studio setup for hardware and scripted inputs.

## Software checks

Use Python with eclipse-zenoh 1.10.2 for the loopback cases. Run on the Studio PC with an unused loopback port. The tests use synthetic input and temporary directories.

```sh
log_dir=$(mktemp -d)
python3 -m unittest discover -v -s tools/teleop_source >"$log_dir/input-tests.log" 2>&1
cargo test --locked --manifest-path runtime/Cargo.toml --lib >"$log_dir/runtime-tests.log" 2>&1
```

Check each exit status. The input tests exercise the six-axis leader conversion, the F710 rate and enable messages, and both message types across Zenoh. The runtime tests cover routing, input loss and reordering, target limits and recording.

## Manual check

Start the simulator from Studio, open Operate and move one right-arm joint. Select Data collection, enter a task and save folder, record a short movement, stop, save and open the resulting episode in Replay. Check that the six named right-arm targets follow the input, the measured joints respond, and the other eleven targets remain fixed. Release the gamepad enable or stop the network publisher and check that the arm holds.

The active simulation directory contains `dora.log`, `config.json`, `progress.json` and `recording-status.json`. The saved dataset contains `meta/info.json`, Parquet observations and actions, and the head and both wrist videos. Count decoded frames in each video and compare them to the Parquet row count.
