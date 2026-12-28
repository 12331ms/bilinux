#!/usr/bin/env python3
"""Deterministic danmaku fixture for the M3 render-path spike.

Writes dm-fixture.json and dm-fixture.ass from the same in-memory list.
Tracks are assigned here; the GSK prototype only computes x from time.

Usage:
  scripts/measure/dm_fixture.py [--out-dir DIR] [--check]
  scripts/measure/dm_fixture.py --sparse [--out-dir DIR]
  scripts/measure/dm_fixture.py --flood RATE [--seconds N] [--out-dir DIR] [--check]

--sparse writes dm-fixture-sparse.{json,ass} instead: a few comments with
idle gaps longer than a scroll pass, for checking that the danmaku layer
stops drawing in gaps and wakes on time.

--flood writes dm-fixture-flood-RATE.json only: the same comments the live
BILINUX_LIVE_DM_FLOOD=RATE generator emits (flood_batch / flood_count in
app/src/live_danmaku.rs), one batch per 100 ms, for comparing VOD and live
cost on identical input via --dm-file.
"""
from __future__ import annotations

import argparse
import json
import os
import random
import statistics
import sys
from pathlib import Path

SEED = 20261022
DURATION_S = 60.0
SCROLL_S = 8.0
DWELL_S = 5.0
PLAY_W = 1920
PLAY_H = 1080
LINE = 40
SCROLL_TRACKS = 20  # 0 reserved for __JITTER__
TOP_TRACKS = 4
BOTTOM_TRACKS = 4
GAP_PX = 32
FONT = "Sans"
OUTLINE = 1
JITTER_TEXT = "__JITTER__"
PHRASES = (
    "弹幕测试",
    "哈哈哈哈",
    "前排",
    "awsl",
    "这个好",
    "补标",
    "来了来了",
    "高能预警",
    "课代表",
    "三连了",
    "hello",
    "2333",
    "草",
    "好活",
    "已阅",
)


def cache_dir() -> Path:
    root = os.environ.get("XDG_CACHE_HOME") or os.path.join(os.path.expanduser("~"), ".cache")
    return Path(root) / "bilinux"


def text_width(text: str, size: int) -> float:
    w = 0.0
    for ch in text:
        w += size if ord(ch) > 127 else size * 0.55
    return w


def ass_time(ms: int) -> str:
    s = max(ms, 0) / 1000.0
    h = int(s // 3600)
    m = int((s % 3600) // 60)
    return f"{h}:{m:02d}:{s % 60:05.2f}"


def ass_color(rgb: int) -> str:
    r, g, b = (rgb >> 16) & 255, (rgb >> 8) & 255, rgb & 255
    return f"&H00{b:02X}{g:02X}{r:02X}"


def ass_escape(text: str) -> str:
    return text.replace("\\", "\\\\").replace("{", "\\{").replace("}", "\\}")


def pick_track(free_at: list[float], t: float, need: float) -> int | None:
    best = None
    best_wait = None
    for i, ready in enumerate(free_at):
        if ready <= t:
            return i
        wait = ready - t
        if best_wait is None or wait < best_wait:
            best, best_wait = i, wait
    if best is not None and best_wait is not None and best_wait <= 0.05:
        return best
    if need <= 0:
        return best
    return None


def build_items(rng: random.Random) -> list[dict]:
    items: list[dict] = []
    # Always-on jitter probe: same text, 8 s scroll, back-to-back on track 0.
    t = 0.0
    while t < DURATION_S - 0.05:
        items.append(
            {
                "time_ms": int(round(t * 1000)),
                "kind": "scroll",
                "color": 0xFFFFFF,
                "size": 36,
                "text": JITTER_TEXT,
                "track": 0,
            }
        )
        t += SCROLL_S

    scroll_free = [0.0] * (SCROLL_TRACKS - 1)
    top_free = [0.0] * TOP_TRACKS
    bottom_free = [0.0] * BOTTOM_TRACKS
    colors = (0xFFFFFF, 0xFFFFFF, 0xFFFFFF, 0xFF6699, 0x66CCFF, 0xFFE14D, 0x9BFF9B)

    t = 0.05
    n = 0
    while t < DURATION_S - 0.2:
        roll = rng.random()
        if roll < 0.06:
            kind = "top"
            size = 36
            dwell = DWELL_S
            text = rng.choice(PHRASES)
            idx = pick_track(top_free, t, 1.0)
            if idx is None:
                t += 0.05
                continue
            top_free[idx] = t + dwell
            items.append(
                {
                    "time_ms": int(round(t * 1000)),
                    "kind": kind,
                    "color": rng.choice(colors),
                    "size": size,
                    "text": text,
                    "track": idx,
                }
            )
        elif roll < 0.10:
            kind = "bottom"
            size = 36
            dwell = DWELL_S
            text = rng.choice(PHRASES)
            idx = pick_track(bottom_free, t, 1.0)
            if idx is None:
                t += 0.05
                continue
            bottom_free[idx] = t + dwell
            items.append(
                {
                    "time_ms": int(round(t * 1000)),
                    "kind": kind,
                    "color": rng.choice(colors),
                    "size": size,
                    "text": text,
                    "track": idx,
                }
            )
        else:
            size = 25 if rng.random() < 0.7 else 36
            text = f"{rng.choice(PHRASES)}{n % 10}"
            tw = text_width(text, size)
            occupy = (tw + GAP_PX) / (PLAY_W + tw) * SCROLL_S
            idx = pick_track(scroll_free, t, occupy)
            if idx is None:
                t += 0.02
                continue
            scroll_free[idx] = t + occupy
            items.append(
                {
                    "time_ms": int(round(t * 1000)),
                    "kind": "scroll",
                    "color": rng.choice(colors),
                    "size": size,
                    "text": text,
                    "track": idx + 1,  # track 0 is the jitter probe
                }
            )
            n += 1
        # ~10 scroll comments per second plus a few top/bottom.
        t += rng.uniform(0.06, 0.12)

    items.sort(key=lambda it: (it["time_ms"], it["kind"], it["track"]))
    return items


# (start s, kind, track): gaps between passes are idle on screen.
SPARSE = (
    (2.0, "scroll", 1),
    (2.0, "scroll", 5),
    (16.0, "top", 0),
    (28.0, "bottom", 0),
    (40.0, "scroll", 3),
    (52.5, "scroll", 8),
)


def build_sparse() -> list[dict]:
    return [
        {
            "time_ms": int(round(t * 1000)),
            "kind": kind,
            "color": 0xFFFFFF,
            "size": 36,
            "text": f"{PHRASES[i % len(PHRASES)]}{i}",
            "track": track,
        }
        for i, (t, kind, track) in enumerate(SPARSE)
    ]


# Mirrors app/src/live_danmaku.rs: FLOOD_TICKS_PER_SEC, FLOOD_COLORS.
FLOOD_TICKS_PER_SEC = 10
FLOOD_COLORS = (0xFFFFFF, 0xFFFFFF, 0xFFFFFF, 0xFE0302, 0x00CD00, 0xFFD302)
FLOOD_MAX_RATE = 20000


def flood_count(rate: int, tick: int) -> int:
    per = FLOOD_TICKS_PER_SEC
    return rate * (tick % per + 1) // per - rate * (tick % per) // per


def flood_item(seq: int, time_ms: int) -> dict:
    kind = {8: "top", 9: "bottom"}.get(seq % 10, "scroll")
    return {
        "time_ms": time_ms,
        "kind": kind,
        "color": FLOOD_COLORS[seq % len(FLOOD_COLORS)],
        "size": 25,
        "text": f"flood {seq:06}" + " ab" * (seq % 9),
    }


def build_flood(rate: int, seconds: int) -> list[dict]:
    items: list[dict] = []
    seq = 0
    for tick in range(seconds * FLOOD_TICKS_PER_SEC):
        time_ms = tick * 1000 // FLOOD_TICKS_PER_SEC
        for _ in range(flood_count(rate, tick)):
            items.append(flood_item(seq, time_ms))
            seq += 1
    return items


def check_flood(items: list[dict], rate: int, seconds: int) -> list[str]:
    errors = []
    if len(items) != rate * seconds:
        errors.append(f"items={len(items)} want {rate * seconds}")
    per_sec = [0] * seconds
    for it in items:
        per_sec[min(it["time_ms"] // 1000, seconds - 1)] += 1
    if any(n != rate for n in per_sec):
        errors.append(f"per-second counts {sorted(set(per_sec))} want {rate}")
    if any(it["time_ms"] % (1000 // FLOOD_TICKS_PER_SEC) for it in items):
        errors.append("time_ms not on a 100 ms batch boundary")
    if items and items[0]["text"] != "flood 000000":
        errors.append(f"first text {items[0]['text']!r}")
    # Same literal as flood_batch_is_fixed_ascii_mostly_scrolling.
    if len(items) > 100 and items[100]["text"] != "flood 000100 ab":
        errors.append(f"seq 100 text {items[100]['text']!r}")
    return errors


def on_screen_counts(items: list[dict]) -> list[int]:
    counts = []
    for sec in range(int(DURATION_S)):
        t = sec + 0.5
        n = 0
        for it in items:
            start = it["time_ms"] / 1000.0
            dur = SCROLL_S if it["kind"] == "scroll" else DWELL_S
            if start <= t < start + dur:
                n += 1
        counts.append(n)
    return counts


def y_scroll(track: int, size: int) -> int:
    return 8 + track * LINE + max(0, (LINE - size) // 2)


def y_top(track: int) -> int:
    return 12 + track * LINE


def y_bottom(track: int) -> int:
    return PLAY_H - 12 - track * LINE


def write_ass(items: list[dict], path: Path) -> None:
    lines = [
        "[Script Info]",
        "Title: bilinux dm-fixture",
        "ScriptType: v4.00+",
        f"PlayResX: {PLAY_W}",
        f"PlayResY: {PLAY_H}",
        "WrapStyle: 2",
        "ScaledBorderAndShadow: yes",
        "",
        "[V4+ Styles]",
        "Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, "
        "OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, "
        "ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, "
        "Alignment, MarginL, MarginR, MarginV, Encoding",
        f"Style: Default,{FONT},25,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,"
        f"0,0,0,0,100,100,0,0,1,{OUTLINE},0,7,0,0,0,1",
        "",
        "[Events]",
        "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
    ]
    for it in items:
        start_ms = it["time_ms"]
        dur = SCROLL_S if it["kind"] == "scroll" else DWELL_S
        end_ms = start_ms + int(round(dur * 1000))
        size = it["size"]
        color = ass_color(it["color"])
        text = ass_escape(it["text"])
        tags = rf"{{\fs{size}\c{color}}}"
        if it["kind"] == "scroll":
            y = y_scroll(it["track"], size)
            tw = text_width(it["text"], size)
            tags = rf"{{\fs{size}\c{color}\move({PLAY_W},{y},{-int(round(tw))},{y})}}"
        elif it["kind"] == "top":
            y = y_top(it["track"])
            tags = rf"{{\an8\fs{size}\c{color}\pos({PLAY_W // 2},{y})}}"
        else:
            y = y_bottom(it["track"])
            tags = rf"{{\an2\fs{size}\c{color}\pos({PLAY_W // 2},{y})}}"
        lines.append(
            f"Dialogue: 0,{ass_time(start_ms)},{ass_time(end_ms)},Default,,0,0,0,,{tags}{text}"
        )
    path.write_text("\n".join(lines) + "\n", encoding="utf-8")


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--out-dir", type=Path, default=None)
    ap.add_argument("--check", action="store_true", help="print median on-screen count and exit 0/1")
    ap.add_argument("--sparse", action="store_true", help="write the sparse idle-gap fixture")
    ap.add_argument("--flood", type=int, metavar="RATE", help="write the live flood fixture")
    ap.add_argument("--seconds", type=int, default=int(DURATION_S), help="flood length (default 60)")
    args = ap.parse_args()
    out_dir = args.out_dir or cache_dir()
    out_dir.mkdir(parents=True, exist_ok=True)

    if args.flood is not None:
        if args.sparse:
            ap.error("--flood and --sparse are exclusive")
        if not 1 <= args.flood <= FLOOD_MAX_RATE or args.seconds < 1:
            ap.error(f"--flood must be 1..={FLOOD_MAX_RATE} and --seconds >= 1")
        items = build_flood(args.flood, args.seconds)
        json_path = out_dir / f"dm-fixture-flood-{args.flood}.json"
        json_path.write_text(json.dumps(items, ensure_ascii=False, indent=0) + "\n", encoding="utf-8")
        kinds = {k: sum(1 for it in items if it["kind"] == k) for k in ("scroll", "top", "bottom")}
        print(f"wrote {json_path}")
        print(f"items={len(items)} scroll={kinds['scroll']} top={kinds['top']} bottom={kinds['bottom']}")
        if args.check:
            errors = check_flood(items, args.flood, args.seconds)
            for e in errors:
                print(f"FAIL: {e}", file=sys.stderr)
            if errors:
                return 1
            print("PASS")
        return 0

    stem = "dm-fixture-sparse" if args.sparse else "dm-fixture"
    items = build_sparse() if args.sparse else build_items(random.Random(SEED))
    json_path = out_dir / f"{stem}.json"
    ass_path = out_dir / f"{stem}.ass"
    json_path.write_text(json.dumps(items, ensure_ascii=False, indent=0) + "\n", encoding="utf-8")
    write_ass(items, ass_path)

    counts = on_screen_counts(items)
    median = statistics.median(counts)
    n_scroll = sum(1 for it in items if it["kind"] == "scroll")
    n_top = sum(1 for it in items if it["kind"] == "top")
    n_bot = sum(1 for it in items if it["kind"] == "bottom")
    print(f"wrote {json_path}")
    print(f"wrote {ass_path}")
    print(
        f"items={len(items)} scroll={n_scroll} top={n_top} bottom={n_bot} "
        f"on_screen_median={median:.0f} on_screen_min={min(counts)} on_screen_max={max(counts)}"
    )
    if args.check:
        print(f"check on_screen_median={median:.0f} (want 70-90)")
        if not 70 <= median <= 90:
            print("FAIL: median on-screen count outside 70-90", file=sys.stderr)
            return 1
        if not any(it["text"] == JITTER_TEXT for it in items):
            print("FAIL: missing jitter probe", file=sys.stderr)
            return 1
        print("PASS")
    return 0


if __name__ == "__main__":
    sys.exit(main())
