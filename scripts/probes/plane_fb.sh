#!/usr/bin/env bash
# Per-second KMS plane FB_IDs on the active CRTC (task 11-02-dm-mainthread-cost).
#
# Shows whether niri scans a client buffer out directly: while compositing,
# the primary plane cycles through niri's few swapchain FB ids; with direct
# scanout it shows the client's buffers' FB ids instead (new ids whenever
# the client creates new wl_buffers, a fixed small set for a fixed ring).
#
# Needs no root: `modetest -p` only reads plane state (the user must be able
# to open /dev/dri/card*, which a logind seat session or the `video` group
# grants). Does not open a window, change modes or touch the compositor.
#
# Usage: scripts/probes/plane_fb.sh [--seconds 20] [--device nvidia-drm]
# Output: one line per second
#   t=1 crtc=206 primary:60=843 overlay:207=0 cursor:200=0
# then a summary per plane: distinct non-zero FB ids and how often each was
# seen (`summary primary:60 distinct=3 ids=843x7,844x7,845x6`).
set -uo pipefail

secs=20; device=nvidia-drm
while [[ $# -gt 0 ]]; do
  case "$1" in
    --seconds) secs="$2"; shift 2;;
    --device) device="$2"; shift 2;;
    *) echo "unknown arg $1"; exit 2;;
  esac
done

if ! command -v modetest >/dev/null 2>&1; then
  echo "plane_fb: modetest not installed (Arch/CachyOS: pacman -S libdrm — it ships /usr/bin/modetest)" >&2
  exit 1
fi
if ! modetest -M "$device" -p >/dev/null 2>&1; then
  echo "plane_fb: 'modetest -M $device -p' failed (no access to /dev/dri/card*, or wrong driver name)" >&2
  exit 1
fi

python3 -I - "$device" "$secs" <<'EOF'
import collections, re, subprocess, sys, time

device, secs = sys.argv[1], int(sys.argv[2])
TYPES = {"0": "overlay", "1": "primary", "2": "cursor"}

def sample():
    out = subprocess.run(["modetest", "-M", device, "-p"], capture_output=True,
                         text=True).stdout.splitlines()
    crtcs, planes, section, cur = [], [], None, None
    for line in out:
        if line.startswith("CRTCs:"):
            section = "crtc"; continue
        if line.startswith("Planes:"):
            section = "plane"; continue
        if line.startswith(("id\t", "id ")):
            continue
        # Top-level rows start with a digit at column 0.
        if section == "crtc":
            m = re.match(r"^(\d+)\s+(\d+)\s", line)
            if m:
                crtcs.append((int(m[1]), int(m[2])))
        elif section == "plane":
            m = re.match(r"^(\d+)\s+(\d+)\s+(\d+)\s.*\s(0x[0-9a-fA-F]+)\s*$", line)
            if m:
                cur = {"id": int(m[1]), "crtc": int(m[2]), "fb": int(m[3]),
                       "possible": int(m[4], 16), "type": "?"}
                planes.append(cur)
                continue
            if cur is not None and re.match(r"^\s+\d+ type:", line):
                cur["want_type"] = True
                continue
            if cur is not None and cur.pop("want_type", False):
                v = re.search(r"value:\s*(\d+)", line)
                if v is None:
                    cur["want_type"] = True  # flags / enums lines come first
                else:
                    cur["type"] = TYPES.get(v[1], v[1])
    # Active CRTC: the first one with a framebuffer; its index is the bit in
    # each plane's "possible crtcs" mask.
    active = [(i, cid) for i, (cid, fb) in enumerate(crtcs) if fb]
    if not active:
        return None, []
    idx, cid = active[0]
    mine = [p for p in planes if p["possible"] & (1 << idx)]
    return cid, mine

seen = collections.defaultdict(collections.Counter)
order = []
t0 = time.monotonic()
for t in range(1, secs + 1):
    time.sleep(max(0.0, t0 + t - time.monotonic()))
    cid, planes = sample()
    if cid is None:
        print(f"t={t} no active crtc", flush=True)
        continue
    cols = []
    for p in planes:
        key = f"{p['type']}:{p['id']}"
        if key not in order:
            order.append(key)
        # A plane on another CRTC is not ours this second.
        fb = p["fb"] if p["crtc"] in (0, cid) else 0
        if fb:
            seen[key][fb] += 1
        cols.append(f"{key}={fb}")
    print(f"t={t} crtc={cid} " + " ".join(cols), flush=True)

for key in order:
    ids = seen[key]
    detail = ",".join(f"{fb}x{n}" for fb, n in sorted(ids.items()))
    print(f"summary {key} distinct={len(ids)} ids={detail or '-'}")
EOF
