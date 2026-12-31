#!/usr/bin/env bash
# Run and screenshot the ear desk inside a sandbox that cannot touch live data.
#
# Everything lives under target/desk-sandbox/. Every process started here gets
# DISPLAY=:97 and XDG_* pointing inside the sandbox, and the sandbox mpv uses
# --ao=null, so nothing can reach the real display, player socket or speakers.
#
# Usage:
#   desk-sandbox.sh start [--size WxH] [--scale N] [--env NAME=VALUE]... [--empty] [--no-voices] [--release]
#                                      --release runs the desk built with --release; the default is the debug build
#   desk-sandbox.sh shot NAME          writes target/desk-sandbox/shots/NAME.png
#   desk-sandbox.sh click X Y
#   desk-sandbox.sh drag X1 Y1 X2 Y2  press at X1 Y1, move in steps, release at X2 Y2
#   desk-sandbox.sh key KEYS           xdotool key names, space separated
#   desk-sandbox.sh type TEXT
#   desk-sandbox.sh scroll X Y up|down N
#   desk-sandbox.sh mpv 'JSON'         one JSON command line to the sandbox mpv
#   desk-sandbox.sh cli ARGS...        run ear-cli inside the sandbox
#   desk-sandbox.sh resume             ear-cli resume (most recent resume point)
#   desk-sandbox.sh play N             ear-cli play N (N as shown by `cli ls`)
#   desk-sandbox.sh stop
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
SB="$ROOT/target/desk-sandbox"
PIDS="$SB/pids"
SOCK="$SB/run/ear/mpv.sock"
SANDBOX_DISPLAY=":97"
# Resolved once, before any sandbox variable is exported. Only ever read from.
REAL_DATA="${XDG_DATA_HOME:-$HOME/.local/share}/ear"

die() { echo "desk-sandbox: $*" >&2; exit 1; }

# The sandbox environment. Background launches use `env "${SBX_ENV[@]}" cmd &`
# directly (no shell function) so that $! is the pid of the program itself.
SBX_ENV=(
  -u WAYLAND_DISPLAY
  DISPLAY="$SANDBOX_DISPLAY"
  XDG_DATA_HOME="$SB/data"
  XDG_RUNTIME_DIR="$SB/run"
  XDG_CONFIG_HOME="$SB/config"
)

# Run a command in the foreground with the sandbox environment.
sbx() { env "${SBX_ENV[@]}" "$@"; }

# The voices in the sandbox's data folder can be links into the real one.
voice_links() {
  local f
  for f in kokoro piper; do
    [ ! -L "$SB/data/ear/$f" ] || echo "$SB/data/ear/$f"
  done
}

# Remove those links: the link itself, never its target (no trailing slash, no -r).
drop_voice_links() {
  local l
  while IFS= read -r l; do
    [ -z "$l" ] || rm -- "$l"
  done < <(voice_links)
}

# --no-voices means none: voice folders the sandbox made for itself (an
# --empty setup) are renamed out of the way, within its own data folder.
# `start --empty` clears them.
set_voices_aside() {
  local f n d="$SB/data/ear"
  case "$d" in
    "$ROOT/target/desk-sandbox/"*) ;;
    *) die "refusing to move voices in $d: not under $ROOT/target/desk-sandbox/" ;;
  esac
  [ ! -L "$SB" ] && [ ! -L "$SB/data" ] && [ ! -L "$d" ] || die "refusing to move voices in $d: it is reached through a link"
  for f in kokoro piper; do
    [ -e "$d/$f" ] && [ ! -L "$d/$f" ] || continue
    n=1
    while [ -e "$d/$f.aside-$n" ] || [ -L "$d/$f.aside-$n" ]; do n=$((n + 1)); done
    mv -T -- "$d/$f" "$d/$f.aside-$n"
    echo "desk-sandbox: set the sandbox's own $f folder aside as $f.aside-$n" >&2
  done
}

# Start time (clock ticks since boot, field 22 of /proc/PID/stat) of a pid.
# Empty if the pid does not exist. Strips "pid (comm) " first, since comm may hold spaces.
starttime() { sed 's/^.*) //' "/proc/$1/stat" 2>/dev/null | cut -d" " -f20 || true; }

# Record "name pid starttime" for the program just backgrounded as $2.
record_pid() { echo "$1 $2 $(starttime "$2")" >>"$PIDS"; }

need_running() { [ -s "$PIDS" ] || die "sandbox is not running (use start)"; }

desk_window() {
  local pid
  pid="$(awk '$1=="desk"{print $2}' "$PIDS")"
  sbx xdotool search --pid "$pid" 2>/dev/null | head -n1
}

cmd_start() {
  local size="1100x750" scale="" empty=0 voices=1 profile=debug
  local -a desk_env=()
  while [ $# -gt 0 ]; do
    case "$1" in
      --size) size="$2"; shift 2 ;;
      --scale) scale="$2"; shift 2 ;;
      --env) [[ "${2:-}" =~ ^[A-Za-z_][A-Za-z0-9_]*=.*$ ]] || die "bad --env (want NAME=VALUE)"; desk_env+=("$2"); shift 2 ;;
      --empty) empty=1; shift ;;
      --no-voices) voices=0; shift ;;
      --release) profile=release; shift ;;
      *) die "unknown start option: $1" ;;
    esac
  done
  [[ "$size" =~ ^[0-9]+x[0-9]+$ ]] || die "bad --size: $size"
  [ ! -s "$PIDS" ] || die "sandbox already started (run stop first)"
  local tool
  for tool in Xvfb xrandr xdotool maim socat mpv python3 cargo; do
    command -v "$tool" >/dev/null || die "need $tool"
  done

  # The whole workspace in either profile: the desk runs ear-cli from beside
  # itself for shelf renders and setup, and would otherwise fall back to an
  # installed one on the path.
  (cd "$ROOT" && cargo build --workspace)
  [ "$profile" = debug ] || (cd "$ROOT" && cargo build --release --workspace)

  # --empty really starts empty: clear the sandbox's own data folder, so
  # nothing left by an earlier start (such as links to the real voices) stays.
  # Nothing follows links here: find does not, and rm removes a link, never
  # its target.
  if [ "$empty" = 1 ]; then
    local clear="$SB/data/ear"
    case "$clear" in
      "$ROOT/target/desk-sandbox/"*) ;;
      *) die "refusing to clear $clear: not under $ROOT/target/desk-sandbox/" ;;
    esac
    [ ! -L "$SB" ] && [ ! -L "$SB/data" ] && [ ! -L "$clear" ] || die "refusing to clear $clear: it is reached through a link"
    if [ -d "$clear" ]; then
      find "$clear" -mindepth 1 -maxdepth 1 -exec rm -rf -- {} +
    fi
  fi
  mkdir -p "$SB/data/ear" "$SB/run/ear" "$SB/config" "$SB/shots"
  # Voice links left by an earlier start go first (only the link is removed,
  # never what it points to); a start that wants them makes them again below.
  drop_voice_links
  [ "$voices" = 1 ] || set_voices_aside
  chmod 700 "$SB/run"

  if [ "$empty" = 0 ]; then
    [ -f "$REAL_DATA/state.json" ] || die "no state.json in $REAL_DATA"
    python3 - "$REAL_DATA/state.json" "$SB/data/ear/state.json" <<'PY'
import json, sys
d = json.load(open(sys.argv[1]))
d["active_session"] = None
d["active_shelf"] = None
json.dump(d, open(sys.argv[2], "w"), indent=2)
PY
    # Sessions named by the resume points, plus the newest folder.
    mkdir -p "$SB/data/ear/sessions"
    local names newest s
    names="$(python3 -c '
import json, sys
for r in json.load(open(sys.argv[1])).get("resume", []):
    print(r["session"])' "$SB/data/ear/state.json")"
    newest="$(ls -t "$REAL_DATA/sessions" 2>/dev/null | head -n1 || true)"
    for s in $names $newest; do
      [ -d "$REAL_DATA/sessions/$s" ] || continue
      [ -e "$SB/data/ear/sessions/$s" ] || cp -r --reflink=auto "$REAL_DATA/sessions/$s" "$SB/data/ear/sessions/$s"
    done
    # Shelf: a real directory, never a folder symlink. The audio is linked,
    # file by file; the .json sidecars are copied as real files, afresh on
    # every start, because the desk writes sidecars (Rename) and a write
    # through a link would change real data. The old entry is removed before
    # copying, so cp never writes through a link left by an older sandbox.
    mkdir -p "$SB/data/ear/shelf"
    local f dest
    for f in "$REAL_DATA/shelf/"*; do
      [ -e "$f" ] || continue
      dest="$SB/data/ear/shelf/$(basename "$f")"
      rm -f "$dest"
      case "$f" in
        *.json) cp -- "$f" "$dest" ;;
        *) ln -s "$f" "$dest" ;;
      esac
    done
    if [ "$voices" = 1 ]; then
      for f in kokoro piper; do
        [ -e "$REAL_DATA/$f" ] || continue
        # A real folder here is the sandbox's own (an --empty setup made it):
        # keep it. A link would land inside it.
        if [ -e "$SB/data/ear/$f" ]; then
          echo "desk-sandbox: keeping the sandbox's own $f folder (start --empty clears it)" >&2
        else
          ln -s "$REAL_DATA/$f" "$SB/data/ear/$f"
        fi
      done
    fi
  fi

  # Any mpv started inside the sandbox (even a respawned one) reads this and stays silent.
  mkdir -p "$SB/config/mpv"
  echo "ao=null" >"$SB/config/mpv/mpv.conf"

  : >"$PIDS"
  # 1. Virtual display
  Xvfb "$SANDBOX_DISPLAY" -noreset -screen 0 "${size}x24" >"$SB/xvfb.log" 2>&1 &
  record_pid xvfb $!
  sleep 1
  kill -0 "$(awk '$1=="xvfb"{print $2}' "$PIDS")" 2>/dev/null || { rm -f "$PIDS"; die "Xvfb failed, see $SB/xvfb.log"; }
  # Xvfb 26 calls its monitor 1280x1024 whatever the screen size. Beyond that
  # the pointer cannot go and screenshots are blank, so give the monitor the
  # screen's own size (-noreset keeps it when xrandr disconnects).
  local mw="${size%x*}" mh="${size#*x}"
  sbx xrandr --newmode sandbox 100 "$mw" "$mw" "$mw" "$mw" "$mh" "$mh" "$mh" "$mh" &&
    sbx xrandr --addmode screen sandbox && sbx xrandr --output screen --mode sandbox ||
    echo "desk-sandbox: could not size the virtual monitor; clicks and shots may stop at 1280x1024" >&2

  # 2. Silent player, before the desk, so nothing else can spawn one
  rm -f "$SOCK"
  env "${SBX_ENV[@]}" mpv --idle=yes --no-video --no-terminal --ao=null \
    --input-ipc-server="$SOCK" >"$SB/mpv.log" 2>&1 &
  record_pid mpv $!
  local i
  for i in $(seq 1 50); do [ -S "$SOCK" ] && break; sleep 0.1; done
  [ -S "$SOCK" ] || die "sandbox mpv socket did not appear"

  # 3. The desk
  if [ -n "$scale" ]; then
    env "${SBX_ENV[@]}" ${desk_env[@]+"${desk_env[@]}"} WINIT_X11_SCALE_FACTOR="$scale" "$ROOT/target/$profile/ear" >"$SB/desk.log" 2>&1 &
  else
    env "${SBX_ENV[@]}" ${desk_env[@]+"${desk_env[@]}"} "$ROOT/target/$profile/ear" >"$SB/desk.log" 2>&1 &
  fi
  record_pid desk $!

  local win=""
  for i in $(seq 1 60); do
    win="$(desk_window || true)"
    [ -n "$win" ] && break
    sleep 0.5
  done
  [ -n "$win" ] || die "desk window did not appear, see $SB/desk.log"
  local w="${size%x*}" h="${size#*x}"
  sbx xdotool windowmove "$win" 0 0
  sbx xdotool windowsize "$win" "$w" "$h"
  sbx xdotool windowfocus "$win"
  echo "sandbox up: display $SANDBOX_DISPLAY, window $win, ${size}"
}

cmd_stop() {
  [ -f "$PIDS" ] || { echo "sandbox not running"; }
  local name pid start now
  # Desk first, then player, then the display. A pid is killed only if it is
  # alive and its start time matches the one recorded, so a stale file (after a
  # reboot or crash) can never hit an unrelated process.
  if [ -f "$PIDS" ]; then
    for name in desk mpv xvfb; do
      read -r pid start < <(awk -v n="$name" '$1==n{print $2, $3}' "$PIDS") || true
      [ -n "${pid:-}" ] || continue
      now="$(starttime "$pid")"
      if [ -z "$now" ]; then
        echo "desk-sandbox: $name pid $pid already gone" >&2
      elif [ "$now" != "$start" ]; then
        echo "desk-sandbox: $name pid $pid is not ours (start time differs), skipping" >&2
      else
        if [ "$name" = desk ]; then
          # Ask the desk to close its window first so eframe saves its preferences.
          local dwin
          dwin="$(desk_window || true)"
          # (No window manager runs here, so send WM_DELETE_WINDOW ourselves; needs python-xlib, else falls back to SIGTERM.)
          [ -z "$dwin" ] || sbx python3 - "$dwin" 2>/dev/null <<'PY' || true
import sys
from Xlib import X, display, protocol
d = display.Display()
w = d.create_resource_object("window", int(sys.argv[1]))
ev = protocol.event.ClientMessage(
    window=w,
    client_type=d.intern_atom("WM_PROTOCOLS"),
    data=(32, [d.intern_atom("WM_DELETE_WINDOW"), X.CurrentTime, 0, 0, 0]),
)
w.send_event(ev, event_mask=X.NoEventMask)
d.flush()
d.sync()
PY
          for _ in $(seq 1 30); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
        fi
        kill "$pid" 2>/dev/null || true
        for _ in $(seq 1 30); do kill -0 "$pid" 2>/dev/null || break; sleep 0.1; done
        if kill -0 "$pid" 2>/dev/null && [ "$(starttime "$pid")" = "$start" ]; then
          kill -9 "$pid" 2>/dev/null || true
        fi
      fi
      pid=""
    done
  fi
  # A respawned player is not in the pids file. Match on this sandbox's own
  # unique socket argument, never on a program name.
  local c p
  for c in /proc/[0-9]*/cmdline; do
    p="${c#/proc/}"; p="${p%/cmdline}"
    if tr '\0' '\n' <"$c" 2>/dev/null | grep -qxF -- "--input-ipc-server=$SOCK"; then
      kill "$p" 2>/dev/null || true
      echo "desk-sandbox: killed stray sandbox player $p" >&2
    fi
  done
  rm -f "$PIDS" "$SOCK"
  echo "sandbox stopped"
}

focus_desk() {
  local win
  win="$(desk_window || true)"
  [ -n "$win" ] || die "desk window not found"
  sbx xdotool windowfocus "$win"
}

cmd_cli() {
  # setup writes into the voice folders. Any argument counts, since options
  # may come before the subcommand.
  local a links
  links="$(voice_links)"
  for a in "$@"; do
    if [ "$a" = setup ] && [ -n "$links" ]; then
      die "refusing setup: it would write into the real voices through" $links "(use start --empty, then setup)"
    fi
  done
  # A cargo test since start may have left a test build here, which cannot
  # play; a normal build puts the real one back (a no-op when fresh).
  (cd "$ROOT" && cargo build --quiet --workspace)
  [ -x "$ROOT/target/debug/ear-cli" ] || die "build first (start does it)"
  sbx "$ROOT/target/debug/ear-cli" "$@"
}

cmd="${1:-}"
[ $# -eq 0 ] || shift
case "$cmd" in
  start) cmd_start "$@" ;;
  stop) cmd_stop ;;
  shot)
    need_running; [ $# -eq 1 ] || die "shot NAME"
    [[ "$1" =~ ^[A-Za-z0-9._-]+$ ]] || die "bad shot name"
    mkdir -p "$SB/shots"
    sbx maim "$SB/shots/$1.png"
    echo "$SB/shots/$1.png" ;;
  click)
    need_running; [ $# -eq 2 ] || die "click X Y"
    sbx xdotool mousemove "$1" "$2" click 1 ;;
  drag)
    need_running; [ $# -eq 4 ] || die "drag X1 Y1 X2 Y2"
    for v in "$@"; do [[ "$v" =~ ^[0-9]+$ ]] || die "drag wants whole numbers"; done
    sbx xdotool mousemove "$1" "$2" mousedown 1
    for i in 1 2 3 4 5 6 7 8 9 10; do
      sleep 0.03
      sbx xdotool mousemove $(( $1 + ($3 - $1) * i / 10 )) $(( $2 + ($4 - $2) * i / 10 ))
    done
    sleep 0.05
    sbx xdotool mouseup 1 ;;
  key)
    need_running; [ $# -ge 1 ] || die "key KEYS"
    focus_desk; sbx xdotool key "$@" ;;
  type)
    need_running; [ $# -ge 1 ] || die "type TEXT"
    focus_desk; sbx xdotool type --delay 20 -- "$*" ;;
  scroll)
    need_running; [ $# -eq 4 ] || die "scroll X Y up|down N"
    case "$3" in up) b=4 ;; down) b=5 ;; *) die "scroll direction must be up or down" ;; esac
    sbx xdotool mousemove "$1" "$2" click --repeat "$4" --delay 30 "$b" ;;
  mpv)
    need_running; [ $# -eq 1 ] || die "mpv 'JSON'"
    printf '%s\n' "$1" | socat - "UNIX-CONNECT:$SOCK" ;;
  cli) need_running; cmd_cli "$@" ;;
  resume) need_running; cmd_cli resume ;;
  play) need_running; [ $# -eq 1 ] || die "play N"; cmd_cli play "$1" ;;
  *) sed -n '8,21p' "${BASH_SOURCE[0]}" | sed 's/^# \{0,1\}//' >&2; exit 2 ;;
esac
