#!/usr/bin/env bash
# Install a built .deb into a fresh matching distro container and check it.
# Shared by local runs and .github/workflows/release.yml. No windows are opened.
#
#   scripts/package/verify-deb.sh [--target ubuntu24.04|ubuntu26.04|debian13] [dist/bilinux_*.deb]
#
# Last line is `RESULT deb-verify PASS` or the script exits non-zero.
set -euo pipefail

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
target=""
deb=""

while [[ $# -gt 0 ]]; do
    case "$1" in
        --target)
            [[ $# -ge 2 ]] || { echo "usage: $0 [--target ubuntu24.04|ubuntu26.04|debian13] [path/to.deb]" >&2; exit 2; }
            target="$2"
            shift 2
            ;;
        -*)
            echo "usage: $0 [--target ubuntu24.04|ubuntu26.04|debian13] [path/to.deb]" >&2
            exit 2
            ;;
        *)
            deb=$(realpath "$1")
            shift
            ;;
    esac
done

if [[ -z "$deb" ]]; then
    if [[ -n "$target" ]]; then
        deb=$(ls -t "$repo"/dist/bilinux_*"~${target}"_amd64.deb 2>/dev/null | head -n 1 || true)
    else
        deb=$(ls -t "$repo"/dist/bilinux_*_amd64.deb 2>/dev/null | head -n 1 || true)
    fi
fi
if [[ -z "$deb" || ! -f "$deb" ]]; then
    echo "FAIL no .deb found (run scripts/package/build-deb.sh first)" >&2
    exit 1
fi

if [[ -z "$target" ]]; then
    case "$(basename "$deb")" in
        *~ubuntu24.04_*) target="ubuntu24.04" ;;
        *~ubuntu26.04_*) target="ubuntu26.04" ;;
        *~debian13_*)    target="debian13" ;;
        *)               target="ubuntu26.04" ;;
    esac
fi

case "$target" in
    ubuntu24.04) base="ubuntu:24.04" ;;
    ubuntu26.04) base="ubuntu:26.04" ;;
    debian13)    base="debian:trixie" ;;
    *)
        echo "unknown deb target: $target (expected ubuntu24.04, ubuntu26.04, or debian13)" >&2
        exit 2
        ;;
esac

echo "deb: $deb ($(du -h "$deb" | cut -f1)) target=${target} base=${base}"

docker run --rm -v "$deb:/pkg/$(basename "$deb"):ro" "$base" \
    bash -euo pipefail -c '
        deb=$(ls /pkg/*.deb)
        export DEBIAN_FRONTEND=noninteractive
        apt-get update -qq
        # Recommends stay on so their package names are checked too.
        apt-get install -y -qq "$deb" desktop-file-utils >/tmp/apt.log 2>&1 \
            || { tail -n 40 /tmp/apt.log; echo "FAIL apt-install"; exit 1; }
        echo "PASS apt-install"

        echo "--- dpkg -I (control)"
        dpkg-deb -f "$deb" Package Version Architecture Depends Recommends Installed-Size

        echo "--- dpkg -c"
        dpkg -c "$deb"
        files=$(dpkg -c "$deb" | awk "/^-/ {print \$6}" | sort)
        expected=$(printf "%s\n" \
            ./usr/bin/bilinux \
            ./usr/share/applications/io.github._12331ms.Bilinux.desktop \
            ./usr/share/doc/bilinux/copyright \
            ./usr/share/icons/hicolor/scalable/apps/io.github._12331ms.Bilinux.svg | sort)
        if [[ "$files" != "$expected" ]]; then
            echo "FAIL dpkg-c: unexpected file list"
            diff <(echo "$expected") <(echo "$files") || true
            exit 1
        fi
        echo "PASS dpkg-c"

        echo "--- ldd"
        if ldd /usr/bin/bilinux | grep "not found"; then
            echo "FAIL ldd"; exit 1
        fi
        echo "PASS ldd ($(ldd /usr/bin/bilinux | wc -l) libraries)"

        # Loaded with dlopen at runtime, invisible to ldd.
        ldconfig -p | grep -q "libEGL.so.1 " || { echo "FAIL dlopen libEGL.so.1"; exit 1; }
        echo "PASS dlopen-libs (libEGL.so.1)"

        dpkg -s gnome-keyring >/dev/null 2>&1 || { echo "FAIL recommends: gnome-keyring not installed"; exit 1; }
        if ! dpkg -s mesa-va-drivers >/dev/null 2>&1 && ! dpkg -s mesa-libgallium >/dev/null 2>&1; then
            echo "FAIL recommends: neither mesa-va-drivers nor mesa-libgallium installed"
            exit 1
        fi
        echo "PASS recommends (gnome-keyring + VA-API/gallium)"

        v=$(bilinux --version)
        echo "$v"
        ver=$(dpkg-deb -f "$deb" Version)
        [[ "$v" == "bilinux ${ver%-*}" ]] || { echo "FAIL --version"; exit 1; }
        echo "PASS --version"

        desktop-file-validate /usr/share/applications/io.github._12331ms.Bilinux.desktop
        echo "PASS desktop-file-validate"
    '
echo "RESULT deb-verify PASS"
