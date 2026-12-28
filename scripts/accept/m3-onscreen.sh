#!/usr/bin/env bash
# M3 danmaku-layer on-screen acceptance (A3–A6). Run by the USER:
# one window at a time, app fullscreen (f), 240Hz unchanged. Never changes display mode.
# Usage: scripts/accept/m3-onscreen.sh
set -uo pipefail
cd "$(dirname "$0")/../.."
unset CARGO_TARGET_DIR

task_dir=/tmp/bilinux-accept/m3
out="$task_dir/research/raw-$(date +%m%d-%H%M%S)"
mkdir -p "$out"
git rev-parse --short HEAD >"$out/git-rev" 2>/dev/null || true

cache="${XDG_CACHE_HOME:-$HOME/.cache}/bilinux"
sample60="$(scripts/measure/sample.sh h264)"
sample30="$(scripts/measure/sample.sh h264 30)"
python3 -I scripts/measure/dm_fixture.py --out-dir "$cache" --check | tee "$out/fixture-check.txt"
ass="$cache/dm-fixture.ass"
json="$cache/dm-fixture.json"
[[ -s "$ass" && -s "$json" ]] || { echo "fixture missing"; exit 1; }

cargo build --release -p bilinux >/dev/null || { echo "build failed"; exit 1; }
bin=target/release/bilinux
bv="${1:-BV1GJ411x7h7}"
res=()

niri msg outputs >"$out/outputs.txt" 2>&1 || true
grep -q '240\.' "$out/outputs.txt" || echo "WARNING: 240Hz mode not detected in 'niri msg outputs' — record it; do NOT change modes for this test."
# Danmaku fps target: monitor refresh. bilinux runs use an empty settings dir,
# so the default fps cap ("display") applies regardless of the user's settings.
hz="$(awk '/Current mode/ { printf "%.0f\n", $(NF-1); exit }' "$out/outputs.txt")"
target="${hz:-60}"
export BILINUX_CONFIG_DIR="$(mktemp -d)"
trap 'rm -rf "$BILINUX_CONFIG_DIR"' EXIT
echo "danmaku fps target=$target (display=${hz:-unknown})" | tee "$out/dm-target.txt"
vf60=()
(( target > 61 )) && vf60=(--vf="fps=$target")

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
ask() { local a; read -r -p "$2 [y/n] " a; [[ "$a" == y* ]] && res+=("PASS $1") || res+=("FAIL $1"); }

cost() {
  local label="$1"
  scripts/measure/cost.py --label "$label" --seconds 20 ${2:+--match "$2"} | tee "$out/${label}-cost.txt"
}

kill_mpv() { pkill -x mpv 2>/dev/null || true; sleep 1; }

echo "== A3 1/6 空闲基线：请确保屏幕上没有视频窗口"
pause "准备好后"
cost idle

echo "== A3 2/6 mpv + 同一份 ASS + fps=$target，1080p60 样片。窗口打开后按 f 应用全屏，屏幕上只留这一个窗口。"
mpv --no-config --hwdec=nvdec --vo=gpu-next --video-sync=audio "${vf60[@]}" \
  --sub-file="$ass" --sub-ass-override=no --loop-file=inf "$sample60" >"$out/mpv-ass.log" 2>&1 &
pause "摆好窗口后"
cost mpv-ass "$sample60"
kill_mpv

run_bilinux() {
  local label="$1"
  shift
  echo "== bilinux $label：按 f 应用全屏，唯一窗口。控制条藏起来，不要动鼠标。"
  BILINUX_STATS=1 GDK_DEBUG=offload BILINUX_LOG=info \
    "$bin" --loop "$@" 2>"$out/${label}.log" &
  local pid=$!
  pause "摆好窗口后"
  cost "$label" target/release/bilinux
  kill -TERM "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  sleep 0.5
}

echo "== A3 3/6 bilinux libass（--dm-file 走同一套排轨）"
run_bilinux bilinux-ass --dm-file "$json" "$sample60"

echo "== A3 4/6 mpv 30fps + fps=$target + 同一份 ASS"
mpv --no-config --hwdec=nvdec --vo=gpu-next --video-sync=audio --vf="fps=$target" \
  --sub-file="$ass" --sub-ass-override=no --loop-file=inf "$sample30" >"$out/mpv-30-ass.log" 2>&1 &
pause "摆好窗口后"
cost mpv-30-ass "$sample30"
kill_mpv

echo "== A3 5/6 bilinux 30fps 样片 + --dm-file（应自动加 vf=fps=$target）"
run_bilinux bilinux-30 --dm-file "$json" "$sample30"

echo "== A4/A5 从 bilinux-ass / bilinux-30 日志核对 paints、hwdec、offload、renders、drops、reload"

python3 -I - "$out" "$target" <<'PY'
import os, re, statistics as st, sys

out = sys.argv[1]
target = int(sys.argv[2])
res = []

def cost_line(label):
    path = os.path.join(out, f"{label}-cost.txt")
    if not os.path.isfile(path):
        return None
    lines = [l for l in open(path, errors="replace") if l.startswith("cost ")]
    if not lines:
        return None
    return dict(p.split("=", 1) for p in lines[-1].split()[1:])

def stats_rows(label):
    path = os.path.join(out, f"{label}.log")
    if not os.path.isfile(path):
        return []
    rows = []
    for l in open(path, errors="replace"):
        if l.startswith("stats "):
            rows.append(dict(p.split("=", 1) for p in l.split()[1:]))
    return rows[-21:-1] if len(rows) > 1 else rows

def med(rows, key, cast=float):
    if not rows:
        return float("nan")
    return st.median(cast(r[key]) for r in rows)

def offload(label):
    path = os.path.join(out, f"{label}.log")
    if not os.path.isfile(path):
        return "no-log", 0, 0
    text = open(path, errors="replace").read()
    att = len(re.findall(r"GdkDmabufTexture Attaching", text))
    bad = text.count("🗙")
    return f"Attaching x{att} 🗙 x{bad}", att, bad

def mode_hw(rows):
    if not rows:
        return "-"
    vals = [r.get("hwdec", "-") for r in rows]
    return st.mode(vals)

print(f"{'label':<16} {'cpu':>6} {'gpu_w':>6} {'paints':>7} {'renders':>8} {'updates':>8} {'drops':>5} hwdec        offload")
print("-" * 110)
for label, is_bili in (
    ("idle", False),
    ("mpv-ass", False),
    ("bilinux-ass", True),
    ("mpv-30-ass", False),
    ("bilinux-30", True),
):
    c = cost_line(label) or {}
    cpu = c.get("cpu_median", "-")
    gpu = c.get("gpu_w_median", "-")
    if is_bili:
        rows = stats_rows(label)
        paints = med(rows, "paints", int)
        renders = med(rows, "renders", int)
        updates = med(rows, "mpv_updates", int)
        drops = med(rows, "drops", int)
        hw = mode_hw(rows)
        of, att, bad = offload(label)
        print(f"{label:<16} {cpu:>6} {gpu:>6} {paints:7.1f} {renders:8.1f} {updates:8.1f} {drops:5.1f} {hw:<12} {of}")
        if target * 0.95 <= paints <= target * 1.05:
            res.append(f"PASS A4-paints-{label}")
        else:
            res.append(f"FAIL A4-paints-{label} median={paints}")
        if hw == "nvdec":
            res.append(f"PASS A4-hwdec-{label}")
        else:
            res.append(f"FAIL A4-hwdec-{label} hwdec={hw}")
        if att and not bad:
            res.append(f"PASS A4-offload-{label}")
        else:
            res.append(f"FAIL A4-offload-{label} {of}")
        if rows and renders == updates and drops == 0:
            res.append(f"PASS A5-sync-{label}")
        else:
            res.append(f"FAIL A5-sync-{label} renders={renders} updates={updates} drops={drops}")
        reload_secs = [r for r in rows if int(r.get("reloads", "0")) > 0]
        if reload_secs:
            for r in reload_secs:
                res.append(
                    f"INFO A5-reload t={r.get('t')} reloads={r.get('reloads')} "
                    f"renders={r.get('renders')} drops={r.get('drops')}"
                )
        else:
            res.append(f"INFO A5-reload-{label} none (fixture is one-shot)")
    else:
        print(f"{label:<16} {cpu:>6} {gpu:>6} {'-':>7} {'-':>8} {'-':>8} {'-':>5} {'-':<12} -")

b = cost_line("bilinux-ass") or {}
m = cost_line("mpv-ass") or {}
try:
    bcpu, mcpu = float(b["cpu_median"]), float(m["cpu_median"])
    bgpu, mgpu = float(b["gpu_w_median"]), float(m["gpu_w_median"])
    if bcpu <= mcpu + 2:
        res.append(f"PASS A3-cpu bilinux={bcpu} mpv={mcpu}")
    else:
        res.append(f"FAIL A3-cpu bilinux={bcpu} mpv={mcpu} (want <= mpv+2)")
    if bgpu <= mgpu + 1:
        res.append(f"PASS A3-gpu bilinux={bgpu} mpv={mgpu}")
    else:
        res.append(f"FAIL A3-gpu bilinux={bgpu} mpv={mgpu} (want <= mpv+1W)")
except (KeyError, ValueError) as e:
    res.append(f"FAIL A3-compare {e}")

path = os.path.join(out, "result-auto.txt")
open(path, "w").write("\n".join(res) + "\n")
print()
print("\n".join(res))
print(f"raw={out}")
PY

echo "== A6 点播目测：$bv 登录后 1080P。弹幕出现后按清单回答，然后关闭窗口。"
pause "即将打开点播窗口"
"$bin" "$bv"
ask A6-sync "弹幕出现且和画面对得上？"
ask A6-fixed "顶部 / 底部弹幕停留后消失？"
ask A6-toggle "d 键能开关弹幕？"
ask A6-pause "暂停时弹幕静止？"
ask A6-seek "seek 后弹幕换成新位置的？"
ask A6-scale "窗口缩放和全屏后弹幕不错位？"
ask A5-look "目测弹幕不抖？"

printf '%s\n' "${res[@]}" | tee -a "$out/result.txt"
if grep -q '^FAIL' "$out/result-auto.txt" 2>/dev/null || printf '%s\n' "${res[@]}" | grep -q '^FAIL'; then
  echo "RESULT m3-onscreen FAIL raw=$out"
  exit 1
fi
echo "RESULT m3-onscreen PASS raw=$out"
