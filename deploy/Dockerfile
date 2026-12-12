FROM node:26-slim AS web-builder
WORKDIR /app/web
COPY web/package.json web/package-lock.json* ./
RUN npm ci || npm install
COPY web/ ./
RUN npm run build

FROM rust:1.100-slim-trixie AS rust-builder
WORKDIR /app
RUN apt-get update && apt-get upgrade -y && apt-get install -y --no-install-recommends pkg-config libssl-dev ca-certificates && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
COPY --from=web-builder /app/web/dist ./web/dist
RUN cargo build --release --locked -p korafs-server

FROM debian:trixie-slim
RUN apt-get update && apt-get upgrade -y && apt-get install -y --no-install-recommends ffmpeg 7zip ca-certificates && rm -rf /var/lib/apt/lists/*
WORKDIR /opt/korafs
COPY --from=rust-builder /app/target/release/korafs /opt/korafs/korafs
COPY config.example.yaml /opt/korafs/config.yaml
EXPOSE 8080
ENTRYPOINT ["/opt/korafs/korafs", "--config", "/opt/korafs/config.yaml"]
