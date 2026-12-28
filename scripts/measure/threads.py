#!/usr/bin/env python3
"""Per-second per-thread CPU%, RSS, fd count and CPU clock of one process.

Diagnostic companion to cost.py: when a process's CPU% drifts over time,
this shows which threads grow and whether the CPU clock dropped.

Usage: threads.py --pid PID --seconds 60 [--top 6]
Prints one block per second:
  t=12 total=31.0 rss_mb=210 fds=48 threads=37 mhz=2310
    pid  comm             cpu
Then a summary of the threads with the highest CPU growth (last 10 s vs first 10 s).
"""
import argparse, glob, os, statistics, time

TCK = os.sysconf("SC_CLK_TCK")


def thread_ticks(pid):
    out = {}
    for d in glob.glob(f"/proc/{pid}/task/*"):
        try:
            with open(f"{d}/stat") as f:
                s = f.read()
        except OSError:
            continue
        comm = s[s.index("(") + 1 : s.rindex(")")]
        fields = s[s.rindex(")") + 2 :].split()
        out[int(os.path.basename(d))] = (comm, int(fields[11]) + int(fields[12]))
    return out


def rss_mb(pid):
    with open(f"/proc/{pid}/status") as f:
        for line in f:
            if line.startswith("VmRSS:"):
                return int(line.split()[1]) // 1024
    return 0


def mean_mhz():
    vals = []
    for p in glob.glob("/sys/devices/system/cpu/cpu*/cpufreq/scaling_cur_freq"):
        try:
            vals.append(int(open(p).read()) / 1000)
        except (OSError, ValueError):
            pass
    return statistics.mean(vals) if vals else float("nan")


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--pid", type=int, required=True)
    ap.add_argument("--seconds", type=int, default=60)
    ap.add_argument("--top", type=int, default=6)
    a = ap.parse_args()
    prev, t_prev = thread_ticks(a.pid), time.monotonic()
    series = {}  # tid -> (comm, [cpu% per second])
    for t in range(1, a.seconds + 1):
        time.sleep(1)
        if not os.path.exists(f"/proc/{a.pid}"):
            print("process exited")
            break
        cur, t_cur = thread_ticks(a.pid), time.monotonic()
        dt = t_cur - t_prev
        rows = []
        for tid, (comm, ticks) in cur.items():
            pct = (ticks - prev.get(tid, (comm, ticks))[1]) / TCK / dt * 100
            series.setdefault(tid, (comm, [0.0] * (t - 1)))[1].append(pct)
            rows.append((pct, tid, comm))
        rows.sort(reverse=True)
        fds = len(os.listdir(f"/proc/{a.pid}/fd"))
        print(f"t={t} total={sum(r[0] for r in rows):.1f} rss_mb={rss_mb(a.pid)} "
              f"fds={fds} threads={len(rows)} mhz={mean_mhz():.0f}")
        for pct, tid, comm in rows[: a.top]:
            print(f"    {tid:>7} {comm:<16} {pct:5.1f}")
        prev, t_prev = cur, t_cur
    print("summary: thread  first10s_mean  last10s_mean")
    growth = []
    for tid, (comm, s) in series.items():
        if len(s) >= 20:
            growth.append((statistics.mean(s[-10:]) - statistics.mean(s[:10]), tid, comm,
                           statistics.mean(s[:10]), statistics.mean(s[-10:])))
    for g, tid, comm, first, last in sorted(growth, reverse=True)[: a.top]:
        print(f"  {tid:>7} {comm:<16} {first:5.1f} -> {last:5.1f} ({g:+.1f})")


if __name__ == "__main__":
    main()
