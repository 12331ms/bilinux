#!/usr/bin/env bash
# Install a built .rpm into a fresh Fedora container and check it.
# Shared by local runs and .github/workflows/release.yml. No windows are opened.
#
#   scripts/package/verify-rpm.sh [--target fedora42] [dist/bilinux-*.rpm]
#
# Last line is `RESULT rpm-verify PASS` or the script exits non-zero.
set -euo pipefail

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
target=""
rpm_file=""

while [[ $# -gt 0 ]]; do
    case "$1" in
        --target)
            [[ $# -ge 2 ]] || { echo "usage: $0 [--target fedora42] [path/to.rpm]" >&2; exit 2; }
            target="$2"
            shift 2
            ;;
        -*)
            echo "usage: $0 [--target fedora42] [path/to.rpm]" >&2
            exit 2
            ;;
        *)
            rpm_file=$(realpath "$1")
            shift
            ;;
    esac
done

if [[ -z "$target" ]]; then
    target="fedora42"
fi

case "$target" in
    fedora42) base="fedora:42" ;;
    *)
        echo "unknown rpm target: $target (expected fedora42)" >&2
        exit 2
        ;;
esac

if [[ -z "$rpm_file" ]]; then
    rpm_file=$(ls -t "$repo"/dist/bilinux-*.x86_64.rpm 2>/dev/null | head -n 1 || true)
fi
if [[ -z "$rpm_file" || ! -f "$rpm_file" ]]; then
    echo "FAIL no .rpm found (run scripts/package/build-rpm.sh first)" >&2
    exit 1
fi

echo "rpm: $rpm_file ($(du -h "$rpm_file" | cut -f1)) target=${target} base=${base}"

docker run --rm -v "$rpm_file:/pkg/$(basename "$rpm_file"):ro" "$base" \
    bash -euo pipefail -c '
        pkg=$(ls /pkg/*.rpm)
        dnf install -y -q "https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-$(rpm -E %fedora).noarch.rpm"
        dnf install -y -q "$pkg" desktop-file-utils >/tmp/dnf.log 2>&1 \
            || { tail -n 40 /tmp/dnf.log; echo "FAIL dnf-install"; exit 1; }
        echo "PASS dnf-install"

        echo "--- rpm -qip"
        rpm -qp --qf "Name: %{NAME}\nVersion: %{VERSION}\nRelease: %{RELEASE}\nArch: %{ARCH}\nLicense: %{LICENSE}\n" "$pkg"

        echo "--- rpm -qlp"
        files=$(rpm -qlp "$pkg" | sort)
        echo "$files"
        expected=$(printf "%s\n" \
            /usr/bin/bilinux \
            /usr/share/applications/io.github._12331ms.Bilinux.desktop \
            /usr/share/icons/hicolor/scalable/apps/io.github._12331ms.Bilinux.svg \
            /usr/share/licenses/bilinux/LICENSE | sort)
        if [[ "$files" != "$expected" ]]; then
            echo "FAIL rpm-qlp: unexpected file list"
            diff <(echo "$expected") <(echo "$files") || true
            exit 1
        fi
        echo "PASS rpm-qlp"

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
        ver=$(rpm -qp --qf "%{VERSION}" "$pkg")
        [[ "$v" == "bilinux ${ver}" ]] || { echo "FAIL --version"; exit 1; }
        echo "PASS --version"

        desktop-file-validate /usr/share/applications/io.github._12331ms.Bilinux.desktop
        echo "PASS desktop-file-validate"
    '
echo "RESULT rpm-verify PASS"
