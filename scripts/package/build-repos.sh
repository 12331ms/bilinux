#!/usr/bin/env bash
# Build GPG-signed static APT and DNF/RPM repositories ready for GitHub Pages.
#
#   scripts/package/build-repos.sh [--input dist] [--output dist/pages] \
#       [--base-url https://12331ms.github.io/bilinux] [--ephemeral-gpg]
#
# Without --ephemeral-gpg, reads REPO_GPG_PRIVATE_KEY (ASCII-armored private key)
# and optional REPO_GPG_PASSPHRASE from the environment. Private keys are staged
# only in a 0700 temp directory and removed on exit.
set -euo pipefail

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
input_dir="$repo/dist"
output_dir="$repo/dist/pages"
base_url="https://12331ms.github.io/bilinux"
ephemeral_gpg=0

while [[ $# -gt 0 ]]; do
    case "$1" in
        --input)
            [[ $# -ge 2 ]] || { echo "usage: $0 [--input dir] [--output dir] [--base-url url] [--ephemeral-gpg]" >&2; exit 2; }
            input_dir="$2"
            shift 2
            ;;
        --output)
            [[ $# -ge 2 ]] || { echo "usage: $0 [--input dir] [--output dir] [--base-url url] [--ephemeral-gpg]" >&2; exit 2; }
            output_dir="$2"
            shift 2
            ;;
        --base-url)
            [[ $# -ge 2 ]] || { echo "usage: $0 [--input dir] [--output dir] [--base-url url] [--ephemeral-gpg]" >&2; exit 2; }
            base_url="$2"
            shift 2
            ;;
        --ephemeral-gpg)
            ephemeral_gpg=1
            shift
            ;;
        *)
            echo "usage: $0 [--input dir] [--output dir] [--base-url url] [--ephemeral-gpg]" >&2
            exit 2
            ;;
    esac
done

base_url="${base_url%/}"
input_dir=$(realpath "$input_dir")
output_dir=$(realpath -m "$output_dir")

if [[ -z "$output_dir" || "$output_dir" == "/" ]]; then
    echo "ERROR refusing unsafe --output path: '$output_dir'" >&2
    exit 2
fi

apt_image=bilinux-repo-apt-builder
rpm_image=bilinux-repo-rpm-builder

apt_suites=(ubuntu24.04 ubuntu26.04 debian13)
found_deb=0
for suite in "${apt_suites[@]}"; do
    for pattern in "$input_dir"/bilinux_*"~${suite}"_amd64.deb "$input_dir"/bilinux_*".${suite}"_amd64.deb; do
        if [[ -f "$pattern" ]]; then
            found_deb=1
            break 2
        fi
    done
done

rpm_file=$(ls -t "$input_dir"/bilinux-*.fc42.x86_64.rpm 2>/dev/null | head -n 1 || true)
found_rpm=0
if [[ -n "$rpm_file" && -f "$rpm_file" ]]; then
    found_rpm=1
fi

if [[ "$found_deb" -eq 0 && "$found_rpm" -eq 0 ]]; then
    echo "ERROR no .deb or .rpm packages found in $input_dir" >&2
    exit 1
fi

keydir=$(mktemp -d)
chmod 700 "$keydir"
cleanup() {
    rm -rf "$keydir"
}
trap cleanup EXIT

docker build -t "$apt_image" "$repo/packaging/repos" -f "$repo/packaging/repos/apt.Dockerfile"
if [[ "$found_rpm" -eq 1 ]]; then
    docker build -t "$rpm_image" "$repo/packaging/repos" -f "$repo/packaging/repos/rpm.Dockerfile"
fi

if [[ "$ephemeral_gpg" -eq 1 ]]; then
    echo "generating ephemeral RSA-4096 GPG key for local verification"
    docker run --rm \
        -v "$keydir:/gpg" \
        -e HOST_UID="$(id -u)" \
        -e HOST_GID="$(id -g)" \
        "$apt_image" \
        bash -euo pipefail -c '
            export GNUPGHOME=/tmp/gnupg
            mkdir -m 700 "$GNUPGHOME"
            cat >/tmp/keygen.conf <<EOF
%no-protection
Key-Type: RSA
Key-Length: 4096
Key-Usage: sign
Name-Real: bilinux ephemeral repo key
Name-Email: noreply@example.invalid
Expire-Date: 0
%commit
EOF
            gpg --batch --generate-key /tmp/keygen.conf
            fpr=$(gpg --list-secret-keys --with-colons | awk -F: "/^fpr:/ {print \$10; exit}")
            gpg --armor --export-secret-keys "$fpr" >/gpg/private.asc
            : >/gpg/passphrase
            chmod 600 /gpg/private.asc /gpg/passphrase
            chown "$HOST_UID:$HOST_GID" /gpg/private.asc /gpg/passphrase
        '
else
    if [[ -z "${REPO_GPG_PRIVATE_KEY:-}" ]]; then
        echo "ERROR REPO_GPG_PRIVATE_KEY is not set (use --ephemeral-gpg for local testing)" >&2
        exit 1
    fi
    printf '%s\n' "$REPO_GPG_PRIVATE_KEY" >"$keydir/private.asc"
    printf '%s' "${REPO_GPG_PASSPHRASE:-}" >"$keydir/passphrase"
    chmod 600 "$keydir/private.asc" "$keydir/passphrase"
fi

rm -rf "$output_dir"
mkdir -p "$output_dir"

if [[ "$found_deb" -eq 1 ]]; then
    for suite in "${apt_suites[@]}"; do
        deb_match=""
        for pattern in "$input_dir"/bilinux_*"~${suite}"_amd64.deb "$input_dir"/bilinux_*".${suite}"_amd64.deb; do
            if [[ -f "$pattern" ]]; then
                deb_match="$pattern"
                break
            fi
        done
        if [[ -z "$deb_match" ]]; then
            continue
        fi
        pool_dir="$output_dir/apt/pool/${suite}/main/b/bilinux"
        mkdir -p "$pool_dir"
        clean_name="$(basename "$deb_match")"
        clean_name="${clean_name//\~/.}"
        install -m 644 "$deb_match" "$pool_dir/$clean_name"
        cat >"$output_dir/apt/bilinux-${suite}.sources" <<EOF
Types: deb
URIs: ${base_url}/apt
Suites: ${suite}
Components: main
Architectures: amd64
Signed-By: /etc/apt/keyrings/bilinux.asc
EOF
    done
fi

echo "signing APT repository metadata and exporting public key"
docker run --rm \
    -v "$output_dir:/pages" \
    -v "$keydir:/gpg:ro" \
    -e HOST_UID="$(id -u)" \
    -e HOST_GID="$(id -g)" \
    -e HAS_DEB="$found_deb" \
    "$apt_image" \
    bash -euo pipefail -c '
        export GNUPGHOME=/tmp/gnupg
        mkdir -m 700 "$GNUPGHOME"
        pass_args=()
        if [[ -s /gpg/passphrase ]]; then
            pass_args=(--passphrase-file /gpg/passphrase)
        else
            pass_args=(--passphrase "")
        fi
        gpg --batch --pinentry-mode loopback "${pass_args[@]}" --import /gpg/private.asc
        fpr=$(gpg --list-secret-keys --with-colons | awk -F: "/^fpr:/ {print \$10; exit}")
        if [[ -z "$fpr" ]]; then
            echo "ERROR failed to import GPG secret key" >&2
            exit 1
        fi
        gpg --armor --export "$fpr" >/pages/gpg.asc
        chmod 644 /pages/gpg.asc

        if [[ "$HAS_DEB" -eq 1 ]]; then
            cd /pages/apt
            for suite_pool in pool/*; do
                [[ -d "$suite_pool" ]] || continue
                suite=$(basename "$suite_pool")
                bin_dir="dists/${suite}/main/binary-amd64"
                mkdir -p "$bin_dir"
                apt-ftparchive packages "pool/${suite}" >"${bin_dir}/Packages"
                gzip -9 -c "${bin_dir}/Packages" >"${bin_dir}/Packages.gz"
                apt-ftparchive \
                    -o APT::FTPArchive::Release::Origin=bilinux \
                    -o APT::FTPArchive::Release::Label=bilinux \
                    -o APT::FTPArchive::Release::Suite="${suite}" \
                    -o APT::FTPArchive::Release::Codename="${suite}" \
                    -o APT::FTPArchive::Release::Architectures=amd64 \
                    -o APT::FTPArchive::Release::Components=main \
                    release "dists/${suite}" >"dists/${suite}/Release"
                gpg --batch --yes --pinentry-mode loopback "${pass_args[@]}" \
                    --digest-algo SHA256 --local-user "$fpr" \
                    --armor --detach-sign \
                    -o "dists/${suite}/Release.gpg" "dists/${suite}/Release"
                gpg --batch --yes --pinentry-mode loopback "${pass_args[@]}" \
                    --digest-algo SHA256 --local-user "$fpr" \
                    --clearsign \
                    -o "dists/${suite}/InRelease" "dists/${suite}/Release"
            done
        fi
        chown -R "$HOST_UID:$HOST_GID" /pages
    '

if [[ "$found_rpm" -eq 1 ]]; then
    echo "signing RPM package and generating DNF repository metadata"
    rpm_repo_dir="$output_dir/rpm/fedora/42/x86_64"
    mkdir -p "$rpm_repo_dir"
    install -m 644 "$rpm_file" "$rpm_repo_dir/$(basename "$rpm_file")"
    cat >"$output_dir/rpm/bilinux.repo" <<EOF
[bilinux]
name=bilinux
baseurl=${base_url}/rpm/fedora/\$releasever/\$basearch
enabled=1
gpgcheck=1
repo_gpgcheck=1
gpgkey=${base_url}/gpg.asc
EOF

    docker run --rm \
        -v "$output_dir:/pages" \
        -v "$keydir:/gpg:ro" \
        -e HOST_UID="$(id -u)" \
        -e HOST_GID="$(id -g)" \
        "$rpm_image" \
        bash -euo pipefail -c '
            export GNUPGHOME=/tmp/gnupg
            mkdir -m 700 "$GNUPGHOME"
            cp /gpg/passphrase /tmp/passphrase
            chmod 600 /tmp/passphrase
            gpg --batch --pinentry-mode loopback --passphrase-file /tmp/passphrase --import /gpg/private.asc
            fpr=$(gpg --list-secret-keys --with-colons | awk -F: "/^fpr:/ {print \$10; exit}")
            if [[ -z "$fpr" ]]; then
                echo "ERROR failed to import GPG secret key" >&2
                exit 1
            fi
            cat >~/.rpmmacros <<EOF
%_signature gpg
%_gpg_name ${fpr}
%_gpg_digest_algo sha256
%__gpg_sign_cmd %{__gpg} gpg --batch --no-verbose --no-armor --digest-algo sha256 --pinentry-mode loopback --passphrase-file /tmp/passphrase --no-secmem-warning -u "%{_gpg_name}" -sbo %{__signature_filename} %{__plaintext_filename}
EOF
            rpm_path=$(ls /pages/rpm/fedora/42/x86_64/*.rpm | head -n 1)
            rpmsign --addsign "$rpm_path"
            rpm --import /pages/gpg.asc
            rpm --checksig "$rpm_path"
            createrepo_c --checksum sha256 /pages/rpm/fedora/42/x86_64
            gpg --batch --yes --pinentry-mode loopback --passphrase-file /tmp/passphrase \
                --digest-algo SHA256 --local-user "$fpr" \
                --armor --detach-sign \
                -o /pages/rpm/fedora/42/x86_64/repodata/repomd.xml.asc \
                /pages/rpm/fedora/42/x86_64/repodata/repomd.xml
            chown -R "$HOST_UID:$HOST_GID" /pages
        '
fi

: >"$output_dir/.nojekyll"
cat >"$output_dir/index.html" <<EOF
<!doctype html>
<html lang="zh-CN">
<head>
  <meta charset="utf-8">
  <meta name="viewport" content="width=device-width, initial-scale=1">
  <title>bilinux 软件源</title>
  <style>
    body { font-family: system-ui, -apple-system, sans-serif; max-width: 760px; margin: 2.5rem auto; padding: 0 1.25rem; line-height: 1.6; }
    pre { background: #1e1e22; color: #f2f2f4; padding: 1rem; border-radius: 8px; overflow-x: auto; }
    code { font-family: ui-monospace, SFMono-Regular, Menlo, monospace; font-size: 0.92em; }
    @media (prefers-color-scheme: light) { pre { background: #f2f2f5; color: #1f1f23; } }
  </style>
</head>
<body>
  <h1>bilinux 官方静态软件源</h1>
  <p>配置一次后即可通过系统包管理器自动获取更新。其他安装包与源码说明请查看 <a href="https://github.com/12331ms/bilinux/releases/latest">GitHub Releases</a>。</p>

  <h2>Ubuntu 24.04 / 26.04 &amp; Debian 13 (APT)</h2>
  <pre><code># 将 &lt;suite&gt; 替换为 ubuntu24.04、ubuntu26.04 或 debian13
sudo mkdir -p /etc/apt/keyrings
curl -fsSL ${base_url}/gpg.asc | sudo tee /etc/apt/keyrings/bilinux.asc &gt;/dev/null
curl -fsSL ${base_url}/apt/bilinux-&lt;suite&gt;.sources | sudo tee /etc/apt/sources.list.d/bilinux.sources &gt;/dev/null
sudo apt update &amp;&amp; sudo apt install bilinux</code></pre>

  <h2>Fedora 42 (DNF)</h2>
  <p>安装前需先启用 RPM Fusion Free（用于获取 <code>mpv-libs</code>）。</p>
  <pre><code>sudo curl -fsSL ${base_url}/rpm/bilinux.repo -o /etc/yum.repos.d/bilinux.repo
sudo dnf install bilinux</code></pre>

  <h2>Arch Linux / CachyOS / EndeavourOS</h2>
  <p>暂可直接从 <a href="https://github.com/12331ms/bilinux/releases/latest">GitHub Releases</a> 下载预编译的 <code>.pkg.tar.zst</code> 安装包执行 <code>sudo pacman -U ./bilinux-*-x86_64.pkg.tar.zst</code>，或使用仓库内的 <code>packaging/arch/PKGBUILD</code>。</p>
</body>
</html>
EOF

if grep -RIl "PRIVATE KEY" "$output_dir" >/dev/null 2>&1; then
    echo "ERROR private key material detected in $output_dir" >&2
    exit 1
fi

echo "built signed repositories in $output_dir"
