# The Agent Relay gateway (relay-gateway) for deploy/compose.yaml. Built from the repository
# root:  docker build -f deploy/Dockerfile -t agent-relay-gateway .
#
# Stage 1 compiles the gateway with the Rust toolchain; stage 2 is a small Debian image with
# the binary, the dashboard files and the donor/consumer scripts, run as an unprivileged user.

FROM rust:1.91-slim-bookworm AS build
WORKDIR /src
COPY . .
# One compile job at the lowest priority by default, so a build on a shared server leaves the
# other services their CPU (RELAY_BUILD_JOBS in deploy/relay raises it on a build machine).
ARG CARGO_BUILD_JOBS=1
# --locked: exactly the versions in Cargo.lock.
RUN --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/src/target \
    nice -n 19 cargo build --release --locked -j "$CARGO_BUILD_JOBS" -p relay-gateway \
    && install -m 755 target/release/relay-gateway /relay-gateway

FROM debian:bookworm-slim
# ca-certificates: only for an error tracker or log store the admin puts outside this host.
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 relay \
    && useradd --system --uid 10001 --gid relay --home-dir /data --shell /usr/sbin/nologin relay \
    && mkdir -p /data && chown relay:relay /data && chmod 700 /data
COPY --from=build /relay-gateway /usr/local/bin/relay-gateway
# The gateway serves <RELAY_WEB>/../../donor/donor.py and consumer/consumer.py.
COPY gateway/web /app/gateway/web
COPY donor/donor.py /app/donor/donor.py
COPY consumer/consumer.py /app/consumer/consumer.py
ENV RELAY_WEB=/app/gateway/web \
    RELAY_DATA=/data \
    RELAY_BIND=0.0.0.0 \
    RELAY_PORT=8787
USER 10001:10001
EXPOSE 8787
HEALTHCHECK --interval=15s --timeout=5s --start-period=10s --retries=3 \
    CMD ["/usr/local/bin/relay-gateway", "health"]
ENTRYPOINT ["/usr/local/bin/relay-gateway"]
