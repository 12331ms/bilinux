#!/usr/bin/env python3
"""Per-second CPU% / GPU power sampler following docs/architecture/perf-measurement.md.

CPU is summed over *all* PIDs whose /proc/<pid>/cmdline contains --match
(not just the main process). GPU power/utilization come from nvidia-smi.

Usage: cost.py --label NAME --seconds 20 [--match SUBSTR]
Prints one line per second, then a summary line:
  cost label=NAME seconds=20 cpu_median=8.1 gpu_w_median=16.9 gpu_util_median=12 procs=1
Omit --match to sample GPU only (idle baseline).
"""
import argparse, os, statistics, subprocess, sys, time

TCK = os.sysconf("SC_CLK_TCK")
SELF = {os.getpid(), os.getppid()}

def matching_pids(substr):
    pids = []
    for d in os.listdir("/proc"):
        if not d.isdigit() or int(d) in SELF:
            continue
        try:
            with open(f"/proc/{d}/cmdline", "rb") as f:
                cmd = f.read().replace(b"\0", b" ").decode(errors="replace")
        except OSError:
            continue
        if substr in cmd and "cost.py" not in cmd:
            pids.append(int(d))
    return pids

def cpu_ticks(pid):
    try:
        with open(f"/proc/{pid}/stat") as f:
            fields = f.read().rsplit(")", 1)[1].split()
        return int(fields[11]) + int(fields[12])  # utime + stime
    except (OSError, IndexError, ValueError):
        return None

def gpu_sample():
    try:
        out = subprocess.run(
            ["nvidia-smi", "--query-gpu=power.draw,utilization.gpu", "--format=csv,noheader,nounits"],
            capture_output=True, text=True, timeout=5, check=True).stdout.strip().splitlines()[0]
        w, u = (x.strip() for x in out.split(","))
        return float(w), float(u)
    except Exception:
        return float("nan"), float("nan")

def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--label", required=True)
    ap.add_argument("--seconds", type=int, default=20)
    ap.add_argument("--match")
    a = ap.parse_args()
    if a.seconds < 12:
        print("warning: <12s samples overestimate (see measurement guide)", file=sys.stderr)
    prev = {}
    if a.match:
        for p in matching_pids(a.match):
            t = cpu_ticks(p)
            if t is not None:
                prev[p] = t
        if not prev:
            print(f"cost label={a.label} error=no-process-matching:{a.match}")
            return 1
    cpu, gw, gu, nprocs = [], [], [], 0
    t_next = time.monotonic() + 1
    for i in range(1, a.seconds + 1):
        time.sleep(max(0, t_next - time.monotonic())); t_next += 1
        total = 0
        if a.match:
            cur = {}
            for p in matching_pids(a.match):
                t = cpu_ticks(p)
                if t is not None:
                    cur[p] = t
                    total += t - prev.get(p, t)  # new PIDs count from their first sample
            prev = cur
            nprocs = max(nprocs, len(cur))
        w, u = gpu_sample()
        c = 100.0 * total / TCK if a.match else float("nan")
        cpu.append(c); gw.append(w); gu.append(u)
        print(f"sample label={a.label} t={i} cpu={c:.1f} gpu_w={w:.1f} gpu_util={u:.0f}", flush=True)
    med = lambda xs: statistics.median(xs) if xs and xs[0] == xs[0] else float("nan")
    print(f"cost label={a.label} seconds={a.seconds} cpu_median={med(cpu):.1f} "
          f"gpu_w_median={med(gw):.1f} gpu_util_median={med(gu):.0f} procs={nprocs}")
    return 0

if __name__ == "__main__":
    sys.exit(main())
