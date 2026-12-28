#!/usr/bin/env bash
# M3 danmaku-layer headless acceptance (A1). No window.
# Usage: scripts/accept/m3.sh
set -uo pipefail
cd "$(dirname "$0")/../.."
unset CARGO_TARGET_DIR
fail=0
check() { local name="$1"; shift; if "$@" >/tmp/bilinux-accept-$name.log 2>&1; then echo "PASS $name"; else echo "FAIL $name (log: /tmp/bilinux-accept-$name.log)"; fail=1; fi; }

check fmt    cargo fmt --all --check
check clippy cargo clippy --workspace --all-targets -- -D warnings
check test   cargo test --workspace

# A2: required layout tests exist
check a2-layout bash -c '
  a=$(cargo test -p danmaku -- --list 2>/dev/null)
  for pat in crowded overlap order twice window escape; do
    grep -qi -- "$pat" <<<"$a" || { echo "danmaku: missing test matching $pat"; exit 1; }
  done'

check e4-no-tick bash -c '! grep -rnE "add_tick_callback|TimedAnimation|connect_tick" app/src'

if scripts/accept/m2b.sh >/tmp/bilinux-accept-m2b.log 2>&1; then echo "PASS m2b"; else echo "FAIL m2b (log: /tmp/bilinux-accept-m2b.log)"; fail=1; fi

check dm-live cargo test -p bili-api dm_segment_live -- --ignored --nocapture --test-threads=1

check build cargo build --release -p bilinux
bv=BV1GJ411x7h7
log=/tmp/bilinux-accept-dm-selftest.log
BILINUX_LOG=debug,mpv=info timeout 90 target/release/bilinux --dm-selftest "$bv" >"$log" 2>&1
st=$?
grep -E '^dm |^RESULT dm-selftest' "$log" || true
if [[ $st -eq 0 ]] && grep -q '^RESULT dm-selftest PASS' "$log" && grep -q '^dm sub-add ok' "$log" && grep -qE 'dm fetch ok segment=' "$log"; then
  echo "PASS dm-selftest"
else
  echo "FAIL dm-selftest (exit $st, log: $log)"
  fail=1
fi
if grep -E 'dm_segment|danmaku segment' "$log" | head -5 | grep -q .; then
  echo "PASS dm-segment-log"
else
  echo "FAIL dm-segment-log (no segment fetch log in $log)"
  fail=1
fi

python3 -I - "$log" <<'PY' || fail=1
import re, sys
log = open(sys.argv[1], errors="replace").read()
found = set()
for k in ("upsig", "mid", "deadline", "trid", "oi", "uipk", "nbs", "gen", "os", "og", "platform", "e"):
    if re.search(r'[?&]' + k + r'=[^&\s\'"<…]+', log): found.add(k)
cred = re.compile(r'(SESSDATA|bili_jct|DedeUserID__ckMd5|refresh_token|bili_ticket|buvid3|buvid4)\s*[=:]\s*"?([^\s";&,)<]+)', re.I)
found |= {m.group(1) for m in cred.finditer(log) if m.group(2).lower() not in ("<redacted>", "redacted", "***", "none", "null")}
if found:
    print("FAIL dm-no-url-or-credential-leak: values found for", sorted(found)); sys.exit(1)
print("PASS dm-no-url-or-credential-leak")
PY

[[ $fail -eq 0 ]] && echo "RESULT m3-headless PASS" || echo "RESULT m3-headless FAIL"
exit $fail
