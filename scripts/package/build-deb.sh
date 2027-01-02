#!/usr/bin/env bash
# Build dist/bilinux_<ver>-1~<target>_amd64.deb inside a clean distro container.
# Shared by local builds and .github/workflows/release.yml.
#
#   scripts/package/build-deb.sh [--target ubuntu24.04|ubuntu26.04|debian13]
#   scripts/package/build-deb.sh --clean
#
# The repo is mounted read-only; registry cache and CARGO_TARGET_DIR live in
# named volumes, so nothing root-owned is left in the working tree. Only the
# .deb is copied to dist/ and chowned to the calling user.
set -euo pipefail

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
target="${DEB_TARGET:-ubuntu24.04}"
vol_cargo=bilinux-deb-cargo

base_image_for() {
    case "$1" in
        ubuntu24.04) echo "ubuntu:24.04" ;;
        ubuntu26.04) echo "ubuntu:26.04" ;;
        debian13)    echo "debian:trixie" ;;
        *)
            echo "unknown deb target: $1 (expected ubuntu24.04, ubuntu26.04, or debian13)" >&2
            exit 2
            ;;
    esac
}

case "${1:-}" in
    "") ;;
    --target)
        [[ $# -eq 2 ]] || { echo "usage: $0 [--target ubuntu24.04|ubuntu26.04|debian13] | [--clean]" >&2; exit 2; }
        target="$2"
        ;;
    --clean)
        for t in ubuntu24.04 ubuntu26.04 debian13; do
            docker rmi -f "bilinux-deb-builder-${t}" >/dev/null 2>&1 || true
            docker volume rm -f "bilinux-deb-target-${t}" >/dev/null 2>&1 || true
        done
        docker rmi -f bilinux-deb-builder >/dev/null 2>&1 || true
        docker volume rm -f bilinux-deb-target "$vol_cargo" >/dev/null 2>&1 || true
        echo "cleaned: deb builder images and cache volumes"
        exit 0
        ;;
    *)
        echo "usage: $0 [--target ubuntu24.04|ubuntu26.04|debian13] | [--clean]" >&2
        exit 2
        ;;
esac

base="$(base_image_for "$target")"
image="bilinux-deb-builder-${target}"
vol_target="bilinux-deb-target-${target}"
revision="1~${target}"

echo "building deb target=${target} base=${base} revision=${revision}"
docker build --build-arg "BASE_IMAGE=${base}" -t "$image" "$repo/packaging/deb"
mkdir -p "$repo/dist"

docker run --rm \
    -v "$repo:/src:ro" \
    -v "$vol_cargo:/cargo-home" \
    -v "$vol_target:/target" \
    -v "$repo/dist:/out" \
    -e HOST_UID="$(id -u)" \
    -e HOST_GID="$(id -g)" \
    -e DEB_REVISION="$revision" \
    -e BILINUX_UPDATE_CHANNEL="${BILINUX_UPDATE_CHANNEL:-deb}" \
    "$image" \
    bash -euo pipefail -c '
        rm -rf /target/debian
        cargo deb -p bilinux --locked --deb-revision "$DEB_REVISION"
        for deb in /target/debian/*.deb; do
            install -m 644 -o "$HOST_UID" -g "$HOST_GID" "$deb" /out/
            echo "built dist/$(basename "$deb")"
        done
    '
