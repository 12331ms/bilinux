#!/usr/bin/env bash
# Danmaku settings on-screen acceptance (A5–A10). Run by the USER:
# one window at a time, app fullscreen (f), 240Hz unchanged. Never changes display mode.
# Usage: scripts/accept/dmset-onscreen.sh [BV]
set -uo pipefail
cd "$(dirname "$0")/../.."
unset CARGO_TARGET_DIR

task_dir=/tmp/bilinux-accept/dmset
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
grep -q '240\.' "$out/outputs.txt" || echo "WARNING: 240Hz mode not detected — record it; do NOT change modes for this test."
hz="$(awk '/Current mode/ { printf "%.0f\n", $(NF-1); exit }' "$out/outputs.txt")"
hz="${hz:-60}"
echo "display=$hz" | tee "$out/display.txt"

cfgroot=$(mktemp -d)
trap 'rm -rf "$cfgroot"' EXIT
# Writes an isolated settings file; args are JSON overrides merged over defaults.
mkcfg() {
  local name="$1" extra="$2"
  mkdir -p "$cfgroot/$name"
  python3 -I - "$cfgroot/$name/danmaku.json" "$extra" <<'PY'
import json, sys
d = {"version": 1, "enabled": True, "opacity_pct": 75, "font_scale_pct": 100, "scroll_ms": 6000,
     "border": "outline", "bold": False, "area": "full", "fps_cap": "display"}
d.update(json.loads(sys.argv[2] or "{}"))
open(sys.argv[1], "w").write(json.dumps(d))
PY
  cp "$cfgroot/$name/danmaku.json" "$out/cfg-$name.json"
}

pause() { read -r -p "$1  [Enter 继续] " _; }
ask() { local a; read -r -p "$2 [y/n] " a; [[ "$a" == y* ]] && res+=("PASS $1") || res+=("FAIL $1"); }
cost() { scripts/measure/cost.py --label "$1" --seconds 20 ${2:+--match "$2"} | tee "$out/$1-cost.txt"; }
kill_mpv() { pkill -x mpv 2>/dev/null || true; sleep 1; }

run_bilinux() {
  local label="$1" cfg="$2" hint="$3"
  shift 3
  echo "== bilinux $label：按 f 应用全屏，唯一窗口。$hint 计时前摆好窗口，计时中不要改变窗口大小。"
  BILINUX_CONFIG_DIR="$cfgroot/$cfg" BILINUX_STATS=1 GDK_DEBUG=offload BILINUX_LOG=info \
    "$bin" --loop "$@" 2>"$out/${label}.log" &
  local pid=$!
  pause "摆好窗口后（计时开始后按提示操作）"
  echo "3 秒后开始计时"
  sleep 3
  cost "$label" target/release/bilinux
  kill -TERM "$pid" 2>/dev/null || true
  wait "$pid" 2>/dev/null || true
  sleep 0.5
}

vf=(); (( hz > 61 )) && vf=(--vf="fps=$hz")
echo "== A5 1/2 mpv + 同一份 ASS + fps=$hz，1080p60 样片"
mpv --no-config --hwdec=nvdec --vo=gpu-next --video-sync=audio "${vf[@]}" \
  --sub-file="$ass" --sub-ass-override=no --loop-file=inf "$sample60" >"$out/mpv-ass.log" 2>&1 &
pause "摆好窗口后"
cost mpv-ass "$sample60"
kill_mpv

mkcfg default '{}'
run_bilinux default default "控制条藏起来，不要动鼠标。" --dm-file "$json" "$sample60"
run_bilinux panel-idle default "计时前打开弹幕设置面板，之后不要动鼠标（面板保持打开、静止）。" --dm-file "$json" "$sample60"
run_bilinux drag default "计时开始后：前 5 秒左右来回拖不透明度滑条，接着 5 秒拖字号滑条；每次松手时不透明度要停在非默认值（如 40）、字号停在非默认值（如 150），然后不动。" --dm-file "$json" "$sample60"
for cap in hz60 hz120 off; do
  mkcfg "cap-$cap" "{\"fps_cap\":\"$cap\"}"
  run_bilinux "cap-$cap" "cap-$cap" "30fps 样片，控制条藏起来，不要动鼠标。" --dm-file "$json" "$sample30"
done
mkcfg bold-shadow '{"bold":true,"border":"shadow"}'
run_bilinux bold-shadow bold-shadow "控制条藏起来，不要动鼠标。" --dm-file "$json" "$sample60"

python3 -I - "$out" "$hz" <<'PY'
import os, re, statistics as st, sys
out, hz = sys.argv[1], int(sys.argv[2])
res = []

def cost(label):
    p = os.path.join(out, f"{label}-cost.txt")
    if not os.path.isfile(p): return {}
    ls = [l for l in open(p, errors="replace") if l.startswith("cost ")]
    return dict(x.split("=", 1) for x in ls[-1].split()[1:]) if ls else {}

def rows(label):
    p = os.path.join(out, f"{label}.log")
    if not os.path.isfile(p): return []
    r = [dict(x.split("=", 1) for x in l.split()[1:]) for l in open(p, errors="replace") if l.startswith("stats ")]
    return r[-21:-1] if len(r) > 1 else r

def med(r, k): return st.median(int(x[k]) for x in r) if r else float("nan")

def offload(label):
    p = os.path.join(out, f"{label}.log")
    t = open(p, errors="replace").read() if os.path.isfile(p) else ""
    return len(re.findall(r"GdkDmabufTexture Attaching", t)), t.count("🗙")

def common(label, target):
    r = rows(label)
    p = med(r, "paints")
    ok = target * 0.95 <= p <= target * 1.05
    res.append(f"{'PASS' if ok else 'FAIL'} paints-{label} median={p} want≈{target}")
    hw = st.mode([x.get("hwdec", "-") for x in r]) if r else "-"
    res.append(f"{'PASS' if hw == 'nvdec' else 'FAIL'} hwdec-{label} {hw}")
    att, bad = offload(label)
    res.append(f"{'PASS' if att and not bad else 'FAIL'} offload-{label} Attaching x{att} 🗙 x{bad}")
    return r

def cpu_gpu(label):
    c = cost(label)
    return float(c.get("cpu_median", "nan")), float(c.get("gpu_w_median", "nan"))

# A5 default vs mpv
common("default", hz)
bc, bg = cpu_gpu("default"); mc, mg = cpu_gpu("mpv-ass")
res.append(f"{'PASS' if bc <= mc + 2 else 'FAIL'} A5-cpu bilinux={bc} mpv={mc}")
res.append(f"{'PASS' if bg <= mg + 1 else 'FAIL'} A5-gpu bilinux={bg} mpv={mg}")

# A6 panel open and idle
r = common("panel-idle", hz)
pc, pg = cpu_gpu("panel-idle")
res.append(f"INFO A6-cost panel-idle cpu={pc} gpu={pg} (default cpu={bc} gpu={bg})")

# A7 dragging: per-second cadence over the drag rows in order.
# Excluded: seconds with restarts>0 and the second after (the loop gap may land there).
# Bounded (gating, A7-drag-sync): drops=0, |renders-mpv_updates|<=1, maxgap<=2.5 periods,
#   and a second with gaps>0 needs a reload in t-1..t+1 (one reload may cause 2-3 one-frame-late gaps).
# Strict (INFO): drops=0, gaps=0, |renders-mpv_updates|<=1.
r = common("drag", hz)
reloads = sum(int(x.get("reloads", "0")) for x in r)

def num(x, k):
    try:
        return float(x.get(k, "0"))
    except ValueError:
        return 0.0

def restarted(i):
    return 0 <= i < len(r) and num(r[i], "restarts") > 0

def reloads_at(i):
    return int(num(r[i], "reloads")) if 0 <= i < len(r) else 0

live = [i for i in range(len(r)) if not restarted(i) and not restarted(i - 1)]

def strict_ok(i):
    x = r[i]
    return (
        int(x["drops"]) == 0
        and int(num(x, "gaps")) == 0
        and abs(int(x["renders"]) - int(x["mpv_updates"])) <= 1
    )

def bounded_ok(i):
    x = r[i]
    fps = num(x, "fps")
    if int(x["drops"]) != 0 or fps <= 0:
        return False
    if abs(int(x["renders"]) - int(x["mpv_updates"])) > 1:
        return False
    if int(num(x, "gaps")) > 0 and reloads_at(i - 1) + reloads_at(i) + reloads_at(i + 1) == 0:
        return False
    return num(x, "maxgap") <= 2.5 * 1000.0 / fps

bounded_bad = [i for i in live if not bounded_ok(i)]
res.append(f"{'PASS' if not bounded_bad and live else 'FAIL'} A7-drag-sync bad_seconds={len(bounded_bad)}")
strict_bad = [i for i in live if not strict_ok(i)]
res.append(
    f"INFO A7-drag-strict {'PASS' if not strict_bad and live else 'FAIL'} bad_seconds={len(strict_bad)}"
)
res.append(f"{'PASS' if reloads > 0 else 'FAIL'} A7-drag-live reloads={reloads}")
for i in live:
    x = r[i]
    if i in bounded_bad or i in strict_bad or int(num(x, "reloads")) > 0 or int(num(x, "gaps")) > 0:
        res.append(
            f"INFO A7 t={x.get('t')} gaps={x.get('gaps')} maxgap={x.get('maxgap')} reloads={x.get('reloads')}"
        )

# A8 fps caps on the 30fps sample
for cap, target in (("hz60", min(60, hz)), ("hz120", min(120, hz)), ("off", 30)):
    common(f"cap-{cap}", target)
    c, g = cpu_gpu(f"cap-{cap}")
    res.append(f"INFO A8-cost cap-{cap} cpu={c} gpu={g}")

# A9 bold + shadow, record only
common("bold-shadow", hz)
c, g = cpu_gpu("bold-shadow")
res.append(f"INFO A9-cost bold-shadow cpu={c} gpu={g} (default cpu={bc} gpu={bg})")

open(os.path.join(out, "result-auto.txt"), "w").write("\n".join(res) + "\n")
print("\n".join(res)); print(f"raw={out}")
PY

echo "== A10 点播目测：$bv，使用你自己的设置文件（~/.config/bilinux/danmaku.json）。"
pause "即将打开点播窗口"
"$bin" "$bv"
ask A10-live "面板里每一项改动都立刻体现在画面上？"
ask A10-area "显示区域半屏时下半屏没有弹幕（含底部弹幕）？"
ask A10-toggle "d 键和面板里的弹幕开关状态一致？"
ask A10-reset "恢复默认有效？"
ask A10-keys "面板关闭后 空格 / 方向键 / d 正常；面板打开时 Escape 关闭面板？"
echo "== A10 重启：再开一次，确认上次的设置还在。"
pause "即将重新打开"
"$bin" "$bv"
ask A10-persist "重启后设置保留？"

printf '%s\n' "${res[@]}" | tee -a "$out/result.txt"
if grep -q '^FAIL' "$out/result-auto.txt" 2>/dev/null || printf '%s\n' "${res[@]}" | grep -q '^FAIL'; then
  echo "RESULT dmset-onscreen FAIL raw=$out"; exit 1
fi
echo "RESULT dmset-onscreen PASS raw=$out"
