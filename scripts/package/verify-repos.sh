#!/usr/bin/env bash
# End-to-end verification of signed static APT and DNF/RPM repositories
# inside fresh distro containers over a temporary local HTTP server.
#
#   scripts/package/verify-repos.sh [--dir dist/pages] [--base-url https://12331ms.github.io/bilinux]
#
# Last line is `RESULT repos-verify PASS` or the script exits non-zero.
set -euo pipefail

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
pages_dir="$repo/dist/pages"
base_url="https://12331ms.github.io/bilinux"

while [[ $# -gt 0 ]]; do
    case "$1" in
        --dir)
            [[ $# -ge 2 ]] || { echo "usage: $0 [--dir pages_dir] [--base-url url]" >&2; exit 2; }
            pages_dir="$2"
            shift 2
            ;;
        --base-url)
            [[ $# -ge 2 ]] || { echo "usage: $0 [--dir pages_dir] [--base-url url]" >&2; exit 2; }
            base_url="$2"
            shift 2
            ;;
        *)
            echo "usage: $0 [--dir pages_dir] [--base-url url]" >&2
            exit 2
            ;;
    esac
done

base_url="${base_url%/}"
pages_dir=$(realpath "$pages_dir")

if [[ ! -f "$pages_dir/gpg.asc" ]]; then
    echo "FAIL missing $pages_dir/gpg.asc" >&2
    exit 1
fi
if ! grep -q "BEGIN PGP PUBLIC KEY BLOCK" "$pages_dir/gpg.asc"; then
    echo "FAIL gpg.asc does not contain a PGP public key block" >&2
    exit 1
fi
if grep -q "PRIVATE KEY" "$pages_dir/gpg.asc"; then
    echo "FAIL gpg.asc contains private key material" >&2
    exit 1
fi
echo "PASS gpg.asc (public key only)"

port=$(python3 - <<'PY'
import socket
s = socket.socket()
s.bind(("127.0.0.1", 0))
print(s.getsockname()[1])
s.close()
PY
)

python3 -m http.server "$port" --bind 127.0.0.1 --directory "$pages_dir" >/tmp/bilinux-repo-http.log 2>&1 &
server_pid=$!
cleanup() {
    kill "$server_pid" >/dev/null 2>&1 || true
    wait "$server_pid" >/dev/null 2>&1 || true
}
trap cleanup EXIT

for _ in $(seq 1 30); do
    if python3 -c "import urllib.request; urllib.request.urlopen('http://127.0.0.1:${port}/gpg.asc', timeout=1).read()" >/dev/null 2>&1; then
        break
    fi
    sleep 0.1
done

local_url="http://127.0.0.1:${port}"
checked_any=0

base_for_suite() {
    case "$1" in
        ubuntu24.04) echo "ubuntu:24.04" ;;
        ubuntu26.04) echo "ubuntu:26.04" ;;
        debian13)    echo "debian:trixie" ;;
        *)           return 1 ;;
    esac
}

if [[ -d "$pages_dir/apt/dists" ]]; then
    for suite_dir in "$pages_dir"/apt/dists/*; do
        [[ -d "$suite_dir" ]] || continue
        suite=$(basename "$suite_dir")
        base=$(base_for_suite "$suite")
        checked_any=1
        echo "--- verifying APT suite=${suite} base=${base}"
        docker run --rm --network host \
            -e LOCAL_URL="$local_url" \
            -e BASE_URL="$base_url" \
            -e SUITE="$suite" \
            "$base" \
            bash -euo pipefail -c '
                export DEBIAN_FRONTEND=noninteractive
                if ! command -v curl >/dev/null 2>&1; then
                    apt-get update -qq
                    apt-get install -y -qq --no-install-recommends curl ca-certificates >/tmp/apt-prep.log 2>&1 \
                        || { tail -n 30 /tmp/apt-prep.log; echo "FAIL apt-prep"; exit 1; }
                fi
                mkdir -p /etc/apt/keyrings
                curl -fsSL "${LOCAL_URL}/gpg.asc" -o /etc/apt/keyrings/bilinux.asc
                curl -fsSL "${LOCAL_URL}/apt/bilinux-${SUITE}.sources" \
                    | sed "s|${BASE_URL}|${LOCAL_URL}|g" \
                    >/etc/apt/sources.list.d/bilinux.sources
                apt-get update -qq >/tmp/apt-update.log 2>&1 \
                    || { cat /tmp/apt-update.log; echo "FAIL apt-update"; exit 1; }
                apt-get install -y -qq bilinux >/tmp/apt-install.log 2>&1 \
                    || { tail -n 40 /tmp/apt-install.log; echo "FAIL apt-install"; exit 1; }
                bilinux --version
            '
        echo "PASS apt-repo (${suite})"
    done
fi

if [[ -f "$pages_dir/rpm/fedora/42/x86_64/repodata/repomd.xml" ]]; then
    checked_any=1
    echo "--- verifying DNF repo target=fedora42 base=fedora:42"
    docker run --rm --network host \
        -e LOCAL_URL="$local_url" \
        -e BASE_URL="$base_url" \
        fedora:42 \
        bash -euo pipefail -c '
            dnf install -y -q "https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-$(rpm -E %fedora).noarch.rpm"
            curl -fsSL "${LOCAL_URL}/rpm/bilinux.repo" \
                | sed "s|${BASE_URL}|${LOCAL_URL}|g" \
                >/etc/yum.repos.d/bilinux.repo
            dnf install -y -q bilinux >/tmp/dnf-install.log 2>&1 \
                || { tail -n 40 /tmp/dnf-install.log; echo "FAIL dnf-install"; exit 1; }
            bilinux --version
        '
    echo "PASS dnf-repo (fedora42)"
fi

if [[ "$checked_any" -eq 0 ]]; then
    echo "FAIL no APT or DNF repositories found in $pages_dir" >&2
    exit 1
fi

echo "RESULT repos-verify PASS"
