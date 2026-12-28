#!/usr/bin/env bash
# Danmaku overlay CPU split by thread (task 11-01-danmaku-overlay, B2 follow-up).
# Run by the USER: one window on screen, app fullscreen (f), 240Hz unchanged. Never
# changes display mode or caps the frame rate.
# Rounds (20 s each): bilinux danmaku on / off, mpv with / without the same ASS,
# all on the 1080p60 sample. cost.py and threads.py sample side by side.
# Usage: scripts/accept/dm-overlay-threads.sh
set -uo pipefail
cd "$(dirname "$0")/../.."
unset CARGO_TARGET_DIR

task_dir=/tmp/bilinux-accept/dm-overlay-threads
[[ -d "$task_dir" ]] || { echo "task dir missing: $task_dir"; exit 1; }
out="$task_dir/research/raw-thr-$(date +%m%d-%H%M%S)"
mkdir -p "$out"
git rev-parse --short HEAD >"$out/git-rev" 2>/dev/null || true

cache="${XDG_CACHE_HOME:-$HOME/.cache}/bilinux"
sample60="$(scripts/measure/sample.sh h264)"
ass="$cache/dm-fixture.ass"
json="$cache/dm-fixture.json"
[[ -s "$ass" && -s "$json" ]] || python3 -I scripts/measure/dm_fixture.py --out-dir "$cache" >/dev/null
cargo build --release -p bilinux >/dev/null || { echo "build failed"; exit 1; }
bin=target/release/bilinux

niri msg outputs >"$out/outputs.txt" 2>&1 || true
grep -q '240\.' "$out/outputs.txt" || echo "WARNING: 240Hz mode not detected — record it; do NOT change modes for this test."

pause() { read -r -p "$1  [Enter 开始计时] " _; }
measure() {
  local label="$1" pid="$2" match="$3"
  echo "t_start $label $(date +%s.%N)" >>"$out/marks.txt"
  scripts/measure/threads.py --pid "$pid" --seconds 20 --top 12 >"$out/$label-threads.txt" &
  local tp=$!
  scripts/measure/cost.py --label "$label" --seconds 20 --match "$match" | tee "$out/$label-cost.txt"
  wait "$tp"
  echo "t_end $label $(date +%s.%N)" >>"$out/marks.txt"
}
stop() { kill -TERM "$1" 2>/dev/null || true; wait "$1" 2>/dev/null || true; sleep 1; }

cfg="$(mktemp -d)"
trap 'rm -rf "$cfg"' EXIT

echo "== 1/4 bilinux 弹幕开：1080p60 样片，按 f 应用全屏，唯一窗口，控制条藏起来。"
BILINUX_CONFIG_DIR="$cfg" BILINUX_STATS=1 BILINUX_LOG=bilinux=info \
  "$bin" --loop --dm-file "$json" "$sample60" 2>"$out/bilinux.log" &
pid=$!
pause "摆好后，鼠标移开"
measure on "$pid" target/release/bilinux

echo "== 2/4 bilinux 弹幕关：按 d 关掉弹幕，保持播放，等 OSD 消失。"
pause "关好后，鼠标移开"
measure off "$pid" target/release/bilinux
stop "$pid"

echo "== 3/4 mpv + 同一份 ASS（按片源 60fps 画弹幕），按 f 应用全屏，唯一窗口。"
mpv --no-config --hwdec=nvdec --vo=gpu-next --video-sync=audio \
  --sub-file="$ass" --sub-ass-override=no --loop-file=inf "$sample60" >"$out/mpv-ass.log" 2>&1 &
mpid=$!
pause "摆好后"
measure mpv-ass "$mpid" "$sample60"
stop "$mpid"

echo "== 4/4 mpv 不带弹幕，按 f 应用全屏，唯一窗口。"
mpv --no-config --hwdec=nvdec --vo=gpu-next --video-sync=audio \
  --loop-file=inf "$sample60" >"$out/mpv-plain.log" 2>&1 &
mpid=$!
pause "摆好后"
measure mpv-plain "$mpid" "$sample60"
stop "$mpid"

echo "== 结束。结果目录：$out"
grep -h '^cost ' "$out"/*-cost.txt
