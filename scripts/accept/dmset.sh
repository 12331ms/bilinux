#!/usr/bin/env bash
# Danmaku settings headless acceptance (A1–A4). No window.
# Usage: scripts/accept/dmset.sh
set -uo pipefail
cd "$(dirname "$0")/../.."
unset CARGO_TARGET_DIR
fail=0
check() { local name="$1"; shift; if "$@" >/tmp/bilinux-accept-$name.log 2>&1; then echo "PASS $name"; else echo "FAIL $name (log: /tmp/bilinux-accept-$name.log)"; fail=1; fi; }

# A1: fmt / clippy / test / M3 headless (includes dm-selftest and leak scan)
if scripts/accept/m3.sh >/tmp/bilinux-accept-m3.log 2>&1; then echo "PASS m3"; else echo "FAIL m3 (log: /tmp/bilinux-accept-m3.log)"; fail=1; fi

# A2: required unit tests exist (names are part of the PRD contract)
check a2-danmaku-tests bash -c '
  a=$(cargo test -p danmaku -- --list 2>/dev/null)
  for pat in border_outline border_heavy border_shadow bold_style display_area_half width_cache_bold default_matches_m3; do
    grep -q -- "$pat" <<<"$a" || { echo "danmaku: missing test matching $pat"; exit 1; }
  done'
check a2-app-tests bash -c '
  a=$(cargo test -p bilinux -- --list 2>/dev/null)
  for pat in settings_default settings_missing_field settings_unknown_field settings_corrupt settings_clamp settings_no_credential target_fps_off; do
    grep -q -- "$pat" <<<"$a" || { echo "bilinux: missing test matching $pat"; exit 1; }
  done'

# A4: temporary env knobs are gone
check a4-no-env bash -c '! grep -rnE "BILINUX_DM_(FPS|OPACITY|SCROLL_MS)" app crates scripts docs'

# R5: still no frame-driven work
check r5-no-tick bash -c '! grep -rnE "add_tick_callback|TimedAnimation|SpringAnimation|connect_tick|frame_clock\(\)\.connect_update" app/src'

# R2: settings file must never carry credentials
check r2-no-cred-in-settings bash -c '
  f=app/src/danmaku_settings.rs
  [[ -f $f ]] || { echo "missing $f"; exit 1; }
  # credential names may only appear inside the test module (after #[cfg(test)])
  awk "/#\\[cfg\\(test\\)\\]/{exit} {print}" "$f" | grep -niE "sessdata|bili_jct|refresh_token|dedeuserid|bili_ticket" && exit 1 || exit 0'

# A3: dm-selftest against an isolated config dir
cargo build --release -p bilinux >/tmp/bilinux-accept-build.log 2>&1 || { echo "FAIL build"; exit 1; }
bv=BV1GJ411x7h7
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

run_selftest() {
  local name="$1"
  BILINUX_CONFIG_DIR="$tmp/$name" BILINUX_LOG=debug,mpv=info \
    timeout 120 target/release/bilinux --dm-selftest "$bv" >"/tmp/bilinux-accept-dmset-$name.log" 2>&1
}

# 1) corrupt file -> defaults + warn, run still passes
mkdir -p "$tmp/corrupt"
printf '{ not json' >"$tmp/corrupt/danmaku.json"
run_selftest corrupt; st=$?
log=/tmp/bilinux-accept-dmset-corrupt.log
if [[ $st -eq 0 ]] && grep -q '^RESULT dm-selftest PASS' "$log" \
  && grep -q '^dm settings source=default' "$log" \
  && grep -qiE 'WARN.*(danmaku )?settings' "$log"; then
  echo "PASS a3-corrupt-fallback"
else
  echo "FAIL a3-corrupt-fallback (exit $st, log: $log)"; fail=1
fi
if grep -q 'not json' "$log"; then echo "FAIL a3-corrupt-no-content-in-log"; fail=1; else echo "PASS a3-corrupt-no-content-in-log"; fi

# 2) valid file -> loaded, relayout with changed settings, area, fps caps
mkdir -p "$tmp/valid"
cat >"$tmp/valid/danmaku.json" <<'JSON'
{"version":1,"enabled":true,"opacity_pct":60,"font_scale_pct":120,"scroll_ms":8000,"border":"heavy","bold":false,"area":"full","fps_cap":"display"}
JSON
run_selftest valid; st=$?
log=/tmp/bilinux-accept-dmset-valid.log
grep -E '^dm |^RESULT dm-selftest' "$log" || true
[[ $st -eq 0 ]] && grep -q '^RESULT dm-selftest PASS' "$log" && echo "PASS a3-selftest" || { echo "FAIL a3-selftest (exit $st, log: $log)"; fail=1; }
grep -q '^dm settings source=file' "$log" && echo "PASS a3-loaded" || { echo "FAIL a3-loaded"; fail=1; }
grep -qE '^dm settings-relayout ok ms=[0-9.]+ placed=[1-9][0-9]*' "$log" && echo "PASS a3-relayout" || { echo "FAIL a3-relayout"; fail=1; }
grep -qE '^dm settings-area ok max_y=[0-9.]+ bottom=0' "$log" && echo "PASS a3-area" || { echo "FAIL a3-area"; fail=1; }
python3 -I - "$log" <<'PY' || fail=1
import re, sys
log = open(sys.argv[1], errors="replace").read()
want = {"off": "none", "hz60": "fps=60", "hz120": "fps=120", "display": "fps=240"}
got = dict(re.findall(r'^dm fpscap cap=(\S+) display_hz=240 vf=(\S+)', log, re.M))
bad = {k: got.get(k) for k, v in want.items() if got.get(k) != v}
if bad:
    print("FAIL a3-fpscap", bad); sys.exit(1)
print("PASS a3-fpscap")
PY
# the selftest must not rewrite the user's settings file
if cmp -s "$tmp/valid/danmaku.json" <(printf '%s\n' '{"version":1,"enabled":true,"opacity_pct":60,"font_scale_pct":120,"scroll_ms":8000,"border":"heavy","bold":false,"area":"full","fps_cap":"display"}'); then
  echo "PASS a3-selftest-readonly"
else
  echo "FAIL a3-selftest-readonly (selftest modified danmaku.json)"; fail=1
fi

[[ $fail -eq 0 ]] && echo "RESULT dmset-headless PASS" || echo "RESULT dmset-headless FAIL"
exit $fail
