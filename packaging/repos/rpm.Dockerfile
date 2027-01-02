# Builder image for generating and signing the static DNF/RPM repository
# (used by scripts/package/build-repos.sh).
FROM fedora:42

RUN dnf install -y --setopt=install_weak_deps=False \
        ca-certificates \
        createrepo_c \
        gnupg2 \
        rpm-sign \
    && dnf clean all
