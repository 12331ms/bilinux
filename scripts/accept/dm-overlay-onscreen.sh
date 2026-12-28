#!/usr/bin/env bash
# Danmaku overlay on-screen acceptance (task 11-01-danmaku-overlay, B1–B4).
# Run by the USER: one window on screen, app fullscreen (f), 240Hz unchanged, controls
# hidden while sampling. Never changes display mode or caps the frame rate.
# Usage: scripts/accept/dm-overlay-onscreen.sh [BV]
set -uo pipefail
cd "$(dirname "$0")/../.."
unset CARGO_TARGET_DIR

task_dir=/tmp/bilinux-accept/dm-overlay
[[ -d "$task_dir" ]] || { echo "task dir missing: $task_dir"; exit 1; }
out="$task_dir/research/raw-on-$(date +%m%d-%H%M%S)"
mkdir -p "$out"
git rev-parse --short HEAD >"$out/git-rev" 2>/dev/null || true
git diff --stat >"$out/git-diff-stat" 2>/dev/null || true

cache="${XDG_CACHE_HOME:-$HOME/.cache}/bilinux"
sample60="$(scripts/measure/sample.sh h264)"
python3 -I scripts/measure/dm_fixture.py --out-dir "$cache" --check | tee "$out/fixture-check.txt"
ass="$cache/dm-fixture.ass"
json="$cache/dm-fixture.json"
[[ -s "$ass" && -s "$json" ]] || { echo "fixture missing"; exit 1; }

cargo build --release -p bilinux >/dev/null || { echo "build failed"; exit 1; }
bin=target/release/bilinux
bv="${1:-BV1z9Jy6rE4y}"
res=()

niri msg outputs >"$out/outputs.txt" 2>&1 || true
grep -q '240\.' "$out/outputs.txt" || echo "WARNING: 240Hz mode not detected — record it; do NOT change modes for this test."

rules="${HOME}/.config/niri/rules.kdl"
{
  echo "== niri opacity"
  if [[ -f "$rules" ]] \
    && grep -q 'app-id="mpv"' "$rules" \
    && grep -q 'app-id="io.github._12331ms.Bilinux"' "$rules" \
    && grep -n '视频软件适配' -A20 "$rules" | grep -q 'opacity 1.0'; then
    echo "PASS niri-opacity mpv + bilinux have opacity 1.0"
  else
    echo "FAIL niri-opacity: $rules must give app-id=mpv and io.github._12331ms.Bilinux opacity 1.0"
    echo "GPU numbers will be invalid if this fails (see docs/architecture/perf-measurement.md)."
  fi
} | tee "$out/niri-opacity.txt"

pause() { read -r -p "$1  [Enter 继续] " _; }
ask() { local a; read -r -p "$2 [y/n] " a; [[ "$a" == y* ]] && res+=("PASS $1") || res+=("FAIL $1 ($a)"); }
mark() { echo "$1 $2 $(date +%s.%N)" >>"$out/marks.txt"; }
cost() {
  mark t_start "$1"
  scripts/measure/cost.py --label "$1" --seconds 20 ${2:+--match "$2"} | tee "$out/$1-cost.txt"
  mark t_end "$1"
}
stop() { kill -TERM "$1" 2>/dev/null || true; wait "$1" 2>/dev/null || true; sleep 1; }

echo "== 1/6 空闲基线：关掉其他窗口，屏幕上什么都不开。"
pause "准备好后"
cost idle

echo "== 2/6 B1：在 bilinux 里打开 $bv 的详情页（默认横屏布局，与原型同一路径），开始播放后按 f 应用全屏，唯一窗口，弹幕开着。"
BILINUX_DM_TRACE="$PWD/$out/b1-trace.csv" BILINUX_STATS=1 GDK_DEBUG=offload BILINUX_LOG=bilinux=debug \
  "$bin" 2>"$out/b1.log" &
pid=$!
pause "开始播放、摆好后，鼠标移开、控制条藏起来"
cost B1 target/release/bilinux

echo "== 3/6 B3 暂停：按空格暂停，等 OSD 消失。"
pause "暂停好后，鼠标移开"
cost B3-pause target/release/bilinux

echo "== 4/6 B3 操作（不计时）：在同一个窗口里依次做下面的操作，每做一项看一下弹幕。"
echo "   - 继续播放；用 ← / → 各 seek 两次"
echo "   - 打开弹幕设置，依次改透明度、字号、描边、粗体、显示区域，再改回来"
echo "   - 拖动窗口大小（按 f 退出全屏 → 拖动缩小 → 再按 f 全屏）"
mark t_start B3-ops
pause "都做完后"
mark t_end B3-ops
ask B3-ops "seek、改设置、缩放之后弹幕位置和样式都正确、没有卡顿？"
ask B4-b1 "B4 目测：滚动弹幕和原型最终版一样顺或更顺，没有重影、顿挫？"
stop "$pid"

echo "== 5/6 B2 对照：mpv + 同一份 ASS，1080p60 样片（mpv 按片源 60fps 画弹幕）。按 f 应用全屏，唯一窗口。"
mpv --no-config --hwdec=nvdec --vo=gpu-next --video-sync=audio \
  --sub-file="$ass" --sub-ass-override=no --loop-file=inf "$sample60" >"$out/mpv-ass.log" 2>&1 &
mpid=$!
pause "摆好窗口后"
cost B2-mpv "$sample60"
stop "$mpid"

echo "== 6/6 B2：bilinux 弹幕层 + 同一份弹幕（--dm-file），1080p60 样片。按 f 应用全屏，唯一窗口，控制条藏起来。"
cfg="$(mktemp -d)"
BILINUX_CONFIG_DIR="$cfg" BILINUX_DM_TRACE="$PWD/$out/b2-trace.csv" BILINUX_STATS=1 GDK_DEBUG=offload \
  BILINUX_LOG=bilinux=debug "$bin" --loop --dm-file "$json" "$sample60" 2>"$out/b2.log" &
pid=$!
pause "摆好后，鼠标移开"
cost B2 target/release/bilinux
ask B4-b2 "B4 目测（60fps 样片）：滚动弹幕顺，没有重影、顿挫？"
stop "$pid"
rm -rf "$cfg"

echo "== 结束。结果目录：$out"
printf '%s\n' "${res[@]}" | tee "$out/answers.txt"
grep -h '^cost ' "$out"/*-cost.txt
