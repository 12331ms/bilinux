#!/usr/bin/env bash
# On-screen cost of live playback for task 10-25-live-playback-mvp: bilinux vs
# mpv on the same live stream, recording niri CPU next to the player's own cost.
# Run by the USER: one window on screen, 240Hz unchanged, do not move the mouse
# while sampling. Never changes display mode or caps the frame rate. Follows
# perf-measurement.md (rule 11: app fullscreen, not niri maximize).
#
# Rounds (20 s each, room 23929781, the best quality the account gets):
#   I  idle desktop (GPU / CPU floor)
#   M  mpv on the stream bilinux selects (`bilinux --live-mpv`: the URL goes
#      to mpv through a pipe, never to a log, a file or argv), --fs
#   B  bilinux live page, fullscreen via niri (default --video-path surface)
#   BW bilinux live page windowed in a maximized niri column, so the page's
#      side panels are on screen and their cost is counted
# Output: /tmp/bilinux-live/<round>/ and summary.txt.
# Usage: scripts/accept/live-onscreen.sh [--seconds 20] [--only I,M,B,BW] [--room ID]
set -uo pipefail

secs=20; only=""; room=23929781
root=/tmp/bilinux-live
bin=target/release/bilinux
bili_app=io.github._12331ms.Bilinux
settle_s=8
active_player=""
sample_pids=()

parse_args() {
  while [[ $# -gt 0 ]]; do
    case "$1" in
      --seconds|--only|--room)
        [[ $# -ge 2 && -n "$2" ]] || { echo "$1 needs a value" >&2; return 2; }
        case "$1" in
          --seconds) secs="$2";;
          --only) only=",$2,";;
          --room) room="$2";;
        esac
        shift 2;;
      -h|--help)
        echo "Usage: scripts/accept/live-onscreen.sh [--seconds 12..20] [--only I,M,B,BW] [--room ID]"
        return 3;;
      *) echo "unknown option" >&2; return 2;;
    esac
  done
  [[ "$secs" =~ ^(1[2-9]|20)$ ]] || { echo "--seconds must be 12..20" >&2; return 2; }
  [[ "$room" =~ ^[1-9][0-9]*$ ]] || { echo "--room must be a positive room ID" >&2; return 2; }
  if [[ -n "$only" ]]; then
    local rounds="${only:1:${#only}-2}"
    [[ "$rounds" =~ ^(I|M|B|BW)(,(I|M|B|BW))*$ ]] || { echo "--only must list I,M,B,BW rounds" >&2; return 2; }
  fi
}
want() { [[ -z "$only" || "$only" == *",$1,"* ]]; }

# niri_window PID APP_ID -> "<window id> <fullscreen yes|no> <WxH> <output>"
# (niri 26.04 has no fullscreen flag in its JSON; compare with the output's
# logical size, as scripts/measure/profile.sh does).
niri_window() {
  python3 -I -c '
import json, subprocess, sys
pid, app = int(sys.argv[1]), sys.argv[2]
q = lambda *a: json.loads(subprocess.run(["niri", "msg", "-j", *a], capture_output=True, text=True, check=True).stdout)
wins = [w for w in q("windows") if w.get("app_id") == app and w.get("pid") == pid]
if not wins:
    sys.exit(0)
w = wins[0]
ws = {x["id"]: x for x in q("workspaces")}.get(w.get("workspace_id"), {})
out = q("outputs").get(ws.get("output") or "", {})
lw, lh = (out.get("logical") or {}).get("width"), (out.get("logical") or {}).get("height")
ww, wh = w["layout"]["window_size"]
fs = lw is not None and abs(ww - lw) <= 1 and abs(wh - lh) <= 1
print(w["id"], "yes" if fs else "no", f"{ww}x{wh}", ws.get("output") or "?")
' "$1" "$2" 2>/dev/null
}

# fullscreen OUT PID APP_ID [request]: waits for the window (a live stream
# takes a few seconds to open), fullscreens it via niri when "request" is
# given, and records the state in meta.txt.
fullscreen() {
  local out="$1" pid="$2" app="$3" req="${4:-}" win="" i fs wsize output
  for (( i = 0; i < 200; i++ )); do
    kill -0 "$pid" 2>/dev/null || break
    win=$(niri_window "$pid" "$app"); [[ -n "$win" ]] && break
    sleep 0.1
  done
  if [[ -z "$win" ]]; then
    echo "FAIL: $app window not found."
    echo "fullscreen=no (window not found)" >>"$out/meta.txt"; return 1
  fi
  if [[ -n "$req" && "${win#* }" != yes* ]]; then
    niri msg action fullscreen-window --id "${win%% *}" >/dev/null 2>&1 || return 1
  fi
  for (( i = 0; i < 30; i++ )); do
    win=$(niri_window "$pid" "$app"); [[ "${win#* }" == yes* ]] && break
    sleep 0.1
  done
  read -r _ fs wsize output <<<"$win"
  echo "fullscreen=$fs window=$wsize output=$output" >>"$out/meta.txt"
  [[ "$fs" == yes ]] || { echo "FAIL: $app is not fullscreen."; return 1; }
}

# niri_maximized PID APP_ID -> "yes" when the window is not fullscreen and
# spans at least 90% of its output's logical width (a maximized column keeps
# the gaps), else "no"; nothing when the window is missing.
niri_maximized() {
  python3 -I -c '
import json, subprocess, sys
pid, app = int(sys.argv[1]), sys.argv[2]
q = lambda *a: json.loads(subprocess.run(["niri", "msg", "-j", *a], capture_output=True, text=True, check=True).stdout)
wins = [w for w in q("windows") if w.get("app_id") == app and w.get("pid") == pid]
if not wins:
    sys.exit(0)
w = wins[0]
ws = {x["id"]: x for x in q("workspaces")}.get(w.get("workspace_id"), {})
lw = ((q("outputs").get(ws.get("output") or "", {}).get("logical")) or {}).get("width")
ww = w["layout"]["window_size"][0]
print("yes" if lw and ww >= 0.9 * lw else "no")
' "$1" "$2" 2>/dev/null
}

# windowed OUT PID APP_ID: waits for the window, maximizes its niri column
# (only when not yet maximized: the action toggles), and records the state in
# meta.txt. Fails when the window is fullscreen or does not end up maximized.
windowed() {
  local out="$1" pid="$2" app="$3" win="" i fs wsize output max=""
  for (( i = 0; i < 200; i++ )); do
    kill -0 "$pid" 2>/dev/null || break
    win=$(niri_window "$pid" "$app"); [[ -n "$win" ]] && break
    sleep 0.1
  done
  if [[ -z "$win" ]]; then
    echo "FAIL: $app window not found."
    echo "fullscreen=no maximized=no (window not found)" >>"$out/meta.txt"; return 1
  fi
  max=$(niri_maximized "$pid" "$app")
  if [[ "$max" != yes ]]; then
    niri msg action focus-window --id "${win%% *}" >/dev/null 2>&1 || return 1
    niri msg action maximize-column >/dev/null 2>&1 || return 1
    for (( i = 0; i < 30; i++ )); do
      max=$(niri_maximized "$pid" "$app"); [[ "$max" == yes ]] && break
      sleep 0.1
    done
  fi
  win=$(niri_window "$pid" "$app")
  read -r _ fs wsize output <<<"$win"
  echo "fullscreen=$fs maximized=${max:-no} window=$wsize output=$output" >>"$out/meta.txt"
  [[ "$fs" == no ]] || { echo "FAIL: $app is fullscreen in the windowed round."; return 1; }
  [[ "$max" == yes ]] || { echo "FAIL: $app column is not maximized."; return 1; }
}

# niri_cpu PID SECS: per-second CPU% of one process from /proc/PID/stat.
niri_cpu() {
  python3 -I -c '
import os, sys, time
pid, secs = sys.argv[1], int(sys.argv[2])
hz = os.sysconf("SC_CLK_TCK")
def ticks():
    f = open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()
    return int(f[11]) + int(f[12])
prev, tp = ticks(), time.monotonic()
for t in range(1, secs + 1):
    time.sleep(max(0.0, tp + 1 - time.monotonic()))
    now, tn = ticks(), time.monotonic()
    print(f"t={t} total={(now - prev) / hz / (tn - tp) * 100:.1f}", flush=True)
    prev, tp = now, tn
' "$1" "$2"
}

median_total() {
  python3 -I -c '
import re, statistics, sys
v = [float(m[1]) for l in open(sys.argv[1]) for m in [re.match(r"t=\d+ total=([\d.]+)", l)] if m]
print(f"{statistics.median(v):.1f}" if v else "-")
' "$1"
}

# mpv_get SOCK PROP...: "prop=value ..." read over mpv's JSON IPC. Never ask
# for path / filename / stream-open-filename: they hold the stream URL.
mpv_get() {
  python3 -I -c '
import json, socket, sys
allowed = {"core-idle", "hwdec-current", "video-format", "video-params/w", "video-params/h",
           "container-fps", "estimated-vf-fps", "frame-drop-count", "decoder-frame-drop-count", "current-vo"}
if not set(sys.argv[2:]) <= allowed:
    sys.exit(2)
s = socket.socket(socket.AF_UNIX)
s.settimeout(2)
s.connect(sys.argv[1])
f = s.makefile("rw")
out = []
for p in sys.argv[2:]:
    f.write(json.dumps({"command": ["get_property", p]}) + "\n")
    f.flush()
    while True:
        r = json.loads(f.readline())
        if "event" not in r:
            break
    if r.get("error") != "success":
        sys.exit(1)
    out.append(p + "=" + str(r.get("data")))
print(" ".join(out))
' "$@" 2>/dev/null
}

meta() {
  local out="$1"; shift
  mkdir -p "$out" || return 1
  # Only truncate this script's outputs; never delete arbitrary files.
  local name
  for name in cost.txt niri.txt planes.txt threads.txt stats.txt launch.log; do
    : >"$out/$name" || return 1
  done
  {
    echo "git=$(git rev-parse --short HEAD 2>/dev/null) dirty=$(git status --porcelain 2>/dev/null | grep -c .)"
    echo "round=$(basename "$out") $*"
    echo "room=$room seconds=$secs"
    echo "date=$(date -Is)"
    echo "gsk_renderer_requested=${GSK_RENDERER:-default}"
    niri msg outputs 2>/dev/null | grep -E 'Current mode|Scale' | tr -s ' ' | tr '\n' ' '; echo
  } >"$out/meta.txt"
}

# measure OUT MATCH [PID]: cost.py (matched processes, GPU) + niri CPU, and
# bilinux per-thread CPU when PID is given, all over the same $secs. With
# PLANES (default 1; 0 turns it off), also KMS plane FB ids (plane_fb.sh).
measure() {
  local out="$1" match="$2" pid="${3:-}" np tp="" pp="" status=0
  local match_args=()
  [[ -z "$match" ]] || match_args=(--match "$match")
  niri_cpu "$niri_pid" "$secs" >"$out/niri.txt" 2>&1 &
  np=$!
  sample_pids=("$np")
  if [[ "${PLANES:-1}" == 1 ]]; then
    scripts/probes/plane_fb.sh --seconds "$secs" >"$out/planes.txt" 2>&1 &
    pp=$!
    sample_pids+=("$pp")
  fi
  if [[ -n "$pid" ]]; then
    scripts/measure/threads.py --pid "$pid" --seconds "$secs" --top 12 >"$out/threads.txt" 2>&1 &
    tp=$!
    sample_pids+=("$tp")
  fi
  scripts/measure/cost.py --label "$(basename "$out")" --seconds "$secs" "${match_args[@]}" \
    >"$out/cost.txt" 2>&1 || status=1
  wait "$np" || status=1
  if [[ -n "$tp" ]]; then wait "$tp" || status=1; fi
  # KMS probing is optional; lack of permissions must not falsify CPU/GPU samples.
  if [[ -n "$pp" ]]; then wait "$pp" || echo "WARNING: KMS plane probe unavailable."; fi
  sample_pids=()
  [[ "$status" == 0 ]] || { echo "FAIL: sampling process failed."; return 1; }
  python3 -I -c '
import math, re, sys
from pathlib import Path
out, secs = Path(sys.argv[1]), int(sys.argv[2])
samples = [line for line in (out / "cost.txt").read_text().splitlines() if line.startswith("sample ")]
niri = [line for line in (out / "niri.txt").read_text().splitlines() if line.startswith("t=")]
if len(samples) != secs or len(niri) != secs:
    sys.exit("FAIL: incomplete per-second samples")
for line in samples:
    fields = dict(re.findall(r"(\w+)=(\S+)", line))
    keys = ["gpu_w", "gpu_util"] + (["cpu"] if out.name != "I" else [])
    if not all(math.isfinite(float(fields[key])) for key in keys):
        sys.exit("FAIL: CPU/GPU sampler returned missing values")
' "$out" "$secs" || return 1
}

summarize() {
  local out="$1"
  {
    echo "### $(basename "$out")"
    grep -E '^(round|fullscreen|mpv |gsk_)' "$out/meta.txt"
    if [[ -s "$out/launch.log" ]]; then
      grep 'live stream selected' "$out/launch.log" | tail -1
    fi
    grep '^cost ' "$out/cost.txt" || tail -3 "$out/cost.txt"
    echo "niri cpu median=$(median_total "$out/niri.txt")%"
    if [[ -s "$out/threads.txt" ]]; then
      echo "bilinux threads (last second):"
      awk '/^t=/{blk=""} {blk=blk $0 "\n"} END{printf "%s", blk}' "$out/threads.txt" | head -8
    fi
    if [[ -s "$out/stats.txt" ]]; then
      grep 'live GSK renderer' "$out/stats.txt" | tail -1
      echo "stats (last 3 s):"; grep '^stats t=' "$out/stats.txt" | tail -3
      grep -m6 -E 'video presentation switched|subsurface unavailable|presentation failed|compositor globals' "$out/stats.txt"
      echo "live:"
      grep -E 'live stream selected|live state' "$out/stats.txt" | sed -E 's/^[^ ]+ +[A-Z]+ +//' | tail -6
    fi
    if [[ -s "$out/planes.txt" ]]; then
      # Compositing cycles a few niri swapchain ids; direct scanout of a
      # fixed client ring shows that ring's ids instead.
      echo "planes: $(grep -m1 '^summary primary' "$out/planes.txt" || tail -1 "$out/planes.txt")"
      grep '^summary overlay' "$out/planes.txt" | sed 's/^/planes: /'
    fi
    echo
  } | tee -a "$root/summary.txt"
}

stop() {
  local pid="$1" i
  kill -TERM "$pid" 2>/dev/null || true
  for (( i = 0; i < 100; i++ )); do
    kill -0 "$pid" 2>/dev/null || break
    sleep 0.1
  done
  kill -0 "$pid" 2>/dev/null && kill -KILL "$pid" 2>/dev/null
  wait "$pid" 2>/dev/null || true
  [[ "$active_player" != "$pid" ]] || active_player=""
  sleep 1
}

cleanup() {
  local pid
  for pid in "${sample_pids[@]}"; do kill -TERM "$pid" 2>/dev/null || true; done
  for pid in "${sample_pids[@]}"; do wait "$pid" 2>/dev/null || true; done
  sample_pids=()
  [[ -z "$active_player" ]] || stop "$active_player"
}

# Only compare non-sensitive domain fields, never the stream URL.
same_selection() {
  python3 -I -c '
import re, sys
def selection(path):
    lines = [line for line in open(path) if "live stream selected" in line]
    if not lines:
        sys.exit("FAIL: live selection metadata missing")
    fields = dict(re.findall(r"(?:^|\s)(room_id|qn|protocol|format|codec)=(\S+)", lines[-1]))
    if len(fields) != 5:
        sys.exit("FAIL: incomplete live selection metadata")
    return fields
if selection(sys.argv[1]) != selection(sys.argv[2]):
    sys.exit("FAIL: mpv and bilinux selected different room/quality/codec/format")
' "$1" "$2"
}

video_samples() {
  python3 -I -c '
import re, sys
lines = [line for line in open(sys.argv[1]) if line.startswith("stats t=")][int(sys.argv[2]):]
if len(lines) < int(sys.argv[3]) - 1:
    sys.exit("FAIL: incomplete video statistics during sampling")
for line in lines:
    fields = dict(re.findall(r"(\w+)=(\S+)", line))
    if (fields.get("hwdec") != "nvdec" or int(fields.get("renders", "0")) <= 0
            or not 59 <= float(fields.get("fps", "0")) <= 61):
        sys.exit("FAIL: video paused/stopped or changed decoding mode during sampling")
' "$1" "$2" "$secs"
}

# Validate the same values that will be written to the round metadata.
mpv_metadata_valid() {
  python3 -I -c '
import sys
try:
    fields = dict(field.split("=", 1) for field in sys.argv[1].split())
    valid = (fields.get("hwdec-current") == "nvdec"
             and fields.get("video-params/w") == "1920"
             and fields.get("video-params/h") == "1080"
             and 59 <= float(fields.get("container-fps", "")) <= 61)
except ValueError:
    valid = False
if not valid:
    sys.exit("FAIL: mpv final metadata is not nvdec/1080p60")
' "$1"
}

run_mpv() {
  local out="$1" sock i props ready=false
  meta "$out" "mpv via bilinux --live-mpv" || return 1
  sock="$out/mpv-$$.sock"
  # bilinux execs mpv (same pid) with stdout / stderr on /dev/null; launch.log
  # only gets what bilinux itself logs before that.
  BILINUX_LOG=bilinux=info "$bin" --live-mpv "live:$room" -- \
    --no-config --load-scripts=no --hwdec=nvdec --vo=gpu-next --video-sync=audio --fs \
    --input-ipc-server="$sock" 2>"$out/launch.log" &
  local pid=$!
  active_player="$pid"
  if ! fullscreen "$out" "$pid" mpv; then
    stop "$pid"; return 1
  fi
  for (( i = 0; i < 100; i++ )); do
    kill -0 "$pid" 2>/dev/null || break
    if [[ "$(mpv_get "$sock" core-idle)" == "core-idle=False" ]]; then ready=true; break; fi
    sleep 0.1
  done
  [[ "$ready" == true ]] || { echo "FAIL: mpv did not start playback."; stop "$pid"; return 1; }
  sleep "$settle_s"
  [[ "$(mpv_get "$sock" core-idle hwdec-current video-params/w video-params/h)" == \
    "core-idle=False hwdec-current=nvdec video-params/w=1920 video-params/h=1080" ]] \
    || { echo "FAIL: mpv is idle or is not decoding 1080p with nvdec."; stop "$pid"; return 1; }
  measure "$out" "$sock" || { stop "$pid"; return 1; }
  props=$(mpv_get "$sock" hwdec-current video-format video-params/w video-params/h \
    container-fps estimated-vf-fps frame-drop-count decoder-frame-drop-count current-vo) \
    || { echo "FAIL: mpv playback metadata unavailable."; stop "$pid"; return 1; }
  mpv_metadata_valid "$props" || { stop "$pid"; return 1; }
  [[ "$(mpv_get "$sock" core-idle)" == "core-idle=False" ]] \
    || { echo "FAIL: mpv stopped during sampling."; stop "$pid"; return 1; }
  echo "mpv $props" >>"$out/meta.txt"
  stop "$pid"
  summarize "$out"
}

# run_bilinux OUT [fs|win]: fullscreen (default) or a maximized column.
run_bilinux() {
  local out="$1" mode="${2:-fs}" i ready=false
  meta "$out" "bilinux live:$room mode=$mode" || return 1
  # The real config dir: the live page needs the stored login for 原画.
  BILINUX_STATS=1 BILINUX_LOG=bilinux=info,player=info \
    "$bin" --hwdec nvdec "live:$room" 2>"$out/stats.txt" &
  local pid=$!
  active_player="$pid"
  for (( i = 0; i < 200; i++ )); do
    kill -0 "$pid" 2>/dev/null || break
    if grep -q 'live state state=Playing' "$out/stats.txt" 2>/dev/null; then ready=true; break; fi
    sleep 0.1
  done
  [[ "$ready" == true ]] || { echo "FAIL: bilinux did not start playback."; stop "$pid"; return 1; }
  if [[ "$mode" == win ]]; then
    windowed "$out" "$pid" "$bili_app" || { stop "$pid"; return 1; }
  elif ! fullscreen "$out" "$pid" "$bili_app" request; then
    stop "$pid"; return 1
  fi
  sleep "$settle_s"
  local first_stats
  first_stats=$(grep '^stats t=' "$out/stats.txt" | tail -1)
  [[ "$first_stats" == *"hwdec=nvdec"* && "$first_stats" =~ renders=[1-9] ]] \
    || { echo "FAIL: bilinux has no hardware-decoded video frames."; stop "$pid"; return 1; }
  if ! python3 -I -c '
import re, sys
match = re.search(r"(?:^| )fps=([0-9.]+)(?: |$)", sys.argv[1])
sys.exit(0 if match and 59 <= float(match[1]) <= 61 else 1)
' "$first_stats"; then
    echo "FAIL: bilinux video is not 60 fps."; stop "$pid"; return 1
  fi
  local states_before stats_before
  states_before=$(grep -c 'live state' "$out/stats.txt")
  stats_before=$(grep -c '^stats t=' "$out/stats.txt")
  measure "$out" "$bin" "$pid" || { stop "$pid"; return 1; }
  [[ "$(grep -c 'live state' "$out/stats.txt")" == "$states_before" ]] && kill -0 "$pid" 2>/dev/null \
    || { echo "FAIL: live playback changed state during sampling."; stop "$pid"; return 1; }
  video_samples "$out/stats.txt" "$stats_before" || { stop "$pid"; return 1; }
  if want M; then
    same_selection "$root/M/launch.log" "$out/stats.txt" || { stop "$pid"; return 1; }
  fi
  stop "$pid"
  summarize "$out"
}

main() {
  local status
  parse_args "$@"; status=$?
  [[ "$status" != 3 ]] || return 0
  [[ "$status" == 0 ]] || return "$status"
  cd "$(dirname "${BASH_SOURCE[0]}")/../.." || return 1
  unset CARGO_TARGET_DIR
  mkdir -p "$root" || return 1
  local tool
  for tool in niri nvidia-smi mpv python3 cargo; do
    command -v "$tool" >/dev/null || { echo "missing tool: $tool"; return 1; }
  done
  cargo build --release -p bilinux >/dev/null || { echo "build failed"; return 1; }
  niri msg outputs 2>/dev/null | grep -q '240\.' \
    || echo "WARNING: 240Hz not detected; do NOT change modes. Record the current refresh rate."
  niri_pid=$(pgrep -x niri | head -1)
  [[ -n "$niri_pid" ]] || { echo "niri process not found"; return 1; }
  trap cleanup EXIT
  trap 'exit 130' INT
  trap 'exit 143' TERM
  [[ -n "$only" ]] || : >"$root/summary.txt"
  echo "屏幕上只留一个窗口，240Hz 不变。采样期间不要动鼠标、不要切窗口。结果目录：$root"
  read -r -p "确认 mpv 和 bilinux 都有 opacity 1.0 的 niri 规则（否则 Ctrl-C），按 Enter " _ || return 1
  if want I; then
    read -r -p "== I 空闲基线：关掉所有窗口，准备好后按 Enter " _ || return 1
    meta "$root/I" idle && measure "$root/I" "" && summarize "$root/I" || return 1
  fi
  if want M; then
    read -r -p "== M mpv 播同一条直播流（全屏）：按 Enter " _ || return 1
    run_mpv "$root/M" || return 1
  fi
  if want B; then
    read -r -p "== B bilinux 直播页（全屏）：按 Enter " _ || return 1
    run_bilinux "$root/B" || return 1
  fi
  if want BW; then
    read -r -p "== BW bilinux 直播页（窗口，niri 最大化列）：按 Enter " _ || return 1
    run_bilinux "$root/BW" win || return 1
  fi
  echo "== 结束。汇总：$root/summary.txt"
  grep -hE '^(### |cost |niri cpu|fullscreen|mpv |planes)' "$root/summary.txt"
}

# Sourcing exposes only helpers for offline regression tests; it never opens a window.
if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  main "$@"
fi
