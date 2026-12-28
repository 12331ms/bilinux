#!/usr/bin/env bash
# Playback controls on-screen acceptance (E6–E11). Run by the USER: one window on screen,
# app fullscreen (f), 240Hz unchanged. Usage: scripts/accept/m2b-onscreen.sh [VOD BV for the seek check]
set -uo pipefail
cd "$(dirname "$0")/../.."
unset CARGO_TARGET_DIR
bv="${1:-BV1GJ411x7h7}"
cargo build --release -p bilinux >/dev/null || { echo "build failed"; exit 1; }
bin=target/release/bilinux
sample="$(scripts/measure/sample.sh h264)"
out="/tmp/bilinux-accept/m2b/raw-$(date +%m%d-%H%M%S)"; mkdir -p "$out"
git rev-parse --short HEAD > "$out/git-rev"
log="$out/play.txt"
res=()
ask() { local a; read -r -p "$2 [y/n] " a; [[ "$a" == y* ]] && res+=("PASS $1") || res+=("FAIL $1"); }

# phase NAME LO HI SECONDS: paints median of the stats lines written during the phase
phase() {
  local name="$1" lo="$2" hi="$3" secs="$4" l0
  l0=$(wc -l <"$log")
  sleep "$secs"
  sed -n "$((l0 + 1)),\$p" "$log" > "$out/$name.txt"
  python3 -I - "$out/$name.txt" "$lo" "$hi" <<'PY' && res+=("PASS $name") || res+=("FAIL $name")
import sys, statistics as st
rows = [dict(p.split("=", 1) for p in l.split()[1:]) for l in open(sys.argv[1], errors="replace") if l.startswith("stats ")][-15:]
lo, hi = float(sys.argv[2]), float(sys.argv[3])
if len(rows) < 10: print(f"  only {len(rows)} stats rows"); sys.exit(1)
p = st.median(int(r["paints"]) for r in rows)
print(f"  paints_median {p} (want {lo:g}..{hi:g})"); sys.exit(0 if lo <= p <= hi else 1)
PY
}

echo "== 本地 1080p60 样片，--loop。窗口出来后按 f 应用全屏，屏幕上只留这一个窗口。"
BILINUX_STATS=1 GDK_DEBUG=offload "$bin" --loop "$sample" 2>"$log" &
pid=$!

read -r -p "E6：全屏后把鼠标移出窗口（或移到屏幕角落）别再动，等控制条消失，然后 [Enter] " _
scripts/measure/cost.py --label m2b-e6 --seconds 20 --match target/release/bilinux > "$out/e6-cost.txt" &
cpid=$!
phase E6-hidden-playing 57 63 17
wait "$cpid"; tail -1 "$out/e6-cost.txt"; res+=("INFO E11 $(tail -1 "$out/e6-cost.txt")")

read -r -p "E7：把鼠标移到进度条上停住不动（控制条应保持显示），然后 [Enter] " _
phase E7-visible-playing 57 64 17
if grep -q 'Attaching' "$out/E7-visible-playing.txt" && ! grep -q '🗙' "$out/E7-visible-playing.txt"; then
  res+=("PASS E9-offload"); else res+=("FAIL E9-offload (no Attaching or 🗙 present)"); fi

kill -USR1 "$pid"
read -r -p "E8a：已暂停。把鼠标移出窗口别动，等控制条消失，然后 [Enter] " _
phase E8a-hidden-paused 0 0 17
read -r -p "E8b：仍是暂停。把鼠标移到进度条上停住不动，然后 [Enter] " _
phase E8b-visible-paused 0 1 17
kill -USR1 "$pid"

echo "== E10 功能检查（同一个窗口，随意操作）"
ask E10-seek-keys "←/→ 跳 5 秒、Shift+←/→ 跳 60 秒，都正确？"
ask E10-seek-drag "拖动或点击进度条能跳到对应位置？"
ask E10-volume "↑/↓ 调音量、m 静音，控制条上的显示正确？"
ask E10-fullscreen "f、双击视频进入/退出全屏，Esc 退出全屏？"
ask E10-autohide "停止操作 3 秒后控制条和光标都隐藏，动鼠标又出现？"
kill "$pid" 2>/dev/null; wait "$pid" 2>/dev/null

echo "== E10 点播：$bv 出画面后拖动进度条、按 →，确认能跳转，然后关闭窗口"
"$bin" "$bv" 2>"$out/vod.txt"
ask E10-vod-seek "点播视频能拖进度、按键跳转？"

printf '%s\n' "${res[@]}" | tee "$out/result.txt"
if printf '%s\n' "${res[@]}" | grep -q '^FAIL'; then echo "RESULT m2b-onscreen FAIL raw=$out"; exit 1; else echo "RESULT m2b-onscreen PASS raw=$out"; fi
