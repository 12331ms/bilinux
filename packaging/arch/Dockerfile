# Build image for the prebuilt Arch Linux package (used by
# scripts/package/build-arch.sh, locally and in CI).
ARG BASE_IMAGE=archlinux:latest
FROM ${BASE_IMAGE}

RUN pacman -Syu --noconfirm --needed \
        base-devel \
        pkgconf \
        glib2 \
        gtk4 \
        libadwaita \
        mpv \
        libglvnd \
        rust \
    && pacman -Scc --noconfirm \
    && useradd -m builder

ENV CARGO_HOME=/cargo-home \
    CARGO_TARGET_DIR=/target
WORKDIR /src
