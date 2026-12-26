# Builds and tests Camkeep on Linux: docker build -t camkeep .
# The window needs a desktop, so run the finished program outside Docker.
FROM rust:1-bookworm
WORKDIR /camkeep
COPY . .
RUN ./scripts/linux-packages.sh
RUN cargo test && cargo build --release
