# Build image for the bilinux .deb (used by scripts/package/build-deb.sh,
# locally and in CI). Supports ubuntu:24.04, ubuntu:26.04, and debian:trixie
# via --build-arg BASE_IMAGE=... .
ARG BASE_IMAGE=ubuntu:26.04
FROM ${BASE_IMAGE}

ARG DEBIAN_FRONTEND=noninteractive
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        build-essential \
        pkg-config \
        dpkg-dev \
        libglib2.0-dev-bin \
        libgtk-4-dev \
        libadwaita-1-dev \
        libmpv-dev \
    && rm -rf /var/lib/apt/lists/*

ENV RUSTUP_HOME=/opt/rustup \
    PATH=/opt/cargo/bin:$PATH
RUN curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs \
        | CARGO_HOME=/opt/cargo sh -s -- -y --profile minimal --default-toolchain stable --no-modify-path \
    && CARGO_HOME=/opt/cargo cargo install --locked cargo-deb \
    && rm -rf /opt/cargo/registry /opt/cargo/git

ENV CARGO_HOME=/cargo-home \
    CARGO_TARGET_DIR=/target
WORKDIR /src
