#!/usr/bin/env bash
# Playback controls headless acceptance (E1–E5). No window. E5 needs network (m2.sh).
# The implementer must not edit this file (see task 10-21-playback-controls).
set -uo pipefail
cd "$(dirname "$0")/../.."
unset CARGO_TARGET_DIR
fail=0
check() { local name="$1"; shift; if "$@" >/tmp/bilinux-accept-$name.log 2>&1; then echo "PASS $name"; else echo "FAIL $name (log: /tmp/bilinux-accept-$name.log)"; fail=1; fi; }

sample="$(scripts/measure/sample.sh h264)" || { echo "FAIL sample"; exit 1; }
export BILINUX_SAMPLE="$sample"

# E1
check fmt    cargo fmt --all --check
check clippy cargo clippy --workspace --all-targets -- -D warnings
check test   cargo test --workspace

# E2: required pure-logic tests exist
check e2-tests bash -c '
  a=$(cargo test -p bilinux -- --list 2>/dev/null)
  for pat in format_time clamp volume auto_hide; do grep -qi -- "$pat" <<<"$a" || { echo "app: missing test matching $pat"; exit 1; }; done'

# E3: the player seek test must exist and actually run (not skip)
check e3-seek bash -c '
  out=$(cargo test -p player seek -- --nocapture 2>&1); echo "$out"
  grep -qE "test result: ok\. [1-9][0-9]* passed" <<<"$out" || exit 1
  ! grep -qi "skip" <<<"$out"'

# E4: no frame-clock driven code in the app
check e4-no-tick bash -c '! grep -rnE "add_tick_callback|TimedAnimation|connect_tick" app/src'

# E5: earlier milestones (m2.sh also runs m0.sh and m1.sh)
if scripts/accept/m2.sh >/tmp/bilinux-accept-m2.log 2>&1; then echo "PASS E5-m2"; else echo "FAIL E5-m2 (log: /tmp/bilinux-accept-m2.log)"; fail=1; fi

[[ $fail -eq 0 ]] && echo "RESULT m2b-headless PASS" || echo "RESULT m2b-headless FAIL"
exit $fail
