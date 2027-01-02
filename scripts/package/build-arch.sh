#!/usr/bin/env bash
# Build dist/bilinux-<ver>-1-x86_64.pkg.tar.zst inside a clean Arch container.
# Shared by local builds and .github/workflows/release.yml.
#
#   scripts/package/build-arch.sh
#   scripts/package/build-arch.sh --clean
#
# The repo is mounted read-only; registry cache and CARGO_TARGET_DIR live in
# named volumes, so nothing root-owned is left in the working tree. Only the
# .pkg.tar.zst is copied to dist/ and chowned to the calling user.
set -euo pipefail

repo=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
image=bilinux-arch-builder
vol_cargo=bilinux-deb-cargo
vol_target=bilinux-arch-target

case "${1:-}" in
    "") ;;
    --clean)
        docker rmi -f "$image" >/dev/null 2>&1 || true
        docker volume rm -f "$vol_target" >/dev/null 2>&1 || true
        echo "cleaned: arch builder image and target volume"
        exit 0
        ;;
    *)
        echo "usage: $0 [--clean]" >&2
        exit 2
        ;;
esac

echo "building arch package base=archlinux:latest"
docker build -t "$image" "$repo/packaging/arch"
mkdir -p "$repo/dist"

docker run --rm \
    -v "$repo:/src:ro" \
    -v "$vol_cargo:/cargo-home" \
    -v "$vol_target:/target" \
    -v "$repo/dist:/out" \
    -e HOST_UID="$(id -u)" \
    -e HOST_GID="$(id -g)" \
    -e BILINUX_UPDATE_CHANNEL="${BILINUX_UPDATE_CHANNEL:-arch-pkg}" \
    "$image" \
    bash -euo pipefail -c '
        cargo build --release -p bilinux --locked
        ver=$(awk -F"\"" "/^version = \"/ {print \$2; exit}" app/Cargo.toml)
        rm -rf /tmp/arch-pkg /tmp/arch-out
        mkdir -p /tmp/arch-pkg /tmp/arch-out
        cat >/tmp/arch-pkg/PKGBUILD <<EOF
pkgname=bilinux
pkgver=${ver}
pkgrel=1
pkgdesc="Third-party Bilibili desktop client for Linux (GTK4 / libadwaita / libmpv)"
arch=("x86_64")
url="https://github.com/12331ms/bilinux"
license=("GPL-3.0-or-later")
depends=("gtk4" "libadwaita" "mpv" "libglvnd")
optdepends=(
  "gnome-keyring: Secret Service credential storage for login"
  "kwallet: Secret Service credential storage for KDE"
  "libva-mesa-driver: VA-API hardware decode for AMD/Intel GPUs"
  "intel-media-driver: VA-API hardware decode for newer Intel GPUs"
  "nvidia-utils: NVDEC hardware decode for NVIDIA GPUs"
)
options=("!debug")

package() {
  install -Dm755 "/target/release/bilinux" "\$pkgdir/usr/bin/bilinux"
  install -Dm644 "/src/app/packaging/io.github._12331ms.Bilinux.desktop" \
    "\$pkgdir/usr/share/applications/io.github._12331ms.Bilinux.desktop"
  install -Dm644 "/src/app/packaging/io.github._12331ms.Bilinux.svg" \
    "\$pkgdir/usr/share/icons/hicolor/scalable/apps/io.github._12331ms.Bilinux.svg"
  install -Dm644 "/src/LICENSE" "\$pkgdir/usr/share/licenses/\$pkgname/LICENSE"
}
EOF
        chown -R builder:builder /tmp/arch-pkg /tmp/arch-out
        su -s /bin/bash builder -c "cd /tmp/arch-pkg && PKGDEST=/tmp/arch-out PKGEXT=.pkg.tar.zst makepkg -f --nodeps"
        pkg="/tmp/arch-out/bilinux-${ver}-1-x86_64.pkg.tar.zst"
        install -m 644 -o "$HOST_UID" -g "$HOST_GID" "$pkg" /out/
        echo "built dist/$(basename "$pkg")"
    '
