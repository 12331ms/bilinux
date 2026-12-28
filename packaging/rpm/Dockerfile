# Build image for the bilinux .rpm (used by scripts/package/build-rpm.sh,
# locally and in CI).
ARG BASE_IMAGE=fedora:42
FROM ${BASE_IMAGE}

RUN dnf install -y "https://mirrors.rpmfusion.org/free/fedora/rpmfusion-free-release-$(rpm -E %fedora).noarch.rpm" \
    && dnf install -y --setopt=install_weak_deps=False \
        ca-certificates \
        curl \
        gcc \
        pkgconf-pkg-config \
        glib2-devel \
        gtk4-devel \
        libadwaita-devel \
        mpv-libs-devel \
        rpm-build \
        binutils \
    && dnf clean all

ENV RUSTUP_HOME=/opt/rustup \
    PATH=/opt/cargo/bin:$PATH
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
        | CARGO_HOME=/opt/cargo sh -s -- -y --profile minimal --default-toolchain stable --no-modify-path \
    && CARGO_HOME=/opt/cargo cargo install --locked cargo-generate-rpm \
    && rm -rf /opt/cargo/registry /opt/cargo/git

ENV CARGO_HOME=/cargo-home \
    CARGO_TARGET_DIR=/target
WORKDIR /src
