FROM rust:1.94-slim AS builder
WORKDIR /app
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY index.html ./
RUN cargo build --release

FROM debian:bookworm-slim
COPY --from=builder /app/target/release/webtransport-chat /usr/local/bin/
COPY index.html /app/index.html
WORKDIR /app
ENV WT_PORT=4433
ENV HTTP_PORT=8080
EXPOSE 8080/tcp
EXPOSE 4433/udp
CMD ["webtransport-chat"]
