#!/usr/bin/env bash
# Generate deterministic 1080p test samples for cost measurement.
# Usage: scripts/measure/sample.sh [h264|hevc] [fps]
#   codec default h264; fps default 60. Existing `sample.sh h264` callers
#   still write ~/.cache/bilinux/sample-1080p60-h264.mp4.
set -euo pipefail
codec="${1:-h264}"
fps="${2:-60}"
if ! [[ "$fps" =~ ^[1-9][0-9]*$ ]]; then
  echo "fps must be a positive integer, got: $fps" >&2
  exit 2
fi
out_dir="${XDG_CACHE_HOME:-$HOME/.cache}/bilinux"
out="$out_dir/sample-1080p${fps}-$codec.mp4"
mkdir -p "$out_dir"
if [[ -s "$out" ]]; then echo "$out"; exit 0; fi
case "$codec" in
  h264) enc=(-c:v h264_nvenc -preset p5 -b:v 8M) ;;
  hevc) enc=(-c:v hevc_nvenc -preset p5 -b:v 6M) ;;
  *) echo "unknown codec: $codec" >&2; exit 2 ;;
esac
gop=$((fps * 2))
ffmpeg -hide_banner -loglevel error -y \
  -f lavfi -i "testsrc2=size=1920x1080:rate=${fps}:duration=60" \
  -f lavfi -i "sine=frequency=440:sample_rate=48000:duration=60" \
  "${enc[@]}" -pix_fmt yuv420p -g "$gop" -c:a aac -b:a 128k -shortest "$out.tmp.mp4"
mv "$out.tmp.mp4" "$out"
echo "$out"
