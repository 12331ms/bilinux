#!/usr/bin/env bash
# On-screen cost of the home card grid for task 11-14-ui-design-system:
# baseline binary (main@3400f06) vs the new card design, same window, same
# interactions. Run by the USER: one bilinux window on screen, 240Hz
# unchanged. Never changes display mode or caps the frame rate. Follows
# perf-measurement.md (sequential rounds, 12-20 s per-second samples, niri
# CPU next to the app's own).
#
# Rounds (each binary in turn, home recommend page, window left as niri opens it):
#   I       idle desktop (no bilinux window)
#   <b>-S   static: do not touch anything
#   <b>-R   scroll: scroll the grid steadily up and down with the touchpad
#   <b>-H   hover: sweep the pointer back and forth across the cards
#   N-Z     new binary only: hover one card ~1 s and move the pointer off the
#           window; press and hold a card, drag off it and release (so
#           nothing opens); leave the pointer outside and stay still;
#           paints must reach 0 within 1 s
# <b> is A (baseline) or N (new). Output: /tmp/bilinux-ui/<round>/, summary.txt.
# --only Z starts the new binary for the N-Z round alone.
# Usage: scripts/accept/ui-design-onscreen.sh [--seconds 12..20] [--only I,A,N,Z]
set -uo pipefail

secs=20; only=""
root=/tmp/bilinux-ui
bin_a=/tmp/bilinux-baseline/bilinux
bin_n=/tmp/bilinux-new/bilinux
bili_app=io.github._12331ms.Bilinux
settle_s=8
app_pid=""

while [[ $# -gt 0 ]]; do
  case "$1" in
    --seconds) secs="${2:-}"; shift 2;;
    --only) only=",${2:-},"; shift 2;;
    -h|--help) sed -n 2,20p "$0"; exit 0;;
    *) echo "unknown option $1" >&2; exit 2;;
  esac
done
[[ "$secs" =~ ^(1[2-9]|20)$ ]] || { echo "--seconds must be 12..20" >&2; exit 2; }
want() { [[ -z "$only" || "$only" == *",$1,"* ]]; }

for b in "$bin_a" "$bin_n"; do
  [[ -x "$b" ]] || { echo "missing binary $b (see the task's research/baseline-summary.md)" >&2; exit 1; }
done
pgrep -x bilinux >/dev/null && { echo "close every bilinux window first" >&2; exit 1; }
niri_pid=$(pgrep -x niri | head -1)
[[ -n "$niri_pid" ]] || { echo "niri not running" >&2; exit 1; }
mkdir -p "$root"

cleanup() { [[ -n "$app_pid" ]] && kill "$app_pid" 2>/dev/null; wait 2>/dev/null; }
trap cleanup EXIT INT TERM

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

# window_size PID -> "WxH" of the bilinux window niri shows for PID.
window_size() {
  python3 -I -c '
import json, subprocess, sys
pid, app = int(sys.argv[1]), sys.argv[2]
wins = json.loads(subprocess.run(["niri", "msg", "-j", "windows"], capture_output=True, text=True).stdout or "[]")
for w in wins:
    if w.get("app_id") == app and w.get("pid") == pid:
        print("{}x{}".format(*w["layout"]["window_size"])); break
' "$1" "$bili_app" 2>/dev/null
}

# round NAME MATCH PROMPT [LOG]: waits for Enter, samples cost + niri over
# $secs, and copies the paints lines printed meanwhile from LOG.
round() {
  local name="$1" match="$2" prompt="$3" log="${4:-}" out="$root/$1" np before=0
  mkdir -p "$out"
  : >"$out/cost.txt"; : >"$out/niri.txt"; : >"$out/paints.txt"
  echo
  echo "== $name: $prompt"
  read -r -p "   ready? press Enter, then do it for ${secs}s " _
  {
    echo "git=$(git rev-parse --short HEAD 2>/dev/null) dirty=$(git status --porcelain 2>/dev/null | grep -c .)"
    echo "round=$name match=${match:-none} seconds=$secs date=$(date -Is)"
    [[ -n "$app_pid" ]] && echo "window=$(window_size "$app_pid")"
    niri msg outputs 2>/dev/null | grep -E 'Current mode|Scale' | tr -s ' ' | tr '\n' ' '; echo
  } >"$out/meta.txt"
  [[ -n "$log" ]] && before=$(wc -l <"$log")
  niri_cpu "$niri_pid" "$secs" >"$out/niri.txt" 2>&1 & np=$!
  local args=(); [[ -n "$match" ]] && args=(--match "$match")
  scripts/measure/cost.py --label "$name" --seconds "$secs" "${args[@]}" >"$out/cost.txt" 2>&1
  wait "$np"
  [[ -n "$log" ]] && tail -n +"$((before + 1))" "$log" | grep -E '^stats t=[0-9]+ paints=' >"$out/paints.txt"
  echo "   $(tail -1 "$out/cost.txt")"
  [[ -s "$out/paints.txt" ]] && echo "   paints: $(awk -F'paints=' '{printf "%s ", $2}' "$out/paints.txt")"
}

# binary LABEL PATH [zonly]: starts PATH with paint stats, lets the home page
# load, then runs the S / R / H (and Z for N) rounds, or only Z with zonly.
binary() {
  local label="$1" path="$2" zonly="${3:-}" log="$root/$1.log"
  [[ -n "$zonly" ]] && log="$root/$1-Z.log"
  : >"$log"
  echo
  echo "== starting $label ($path). Wait for the home page, keep this one window on screen."
  BILINUX_STATS=1 "$path" >/dev/null 2>"$log" & app_pid=$!
  sleep "$settle_s"
  kill -0 "$app_pid" 2>/dev/null || { echo "FAIL: $label exited, see $log"; app_pid=""; return 1; }
  if [[ -z "$zonly" ]]; then
    round "$label-S" "$path" "static: do not touch anything" "$log"
    round "$label-R" "$path" "scroll the grid steadily up and down" "$log"
    round "$label-H" "$path" "sweep the pointer across the cards, no clicks" "$log"
  fi
  [[ "$label" == N ]] && round "$label-Z" "$path" \
    "hover a card ~1 s, pointer out; press-hold a card, drag off, release; pointer out, stay still" "$log"
  kill "$app_pid" 2>/dev/null; wait "$app_pid" 2>/dev/null; app_pid=""
  sleep 2
}

want I && round I "" "idle desktop: no bilinux window, do not touch anything"
want A && binary A "$bin_a"
want N && binary N "$bin_n"
want Z && ! want N && binary N "$bin_n" zonly

python3 -I - "$root" <<'EOF' | tee "$root/summary.txt"
import re, statistics, sys
from pathlib import Path
root = Path(sys.argv[1])
med = lambda v: f"{statistics.median(v):.1f}" if v else "-"
print("round  cpu_med  niri_med  gpu_w_med  paints_med  paints_last5  window")
for d in sorted(p for p in root.iterdir() if p.is_dir()):
    cost = (d / "cost.txt").read_text() if (d / "cost.txt").exists() else ""
    m = re.search(r"cpu_median=(\S+).*gpu_w_median=(\S+)", cost)
    niri = [float(x) for x in re.findall(r"total=([\d.]+)", (d / "niri.txt").read_text())] if (d / "niri.txt").exists() else []
    paints = [int(x) for x in re.findall(r"paints=(\d+)", (d / "paints.txt").read_text())] if (d / "paints.txt").exists() else []
    win = re.search(r"window=(\S*)", (d / "meta.txt").read_text())
    print(f"{d.name:6} {m[1] if m else '-':>7}  {med(niri):>8}  {m[2] if m else '-':>9}  "
          f"{med(paints):>10}  {' '.join(map(str, paints[-5:])) or '-':>12}  {win[1] if win else '-'}")
EOF
echo "raw data: $root/<round>/"
