# Builds and tests Camkeep on Linux: docker build -t camkeep .
# The window needs a desktop, so run the finished program outside Docker.
FROM rust:1-bookworm
RUN apt-get update && apt-get install -y --no-install-recommends \
    ffmpeg pkg-config libssl-dev libwayland-dev libxkbcommon-dev libxkbcommon-x11-dev \
    libx11-dev libx11-xcb-dev libxcb1-dev libfontconfig-dev libfreetype-dev libvulkan-dev clang cmake
WORKDIR /camkeep
COPY . .
RUN cargo test && cargo build --release
