#!/usr/bin/env bash
# Profile bilinux's user-space CPU with perf while playing the 1080p60 sample
# fullscreen (niri fullscreen-window, same state as the app's `f` key). Run by
# the USER (opens one window). Never changes display mode or caps the frame rate.
# Usage:
#   scripts/measure/profile.sh [--gsk default|gl|vulkan] [--seconds 15] [--dm] [--stack 16384]
#   scripts/measure/profile.sh --all [--seconds 20] [--stack 16384]
#     --gsk  default (GSK_RENDERER unset, the default) | gl (alias ngl) | vulkan
#     --dm   load the same danmaku fixture as dm-overlay-onscreen.sh B2
#            (dm_fixture.py JSON via --dm-file); without it no danmaku at all
#     --all  four rounds in a row: default dm, default nodm, vulkan dm, vulkan nodm
#     --stack  dwarf stack bytes copied per sample (max 65528); raise it when
#            perf_frame_split.py reports many "truncated" samples
# Output per round: /tmp/bilinux-profile/<gsk>-<dm|nodm>/{perf.data,stats.txt,meta.txt}
# meta.txt records the renderer GTK actually picked (GSK_DEBUG=renderer prints
# one "Using renderer" line per surface, not per frame), whether niri reports
# the window fullscreen, and the output mode.
# Analyse: scripts/probes/perf_frame_split.py <dir> [--compare <dir>]
set -uo pipefail
cd "$(dirname "$0")/../.."
unset CARGO_TARGET_DIR

gsk=default; secs=""; dm=0; all=0; stack=16384
while [[ $# -gt 0 ]]; do
  case "$1" in
    --gsk) gsk="$2"; shift 2;;
    --seconds) secs="$2"; shift 2;;
    --dm) dm=1; shift;;
    --all) all=1; shift;;
    --stack) stack="$2"; shift 2;;
    *) echo "unknown arg $1"; exit 2;;
  esac
done
[[ -n "$secs" ]] || { (( all )) && secs=20 || secs=15; }
[[ "$gsk" == ngl ]] && gsk=gl
case "$gsk" in default|gl|vulkan) ;; *) echo "unknown --gsk $gsk (default|gl|vulkan)"; exit 2;; esac

root=/tmp/bilinux-profile
cache="${XDG_CACHE_HOME:-$HOME/.cache}/bilinux"
sample="$(scripts/measure/sample.sh h264)"
json="$cache/dm-fixture.json"
[[ -s "$json" ]] || python3 -I scripts/measure/dm_fixture.py --out-dir "$cache" >/dev/null
[[ -s "$json" ]] || { echo "fixture missing: $json"; exit 1; }
cargo build --release -p bilinux >/dev/null || { echo "build failed"; exit 1; }
bin=target/release/bilinux

niri msg outputs 2>/dev/null | grep -q '240\.' \
  || echo "WARNING: 240Hz mode not detected — record it; do NOT change modes for this test."
grep -qs 'app-id="io.github._12331ms.Bilinux"' "$HOME/.config/niri/rules.kdl" \
  || echo "WARNING: no niri opacity 1.0 rule for bilinux (see perf-measurement.md)."

# perf must start bilinux itself: with Yama ptrace_scope=1, attaching to an
# already running process (-p) is refused. --delay skips the startup (and the
# auto-hide of the control bar, which needs the mouse to stay still).
delay_ms=7500

app_id=io.github._12331ms.Bilinux

# niri_window PID -> "<window id> <fullscreen yes|no> <WxH> <output>" for the
# bilinux window owned by PID (empty if none). niri 26.04 has no fullscreen
# flag in its JSON: fullscreen = window size equals the output's logical size.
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
' "$1" "$app_id" 2>/dev/null
}

# output_mode NAME -> "WxH@Hz scale=S logical=WxH"
output_mode() {
  python3 -I -c '
import json, subprocess, sys
o = json.loads(subprocess.run(["niri", "msg", "-j", "outputs"], capture_output=True, text=True, check=True).stdout).get(sys.argv[1])
if not o or o.get("current_mode") is None:
    print("unknown"); sys.exit(0)
m, l = o["modes"][o["current_mode"]], o["logical"]
print("{}x{}@{:.3f} scale={} logical={}x{}".format(m["width"], m["height"], m["refresh_rate"] / 1000, l["scale"], l["width"], l["height"]))
' "$1" 2>/dev/null || echo unknown
}

# round GSK DM(0|1)
round() {
  local g="$1" d="$2" tag out cfg pp bpid t0 win="" i
  tag="$g-$( (( d )) && echo dm || echo nodm)"
  out="$root/$tag"; mkdir -p "$out"; rm -f "$out"/perf.data* "$out/stats.txt"
  cfg="$(mktemp -d)"
  local env_gsk=() dm_args=()
  # GTK 4.24 renamed the "ngl" renderer to "gl"; "default" leaves it unset.
  [[ "$g" != default ]] && env_gsk=(GSK_RENDERER="$g")
  (( d )) && dm_args=(--dm-file "$json")
  {
    echo "tag=$tag gsk=$g dm=$d seconds=$secs delay_ms=$delay_ms stack=$stack"
    echo "git=$(git rev-parse --short HEAD 2>/dev/null) dirty=$(git status --porcelain 2>/dev/null | grep -c .)"
    echo "sample=$sample"; (( d )) && echo "dm_file=$json"
    echo "date=$(date -Is)"
  } >"$out/meta.txt"
  t0=$EPOCHREALTIME
  env "${env_gsk[@]}" GSK_DEBUG=renderer BILINUX_CONFIG_DIR="$cfg" BILINUX_STATS=1 BILINUX_LOG=bilinux=info \
    perf record -e cpu-clock:u -F 999 --call-graph "dwarf,$stack" --user-callchains \
    --delay="$delay_ms" -o "$out/perf.data" -- \
    "$bin" --hwdec nvdec --loop "${dm_args[@]}" "$sample" 2>"$out/stats.txt" &
  pp=$!
  # Fullscreen once the window is mapped (poll up to ~5 s), well before
  # sampling starts at delay_ms.
  for (( i = 0; i < 50; i++ )); do
    bpid=$(pgrep -x -P "$pp" bilinux | head -1)
    [[ -n "$bpid" ]] && win=$(niri_window "$bpid")
    [[ -n "$win" ]] && break
    sleep 0.1
  done
  if [[ -z "$win" ]]; then
    echo "WARNING: bilinux window not found in niri after 5 s; not fullscreen."
    echo "fullscreen=no (window not found)" >>"$out/meta.txt"
  else
    [[ "${win#* }" == yes* ]] || niri msg action fullscreen-window --id "${win%% *}" >/dev/null 2>&1
    for (( i = 0; i < 20; i++ )); do
      sleep 0.1
      win=$(niri_window "$bpid"); [[ "${win#* }" == yes* ]] && break
    done
    read -r _ fs wsize output <<<"$win"
    [[ "$fs" == yes ]] || echo "WARNING: niri does not report bilinux fullscreen (window $wsize)."
    echo "fullscreen=$fs window=$wsize output=$output mode=$(output_mode "$output")" >>"$out/meta.txt"
  fi
  # Sleep out the rest of delay + sample window, measured from launch.
  sleep "$(awk -v t0="$t0" -v now="$EPOCHREALTIME" -v d="$delay_ms" -v s="$secs" \
    'BEGIN { r = t0 + d / 1000 + s - now; print (r > 0 ? r : 0) }')"
  pkill -TERM -x -P "$pp" bilinux 2>/dev/null || true
  wait "$pp" 2>/dev/null || true
  rm -rf "$cfg"
  grep -m1 'Environment variable GSK_RENDERER' "$out/stats.txt" | sed 's/^/gsk_env: /' >>"$out/meta.txt"
  { grep -m1 "Using renderer" "$out/stats.txt" || echo "Using renderer: not reported"; } \
    | sed 's/^/renderer: /' >>"$out/meta.txt"
  grep -E '^(fullscreen|renderer)' "$out/meta.txt"
  grep '^stats ' "$out/stats.txt" | tail -1
  echo "DONE $out/perf.data"
}

if (( all )); then
  echo "共 4 轮，每轮约 $(( delay_ms / 1000 + secs )) 秒：bilinux 自动全屏，7.5 秒后开始采样 ${secs} 秒，到时自动退出。"
  echo "每轮期间屏幕上只留 bilinux 一个窗口，不要动鼠标（控制条会自动隐藏）、不要切窗口。"
  n=0
  for g in default vulkan; do
    for d in 1 0; do
      n=$((n + 1))
      read -r -p "== 第 $n/4 轮：GSK=$g，弹幕$( (( d )) && echo 开 || echo 关)。准备好后按 Enter 启动 " _
      round "$g" "$d"
    done
  done
  echo "== 全部结束。结果在 $root/{default,vulkan}-{dm,nodm}/"
else
  echo "bilinux 启动后自动全屏，7.5 秒后开始采样 ${secs} 秒，期间请不要动鼠标和屏幕…"
  round "$gsk" "$dm"
fi
