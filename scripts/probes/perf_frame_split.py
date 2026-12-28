#!/usr/bin/env python3
"""Split bilinux main-thread CPU per frame by phase, from a perf recording.

Input is a profile.sh round directory (perf.data + stats.txt [+ meta.txt]),
a perf.data path, or saved `perf script` text (then pass --stats). Only
samples whose tid == pid (the GTK main thread) count.

Each sample is classified in three passes over its call chain: WHOLE_CHAIN
(our own phases, anywhere in the chain), then BUCKETS from the innermost frame
outwards (first matching frame wins), then FALLBACK (any of our frames). Samples whose leaf lies
in a GPU driver / loader DSO are also counted in a per-bucket "driver"
column. Chains that match no marker and do not reach a known root frame are
reported as "truncated" (the dwarf stack copy was too small; rerun
profile.sh with a larger --stack).

Time comes from the cpu-clock period of each sample (ns), so per-frame
numbers are user-space CPU only (cpu-clock:u; kernel time is not sampled).
Frames = paints per second (median of stats lines inside the sampled
window) x window length (first..last main-thread sample).

Usage:
  perf_frame_split.py RUN [--stats stats.txt] [--top 15] [--leaves BUCKET]
  perf_frame_split.py RUN_A --compare RUN_B      # e.g. default-dm vs default-nodm
"""

from __future__ import annotations

import argparse
import re
import statistics
import subprocess
import sys
from collections import Counter, defaultdict
from dataclasses import dataclass, field
from pathlib import Path

# ---- markers: edit these -------------------------------------------------
# Checked first against the whole chain: our own phases, whatever GTK / cairo
# code they call (gtk_snapshot_append_texture would otherwise be "snapshot").
WHOLE_CHAIN: list[tuple[str, str]] = [
    ("dm-snapshot", r"danmaku_overlay.*[Ss]napshot|DanmakuOverlay.*snapshot"),
    ("dm-tick", r"danmaku_overlay.*(tick|Tick)"),
]
# (bucket, regex on the symbol name). Innermost matching frame wins; ties on
# one frame go to the earlier entry. Leaf-side markers (present, offload)
# therefore win over gsk_renderer_render, which calls them.
BUCKETS: list[tuple[str, str]] = [
    ("present", r"eglSwapBuffers|glXSwapBuffers|vkQueuePresentKHR|wl_surface_commit|wl_display_flush"
                r"|gdk_draw_context_end_frame|gdk_\w*_end_frame|gdk_wayland_surface_\w*commit"
                r"|gdk_surface_\w*present"),
    ("offload", r"gsk_offload|gdk_subsurface_|gdk_wayland_subsurface_"),
    ("video-glarea", r"mpv_render_context_render|gtk_gl_area_\w*(render|draw)"),
    ("gsk-render", r"gsk_renderer_render|gsk_gpu_|gsk_gl_|gsk_vulkan_|gsk_ngl_"),
    ("snapshot", r"gtk_widget_snapshot|gtk_widget_create_render_node|gtk_snapshot_|gtk_\w+_snapshot"),
    ("layout", r"gtk_widget_allocate|gtk_widget_size_allocate|gtk_widget_measure"
               r"|gtk_\w*layout\w*|gtk_window_compute_size|gtk_widget_ensure_allocate"),
    ("css", r"gtk_css_|gtk_style_context"),
    ("events", r"gtk_main_do_event|gdk_event_|_gdk_\w*event|gdk_wayland_\w*(event|dispatch)"
               r"|wl_display_dispatch|wl_display_read_events"),
    ("frame-clock", r"gdk_frame_clock_|gtk_widget_on_frame_clock|tick_callback|surface_render_cb"
                    r"|gdk_surface_paint_on_clock"),
    ("mainloop", r"g_main_context_|g_main_loop_|g_poll|g_main_dispatch"),
]
# Only when nothing above matched: our other callbacks (mpv events, stats,
# danmaku clock sampling, ...).
FALLBACK: list[tuple[str, str]] = [
    ("app", r"bilinux::|player::|danmaku::|bili_api::"),
]
GSK_BACKENDS = [("gl", r"gsk_gl_|gdk_gl_"), ("vulkan", r"gsk_vulkan_|gdk_vulkan_|^vk")]
DRIVER_DSO = re.compile(r"libnvidia|_nvidia\.so|libgallium|libvulkan|libGLdispatch|libEGL|libGLX"
                        r"|libGL\.so|libdrm|libgbm|libnvidia-egl")
ROOTS = re.compile(r"^(_start|__libc_start_main\w*|main|__GI___clone3?|start_thread)$"
                   r"|::main$|Application.*::run|g_application_run|gtk_main$")
# --------------------------------------------------------------------------

WHOLE_RES = [(b, re.compile(r)) for b, r in WHOLE_CHAIN]
BUCKET_RES = [(b, re.compile(r)) for b, r in BUCKETS]
FALLBACK_RES = [(b, re.compile(r)) for b, r in FALLBACK]
BACKEND_RES = [(b, re.compile(r)) for b, r in GSK_BACKENDS]
HEADER_RE = re.compile(r"^(\S.*?)\s+(\d+)/(\d+)\s+([\d.]+):\s+(\d+)\s*(\S*)")
FRAME_RE = re.compile(r"^\s*([0-9a-f]+)\s+(.*?)\s+\(([^()]*)\)\s*$")
STATS_RE = re.compile(r"^stats t=(\d+) .*?\bpaints=(\d+)")
DMP_RE = re.compile(r"\bdmp=(\d+)")


@dataclass
class Run:
    name: str
    span_s: float = 0.0
    paints_per_s: float = 0.0
    dmp_per_s: float | None = None
    total_ns: int = 0
    samples: int = 0
    ns: Counter = field(default_factory=Counter)
    driver_ns: Counter = field(default_factory=Counter)
    leaves: dict = field(default_factory=lambda: defaultdict(Counter))

    @property
    def frames(self) -> float:
        return self.paints_per_s * self.span_s


def perf_script(data: Path) -> str:
    cache = data.with_name(data.name + ".main.txt")
    if cache.exists() and cache.stat().st_mtime >= data.stat().st_mtime:
        return cache.read_text(errors="replace")
    cmd = ["perf", "script", "-i", str(data), "--comm", "bilinux",
           "-F", "comm,pid,tid,time,period,ip,sym,dso"]
    out = subprocess.run(cmd, check=True, capture_output=True, text=True, errors="replace").stdout
    cache.write_text(out)
    return out


def samples(text: str):
    """Yield (pid, tid, time, period_ns, frames[(sym, dso)] innermost first)."""
    head = None
    frames: list[list[str]] = []
    for line in text.splitlines() + [""]:
        if not line.strip():
            if head:
                # inlined frames share the address of the next real frame
                for i in range(len(frames) - 2, -1, -1):
                    if frames[i][2] == "inlined" and frames[i][0] == frames[i + 1][0]:
                        frames[i][2] = frames[i + 1][2]
                yield (*head, [(f[1], f[2]) for f in frames])
            head, frames = None, []
            continue
        if line[0] not in " \t":
            m = HEADER_RE.match(line)
            if m:
                head = (int(m[2]), int(m[3]), float(m[4]), int(m[5]))
            continue
        m = FRAME_RE.match(line)
        if m:
            frames.append([m[1], m[2], m[3]])


def classify(frames: list[tuple[str, str]]) -> str:
    for bucket, rx in WHOLE_RES:
        if any(rx.search(s) for s, _ in frames):
            return bucket
    for sym, _dso in frames:
        for bucket, rx in BUCKET_RES:
            if rx.search(sym):
                if bucket == "gsk-render":
                    for backend, brx in BACKEND_RES:
                        if any(brx.search(s) for s, _ in frames):
                            return f"gsk-render/{backend}"
                    return "gsk-render/common"
                return bucket
    for bucket, rx in FALLBACK_RES:
        if any(rx.search(s) for s, _ in frames):
            return bucket
    if not frames or not ROOTS.search(frames[-1][0]):
        return "truncated"
    return "other"


def read_stats(path: Path | None, delay_s: float, span_s: float):
    if not path or not path.exists():
        return None, None
    rows = []
    for line in path.read_text(errors="replace").splitlines():
        m = STATS_RE.match(line)
        if m:
            d = DMP_RE.search(line)
            rows.append((int(m[1]), int(m[2]), int(d[1]) if d else None))
    if not rows:
        return None, None
    # stats t counts seconds from player start (~ process start); keep the
    # fully sampled seconds, falling back to everything for short runs
    inside = [r for r in rows if delay_s + 1 < r[0] <= delay_s + span_s] or rows
    paints = statistics.median(r[1] for r in inside)
    dmps = [r[2] for r in inside if r[2] is not None]
    return paints, (statistics.median(dmps) if dmps else None)


def meta_delay(run_dir: Path) -> float:
    meta = run_dir / "meta.txt"
    if meta.exists():
        m = re.search(r"delay_ms=(\d+)", meta.read_text())
        if m:
            return int(m[1]) / 1000
    return 7.5


def load(arg: str, stats_arg: str | None, paints_arg: float | None) -> Run:
    p = Path(arg)
    if p.is_dir():
        run_dir, data = p, p / "perf.data"
        text = perf_script(data)
    elif p.name.endswith(".data"):
        run_dir, data = p.parent, p
        text = perf_script(data)
    else:
        run_dir, text = p.parent, p.read_text(errors="replace")
    run = Run(name=str(p))
    t0 = t1 = None
    for pid, tid, t, period, frames in samples(text):
        if tid != pid:
            continue
        t0 = t if t0 is None else min(t0, t)
        t1 = t if t1 is None else max(t1, t)
        bucket = classify(frames)
        run.samples += 1
        run.total_ns += period
        run.ns[bucket] += period
        leaf_sym, leaf_dso = frames[0] if frames else ("[none]", "")
        if DRIVER_DSO.search(leaf_dso):
            run.driver_ns[bucket] += period
        run.leaves[bucket][f"{leaf_sym}  [{Path(leaf_dso).name}]"] += period
    if not run.samples:
        sys.exit(f"{arg}: no main-thread samples")
    run.span_s = (t1 - t0) if t1 > t0 else 0.0
    stats = Path(stats_arg) if stats_arg else run_dir / "stats.txt"
    paints, dmp = read_stats(stats, meta_delay(run_dir), run.span_s)
    run.paints_per_s = paints_arg or paints or 0.0
    run.dmp_per_s = dmp
    return run


def order(runs: list[Run]) -> list[str]:
    keys = set().union(*(r.ns.keys() for r in runs))
    return sorted(keys, key=lambda k: -max(r.ns[k] for r in runs))


def report(run: Run, top: int, leaves: list[str]) -> None:
    f = run.frames
    print(f"== {run.name}")
    print(f"main-thread samples={run.samples} window={run.span_s:.1f}s "
          f"user CPU={run.total_ns / 1e9 / run.span_s * 100:.2f}% of a core "
          f"paints/s={run.paints_per_s:g} dmp/s={run.dmp_per_s if run.dmp_per_s is not None else '-'} "
          f"frames={f:.0f}")
    if f <= 0:
        print("WARNING: no paints in stats; per-frame columns are 0")
    print(f"{'bucket':<20} {'%main':>6} {'us/frame':>9} {'driver us':>9} {'CPU%':>6}")
    for k in order([run]):
        ns = run.ns[k]
        print(f"{k:<20} {ns / run.total_ns * 100:6.1f} {ns / 1e3 / f if f else 0:9.1f} "
              f"{run.driver_ns[k] / 1e3 / f if f else 0:9.1f} {ns / 1e9 / run.span_s * 100:6.2f}")
    print(f"{'total':<20} {100:6.1f} {run.total_ns / 1e3 / f if f else 0:9.1f} "
          f"{sum(run.driver_ns.values()) / 1e3 / f if f else 0:9.1f} "
          f"{run.total_ns / 1e9 / run.span_s * 100:6.2f}")
    for b in leaves:
        c = run.leaves.get(b)
        if not c:
            continue
        tot = sum(c.values())
        print(f"-- top {top} leaf functions in {b} ({tot / 1e6:.0f} ms)")
        for sym, ns in c.most_common(top):
            print(f"{ns / tot * 100:6.1f}%  {sym}")


def compare(a: Run, b: Run) -> None:
    dframes = (a.paints_per_s - b.paints_per_s)
    print(f"== compare A={a.name} B={b.name}")
    print(f"paints/s A={a.paints_per_s:g} B={b.paints_per_s:g}; CPU% = user CPU of the main thread, "
          f"marginal = (A-B) CPU per extra paint")
    print(f"{'bucket':<20} {'A us/fr':>8} {'B us/fr':>8} {'A CPU%':>7} {'B CPU%':>7} "
          f"{'dCPU%':>7} {'marg us':>8}")

    def cpu(r: Run, k: str | None) -> float:
        ns = r.total_ns if k is None else r.ns[k]
        return ns / 1e9 / r.span_s * 100

    def perf_frame(r: Run, k: str | None) -> float:
        ns = r.total_ns if k is None else r.ns[k]
        return ns / 1e3 / r.frames if r.frames else 0.0

    for k in order([a, b]) + [None]:
        d = cpu(a, k) - cpu(b, k)
        # only meaningful when the runs differ in frame rate (dm 240 vs nodm 60)
        marg = f"{d / 100 * 1e6 / dframes:8.1f}" if abs(dframes) >= 10 else f"{'-':>8}"
        print(f"{k or 'total':<20} {perf_frame(a, k):8.1f} {perf_frame(b, k):8.1f} {cpu(a, k):7.2f} "
              f"{cpu(b, k):7.2f} {d:+7.2f} {marg}")


def main() -> None:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("run", help="profile.sh round dir, perf.data, or perf script text")
    ap.add_argument("--stats", help="stats.txt (default: next to the input)")
    ap.add_argument("--paints", type=float, help="override paints per second")
    ap.add_argument("--compare", metavar="RUN_B", help="second run (e.g. nodm) to diff against")
    ap.add_argument("--top", type=int, default=15, help="leaf functions to list (default 15)")
    ap.add_argument("--leaves", action="append", default=[],
                    help="also list top leaves of this bucket (repeatable; 'other' always listed)")
    args = ap.parse_args()
    a = load(args.run, args.stats, args.paints)
    leaves = ["other"] + [b for b in args.leaves if b != "other"]
    report(a, args.top, leaves)
    if args.compare:
        b = load(args.compare, None, None)
        print()
        report(b, args.top, leaves)
        print()
        compare(a, b)


if __name__ == "__main__":
    main()
