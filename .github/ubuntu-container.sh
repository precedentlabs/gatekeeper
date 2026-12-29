#!/usr/bin/env bash
# The Linux jobs of release.yml run in an Ubuntu 22.04 container, for its glibc 2.35. Installs what
# the image lacks: a C compiler, the libraries of the desktop app and its bundles, and Rust.
set -euo pipefail

export DEBIAN_FRONTEND=noninteractive
apt-get update -q
apt-get install -qy build-essential ca-certificates curl file pkg-config patchelf xdg-utils \
    libwebkit2gtk-4.1-dev libayatana-appindicator3-dev librsvg2-dev libdbus-1-dev
curl --proto '=https' --tlsv1.2 -sSf https://sh.rustup.rs | sh -s -- -y --profile minimal
echo "$HOME/.cargo/bin" >>"$GITHUB_PATH"
