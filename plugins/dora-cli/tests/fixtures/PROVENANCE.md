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
with stable values (`12353`, `12354`). No other characters were changed; there
are no local checkout paths in these files.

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
