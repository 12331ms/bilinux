# Builder image for generating and signing the static APT repository
# (used by scripts/package/build-repos.sh).
FROM debian:trixie

ARG DEBIAN_FRONTEND=noninteractive
RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        apt-utils \
        ca-certificates \
        gnupg \
        gzip \
    && rm -rf /var/lib/apt/lists/*
