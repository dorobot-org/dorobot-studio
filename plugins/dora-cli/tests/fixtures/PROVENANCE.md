# D-03.2 fixture provenance

These are real outputs captured from `dora-cli 1.1.0` (`~/.bin/dora`), not
hand-written shapes. Capture date: 2026-11-30.

Setup:

```sh
# Coordinator + daemon
dora up

# A real two-node dataflow (F-04.1 sender → counter), with debug inspection so
# topic list/echo/hz have something to query.
cd dora/examples/p03-f04.1-10msg
dora start dataflow.yml --name d03-fixture --detach --debug

# Params were then set through the CLI's own read/write API:
dora param set sender speed 1.5
dora param set sender mode '"auto"'
```

Captured with:

```sh
dora topic list                > topic-list.txt
dora topic list --format json  > topic-list.jsonl   # JSON Lines
dora node list                 > node-list.txt
dora node list --format json   > node-list.jsonl    # JSON Lines
dora param list sender         > param-list.txt
dora param list sender --format json > param-list.json
```

Sanitisation: the node PIDs in `node-list.txt` / `node-list.jsonl` were replaced
with stable values (`12353`, `12354`); `node-info.txt` also has its dataflow
name normalised to `d03-fixture` and its runtime PID to `12353`. No other
characters were changed; there are no local checkout paths in these files.

The list fixtures feed `parses_captured_dora_cli_output`; the echo/hz fixtures
feed `stream_ingests_captured_echo_and_hz_output`; `node-info.txt` and
`param-get.txt` feed the panel display test.

Additional captures from the same coordinator:

```sh
dora node info sender        > node-info.txt
dora param get sender speed  > param-get.txt
```

`topic echo` / `topic hz` need a live topic while they are attached. The F-04.1
sender emits its 10 messages immediately, so these two were captured against a
one-second ticker variant with `SEND_TOTAL=20`:

```sh
# /tmp/d03-slow.yaml: same sender binary, tick = 1000 ms, SEND_TOTAL=20
dora start /tmp/d03-slow.yaml --name d03-slow --detach --debug

( dora topic echo sender/message > topic-echo.txt 2>&1 & echo $! > echo.pid )
( dora topic hz sender/message --window 5 --duration 4 > topic-hz.txt 2>&1 & echo $! > hz.pid )
sleep 5
kill "$(cat echo.pid)"
```

Observed shapes (also in the fixtures):

- `topic echo` prints `sender/message<TAB> data=[…] metadata={…}` per message.
- `topic hz` prints a tab-separated header then the `ALL` row and the
  `sender/message` row after the duration ends.
- `node info` is plain text (`Node:`, `Dataflow:`, `Inputs:`, `Outputs:` …).
- `param get` prints the raw JSON value (`1.5` for the number).

Notes that the parser must keep handling:

- `topic list` is rendered by `tabwriter`, so the source's `\t` separators come
  out as runs of two or more spaces. A topic id is **`Node` + "/" + `Name`**,
  not the first column.
- The `Subscribers` column contains input mappings such as
  `counter/message`; they must not be listed as topics.
- `node list` is a single id in the first column, with status/PID/CPU columns
  after it.
- `param list` starts with ``Parameters for node `sender`:`` and then
  `  key = value` rows. Only the key is a parameter id.
- `param list --format json` is one pretty-printed JSON object, while
  `topic list --format json` is one object per line.
