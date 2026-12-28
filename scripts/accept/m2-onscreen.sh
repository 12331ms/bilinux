#!/usr/bin/env bash
# M2 on-screen acceptance (C6–C10). Run by the USER, logged in, one window at a time, 240Hz unchanged.
# Usage: scripts/accept/m2-onscreen.sh <1080P-video BV> <C7-video BV>
# C7 checks that paints follow the stream frame rate (hard rule 1). Non-VIP
# accounts get no 60fps qn (74/116) as of 2026-10-21, so any stream works;
# a 60fps one is preferred when available.
set -uo pipefail
cd "$(dirname "$0")/../.."
# The binary below is read from ./target; a custom target dir would run a stale build.
unset CARGO_TARGET_DIR
[[ $# -eq 2 ]] || { echo "usage: $0 <1080P BV> <C7 BV>"; exit 2; }
v1080="$1"; vc7="$2"; free4k=BV1NGZtBwELa
cargo build --release -p bilinux >/dev/null || { echo "build failed"; exit 1; }
bin=target/release/bilinux
out="/tmp/bilinux-accept/m2/raw-$(date +%m%d-%H%M%S)"; mkdir -p "$out"
git rev-parse --short HEAD > "$out/git-rev"
res=()
ask() { local a; read -r -p "$2 [y/n] " a; [[ "$a" == y* ]] && res+=("PASS $1") || res+=("FAIL $1"); }
stat() { grep '^stats ' "$1" | tail -1 | grep -o 'hwdec=[^ ]*'; }

"$bin" --api-selftest 2>/dev/null | grep -q 'nav ok login=yes' || { echo "请先登录（运行 bilinux 扫码）"; exit 1; }

echo "== C6 1080P：窗口打开后最大化，看标签、拖动进度（键盘 ←/→ 或 mpv 默认按键不可用时略过拖动），完成后关闭"
BILINUX_STATS=1 "$bin" --qn 80 "$v1080" 2>"$out/c6.txt"
echo "  $(stat "$out/c6.txt")"
[[ "$(stat "$out/c6.txt")" == hwdec=nvdec ]] && ask C6-1080p "标签显示 1080P、音画同步、画面正常？" || res+=("FAIL C6-1080p ($(stat "$out/c6.txt"))")

echo "== C7 重绘跟随帧率 + 成本：摆好后不要再动窗口、不要暂停；20 秒后脚本采样结束会自动关闭"
BILINUX_STATS=1 "$bin" "$vc7" 2>"$out/c7-stats.txt" &
pid=$!
read -r -p "摆好窗口后 [Enter] " _
scripts/measure/cost.py --label m2-c7 --seconds 20 --match target/release/bilinux | tee "$out/c7-cost.txt" | tail -1
kill "$pid" 2>/dev/null; wait "$pid" 2>/dev/null
python3 -I - "$out/c7-stats.txt" <<'PY' && res+=("PASS C7-paints") || res+=("FAIL C7-paints")
import sys, statistics as st
rows=[dict(p.split("=",1) for p in l.split()[1:]) for l in open(sys.argv[1]) if l.startswith("stats ")][-20:]
if not rows: print("  no stats rows"); sys.exit(1)
p=st.median(int(r["paints"]) for r in rows); f=st.median(float(r["fps"]) for r in rows)
print(f"  paints_median {p} stream_fps {f:.3f}"); sys.exit(0 if f > 0 and abs(p - f) <= 3 else 1)
PY

echo "== C8 三种编码（每个窗口出画面后关闭即可）"
for c in av1 hevc avc; do
  BILINUX_STATS=1 "$bin" --qn 80 --codec "$c" "$v1080" 2>"$out/c8-$c.txt"
  ask "C8-$c" "$c 出画面了吗？（标签应显示 ${c^^}）"
done

echo "== R9 编码成本（不判 PASS/FAIL）：同一 1080P 视频，每种编码摆好窗口后不要再动，20 秒后自动关闭"
for c in av1 hevc avc; do
  BILINUX_STATS=1 "$bin" --qn 80 --codec "$c" "$v1080" 2>"$out/r9-$c-stats.txt" &
  pid=$!
  read -r -p "$c：摆好窗口后 [Enter] " _
  scripts/measure/cost.py --label "m2-r9-$c" --seconds 20 --match target/release/bilinux | tee "$out/r9-$c-cost.txt" | tail -1
  kill "$pid" 2>/dev/null; wait "$pid" 2>/dev/null
done

echo "== C9 限免 4K（条件项）"
BILINUX_STATS=1 "$bin" --qn 120 "$free4k" 2>"$out/c9.txt"
read -r -p "标签显示 4K 吗？y=是并且播放正常 / n=显示 4K 但播放异常 / s=没有提供 4K [y/n/s] " a
case "$a" in y*) res+=("PASS C9-4k");; s*) res+=("SKIP C9-4k");; *) res+=("FAIL C9-4k");; esac

echo "== C10 账户窗口输入：输入一个 BV 号播放，再输入 'not-a-video' 看错误提示"
"$bin" 2>"$out/c10.txt"
ask C10-input "输入框能打开播放窗口，无效输入显示错误且没有崩溃？"

printf '%s\n' "${res[@]}" | tee "$out/result.txt"
if printf '%s\n' "${res[@]}" | grep -q '^FAIL'; then echo "RESULT m2-onscreen FAIL raw=$out"; exit 1; else echo "RESULT m2-onscreen PASS raw=$out"; fi
