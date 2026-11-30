# D-03.3 fixture provenance

These fixtures are used by `plugins/diagnostics/tests/review_regressions.rs`.
They are committed verbatim after the sanitisation described below; no fields,
levels, node ids or line order were changed.

## `dora-json.log`

- Source: a real run captured on the development machine with **dora-cli 1.1.0**.
- Original file: `/tmp/dora-json-110.log`.
- Command (from the dataflow directory):

  ```sh
  dora run dataflow.yml --stop-after 4s --log-format json > /tmp/dora-json-110.log 2>&1
  ```

- Dataflow: the F-04.1 sender/counter acceptance graph, reproduced below without
  the `build:` steps and with relative binary placeholders.
- Composition: 43 lines total, 39 JSON records + 4 plain-text lines. 24 records
  are `"level":"stdout"`, `"target":null` with `node_id` `sender` or `counter`.
- Sanitisation: the two `spawning ...` messages contained an absolute local
  checkout path; each was rewritten to `/opt/dorobot/...`. Line count, JSON
  structure, level values, node ids and timestamps are untouched.
- Lines: **43**
- sha256: `2245ca69cd5e92f79f90e1515cc745da235c887a3862c8ab5eea3997335e8542`

Minimal dataflow used for the run (save as `dataflow.yml`):

```yaml
# F-04.1 reproduction: sender emits 10 messages, counter verifies the sequence.
# Build sender/counter from the F-04.1 node sources and put the binaries under
# ./bin/ before running. No `build:` step so the command works from any checkout.
nodes:
  - id: sender
    path: ./bin/sender
    inputs:
      tick: dora/timer/millis/100
    outputs:
      - message
    env:
      SEND_TOTAL: "10"

  - id: counter
    path: ./bin/counter
    inputs:
      message: sender/message
    env:
      EXPECT_TOTAL: "10"
```

The original F-04.1 dataflow lives at
`dora/examples/p03-f04.1-10msg/dataflow.yml`; only `build:` and the
checkout-relative node paths were removed above.

## `studio-real.log`

- Source: one **real Studio simulation session**, not an example dataflow. A
  source build of Studio from this branch (`task/D-03.3-run-log-history`)
  started a simulation, recorded and saved one take (75 frames), and the
  runtime wrote `dora.log` into the run directory; that file is this fixture.
  The graph ran on the `dorobot-nano-runtime` shipped in the release package
  (`rc.2`) under **dora-cli 1.0.1**.
- This is the Studio-side evidence the review asked for. In contrast,
  `dora-json.log` was captured from the F-04.1 sender/counter example dataflow
  and is not a Studio simulation/recording log.
- Composition: 36 lines total, 30 JSON records + 6 plain-text lines. Levels:
  12 `DEBUG`, 14 `INFO`, 4 `"level":"stdout"`. Node ids cover
  `control`/`gamepad`/`guard`/`preview`/`recorder`/`sim`; 2 records have
  `node_id: null`. The plain-text lines are the six `node: DEBUG building node`
  startup lines.
- Sanitisation: the absolute local paths inside the six `spawning ...` messages
  (the runtime binary inside the release package, and the run directory) were
  rewritten to `/opt/dorobot/...` and `/tmp/dorobot-runs/...` respectively.
  Line count, JSON structure, level values, node ids, timestamps and every
  other message character are untouched.
- Lines: **36**
- sha256: `76577f2106804be0e912aedc5a62fbdd6a7b3c12eab91cd9e5c9ec4aaa2c3117`

## `failure-role.json`

- Source: the current runtime writes this file at `runtime/src/main.rs:246`:

  ```rust
  write_json(
      &config.output.join(format!("failure-{role}.json")),
      &json!({"node": role, "error": format!("{error:#}")}),
  )?;
  ```

- Therefore the real shape has exactly two keys, `node` and `error`, with pretty
  JSON indentation from `write_json`/`to_vec_pretty`.
- The fixture is a constructed example of that exact shape (no failure run was
  captured), not a hand-written extension: it deliberately contains no
  `role`/`stage`/`message`/`reason` keys.
- Lines: **4**
- sha256: `1b2e428dc3b62e7423e3d8731f754e778e5b3b7f0da974985bc4b9152d2afba2`

## `plain-mixed.log`

- Hand-written boundary fixture covering the plain-text parser: node-prefixed
  `DEBUG`, a fake epoch in a run id, lowercase prose `Info about calibration`,
  a Rust panic header plus backtrace note, bracketed/`LEVEL:` forms and 10/13
  digit epochs.
- Lines: **12**
- sha256: `8be8e67ea38782fdaaa9d596f9c4b13edfdd3595d47e9a49b65730fb611e0b08`
