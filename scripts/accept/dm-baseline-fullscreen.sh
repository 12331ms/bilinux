#!/usr/bin/env bash
# Fullscreen baseline for task 11-02-dm-mainthread-cost: bilinux vs mpv, with
# and without danmaku, recording niri CPU next to the player's own cost.
# Run by the USER: one window on screen, 240Hz unchanged, controls hidden while
# sampling. Never changes display mode or caps the frame rate. Follows
# perf-measurement.md (rule 11: app fullscreen, not niri maximize).
#
# Rounds (20 s each, 1080p60 h264 sample, B2 danmaku fixture):
#   I   idle desktop (GPU / CPU floor)
#   M0  mpv, no subtitles, --fs
#   M   mpv + the fixture ASS (--sub-file), --fs
#   B0  bilinux local file, no danmaku, fullscreen via niri (default
#       --video-path surface: the video in its own subsurface)
#   B0G like B0 with --video-path offload (GtkGraphicsOffload, the old path)
#   B2  bilinux local file + the fixture JSON (--dm-file), fullscreen via niri
#       (default path: danmaku drawn by the dm-compose thread into its own
#       subsurface above the video one)
#   B2G like B2 with --video-path offload (GTK danmaku overlay, the old path)
#   B2P like B2 with a user-space perf record of the dm-compose thread
#       (perf.data + report.txt); perf inflates CPU, read the distribution
#       only.
#   B1  (optional) bilinux detail page of a BV, the user opens it and presses f
# Every bilinux round also samples KMS plane FB ids (scripts/probes/plane_fb.sh
# -> planes.txt; PLANES=0 turns it off). B2 / B2P stats.txt carry "dm compose
# split" lines (per-second dm-compose thread CPU per section; BILINUX_STATS=1).
# Output: /tmp/bilinux-baseline/<round>/ and summary.txt.
# Usage: scripts/accept/dm-baseline-fullscreen.sh [--seconds 20] [--only M,B0,B2,B1] [--bv BV...]
set -uo pipefail
cd "$(dirname "$0")/../.."
unset CARGO_TARGET_DIR

secs=20; only=""; bv=BV1z9Jy6rE4y
while [[ $# -gt 0 ]]; do
  case "$1" in
    --seconds) secs="$2"; shift 2;;
    --only) only=",$2,"; shift 2;;
    --bv) bv="$2"; shift 2;;
    *) echo "unknown arg $1"; exit 2;;
  esac
done
want() { [[ -z "$only" || "$only" == *",$1,"* ]]; }

root=/tmp/bilinux-baseline
mkdir -p "$root"
cache="${XDG_CACHE_HOME:-$HOME/.cache}/bilinux"
sample="$(scripts/measure/sample.sh h264)"
python3 -I scripts/measure/dm_fixture.py --out-dir "$cache" >/dev/null
ass="$cache/dm-fixture.ass"
json="$cache/dm-fixture.json"
[[ -s "$ass" && -s "$json" ]] || { echo "fixture missing in $cache"; exit 1; }
cargo build --release -p bilinux >/dev/null || { echo "build failed"; exit 1; }
bin=target/release/bilinux
bili_app=io.github._12331ms.Bilinux
hide_s=7.5   # bilinux control bar auto-hide after start (do not move the mouse)

niri msg outputs 2>/dev/null | grep -q '240\.' \
  || echo "WARNING: 240Hz mode not detected — record it; do NOT change modes for this test."
for a in mpv "$bili_app"; do
  grep -qs "app-id=\"$a\"" "$HOME/.config/niri/rules.kdl" \
    || echo "WARNING: no niri opacity 1.0 rule for $a (see perf-measurement.md)."
done
niri_pid=$(pgrep -x niri | head -1)
[[ -n "$niri_pid" ]] || { echo "niri process not found"; exit 1; }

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

# fullscreen OUT PID APP_ID [request]: waits for the window, fullscreens it via
# niri when "request" is given, and records the state in meta.txt.
fullscreen() {
  local out="$1" pid="$2" app="$3" req="${4:-}" win="" i fs wsize output
  for (( i = 0; i < 50; i++ )); do
    win=$(niri_window "$pid" "$app"); [[ -n "$win" ]] && break
    sleep 0.1
  done
  if [[ -z "$win" ]]; then
    echo "WARNING: $app window not found in niri after 5 s."
    echo "fullscreen=no (window not found)" >>"$out/meta.txt"; return
  fi
  [[ -n "$req" && "${win#* }" != yes* ]] && niri msg action fullscreen-window --id "${win%% *}" >/dev/null 2>&1
  for (( i = 0; i < 30; i++ )); do
    win=$(niri_window "$pid" "$app"); [[ "${win#* }" == yes* ]] && break
    sleep 0.1
  done
  read -r _ fs wsize output <<<"$win"
  [[ "$fs" == yes ]] || echo "WARNING: niri does not report $app fullscreen (window $wsize)."
  echo "fullscreen=$fs window=$wsize output=$output" >>"$out/meta.txt"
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

meta() {
  local out="$1"; shift
  mkdir -p "$out"; rm -f "$out"/*
  {
    echo "git=$(git rev-parse --short HEAD 2>/dev/null) dirty=$(git status --porcelain 2>/dev/null | grep -c .)"
    echo "round=$(basename "$out") $*"
    echo "sample=$sample seconds=$secs"
    echo "date=$(date -Is)"
  } >"$out/meta.txt"
}

# measure OUT MATCH [PID]: cost.py (matched processes, GPU) + niri CPU, and
# bilinux per-thread CPU when PID is given, all over the same $secs. With
# PLANES (default 1; 0 turns it off), also KMS plane FB ids (plane_fb.sh).
measure() {
  local out="$1" match="$2" pid="${3:-}" np tp="" pp=""
  niri_cpu "$niri_pid" "$secs" >"$out/niri.txt" 2>&1 &
  np=$!
  if [[ "${PLANES:-1}" == 1 ]]; then
    scripts/probes/plane_fb.sh --seconds "$secs" >"$out/planes.txt" 2>&1 &
    pp=$!
  fi
  if [[ -n "$pid" ]]; then
    scripts/measure/threads.py --pid "$pid" --seconds "$secs" --top 12 >"$out/threads.txt" 2>&1 &
    tp=$!
  fi
  scripts/measure/cost.py --label "$(basename "$out")" --seconds "$secs" ${match:+--match "$match"} \
    >"$out/cost.txt" 2>&1
  wait "$np"; [[ -n "$tp" ]] && wait "$tp"; [[ -n "$pp" ]] && wait "$pp"
  summarize "$out"
}

summarize() {
  local out="$1"
  {
    echo "### $(basename "$out")"
    grep -E '^(round|fullscreen)' "$out/meta.txt"
    grep '^cost ' "$out/cost.txt" || tail -3 "$out/cost.txt"
    echo "niri cpu median=$(median_total "$out/niri.txt")%"
    if [[ -s "$out/threads.txt" ]]; then
      echo "bilinux threads (last second):"
      awk '/^t=/{blk=""} {blk=blk $0 "\n"} END{printf "%s", blk}' "$out/threads.txt" | head -8
    fi
    if [[ -s "$out/stats.txt" ]]; then
      echo "stats (last 3 s):"; grep '^stats t=' "$out/stats.txt" | tail -3
      echo "offload: $(grep -c 'Attaching' "$out/stats.txt") attaching, $(grep -c '🗙' "$out/stats.txt") 🗙"
      grep -m6 -E 'video presentation switched|subsurface unavailable|presentation failed|compositor globals' "$out/stats.txt"
      grep 'dm compose split' "$out/stats.txt" | tail -3 | sed 's/^.*dm compose split/dm compose split/'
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
  kill -TERM "$1" 2>/dev/null || true
  wait "$1" 2>/dev/null || true
  sleep 1
}

run_mpv() {
  local out="$1"; shift
  meta "$out" "mpv $*"
  mpv --no-config --hwdec=nvdec --vo=gpu-next --video-sync=audio --fs --loop-file=inf \
    "$@" "$sample" >"$out/mpv.log" 2>&1 &
  local pid=$!
  fullscreen "$out" "$pid" mpv
  sleep 3   # OSC / cursor settle; mpv hides them on its own
  measure "$out" "$sample"
  stop "$pid"
}

run_bilinux() {
  local out="$1"; shift
  local cfg; cfg="$(mktemp -d)"
  meta "$out" "bilinux $*"
  local t0=$EPOCHREALTIME
  BILINUX_CONFIG_DIR="$cfg" BILINUX_STATS=1 GDK_DEBUG=offload BILINUX_LOG=bilinux=info,player=info \
    "$bin" --hwdec nvdec --loop "$@" "$sample" 2>"$out/stats.txt" &
  local pid=$!
  fullscreen "$out" "$pid" "$bili_app" request
  sleep "$(awk -v t0="$t0" -v now="$EPOCHREALTIME" -v d="$hide_s" 'BEGIN { r = t0 + d - now; print (r > 0 ? r : 0) }')"
  measure "$out" "$bin" "$pid"
  stop "$pid"
  rm -rf "$cfg"
}

[[ -n "$only" ]] || : >"$root/summary.txt"
echo "屏幕上只留一个窗口，240Hz 不变。每轮自动启动并全屏，采样期间不要动鼠标、不要切窗口。结果目录：$root"

if want I; then
  read -r -p "== I 空闲基线：关掉所有窗口，准备好后按 Enter " _
  meta "$root/I" idle
  measure "$root/I" ""
fi
if want M0; then
  read -r -p "== M0 mpv 无弹幕（全屏）：按 Enter " _
  run_mpv "$root/M0"
fi
if want M; then
  read -r -p "== M mpv + 同一份 ASS 弹幕（全屏）：按 Enter " _
  run_mpv "$root/M" --sub-file="$ass" --sub-ass-override=no
fi
if want B0; then
  read -r -p "== B0 bilinux 无弹幕（全屏）：按 Enter " _
  run_bilinux "$root/B0"
fi
if want B0G; then
  read -r -p "== B0G bilinux 无弹幕，旧路径 --video-path offload（全屏）：按 Enter " _
  run_bilinux "$root/B0G" --video-path offload
fi
if want B2; then
  read -r -p "== B2 bilinux 弹幕 + 同一份弹幕，默认路径（自管视频 / 弹幕子 surface，全屏）：按 Enter " _
  run_bilinux "$root/B2" --dm-file "$json"
fi
if want B2G; then
  read -r -p "== B2G bilinux 弹幕，旧路径 --video-path offload（GTK 弹幕层，全屏）：按 Enter " _
  run_bilinux "$root/B2G" --video-path offload --dm-file "$json"
fi
if want B2P; then
  read -r -p "== B2P 同 B2，另对 dm-compose 线程做 perf 采样（只看分布）：按 Enter " _
  out="$root/B2P"
  meta "$out" "bilinux --dm-file perf dm-compose"
  cfg="$(mktemp -d)"
  t0=$EPOCHREALTIME
  BILINUX_CONFIG_DIR="$cfg" BILINUX_STATS=1 GDK_DEBUG=offload BILINUX_LOG=bilinux=info,player=info \
    "$bin" --hwdec nvdec --loop --dm-file "$json" "$sample" 2>"$out/stats.txt" &
  pid=$!
  fullscreen "$out" "$pid" "$bili_app" request
  sleep "$(awk -v t0="$t0" -v now="$EPOCHREALTIME" -v d="$hide_s" 'BEGIN { r = t0 + d - now; print (r > 0 ? r : 0) }')"
  tid=$(grep -lx dm-compose /proc/"$pid"/task/*/comm 2>/dev/null | head -1 | cut -d/ -f5)
  if [[ -n "$tid" ]]; then
    perf record -e cpu-clock:u -F 999 --call-graph dwarf,16384 --user-callchains \
      -t "$tid" -o "$out/perf.data" -- sleep "$secs" >"$out/perf.log" 2>&1
    perf report -i "$out/perf.data" --no-children --sort dso,sym --stdio 2>/dev/null \
      | grep -E '^ +[0-9]' | head -40 >"$out/report.txt"
    perf report -i "$out/perf.data" --children --sort sym --stdio -g none 2>/dev/null \
      | grep -E '^ +[0-9]' | head -60 >"$out/report-children.txt"
  else
    echo "WARNING: dm-compose thread not found (own presentation not active?)" | tee "$out/perf.log"
  fi
  stop "$pid"
  rm -rf "$cfg"
  {
    echo "### B2P"
    grep 'dm compose split' "$out/stats.txt" | tail -3 | sed 's/^.*dm compose split/dm compose split/'
    head -15 "$out/report.txt" 2>/dev/null
    echo
  } | tee -a "$root/summary.txt"
fi
if want B1; then
  read -r -p "== B1（可选）详情页 $bv：跑吗？[y/N] " a
  if [[ "$a" == [yY]* ]]; then
    out="$root/B1"
    meta "$out" "bilinux detail page $bv"
    BILINUX_STATS=1 GDK_DEBUG=offload BILINUX_LOG=bilinux=info,player=info "$bin" 2>"$out/stats.txt" &
    pid=$!
    read -r -p "   打开 $bv 详情页、开始播放、按 f 全屏，鼠标移开等控制条隐藏后按 Enter " _
    fullscreen "$out" "$pid" "$bili_app"
    measure "$out" "$bin" "$pid"
    stop "$pid"
  fi
fi

echo "== 结束。汇总：$root/summary.txt"
grep -hE '^(### |cost |niri cpu|fullscreen|planes|dm compose split)' "$root/summary.txt"
