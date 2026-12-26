#!/bin/sh
# What building Camkeep needs on Debian and Ubuntu.
set -eu
sudo=$(command -v sudo || true)
$sudo apt-get update
$sudo apt-get install -y --no-install-recommends \
    ffmpeg pkg-config libssl-dev libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev \
    libx11-dev libx11-xcb-dev libxcb1-dev libfontconfig-dev libfreetype-dev libvulkan-dev clang cmake
