#!/usr/bin/env bash
# M2 headless acceptance (C1–C5). No window. Needs network. Never prints URLs or credentials.
# The implementer must not edit this file (see task 10-21-m2-vod-playback).
set -uo pipefail
cd "$(dirname "$0")/../.."
# The checks below run ./target/release/bilinux; a custom target dir would run a stale build.
unset CARGO_TARGET_DIR
fail=0
check() { local name="$1"; shift; if "$@" >/tmp/bilinux-accept-$name.log 2>&1; then echo "PASS $name"; else echo "FAIL $name (log: /tmp/bilinux-accept-$name.log)"; fail=1; fi; }

# C1
check fmt    cargo fmt --all --check
check clippy cargo clippy --workspace --all-targets -- -D warnings
check test   cargo test --workspace
check build  cargo build --release -p bilinux

# C2: required tests exist (loose name match)
check c2-tests bash -c '
  p=$(cargo test -p player -- --list 2>/dev/null); b=$(cargo test -p bili-api -- --list 2>/dev/null)
  for pat in redact edl; do grep -qi -- "$pat" <<<"$p" || { echo "player: missing test matching $pat"; exit 1; }; done
  for pat in parse b23 select codec candidate frame_rate; do grep -qi -- "$pat" <<<"$b" || { echo "bili-api: missing test matching $pat"; exit 1; }; done'

# C3 + C4
bv=BV1GJ411x7h7
log=/tmp/bilinux-accept-vod-selftest.log
BILINUX_LOG=trace,mpv=debug timeout 90 target/release/bilinux --vod-selftest "$bv" >"$log" 2>&1
st=$?
grep -E '^vod |^RESULT vod-selftest' "$log"
if [[ $st -eq 0 ]] && grep -q '^RESULT vod-selftest PASS' "$log" && grep -q '^vod play ok' "$log" && ! grep -q '^vod play ok hwdec=no' "$log"; then
  echo "PASS C3-vod-selftest"; else echo "FAIL C3-vod-selftest (exit $st)"; fail=1; fi

python3 -I - "$log" <<'PY' || fail=1
import re, sys
log = open(sys.argv[1], errors="replace").read()
found = set()
# signed CDN query parameters with a value
for k in ("upsig", "mid", "deadline", "trid", "oi", "uipk", "nbs", "gen", "os", "og", "platform", "e"):
    if re.search(r'[?&]' + k + r'=[^&\s\'"<…]+', log): found.add(k)
cred = re.compile(r'(SESSDATA|bili_jct|DedeUserID__ckMd5|refresh_token|bili_ticket|buvid3|buvid4)\s*[=:]\s*"?([^\s";&,)<]+)', re.I)
found |= {m.group(1) for m in cred.finditer(log) if m.group(2).lower() not in ("<redacted>", "redacted", "***", "none", "null")}
if re.search(r'eyJ[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{20,}', log): found.add("JWT")
if re.search(r'\.m4s\?[^…\s]', log): found.add("m4s-query")
if found:
    print("FAIL C4-no-url-or-credential-leak: values found for", sorted(found)); sys.exit(1)
print("PASS C4-no-url-or-credential-leak")
PY

# C5
if scripts/accept/m0.sh >/tmp/bilinux-accept-m0.log 2>&1; then echo "PASS C5-m0"; else echo "FAIL C5-m0"; fail=1; fi
if scripts/accept/m1.sh >/tmp/bilinux-accept-m1.log 2>&1; then echo "PASS C5-m1"; else echo "FAIL C5-m1"; fail=1; fi

[[ $fail -eq 0 ]] && echo "RESULT m2-headless PASS" || echo "RESULT m2-headless FAIL"
exit $fail
