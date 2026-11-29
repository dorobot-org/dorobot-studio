#!/usr/bin/env bash
# install.sh [--apps-dir <apps_dir>] <dest-dir> [<binary>]: put the bridge where DORA_NAV starts it from, outside this
# dev checkout.
#
# Copies <binary> (default: ${CARGO_TARGET_DIR:-<this dir>/target}/release/dorobot-nav-bridge) to
# <dest-dir>/dorobot-nav-bridge and config/tracer.json to <dest-dir>/tracer.json, each as a temporary file renamed
# over the old one: a bridge running from <dest-dir> keeps its file, the next start gets the new one. Then prints the
# lines for ~/.config/dora-nav/env: NAV_VIZ_BRIDGE and NAV_VIZ_CMD_GOAL_ENABLED=1, with a comment that ROBOT / SITE
# select DORA_NAV's robot and site profile. The bridge's config is the one DORA_NAV renders from the profile into the
# robot's app directory (apps/<apps_dir>/gen/bridge.json; --apps-dir, default tracer: the Tracer's apps/tracer, as
# before; e.g. hunter for the Hunter SE), so no NAV_VIZ_BRIDGE_CONFIG line: set, it would still override that file.
# The installed tracer.json is only an example (no model, goal commands off), used only if NAV_VIZ_BRIDGE_CONFIG
# names it; it is the same for every robot.
# Refuses (exit 1, nothing changed) a <dest-dir> with a character outside
# [A-Za-z0-9_./+,:=%~-] (the same set as viz_overlay.py's PATH_OK: Dora splits a node's args shell-style), an
# <apps_dir> that is not a plain name ([A-Za-z0-9_.-], not . or ..: a directory under DORA_NAV's apps/, the profile's
# apps_dir) and a binary whose `--help` does not run.
set -euo pipefail
HERE=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)

fail() { echo "install.sh: $*" >&2; exit 1; }

USAGE="usage: install.sh [--apps-dir <apps_dir>] <dest-dir> [<binary>]"
apps_dir=tracer
if [ "${1:-}" = --apps-dir ]; then
  [ $# -ge 2 ] || fail "$USAGE"
  apps_dir=$2
  shift 2
fi
[ $# -ge 1 ] && [ $# -le 2 ] || fail "$USAGE"
case $apps_dir in
  "" | . | .. | *[!A-Za-z0-9_.-]*) fail "<apps_dir> must be a directory name under DORA_NAV's apps/ ([A-Za-z0-9_.-]): '$apps_dir'" ;;
esac
dest=$1
bin=${2:-${CARGO_TARGET_DIR:-$HERE/target}/release/dorobot-nav-bridge}
config=$HERE/config/tracer.json

case $dest in
  "") fail "empty <dest-dir>" ;;
  /*) ;;
  *) dest=$PWD/$dest ;;
esac
# Exactly what viz_overlay.py (DORA_NAV apps/tracer) accepts: PATH_OK = [A-Za-z0-9_./+,:=%~-]+ . Dora splits a
# node's args shell-style and the path goes into a systemd-read env file and a YAML, so anything else is refused
# (tr in the C locale: a non-ASCII letter must not pass as a range member; a newline is not in the set either).
# The trailing x keeps $(...) from swallowing a trailing newline.
rest=$(printf '%s' "$dest" | LC_ALL=C tr -d 'A-Za-z0-9_./+,:=%~-'; printf x)
if [ "$rest" != x ]; then
  fail "unsupported character in <dest-dir> (only A-Z a-z 0-9 _ . / + , : = % ~ -): '$dest'"
fi
[ -f "$bin" ] && [ -x "$bin" ] || fail "no executable bridge at $bin (build it: cargo build --release --locked)"
[ -f "$config" ] || fail "no config at $config"
usage=$(timeout 5 "$bin" --help 2>&1) || fail "$bin --help failed: $usage"
case $usage in
  "usage: dorobot-nav-bridge "*) ;;
  *) fail "$bin --help does not print the bridge's usage: $usage" ;;
esac

mkdir -p "$dest"
put() { # put <source> <name> <mode>: copy to a temporary name in <dest>, then rename over <name>
  local tmp
  tmp=$(mktemp "$dest/.$2.XXXXXX")
  if ! { cp "$1" "$tmp" && chmod "$3" "$tmp" && mv -f "$tmp" "$dest/$2"; }; then
    rm -f "$tmp"
    fail "could not install $dest/$2"
  fi
}
put "$bin" dorobot-nav-bridge 755
put "$config" tracer.json 644

echo "installed $dest/dorobot-nav-bridge (from $bin) and $dest/tracer.json (an example config, not used by default)"
echo "Put these lines in ~/.config/dora-nav/env, then restart dora-nav (systemctl --user restart dora-nav):"
echo "NAV_VIZ_BRIDGE=$dest/dorobot-nav-bridge"
echo "NAV_VIZ_CMD_GOAL_ENABLED=1"
if [ "$apps_dir" = tracer ]; then
  echo "# ROBOT=tracer_mini and SITE=garage_20261121 (the defaults) select DORA_NAV's robot and site profile; the bridge"
else
  echo "# ROBOT=<robot> and SITE=<site> select DORA_NAV's robot and site profile (a robot whose apps_dir is $apps_dir); the bridge"
fi
echo "# config is the one it renders (apps/$apps_dir/gen/bridge.json). No NAV_VIZ_BRIDGE_CONFIG line: it would override that."
echo "# NAV_VIZ_CMD_GOAL_ENABLED=1 (exactly 1) opens Studio's goal / initial pose commands; they also need"
echo "# ~/.config/dviz/cmd_token (mode 600)."
