FROM node:26-slim AS web-builder
RUN npm install -g pnpm@12
WORKDIR /app/web
COPY web/package.json web/pnpm-lock.yaml web/pnpm-workspace.yaml ./
RUN pnpm install --frozen-lockfile
COPY web/ ./
RUN pnpm build

FROM rust:1-bookworm AS rust-builder
WORKDIR /app
COPY Cargo.toml Cargo.lock build.rs ./
COPY src/ ./src/
COPY sites/ ./sites/
COPY --from=web-builder /app/web/dist ./web/dist
RUN cargo build --release --locked && strip target/release/neodymium

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --gid 1000 neodymium \
    && useradd --uid 1000 --gid 1000 --create-home --home-dir /home/neodymium neodymium \
    && mkdir -p /data \
    && chown -R neodymium:neodymium /data

COPY --from=rust-builder /app/target/release/neodymium /usr/local/bin/neodymium

USER neodymium
VOLUME ["/data"]
ENV NEODYMIUM_DATA_DIR=/data PORT=4000
EXPOSE 4000
HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 CMD ["/usr/local/bin/neodymium", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/neodymium"]
