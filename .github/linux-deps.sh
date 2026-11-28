#!/bin/sh
# System packages needed to build GPUI on Ubuntu.
set -eu
sudo apt-get update
sudo apt-get install -y --no-install-recommends \
    build-essential clang cmake pkg-config \
    libfontconfig-dev libssl-dev libvulkan1 libwayland-dev libx11-xcb-dev \
    libxkbcommon-x11-dev libzstd-dev
