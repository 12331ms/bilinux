#!/usr/bin/env bash
# M1 headless acceptance (B1–B5). Safe to run without opening any window.
# Needs network. Never prints credential values.
# The implementer must not edit this file (see task 10-21-m1-api-login).
set -uo pipefail
cd "$(dirname "$0")/../.."
fail=0
check() { local name="$1"; shift; if "$@" >/tmp/bilinux-accept-$name.log 2>&1; then echo "PASS $name"; else echo "FAIL $name (log: /tmp/bilinux-accept-$name.log)"; fail=1; fi; }

# B1
check fmt    cargo fmt --all --check
check clippy cargo clippy --workspace --all-targets -- -D warnings
check test   cargo test --workspace
check build  cargo build --release -p bilinux

# B2: required unit tests exist and pass (names are matched loosely)
check b2-tests bash -c '
  out=$(cargo test -p bili-api -- --list 2>/dev/null)
  for pat in wbi ticket refresh session retry 412 not_logged; do
    grep -qi -- "$pat" <<<"$out" || { echo "missing test matching: $pat"; exit 1; }
  done'

# B3 + B4: selftest at trace level, then scan the log for credential-looking values
log=/tmp/bilinux-accept-selftest.log
BILINUX_LOG=trace timeout 60 target/release/bilinux --api-selftest >"$log" 2>&1
st=$?
grep '^selftest \|^RESULT selftest' "$log"
if [[ $st -eq 0 ]] && grep -q '^RESULT selftest PASS' "$log"; then echo "PASS B3-selftest"; else echo "FAIL B3-selftest (exit $st)"; fail=1; fi

python3 -I - "$log" <<'PY' || fail=1
import re, subprocess, sys
log = open(sys.argv[1], errors="replace").read()
# name=value pairs where value is non-empty and not an obvious redaction
pat = re.compile(r'(SESSDATA|bili_jct|DedeUserID__ckMd5|refresh_token|bili_ticket|buvid3|buvid4|qrcode_key)\s*[=:]\s*"?([^\s";&,)<]+)', re.I)
bad = [m.group(1) for m in pat.finditer(log) if m.group(2).lower() not in ("<redacted>", "redacted", "***", "none", "null", "yes", "no", "true", "false")]
bad += ["JWT"] * len(re.findall(r'eyJ[A-Za-z0-9_-]{20,}\.[A-Za-z0-9_-]{20,}', log))  # bili_ticket
if bad:
    # Only field names are printed, never the values.
    print("FAIL B4-log-leak:", len(bad), "suspicious values for:", sorted(set(bad)))
    sys.exit(1)
# tracked files: no JWTs or long hex SESSDATA-like cookie values outside research docs
files = subprocess.run(["git", "ls-files", "-co", "--exclude-standard"], capture_output=True, text=True).stdout.split()
hits = []
for f in files:
    if "/research/" in f or f.endswith((".png", ".lock")): continue
    try: t = open(f, errors="ignore").read()
    except OSError: continue
    if re.search(r'SESSDATA=[0-9a-f]{8}%2C', t) or re.search(r'eyJhbGciOi[A-Za-z0-9_-]{30,}', t):
        hits.append(f)
if hits:
    print("FAIL B4-repo-leak:", hits); sys.exit(1)
print("PASS B4-no-credential-leak")
PY

# B5: playback path untouched
if scripts/accept/m0.sh >/tmp/bilinux-accept-m0.log 2>&1; then echo "PASS B5-m0"; else echo "FAIL B5-m0 (log: /tmp/bilinux-accept-m0.log)"; fail=1; fi

[[ $fail -eq 0 ]] && echo "RESULT m1-headless PASS" || echo "RESULT m1-headless FAIL"
exit $fail
