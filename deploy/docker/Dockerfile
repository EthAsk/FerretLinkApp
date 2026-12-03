# FerretLink server in a container.
#   docker build -f deploy/docker/Dockerfile -t ferretlink-server .
# or use deploy/docker/docker-compose.yml, which adds Caddy for HTTPS.
FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN cargo build --locked --release -p ferretlink-server -p ferretlink-licence

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 ferretlink \
    && useradd --system --uid 10001 --gid ferretlink --home-dir /data --no-create-home --shell /usr/sbin/nologin ferretlink \
    && install -d -o ferretlink -g ferretlink -m 0700 /data \
    && install -d -m 0755 /usr/share/ferretlink/runners /usr/share/ferretlink/downloads
COPY --from=build /src/target/release/ferretlink-server /src/target/release/ferretlink-licence /usr/bin/
ENV FERRETLINK_DB=/data/ferretlink.db \
    FERRETLINK_BIND=0.0.0.0:8443 \
    FERRETLINK_RUNNER_DIR=/usr/share/ferretlink/runners \
    FERRETLINK_DOWNLOAD_DIR=/usr/share/ferretlink/downloads
USER ferretlink
WORKDIR /data
VOLUME /data
EXPOSE 8443
HEALTHCHECK --interval=30s --timeout=3s CMD ["/usr/bin/ferretlink-server", "healthcheck"]
ENTRYPOINT ["/usr/bin/ferretlink-server"]
