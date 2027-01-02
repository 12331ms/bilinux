#!/usr/bin/env bash
# Build dist/bilinux-<ver>-1.<dist>.x86_64.rpm inside a clean Fedora container.
# Shared by local builds and .github/workflows/release.yml.
#
#   scripts/package/build-rpm.sh [--target fedora42]
#   scripts/package/build-rpm.sh --clean
#
# The repo is mounted read-only; registry cache and CARGO_TARGET_DIR live in
# named volumes, so nothing root-owned is left in the working tree. Only the
# .rpm is copied to dist/ and chowned to the calling user.
set -euo pipefail

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
target="${RPM_TARGET:-fedora42}"
vol_cargo=bilinux-deb-cargo

base_image_for() {
    case "$1" in
        fedora42) echo "fedora:42" ;;
        *)
            echo "unknown rpm target: $1 (expected fedora42)" >&2
            exit 2
            ;;
    esac
}

dist_tag_for() {
    case "$1" in
        fedora42) echo "fc42" ;;
        *)
            echo "unknown rpm target: $1 (expected fedora42)" >&2
            exit 2
            ;;
    esac
}

case "${1:-}" in
    "") ;;
    --target)
        [[ $# -eq 2 ]] || { echo "usage: $0 [--target fedora42] | [--clean]" >&2; exit 2; }
        target="$2"
        ;;
    --clean)
        for t in fedora42; do
            docker rmi -f "bilinux-rpm-builder-${t}" >/dev/null 2>&1 || true
            docker volume rm -f "bilinux-rpm-target-${t}" >/dev/null 2>&1 || true
        done
        echo "cleaned: rpm builder images and target volumes"
        exit 0
        ;;
    *)
        echo "usage: $0 [--target fedora42] | [--clean]" >&2
        exit 2
        ;;
esac

base="$(base_image_for "$target")"
dist_tag="$(dist_tag_for "$target")"
image="bilinux-rpm-builder-${target}"
vol_target="bilinux-rpm-target-${target}"

echo "building rpm target=${target} base=${base} release=1.${dist_tag}"
docker build --build-arg "BASE_IMAGE=${base}" -t "$image" "$repo/packaging/rpm"
mkdir -p "$repo/dist"

docker run --rm \
    -v "$repo:/src:ro" \
    -v "$vol_cargo:/cargo-home" \
    -v "$vol_target:/target" \
    -v "$repo/dist:/out" \
    -e HOST_UID="$(id -u)" \
    -e HOST_GID="$(id -g)" \
    -e RPM_DIST="$dist_tag" \
    -e BILINUX_UPDATE_CHANNEL="${BILINUX_UPDATE_CHANNEL:-rpm}" \
    "$image" \
    bash -euo pipefail -c '
        rm -rf /target/generate-rpm
        cargo build --release -p bilinux --locked
        strip -s /target/release/bilinux
        ver=$(awk -F"\"" "/^version = \"/ {print \$2; exit}" app/Cargo.toml)
        out_rpm="/target/generate-rpm/bilinux-${ver}-1.${RPM_DIST}.x86_64.rpm"
        mkdir -p /target/generate-rpm
        cargo generate-rpm -p app \
            --target-dir /target \
            --auto-req find-requires \
            -s "release = \"1.${RPM_DIST}\"" \
            -o "$out_rpm"
        install -m 644 -o "$HOST_UID" -g "$HOST_GID" "$out_rpm" /out/
        echo "built dist/$(basename "$out_rpm")"
    '
