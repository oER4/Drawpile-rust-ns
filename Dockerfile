# SPDX-License-Identifier: GPL-3.0-or-later
FROM node:24-bookworm-slim AS node
FROM rust:1-bookworm AS build
COPY --from=node /usr/local/bin/node /usr/local/bin/node
WORKDIR /build
ENV CARGO_BUILD_JOBS=2
COPY rust-toolchain.toml ./
RUN rustup toolchain install 1.100.1 --profile minimal --target wasm32-unknown-unknown \
    && cargo install wasm-pack --version 0.14.0 --locked
COPY Cargo.toml Cargo.lock ./
COPY .cargo/config.toml .cargo/
COPY vendor/ vendor/
COPY src/web/ src/web/
RUN cargo build --locked --release --bin server && node src/web/build.mjs

FROM debian:bookworm-slim
WORKDIR /app
RUN mkdir /data && chown 10001:10001 /data
COPY --from=build /build/src/web/target/release/server ./server
COPY --from=build /build/src/web/dist/ ./dist/
COPY LICENSE.txt AUTHORS src/web/fonts/OFL.txt vendor/gpui_renderer_wgpu/LICENSE-APACHE ./licenses/
ENV RUSTCANV_ADDR=0.0.0.0:8080 RUSTCANV_AUTH=hard RUSTCANV_DB=/data/rooms.redb
USER 10001:10001
EXPOSE 8080
ENTRYPOINT ["/app/server"]
