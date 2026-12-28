#!/usr/bin/env bash
# M3 danmaku-render spike on-screen measurements (PRD S2). Run by the USER:
# one window at a time, app fullscreen (f), 240Hz unchanged. Never changes display mode.
# Historical record only: the --dm-spike* flags lived on branch
# spike/danmaku-render, which no longer exists, so this script cannot run as is.
# Usage: scripts/accept/m3-spike-onscreen.sh
set -uo pipefail
cd "$(dirname "$0")/../.."
unset CARGO_TARGET_DIR

task_dir=/tmp/bilinux-accept/m3-spike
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

niri msg outputs >"$out/outputs.txt" 2>&1 || true
grep -q '240\.' "$out/outputs.txt" || echo "WARNING: 240Hz mode not detected in 'niri msg outputs' — record it; do NOT change modes for this test."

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

cost() {
  local label="$1"
  scripts/measure/cost.py --label "$label" --seconds 20 ${2:+--match "$2"} | tee "$out/${label}-cost.txt"
}

kill_mpv() { pkill -x mpv 2>/dev/null || true; sleep 1; }

echo "== 1/8 空闲基线：请确保屏幕上没有视频窗口"
pause "准备好后"
cost idle

echo "== 2/8 mpv 单独播 1080p60 样片（无弹幕）。窗口打开后按 f 应用全屏，屏幕上只留这一个窗口。"
mpv --no-config --hwdec=nvdec --vo=gpu-next --video-sync=audio --loop-file=inf "$sample60" >"$out/mpv.log" 2>&1 &
pause "摆好窗口后"
cost mpv "$sample60"
kill_mpv

echo "== 3/8 mpv + 同一份 ASS。同样全屏、唯一窗口。"
mpv --no-config --hwdec=nvdec --vo=gpu-next --video-sync=audio \
  --sub-file="$ass" --sub-ass-override=no --loop-file=inf "$sample60" >"$out/mpv-ass.log" 2>&1 &
pause "摆好窗口后"
cost mpv-ass "$sample60"
kill_mpv

run_bilinux() {
  local label="$1"
  shift
  echo "== bilinux $label：按 f 应用全屏，唯一窗口。控制条藏起来，不要动鼠标。"
  # shellcheck disable=SC2086
  BILINUX_STATS=1 GDK_DEBUG=offload BILINUX_LOG=info,dm=debug \
    "$bin" --loop "$@" 2>"$out/${label}.log" &
  local pid=$!
  pause "摆好窗口后"
  cost "$label" target/release/bilinux
  kill -TERM "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  sleep 0.5
}

echo "== 4/8 bilinux libass 原型"
run_bilinux bilinux-ass --dm-spike ass "$ass" "$sample60"

echo "== 5a/8 bilinux GSK 原型（8 方向 1px 偏移描边）"
run_bilinux bilinux-gsk-offset --dm-spike gsk "$json" --dm-spike-outline offset "$sample60"

echo "== 5b/8 bilinux GSK 原型（gsk::ShadowNode 零模糊多阴影）"
run_bilinux bilinux-gsk-shadow --dm-spike gsk "$json" --dm-spike-outline shadow "$sample60"

echo "== 6a/8 bilinux 30fps 样片，不加 fps=60"
run_bilinux bilinux-30-off --dm-spike-fps60 off "$sample30"

echo "== 6b/8 bilinux 30fps 样片，加 vf=fps=60"
run_bilinux bilinux-30-on --dm-spike-fps60 on "$sample30"

python3 -I - "$out" <<'PY'
import math, os, re, statistics as st, sys

out = sys.argv[1]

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
    # The last row is the partial second during SIGTERM teardown (hwdec=no).
    return rows[-21:-1]

def med(rows, key, cast=float):
    if not rows:
        return float("nan")
    return st.median(cast(r[key]) for r in rows)

def offload(label):
    path = os.path.join(out, f"{label}.log")
    if not os.path.isfile(path):
        return "no-log"
    text = open(path, errors="replace").read()
    att = len(re.findall(r"GdkDmabufTexture Attaching", text))
    bad = text.count("🗙")
    if att and not bad:
        return f"Attaching x{att}"
    if att and bad:
        return f"Attaching x{att} 🗙 x{bad}"
    if bad:
        return f"🗙 x{bad}"
    return "no-Attaching"

def parse_dm_frames(text):
    frames = []
    for l in text.splitlines():
        if "dm-frame " not in l:
            continue
        msg = l[l.index("dm-frame "):]
        kv = {}
        for p in msg.split():
            if "=" in p:
                k, v = p.split("=", 1)
                kv[k] = v
        try:
            frames.append(
                {
                    "t": float(kv["t"]),
                    "time_pos": float(kv.get("time_pos", "nan")),
                    "v": float(kv["v"]),
                    "start": float(kv["start"]),
                }
            )
        except (KeyError, ValueError):
            continue
    return frames

def p99(xs):
    if not xs:
        return float("nan")
    s = sorted(xs)
    return s[min(len(s) - 1, max(0, math.ceil(0.99 * len(s)) - 1))]

def jitter_metrics(frames):
    """Step regularity and time-pos fallback error from consecutive dm-frame lines.

    x0 is a function of t, so |Δx - v Δt| is identically ~0 and is not used.
    Within one start= spawn: nominal dt is the median of positive dt.
    """
    nan = float("nan")
    empty = {
        "n": len(frames),
        "dup": 0,
        "skip": 0,
        "nominal_dt": nan,
        "step_p99_px": nan,
        "step_max_px": nan,
        "fb_median_px": nan,
        "fb_max_px": nan,
    }
    if len(frames) < 2:
        return empty
    dts_pos, step, fb = [], [], []
    dups = 0
    for a, b in zip(frames, frames[1:]):
        if a["start"] != b["start"]:
            continue
        dt = b["t"] - a["t"]
        if dt == 0:
            dups += 1
        elif dt > 0:
            dts_pos.append((dt, abs(a["v"])))
    for f in frames:
        tp, t, v = f["time_pos"], f["t"], abs(f["v"])
        if tp == tp:  # not NaN
            fb.append(abs(tp - t) * v)
    if not dts_pos:
        empty["dup"] = dups
        if fb:
            empty["fb_median_px"] = st.median(fb)
            empty["fb_max_px"] = max(fb)
        return empty
    nominal = st.median(dt for dt, _ in dts_pos)
    skips = 0
    for dt, v in dts_pos:
        if dt > 1.5 * nominal:
            skips += 1
        step.append(abs(dt - nominal) * v)
    return {
        "n": len(frames),
        "dup": dups,
        "skip": skips,
        "nominal_dt": nominal,
        "step_p99_px": p99(step),
        "step_max_px": max(step),
        "fb_median_px": st.median(fb) if fb else nan,
        "fb_max_px": max(fb) if fb else nan,
    }

def fmt_jitter(m):
    if m["n"] < 8:
        return f"n={m['n']}"
    if m["nominal_dt"] != m["nominal_dt"]:
        return f"n={m['n']} dup={m['dup']} no-dt"
    return (
        f"dup={m['dup']} skip={m['skip']} "
        f"p99={m['step_p99_px']:.2f} max={m['step_max_px']:.2f} "
        f"fb={m['fb_median_px']:.2f}/{m['fb_max_px']:.2f}"
    )

def jitter_for_log(path):
    if not os.path.isfile(path):
        return None, "no-log"
    frames = parse_dm_frames(open(path, errors="replace").read())
    m = jitter_metrics(frames)
    return m, fmt_jitter(m)

labels = [
    ("idle", None),
    ("mpv", None),
    ("mpv-ass", None),
    ("bilinux-ass", "bilinux-ass"),
    ("bilinux-gsk-offset", "bilinux-gsk-offset"),
    ("bilinux-gsk-shadow", "bilinux-gsk-shadow"),
    ("bilinux-30-off", "bilinux-30-off"),
    ("bilinux-30-on", "bilinux-30-on"),
]

jitter_rows = []
print()
print(f"{'label':<22} {'cpu':>6} {'gpu_w':>6} {'paints':>7} {'renders':>8} {'hwdec':<12} offload  jitter")
print("-" * 120)
for label, log in labels:
    c = cost_line(label) or {}
    cpu = c.get("cpu_median", "-")
    gpu = c.get("gpu_w_median", "-")
    if log:
        rows = stats_rows(log)
        paints = med(rows, "paints", int)
        renders = med(rows, "renders", int)
        hw = st.mode(r["hwdec"] for r in rows) if rows else "-"
        of = offload(log)
        if "gsk" in log:
            m, jit = jitter_for_log(os.path.join(out, f"{log}.log"))
            if m is not None:
                jitter_rows.append((label, m))
        else:
            jit = "-"
        print(f"{label:<22} {cpu:>6} {gpu:>6} {paints:7.1f} {renders:8.1f} {hw:<12} {of}  {jit}")
    else:
        print(f"{label:<22} {cpu:>6} {gpu:>6} {'-':>7} {'-':>8} {'-':<12} -  -")

jpath = os.path.join(out, "jitter.txt")
with open(jpath, "w") as f:
    f.write(
        "label n dup skip nominal_dt step_p99_px step_max_px fb_median_px fb_max_px\n"
    )
    for label, m in jitter_rows:
        f.write(
            f"{label} {m['n']} {m['dup']} {m['skip']} {m['nominal_dt']:.6f} "
            f"{m['step_p99_px']:.4f} {m['step_max_px']:.4f} "
            f"{m['fb_median_px']:.4f} {m['fb_max_px']:.4f}\n"
        )

print()
print(f"raw={out}")
print(f"jitter={jpath}")
print("Copy the table into research/spike-results.md after this run.")
PY

echo "RESULT m3-spike-onscreen raw=$out"
echo "Next: look at hwdec-current on 6b (fps=60). If it is nvdec-copy / no, stop and decide R1."
