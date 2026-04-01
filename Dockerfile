FROM rust:1.94-slim AS builder
WORKDIR /app
# Layer 1: cache dependency compilation (only rebuilds when Cargo.toml/lock change)
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo "fn main(){}" > src/main.rs && cargo build --release && rm -rf src
# Layer 2: build actual source (~2s)
COPY src ./src
COPY index.html ./
RUN touch src/main.rs && cargo build --release

FROM debian:bookworm-slim
COPY --from=builder /app/target/release/webtransport-chat /usr/local/bin/
WORKDIR /app
ENV WT_PORT=443
ENV HTTP_PORT=8080
EXPOSE 8080/tcp
EXPOSE 443/udp
CMD ["webtransport-chat"]
