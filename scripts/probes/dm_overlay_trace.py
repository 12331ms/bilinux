#!/usr/bin/env python3
"""Analyse a BILINUX_DM_TRACE file from the danmaku overlay.

Usage: python3 -I scripts/probes/dm_overlay_trace.py TRACE [--fps 30] [--skip-s 2]

Trace rows (written by app/src/widgets/danmaku_overlay.rs):
  frame_us,draw_us,pos,ref_x_dev,n_visible,snap_us,ref_id,ref_v_dev,ref_xf_dev,
    sync_raster,missing,ref_phase,ref_xe_dev                           per snapshot
  S,t_us,time_pos,pred,slew                                            per 250 ms sample
  R,t_us,pos,rate,paused,reason                                        per hard re-anchor
    (load / seek / restart / cache-resume rows are paused holds; the clock runs
    from the next first-frame row, anchored at the presentation time of
    the frame clock frame showing the first new video frame, or from
    first-frame-timeout when no frame came within 500 ms. After a cache
    stall that row may carry a future t_us: the clock holds at pos until
    then while the video catches up)
  F,frame_us,update_us,layout_us,paint_us,after_paint_us,prev_presentation_us,
    prev_refresh_us,before_paint_us,frame_counter,prev_counter,snap_start_us,
    snap_us,sync_raster,prefetch_inserted                              per frame clock frame
  P,t_us,id,inserted,urgent,latency_us,raster_us,layout_us,path_us,
    surface_us,shadow_us,outline_us,fill_us,composite_us,downsample_us,
    n,w,h                                                              per raster-thread result
    (stage split of raster_us, measured on the raster thread: layout = font
    + set_text + extents; path = glyph path at 1x; surface = n-x surface +
    context; shadow / outline / fill = the three cairo draws; composite =
    group to source + paint + flush; downsample = all n phases, or the
    take_data copy for n = 1. n = phase count (4 scroll, 1 fixed), w/h =
    output bitmap size. All 0 for skipped items. Older traces end at
    raster_us; the Raster stages section is then skipped)
  I,t_us,pos,next_pos,delay_us[,reason]                                tick stopped for a gap
    (next_pos = next comment start, nan if none; delay_us = first timer
    delay, -1 if none; reason nopic = stopped because there is no video
    picture to draw into yet, always nan / -1)
  W,t_us,pos,reason                                                    gap stop ended
    (reason timer = woken before next_pos; otherwise the state change that
    re-evaluated: playing / redraw / items / enable / map / resize / ...)

Snapshot rows: sync_raster = bitmaps drawn on the main thread in that
snapshot, missing = live comments left undrawn (over the sync budget,
waiting for the raster thread). Older traces without these columns load
with 0. ref_x_dev is the whole device pixel the texture is placed at,
ref_phase the subpixel phase drawn (0..3, quarter pixels; scroll comments
only) and ref_xe_dev = ref_x_dev + ref_phase / 4 the effective position.
Traces from before subpixel phases lack the last two; the effective
position then falls back to ref_x_dev.

F rows (frame clock signals; 0 = phase not run in that frame). Our signal
handlers run after GTK's own, so each timestamp is roughly the end of that
phase: before_paint = frame start, update = tick callbacks done, layout =
layout done, paint = GTK snapshot + GSK render of the window done,
after_paint = frame end. prev_* are GdkFrameTimings of frame prev_counter
(the newest complete earlier frame; 0 if none).

Phases: each long frame-start interval (> 1.5x median, F rows) is
attributed to the component of the previous frame (update, layout, paint,
after_paint) or the gap after it (main loop busy / waiting outside a frame)
whose duration exceeds its own median the most.

P1 step: for consecutive snapshots of the same reference scroll comment
(no re-anchor in between), measured device-pixel step vs
ref_v_dev * rate * (draw_us delta). Whole-pixel numbers use ref_x_dev
(placement base; rounding alone makes this up to ~1 px when the per-frame
step is fractional). Effective numbers use ref_xe_dev: the quantization
residual |xe - xf| is at most 1/8 px (target p99 <= 0.125 + clock error);
a step can then differ from the exact one by less than one quarter pixel
(only the two quarter steps around v occur). The unrounded step
(ref_xf_dev, i.e. clock smoothness) is reported separately.
P2 drift: per-sample time_pos - pred, and the clock's own estimator
(max over the last 8 samples advanced at rate, minus pred). All samples
after --skip-s, then the A3 criterion "after 1 s": samples while held
(latest anchor paused) or within 1 s of a first-frame / first-frame-timeout
/ resume anchor are left out; pass = estimator p99 < 1 video frame.
P3: re-anchor reasons and snapshots while paused.
Raster stages: P rows with raster_us > 0 and stage columns, split into
scroll (n > 1) and fixed (n = 1): count, p50/p90/p99/max of raster_us and
of each stage, and each stage's mean share of raster_us. A7: scroll
raster_us p50 <= 1.5 ms.
P4: backward steps between consecutive snapshots. Seeks back are real;
a small step (< 0.5 s) means a re-anchor behind the running clock (e.g.
the clock started before playback did).
Idle: gap stops (I rows) and their wall time (I to the next W, or to the
end of the trace). For each timer wake, the first snapshot at or after
next_pos (the next comment is live): lateness = its pos - next_pos in ms;
late = more than one frame interval (median snapshot interval x rate),
i.e. a scroll comment first drawn more than one frame's step past its
entry edge. pre-roll = snapshots after the wake before next_pos. P1 and
frame-phase long intervals skip intervals that start inside a gap stop.
Standard library only.
"""

import argparse
import math
import sys


def pct(values, q):
    if not values:
        return float("nan")
    s = sorted(values)
    i = min(len(s) - 1, max(0, math.ceil(q / 100.0 * len(s)) - 1))
    return s[i]


STAGES = ("layout", "path", "surface", "shadow", "outline", "fill",
          "composite", "downsample")
A7_SCROLL_P50_US = 1500


def load(path):
    frames, samples, anchors, phases, prefetch = [], [], [], [], []
    idle = []
    seq = 0
    with open(path, encoding="utf-8") as f:
        for line in f:
            line = line.strip()
            if not line or line.startswith("#"):
                continue
            parts = line.split(",")
            seq += 1
            if parts[0] == "S":
                samples.append(
                    dict(seq=seq, t=int(parts[1]), pos=float(parts[2]),
                         pred=float(parts[3]), slew=float(parts[4])))
            elif parts[0] == "F":
                v = [int(x) for x in parts[1:]]
                v += [0] * (14 - len(v))
                phases.append(
                    dict(seq=seq, frame=v[0], update=v[1], layout=v[2], paint=v[3],
                         after=v[4], prev_pres=v[5], prev_refresh=v[6], before=v[7],
                         counter=v[8], prev_counter=v[9], snap_start=v[10], snap=v[11],
                         sync=v[12], inserted=v[13]))
            elif parts[0] == "P":
                row = dict(seq=seq, t=int(parts[1]), id=int(parts[2]),
                           inserted=parts[3] == "1", urgent=parts[4] == "1",
                           latency=int(parts[5]), raster=int(parts[6]))
                if len(parts) >= 7 + len(STAGES) + 3:
                    v = [int(x) for x in parts[7:7 + len(STAGES) + 3]]
                    row["stages"] = dict(zip(STAGES, v[:len(STAGES)]))
                    row["n"], row["w"], row["h"] = v[len(STAGES):]
                prefetch.append(row)
            elif parts[0] == "I":
                idle.append(
                    dict(seq=seq, kind="I", t=int(parts[1]), pos=float(parts[2]),
                         next=float(parts[3]), delay=int(parts[4]),
                         reason=parts[5] if len(parts) > 5 else ""))
            elif parts[0] == "W":
                idle.append(
                    dict(seq=seq, kind="W", t=int(parts[1]), pos=float(parts[2]),
                         reason=parts[3] if len(parts) > 3 else ""))
            elif parts[0] == "R":
                anchors.append(
                    dict(seq=seq, t=int(parts[1]), pos=float(parts[2]),
                         rate=float(parts[3]), paused=parts[4] == "1",
                         reason=parts[5] if len(parts) > 5 else ""))
            else:
                x = float(parts[3])
                frames.append(
                    dict(seq=seq, frame=int(parts[0]), draw=int(parts[1]),
                         pos=float(parts[2]), x=None if math.isnan(x) else x,
                         n=int(parts[4]), snap=int(parts[5]), ref=int(parts[6]),
                         v=float(parts[7]),
                         xf=float(parts[8]) if len(parts) > 8 else float("nan"),
                         sync=int(parts[9]) if len(parts) > 9 else 0,
                         missing=int(parts[10]) if len(parts) > 10 else 0,
                         phase=int(parts[11]) if len(parts) > 11 else None,
                         xe=float(parts[12]) if len(parts) > 12 else float("nan")))
    return frames, samples, anchors, phases, prefetch, idle


def idle_spans(idle, end_t):
    """(stop row, wake row or None, t_end) per gap stop."""
    spans = []
    open_stop = None
    for r in idle:
        if r["kind"] == "I":
            if open_stop is not None:
                spans.append((open_stop, None, r["t"]))
            open_stop = r
        elif open_stop is not None:
            spans.append((open_stop, r, r["t"]))
            open_stop = None
    if open_stop is not None:
        spans.append((open_stop, None, max(end_t, open_stop["t"])))
    return spans


def in_gap(spans, t):
    return any(s["t"] <= t < end for s, _, end in spans)


def anchor_state(anchors, seq):
    """Latest re-anchor before trace row `seq` (None if none)."""
    last = None
    for a in anchors:
        if a["seq"] > seq:
            break
        last = a
    return last


def effective(f):
    """Effective device x of the reference comment (base + phase / 4), or
    the whole-pixel base for traces without phases."""
    return f["x"] if math.isnan(f["xe"]) else f["xe"]


def p1(frames, anchors, t0, spans=()):
    errs, clock_errs, ideal_errs, residual = [], [], [], []
    eff_errs, eff_residual = [], []
    phases = {}
    repeats = jumps = pairs = 0
    eff_repeats = eff_outside = 0
    for a, b in zip(frames, frames[1:]):
        if a["draw"] < t0 or b["draw"] <= a["draw"]:
            continue
        sa, sb = anchor_state(anchors, a["seq"]), anchor_state(anchors, b["seq"])
        if sa is None or sa is not sb or sa["paused"]:
            continue
        # Held at the anchor position until its (future) time: not moving.
        if a["draw"] < sa["t"]:
            continue
        if a["x"] is None or b["x"] is None or a["ref"] == 0 or a["ref"] != b["ref"]:
            continue
        dt = (b["draw"] - a["draw"]) / 1e6
        expected = b["v"] * sa["rate"] * dt
        measured = b["x"] - a["x"]
        err = measured - expected
        pairs += 1
        errs.append(abs(err))
        clock_err = abs((b["pos"] - a["pos"] - sa["rate"] * dt) * b["v"])
        clock_errs.append(clock_err)
        if not (math.isnan(a["xf"]) or math.isnan(b["xf"])):
            ideal_errs.append(abs(b["xf"] - a["xf"] - expected))
            residual.append(abs(b["x"] - b["xf"]))
        if measured == 0 and abs(expected) >= 0.5:
            repeats += 1
        if abs(measured) > abs(expected) + 1.5:
            jumps += 1
        eff = effective(b) - effective(a)
        eff_errs.append(abs(eff - expected))
        if not math.isnan(b["xf"]):
            eff_residual.append(abs(effective(b) - b["xf"]))
        if eff == 0 and abs(expected) >= 0.125:
            eff_repeats += 1
        # Allowed effective steps: the quarter steps around the exact one
        # (plus clock error).
        lo = math.floor(expected * 4 - clock_err * 4 - 1e-6) / 4
        hi = math.ceil(expected * 4 + clock_err * 4 + 1e-6) / 4
        if not lo - 1e-6 <= eff <= hi + 1e-6:
            eff_outside += 1
        if b["phase"] is not None:
            phases[b["phase"]] = phases.get(b["phase"], 0) + 1
    within = sum(1 for e in errs if e <= 0.5)
    print("P1 step (device px)")
    print(f"  pairs={pairs} repeats={repeats} jumps={jumps}")
    if pairs:
        print(f"  whole-pixel |err| p50={pct(errs, 50):.3f} p99={pct(errs, 99):.3f} "
              f"max={max(errs):.3f} within0.5={within / pairs * 100:.2f}%")
        print(f"  clock-only |err| p99={pct(clock_errs, 99):.4f} max={max(clock_errs):.4f}")
    if ideal_errs:
        print(f"  unrounded step |err| p99={pct(ideal_errs, 99):.4f} max={max(ideal_errs):.4f}; "
              f"whole-pixel residual |x - xf| max={max(residual):.3f}")
    if eff_errs:
        print(f"  effective step |err| p50={pct(eff_errs, 50):.3f} p99={pct(eff_errs, 99):.3f} "
              f"max={max(eff_errs):.3f} (< 0.25 + clock expected) "
              f"steps outside quarter floor/ceil={eff_outside} repeats={eff_repeats}")
    if eff_residual:
        target = 0.125 + pct(clock_errs, 99)
        p99 = pct(eff_residual, 99)
        print(f"  effective residual |xe - xf| p99={p99:.3f} max={max(eff_residual):.3f} "
              f"target p99<={target:.3f} pass={'yes' if p99 <= target + 1e-3 else 'no'}")
    if phases:
        total = sum(phases.values())
        print("  phase distribution: " + " ".join(
            f"{k}={v} ({v / total * 100:.1f}%)" for k, v in sorted(phases.items())))
    else:
        print("  phase distribution: no ref_phase column (pre-subpixel trace)")
    gaps = [b["frame"] - a["frame"] for a, b in zip(frames, frames[1:])
            if a["frame"] >= t0 and b["frame"] > a["frame"] and not in_gap(spans, a["draw"])]
    if gaps:
        med = pct(gaps, 50)
        long_gaps = sum(1 for g in gaps if g > 1.5 * med)
        print(f"  frame interval median={med / 1e3:.3f} ms, >1.5x median: {long_gaps}")
    snaps = [f["snap"] for f in frames if f["frame"] >= t0]
    if snaps:
        print(f"  snapshot us p50={pct(snaps, 50)} p99={pct(snaps, 99)} max={max(snaps)} "
              f">2ms={sum(1 for s in snaps if s > 2000)}")


SETTLE_REASONS = ("first-frame", "first-frame-timeout", "resume")
SETTLE_US = 1_000_000


def settled(s, anchors, a):
    """Sample `s` counts for the "after 1 s" drift line: the clock runs
    (latest anchor `a` not paused) and the latest start anchor is at least
    1 s old."""
    if a is None or a["paused"]:
        return False
    start = None
    for x in anchors:
        if x["seq"] > s["seq"]:
            break
        if x["reason"] in SETTLE_REASONS:
            start = x
    return start is None or s["t"] - start["t"] >= SETTLE_US


def p2(samples, anchors, t0, fps):
    raw, est = [], []
    late_raw, late_est = [], []
    window = []
    last_anchor = None
    for s in samples:
        a = anchor_state(anchors, s["seq"])
        if a is not last_anchor:
            window = [] if a is None else [(a["t"], a["pos"])]
            last_anchor = a
        rate = a["rate"] if a else 1.0
        if a is not None and s["t"] < a["t"]:
            continue  # the clock ignores samples while a resume holds
        window.append((s["t"], s["pos"]))
        window = window[-8:]
        if s["t"] < t0:
            continue
        raw.append(s["pos"] - s["pred"])
        best = max(p + (s["t"] - t) / 1e6 * rate for t, p in window)
        est.append(best - s["pred"])
        if settled(s, anchors, a):
            late_raw.append(raw[-1])
            late_est.append(est[-1])
    print("P2 drift (time_pos - clock)")
    if not raw:
        print("  no samples")
        return
    frame_ms = 1000.0 / fps
    abs_est = [abs(e) for e in est]
    print(f"  samples={len(raw)} raw ms p50={pct(raw, 50) * 1e3:.2f} "
          f"min={min(raw) * 1e3:.2f} max={max(raw) * 1e3:.2f}")
    print(f"  estimator |ms| p50={pct(abs_est, 50) * 1e3:.2f} p99={pct(abs_est, 99) * 1e3:.2f} "
          f"max={max(abs_est) * 1e3:.2f} (1 frame = {frame_ms:.2f} ms)")
    if late_est:
        abs_late = [abs(e) for e in late_est]
        p99 = pct(abs_late, 99) * 1e3
        print(f"  after 1 s: samples={len(late_est)} raw ms p50={pct(late_raw, 50) * 1e3:.2f} "
              f"estimator |ms| p50={pct(abs_late, 50) * 1e3:.2f} p99={p99:.2f} "
              f"max={max(abs_late) * 1e3:.2f} pass={'yes' if p99 < frame_ms else 'no'}")
    else:
        print("  after 1 s: no samples pass=no")
    slews = [s["slew"] for s in samples if s["t"] >= t0]
    print(f"  slew nonzero samples={sum(1 for v in slews if v != 0)}")


def p3(frames, anchors):
    print("P3 re-anchors")
    counts = {}
    for a in anchors:
        counts[a["reason"]] = counts.get(a["reason"], 0) + 1
    print("  " + (" ".join(f"{k}={v}" for k, v in sorted(counts.items())) or "none"))
    paused_frames = 0
    for i, a in enumerate(anchors):
        if not a["paused"]:
            continue
        end = anchors[i + 1]["seq"] if i + 1 < len(anchors) else float("inf")
        n = sum(1 for f in frames if a["seq"] < f["seq"] < end)
        # One redraw at the frozen position is expected per pause.
        extra = max(0, n - 1)
        paused_frames += extra
        print(f"  paused at t={a['t']} pos={a['pos']:.3f}: snapshots={n}")
    print(f"  snapshots beyond the first per pause: {paused_frames}")


def p4(frames, anchors):
    print("P4 backward steps")
    small = []
    big = 0
    for a, b in zip(frames, frames[1:]):
        step = b["pos"] - a["pos"]
        if step >= -1e-6:
            continue
        if step <= -0.5:
            big += 1
            continue
        between = [x["reason"] for x in anchors if a["seq"] < x["seq"] < b["seq"]]
        small.append((b["draw"], a["pos"], b["pos"], between))
    print(f"  small (< 0.5 s)={len(small)} large (seek back)={big}")
    for t, pa, pb, between in small[:10]:
        print(f"  t={t} {pa:.3f} -> {pb:.3f} via {'/'.join(between) or 'no re-anchor'}")
    starts = [x for x in anchors if not x["paused"]]
    reasons = {}
    for x in starts:
        reasons[x["reason"]] = reasons.get(x["reason"], 0) + 1
    print("  running anchors: " +
          (" ".join(f"{k}={v}" for k, v in sorted(reasons.items())) or "none"))


def raster(frames, prefetch, t0):
    print("Rasterization")
    fr = [f for f in frames if f["frame"] >= t0]
    sync = sum(f["sync"] for f in fr)
    missing = [f["missing"] for f in fr if f["missing"]]
    print(f"  sync_raster={sync} (snapshots with any: {sum(1 for f in fr if f['sync'])}) "
          f"snapshots with missing comments={len(missing)} "
          f"max missing={max(missing) if missing else 0}")
    big = [f for f in fr if f["snap"] > 2000]
    print(f"  snapshots >2ms={len(big)}, of which with sync_raster: "
          f"{sum(1 for f in big if f['sync'])}")
    pf = [p for p in prefetch if p["t"] >= t0]
    if not pf:
        print("  no prefetch rows")
        return
    ins = [p for p in pf if p["inserted"]]
    lat = [p["latency"] for p in ins]
    ras = [p["raster"] for p in pf if p["raster"]]
    print(f"  prefetch results={len(pf)} inserted={len(ins)} "
          f"dropped={len(pf) - len(ins)} urgent inserted={sum(1 for p in ins if p['urgent'])}")
    if lat:
        print(f"  worker latency us p50={pct(lat, 50)} p99={pct(lat, 99)} max={max(lat)}")
    if ras:
        print(f"  worker raster us p50={pct(ras, 50)} p99={pct(ras, 99)} max={max(ras)}")


def raster_stages(prefetch, t0):
    rows = [p for p in prefetch
            if p["t"] >= t0 and p["raster"] > 0 and "stages" in p and p["n"] > 0]
    if not any("stages" in p for p in prefetch):
        return
    print("Raster stages (us)")
    if not rows:
        print("  no rasterized rows with stage columns")
        return
    scroll_p50 = None
    for name, group in (("scroll n>1", [p for p in rows if p["n"] > 1]),
                        ("fixed n=1", [p for p in rows if p["n"] == 1])):
        if not group:
            print(f"  {name}: none")
            continue
        tot = [p["raster"] for p in group]
        if group[0]["n"] > 1:
            scroll_p50 = pct(tot, 50)
        px = [p["w"] * p["h"] for p in group]
        print(f"  {name}: count={len(group)} bitmap px p50={pct(px, 50)} max={max(px)}")
        print(f"    {'stage':<11}{'p50':>7}{'p90':>7}{'p99':>7}{'max':>8}  share")
        print(f"    {'total':<11}{pct(tot, 50):>7}{pct(tot, 90):>7}{pct(tot, 99):>7}"
              f"{max(tot):>8}")
        for st in STAGES:
            v = [p["stages"][st] for p in group]
            share = sum(p["stages"][st] / p["raster"] for p in group) / len(group)
            print(f"    {st:<11}{pct(v, 50):>7}{pct(v, 90):>7}{pct(v, 99):>7}"
                  f"{max(v):>8}  {100 * share:5.1f}%")
        rest = sum((p["raster"] - sum(p["stages"].values())) / p["raster"]
                   for p in group) / len(group)
        print(f"    {'(other)':<11}{'':>29}  {100 * rest:5.1f}%")
    if scroll_p50 is None:
        print(f"  A7 scroll raster_us p50: no scroll rows (target <= {A7_SCROLL_P50_US})")
    else:
        verdict = "PASS" if scroll_p50 <= A7_SCROLL_P50_US else "FAIL"
        print(f"  A7 scroll raster_us p50={scroll_p50} target<={A7_SCROLL_P50_US} {verdict}")


PHASES = ("update", "layout", "paint", "after_paint", "gap")


def components(a, b):
    """Durations (us) of frame a's phases and the gap until frame b starts.
    A phase that did not run (0) gets duration 0."""
    t = a["before"]
    out = {}
    for name, key in (("update", "update"), ("layout", "layout"),
                      ("paint", "paint"), ("after_paint", "after")):
        v = a[key]
        if v:
            out[name] = v - t
            t = v
        else:
            out[name] = 0
    start_b = b["before"] or b["frame"]
    out["gap"] = start_b - t
    return out


def frame_phases(phases, t0, spans=()):
    print("Frame phases (F rows)")
    rows = [p for p in phases if p["frame"] >= t0 and p["before"]]
    if len(rows) < 3:
        print("  no F rows")
        return
    pairs = [(a, b) for a, b in zip(rows, rows[1:])
             if b["counter"] == a["counter"] + 1 and not in_gap(spans, a["frame"])]
    gaps = [b["frame"] - a["frame"] for a, b in pairs]
    comps = [components(a, b) for a, b in pairs]
    med = pct(gaps, 50)
    meds = {k: pct([c[k] for c in comps], 50) for k in PHASES}
    print(f"  frames={len(rows)} interval median={med / 1e3:.3f} ms")
    print("  phase us p50/p99/max: " + " ".join(
        f"{k}={meds[k]}/{pct([c[k] for c in comps], 99)}/{max(c[k] for c in comps)}"
        for k in PHASES))
    counts = dict.fromkeys(PHASES, 0)
    with_sync = with_insert = 0
    for (a, b), gap, c in zip(pairs, gaps, comps):
        if gap <= 1.5 * med:
            continue
        dominant = max(PHASES, key=lambda k: c[k] - meds[k])
        counts[dominant] += 1
        with_sync += 1 if a["sync"] else 0
        with_insert += 1 if a["inserted"] else 0
    long_n = sum(counts.values())
    print(f"  long intervals (>1.5x median)={long_n}: " +
          " ".join(f"{k}={v}" for k, v in counts.items()))
    print(f"  long intervals after a frame with sync_raster={with_sync}, "
          f"with prefetch inserts={with_insert}")
    snaps = [p["snap"] for p in rows if p["snap"]]
    if snaps:
        print(f"  overlay snapshot us p50={pct(snaps, 50)} p99={pct(snaps, 99)} max={max(snaps)}")
    pres = {}
    for p in rows:
        if p["prev_counter"] and p["prev_pres"]:
            pres[p["prev_counter"]] = (p["prev_pres"], p["prev_refresh"])
    keys = sorted(pres)
    pgaps = [(pres[b][0] - pres[a][0], pres[b][1]) for a, b in zip(keys, keys[1:])
             if b == a + 1 and pres[b][1] > 0]
    if pgaps:
        missed = sum(1 for g, r in pgaps if g > 1.5 * r)
        print(f"  presented frames={len(pgaps) + 1} presentation gaps >1.5x refresh={missed} "
              f"max gap={max(g for g, _ in pgaps) / 1e3:.3f} ms")


def idle_report(frames, anchors, idle, spans):
    print("Idle (I/W rows)")
    stops = [r for r in idle if r["kind"] == "I"]
    if not stops:
        print("  no idle stops")
        return
    wall = sum(end - s["t"] for s, _, end in spans)
    reasons = {}
    for _, w, _ in spans:
        k = w["reason"] if w else "open"
        reasons[k] = reasons.get(k, 0) + 1
    print(f"  stops={len(stops)} (no next comment: "
          f"{sum(1 for s in stops if math.isnan(s['next']))}, no picture: "
          f"{sum(1 for s in stops if s['reason'] == 'nopic')}) idle wall={wall / 1e6:.3f} s "
          f"ended by: " + " ".join(f"{k}={v}" for k, v in sorted(reasons.items())))
    gaps = [b["draw"] - a["draw"] for a, b in zip(frames, frames[1:])
            if b["draw"] > a["draw"] and not in_gap(spans, a["draw"])]
    frame_us = pct(gaps, 50) if gaps else float("nan")
    late_ms, late, missing, no_frame, preroll = [], 0, 0, 0, []
    for s, w, _ in spans:
        if w is None or w["reason"] != "timer" or math.isnan(s["next"]):
            continue
        after = [f for f in frames if f["seq"] > w["seq"]]
        first = next((f for f in after if f["pos"] >= s["next"] - 1e-6), None)
        if first is None:
            no_frame += 1
            continue
        a = anchor_state(anchors, first["seq"])
        rate = a["rate"] if a else 1.0
        ms = (first["pos"] - s["next"]) * 1e3
        late_ms.append(ms)
        if ms > frame_us / 1e3 * rate:
            late += 1
        if first["missing"]:
            missing += 1
        preroll.append(sum(1 for f in after if f["seq"] < first["seq"]))
    if not late_ms and not no_frame:
        print("  timer wakes: none")
        return
    print(f"  timer wakes={len(late_ms) + no_frame} (frame interval {frame_us / 1e3:.3f} ms) "
          f"lateness ms p50={pct(late_ms, 50):.2f} max={max(late_ms, default=float('nan')):.2f} "
          f"late (> 1 frame)={late} missing bitmap at first live frame={missing} "
          f"no live frame after wake={no_frame}")
    if preroll:
        print(f"  pre-roll snapshots before the start p50={pct(preroll, 50)} "
              f"min={min(preroll)}")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("trace")
    ap.add_argument("--fps", type=float, default=30.0, help="video frame rate")
    ap.add_argument("--skip-s", type=float, default=2.0, help="ignore the first seconds")
    args = ap.parse_args()
    frames, samples, anchors, phases, prefetch, idle = load(args.trace)
    if not frames and not samples:
        print("empty trace", file=sys.stderr)
        return 1
    start = min([f["frame"] for f in frames] + [s["t"] for s in samples])
    t0 = start + int(args.skip_s * 1e6)
    end_t = max([f["draw"] for f in frames] + [s["t"] for s in samples] +
                [r["t"] for r in idle])
    spans = idle_spans(idle, end_t)
    print(f"frames={len(frames)} samples={len(samples)} anchors={len(anchors)}")
    p1(frames, anchors, t0, spans)
    p2(samples, anchors, t0, args.fps)
    p3(frames, anchors)
    p4(frames, anchors)
    raster(frames, prefetch, t0)
    raster_stages(prefetch, t0)
    frame_phases(phases, t0, spans)
    idle_report(frames, anchors, idle, spans)
    return 0


if __name__ == "__main__":
    sys.exit(main())
