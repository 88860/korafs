FROM node:24-slim AS web-builder
WORKDIR /app/web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

FROM rust:1-slim-trixie AS rust-builder
WORKDIR /app
RUN apt-get update && apt-get install -y --no-install-recommends pkg-config ca-certificates && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY crates/ ./crates/
COPY --from=web-builder /app/web/dist ./web/dist
RUN cargo build --release --locked -p korafs-server

FROM debian:trixie-slim
RUN apt-get update && apt-get install -y --no-install-recommends ffmpeg 7zip ca-certificates curl && rm -rf /var/lib/apt/lists/* \
    && useradd --system --home-dir /opt/korafs --shell /usr/sbin/nologin korafs \
    && mkdir -p /opt/korafs/data /opt/korafs/.config /opt/korafs/.local/bin /usr/syno/synoman/webman/modules /var/packages/pan-xunlei-com/target/bin /var/packages/pan-xunlei-com/target/var /var/packages/pan-xunlei-com/target/ui \
    && printf 'unique="synology_geminilake_920+"\nmodel="DS920+"\nupnpmodelname="KoraFS"\ncompany_title="KoraFS"\n' > /etc/synoinfo.conf \
    && chown -R korafs:korafs /opt/korafs/data /opt/korafs/.config /opt/korafs/.local /usr/syno/synoman/webman/modules /var/packages/pan-xunlei-com /etc/synoinfo.conf
ENV HOME=/opt/korafs
WORKDIR /opt/korafs
COPY --from=rust-builder /app/target/release/korafs /opt/korafs/korafs
COPY config.example.yaml /opt/korafs/config.example.yaml
USER korafs
EXPOSE 8090 8443
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD curl -fsS http://127.0.0.1:8090/api/v1/public/ui >/dev/null || exit 1
ENTRYPOINT ["/opt/korafs/korafs"]
CMD ["--config", "/opt/korafs/config.yaml", "--public", "--port", "8090"]
