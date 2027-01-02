#!/usr/bin/env bash
# Install a built .pkg.tar.zst into a fresh Arch Linux container and check it.
# Shared by local runs and .github/workflows/release.yml. No windows are opened.
#
#   scripts/package/verify-arch.sh [dist/bilinux-*-x86_64.pkg.tar.zst]
#
# Last line is `RESULT arch-verify PASS` or the script exits non-zero.
set -euo pipefail

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
pkg_file=""

while [[ $# -gt 0 ]]; do
    case "$1" in
        -*)
            echo "usage: $0 [path/to.pkg.tar.zst]" >&2
            exit 2
            ;;
        *)
            pkg_file=$(realpath "$1")
            shift
            ;;
    esac
done

if [[ -z "$pkg_file" ]]; then
    pkg_file=$(ls -t "$repo"/dist/bilinux-*-x86_64.pkg.tar.zst 2>/dev/null | head -n 1 || true)
fi
if [[ -z "$pkg_file" || ! -f "$pkg_file" ]]; then
    echo "FAIL no .pkg.tar.zst found (run scripts/package/build-arch.sh first)" >&2
    exit 1
fi

echo "pkg: $pkg_file ($(du -h "$pkg_file" | cut -f1)) base=archlinux:latest"

docker run --rm -v "$pkg_file:/pkg/$(basename "$pkg_file"):ro" archlinux:latest \
    bash -euo pipefail -c '
        pkg=$(ls /pkg/*.pkg.tar.zst)
        pacman -Syu --noconfirm >/tmp/pacman-sync.log 2>&1 \
            || { tail -n 40 /tmp/pacman-sync.log; echo "FAIL pacman-syu"; exit 1; }
        pacman -U --noconfirm "$pkg" >/tmp/pacman-install.log 2>&1 \
            || { tail -n 40 /tmp/pacman-install.log; echo "FAIL pacman-u"; exit 1; }
        pacman -S --noconfirm --needed desktop-file-utils >/tmp/pacman-tools.log 2>&1 \
            || { tail -n 40 /tmp/pacman-tools.log; echo "FAIL desktop-file-utils"; exit 1; }
        echo "PASS pacman-install"

        echo "--- pacman -Qi"
        pacman -Qi bilinux

        echo "--- pacman -Ql"
        files=$(pacman -Ql bilinux | awk "\$2 !~ /\/$/ {print \$2}" | sort)
        echo "$files"
        expected=$(printf "%s\n" \
            /usr/bin/bilinux \
            /usr/share/applications/io.github._12331ms.Bilinux.desktop \
            /usr/share/icons/hicolor/scalable/apps/io.github._12331ms.Bilinux.svg \
            /usr/share/licenses/bilinux/LICENSE | sort)
        if [[ "$files" != "$expected" ]]; then
            echo "FAIL pacman-ql: unexpected file list"
            diff <(echo "$expected") <(echo "$files") || true
            exit 1
        fi
        echo "PASS pacman-ql"

        echo "--- ldd"
        if ldd /usr/bin/bilinux | grep "not found"; then
            echo "FAIL ldd"; exit 1
        fi
        echo "PASS ldd ($(ldd /usr/bin/bilinux | wc -l) libraries)"

        # Loaded with dlopen at runtime, invisible to ldd.
        ldconfig -p | grep -q "libEGL.so.1 " || { echo "FAIL dlopen libEGL.so.1"; exit 1; }
        echo "PASS dlopen-libs (libEGL.so.1)"

        v=$(bilinux --version)
        echo "$v"
        pkgver=$(pacman -Q bilinux | awk "{print \$2}")
        ver="${pkgver%-*}"
        [[ "$v" == "bilinux ${ver}" ]] || { echo "FAIL --version"; exit 1; }
        echo "PASS --version"

        desktop-file-validate /usr/share/applications/io.github._12331ms.Bilinux.desktop
        echo "PASS desktop-file-validate"
    '
echo "RESULT arch-verify PASS"
