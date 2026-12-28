#!/usr/bin/env bash
# Fetch debug info for the libraries bilinux's main thread runs through, into
# perf's build-id cache (~/.debug). No window, safe for agents to run.
# CachyOS rebuilds most packages (version suffix ".1"), and their build ids
# exist only on CachyOS's debuginfod, so query it before Arch's.
# Usage: scripts/measure/perf-symbols.sh [extra libs...]
set -uo pipefail
cd "$(dirname "$0")/../.."
urls="https://debuginfod.cachyos.org https://debuginfod.archlinux.org"
cache="${XDG_CACHE_HOME:-$HOME/.cache}/debuginfod_client"
bin=target/release/bilinux
[[ -x "$bin" ]] || cargo build --release -p bilinux >/dev/null || { echo "build failed"; exit 1; }

linked_re='libgtk-4|libgdk|libglib-2|libgobject-2|libgio-2|libadwaita|libgraphene|libepoxy|libcairo\.|libpango-|libpangocairo|libpangoft2|libharfbuzz\.|libfreetype|libpixman|libwayland-(client|egl|cursor)|libEGL\.|libGLdispatch|libGLX\.|libGL\.|libvulkan\.|libmpv|libc\.so|libm\.so|libstdc\+\+|libxkbcommon\.|libfontconfig|libfribidi|libpng16|libdrm\.|libgbm'
mapfile -t libs < <(ldd "$bin" | awk '$3 ~ /^\// {print $3}' | grep -E "$linked_re")
# dlopen'ed at run time (EGL / Vulkan vendor libraries); NVIDIA's own
# blobs are closed and have no debug info, only exported symbols.
for l in /usr/lib/libEGL_mesa.so.0 /usr/lib/libgallium-*.so /usr/lib/libGLX_mesa.so.0 \
  /usr/lib/libnvidia-egl-wayland2.so.1 /usr/lib/libnvidia-egl-wayland.so.1 /usr/lib/libnvidia-egl-gbm.so.1 \
  /usr/lib/libvulkan_lvp.so /usr/lib/libvulkan_radeon.so \
  /usr/lib/libEGL_nvidia.so.0 /usr/lib/libGLX_nvidia.so.0 /usr/lib/libnvidia-eglcore.so.* \
  /usr/lib/libnvidia-glcore.so.* /usr/lib/libnvidia-gpucomp.so.* "$@"; do
  [[ -e "$l" ]] && libs+=("$l")
done

printf 'lib\tpackage\tbuild-id\tstatus\n'
for l in "${libs[@]}"; do
  f=$(readlink -f "$l")
  id=$(readelf -n "$f" 2>/dev/null | awk '/Build ID/ {print $3; exit}')
  pkg=$(LC_ALL=C pacman -Qo "$f" 2>/dev/null | awk '{print $(NF-1) "-" $NF}')
  [[ -n "$id" ]] || { printf '%s\t%s\t-\tno-build-id\n' "$f" "$pkg"; continue; }
  dbg="$HOME/.debug/.build-id/${id:0:2}/${id:2}/debug"
  if [[ ! -s "$dbg" ]]; then
    # A 0-byte debuginfo is a cached miss (e.g. from Arch's server only);
    # debuginfod would not retry it for cache_miss_s seconds.
    [[ -f "$cache/$id/debuginfo" && ! -s "$cache/$id/debuginfo" ]] && rm -rf "${cache:?}/$id"
    timeout 300 perf buildid-cache --debuginfod="$urls" -u "$f" >/dev/null 2>&1 \
      || timeout 300 perf buildid-cache --debuginfod="$urls" -a "$f" >/dev/null 2>&1
  fi
  if [[ -s "$dbg" ]]; then st=debuginfo
  elif nm -D --defined-only "$f" >/dev/null 2>&1; then st=dynsym-only
  else st=none; fi
  printf '%s\t%s\t%s\t%s\n' "$f" "$pkg" "$id" "$st"
done
