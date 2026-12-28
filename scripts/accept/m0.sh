#!/usr/bin/env bash
# M0 headless acceptance (A1, A2). Safe to run without opening any window.
# Usage: scripts/accept/m0.sh            Exit 0 only if every check passes.
# The implementer must not edit this file (see task 10-20-m0-render-prototype).
set -uo pipefail
cd "$(dirname "$0")/../.."
fail=0
check() { local name="$1"; shift; if "$@" >/tmp/bilinux-accept-$name.log 2>&1; then echo "PASS $name"; else echo "FAIL $name (log: /tmp/bilinux-accept-$name.log)"; fail=1; fi; }

check fmt    cargo fmt --all --check
check clippy cargo clippy --workspace --all-targets -- -D warnings
check test   cargo test --workspace
check build  cargo build --release --workspace --bins --examples

sample="$(scripts/measure/sample.sh h264)"
secs=15
out="$(timeout 60 target/release/examples/headless_probe --hwdec nvdec --seconds "$secs" "$sample" 2>/tmp/bilinux-accept-probe.err | grep '^probe ' | tail -1)"
echo "$out"
python3 -I - "$out" "$secs" <<'PY' || fail=1
import sys
line, secs = sys.argv[1], float(sys.argv[2])
kv = dict(p.split("=", 1) for p in line.split()[1:] if "=" in p)
errs = []
hw = kv.get("hwdec", "")
if hw != "nvdec": errs.append(f"hwdec={hw!r} (want 'nvdec', no -copy)")
frames, seconds = int(kv.get("frames", 0)), float(kv.get("seconds", 0))
if seconds < secs * 0.95: errs.append(f"ran {seconds}s < {secs}s")
if frames < seconds * 60 * 0.95: errs.append(f"frames={frames} < 95% of {seconds*60:.0f}")
bad = int(kv.get("drops", 1 << 30)) + int(kv.get("delayed", 1 << 30))
if bad > max(frames, 1) * 0.01: errs.append(f"drops+delayed={bad} > 1%")
print("PASS A2-headless-probe" if not errs else "FAIL A2-headless-probe: " + "; ".join(errs))
sys.exit(1 if errs else 0)
PY
[[ $fail -eq 0 ]] && echo "RESULT m0-headless PASS" || echo "RESULT m0-headless FAIL"
exit $fail
