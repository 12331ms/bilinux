#!/usr/bin/env bash
# M0 on-screen acceptance (A3–A6). Run by the USER, not by an agent.
# Opens ONE window at a time; never changes display mode or refresh rate.
# Usage: scripts/accept/m0-onscreen.sh [--hwdec nvdec] [--gsk ngl|vulkan|default]
set -uo pipefail
cd "$(dirname "$0")/../.."
hwdec=nvdec; gsk=default
while [[ $# -gt 0 ]]; do case "$1" in --hwdec) hwdec="$2"; shift 2;; --gsk) gsk="$2"; shift 2;; *) echo "unknown arg $1"; exit 2;; esac; done
task_dir=/tmp/bilinux-accept/m0
run_id="$(date +%m%d-%H%M%S)-$hwdec-$gsk"; out="$task_dir/raw-$run_id"; mkdir -p "$out"
sample="$(scripts/measure/sample.sh h264)"
cargo build --release -p bilinux >/dev/null || { echo "build failed"; exit 1; }
git rev-parse --short HEAD > "$out/git-rev" 2>/dev/null
niri msg outputs > "$out/outputs.txt" 2>&1
grep -q '240\.' "$out/outputs.txt" || echo "WARNING: 240Hz mode not detected in 'niri msg outputs' — record it; do NOT change modes for this test."
pause() { read -r -p "$1  [Enter 继续] " _; }

echo "== 1/3 空闲基线：请确保屏幕上没有视频窗口"; pause "准备好后"
scripts/measure/cost.py --label idle --seconds 15 | tee "$out/idle.txt" | tail -1

echo "== 2/3 基线 mpv：窗口打开后按 f 应用全屏，确保它是屏幕上唯一的窗口"
mpv --no-config --hwdec="$hwdec" --vo=gpu-next --video-sync=audio --loop-file=inf "$sample" >"$out/mpv.log" 2>&1 &
pause "摆好窗口后"
scripts/measure/cost.py --label mpv --seconds 20 --match "$sample" | tee "$out/mpv-cost.txt" | tail -1
pkill -x mpv; sleep 1

echo "== 3/3 bilinux：同样按 f 应用全屏，唯一窗口"
env_gsk=(); [[ "$gsk" != default ]] && env_gsk=(GSK_RENDERER="$gsk")
env "${env_gsk[@]}" BILINUX_STATS=1 target/release/bilinux --hwdec "$hwdec" --loop "$sample" 2>"$out/bilinux-stats.txt" &
bpid=$!
pause "摆好窗口后"
t0=$(grep -c '^stats ' "$out/bilinux-stats.txt")
scripts/measure/cost.py --label bilinux --seconds 20 --match target/release/bilinux | tee "$out/bilinux-cost.txt" | tail -1
t1=$(grep -c '^stats ' "$out/bilinux-stats.txt")
kill -USR1 "$bpid"; echo "已发送暂停信号，采样 8 秒…"; sleep 8
t2=$(grep -c '^stats ' "$out/bilinux-stats.txt")
kill "$bpid" 2>/dev/null; wait "$bpid" 2>/dev/null

read -r -p "A7 目测：画面方向正确、无撕裂/闪烁？[y/n] " a7
python3 -I - "$out" "$t0" "$t1" "$t2" "$a7" <<'PY'
import sys, statistics as st
out, t0, t1, t2, a7 = sys.argv[1], int(sys.argv[2]), int(sys.argv[3]), int(sys.argv[4]), sys.argv[5]
rows = [dict(p.split("=", 1) for p in l.split()[1:]) for l in open(f"{out}/bilinux-stats.txt") if l.startswith("stats ")]
play, paused = rows[t0:t1], rows[t2 - 5:t2] if t2 - 5 > t1 else []
def summ(path):
    l = [x for x in open(path) if x.startswith("cost ")][-1]
    return {k: float(v) for k, v in (p.split("=", 1) for p in l.split()[1:]) if k.endswith("median")}
mpv, bl = summ(f"{out}/mpv-cost.txt"), summ(f"{out}/bilinux-cost.txt")
med = lambda rs, k: st.median(float(r[k]) for r in rs) if rs else float("nan")
res = []
p = med(play, "paints"); res.append(("A3-paints", 57 <= p <= 63, f"paints_median={p}"))
r, u = sum(int(x["renders"]) for x in play), sum(int(x["mpv_updates"]) for x in play)
res.append(("A3-renders", u > 0 and abs(r - u) <= 0.05 * u, f"renders={r} mpv_updates={u}"))
pp = med(paused, "paints"); res.append(("A4-paused", pp == 0, f"paused_paints_median={pp}"))
frames = sum(int(x["renders"]) for x in play); bad = sum(int(x["drops"]) + int(x["delayed"]) for x in play)
res.append(("A5-drops", bad <= 0.01 * max(frames, 1), f"drops+delayed={bad}/{frames}"))
hw = {x.get("hwdec") for x in play}; res.append(("R5-hwdec", all(h and not h.endswith("-copy") and h != "no" for h in hw), f"hwdec={sorted(hw)}"))
dc, dw = bl["cpu_median"] - mpv["cpu_median"], bl["gpu_w_median"] - mpv["gpu_w_median"]
res.append(("A6-cpu", dc <= 2.0, f"bilinux={bl['cpu_median']} mpv={mpv['cpu_median']} delta={dc:+.1f}"))
res.append(("A6-gpu", dw <= 1.0, f"bilinux={bl['gpu_w_median']}W mpv={mpv['gpu_w_median']}W delta={dw:+.1f}W"))
res.append(("A7-visual", a7.strip().lower() == "y", f"answer={a7!r}"))
for n, ok, d in res: print(("PASS " if ok else "FAIL ") + n + " " + d)
ok = all(x[1] for x in res)
print(f"RESULT m0-onscreen {'PASS' if ok else 'FAIL'} raw={out}")
PY
