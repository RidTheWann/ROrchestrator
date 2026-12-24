FROM rust:1-slim-bookworm AS builder
RUN apt-get update \
    && apt-get install -y --no-install-recommends nasm cmake perl libclang-dev clang \
    && rm -rf /var/lib/apt/lists/*
RUN --mount=type=bind,target=/build \
    --mount=type=cache,target=/usr/local/cargo/registry \
    --mount=type=cache,target=/tmp/target \
    --mount=type=secret,id=cargo_ca \
    set -eu; \
    if [ -f /run/secrets/cargo_ca ]; then export CARGO_HTTP_CAINFO=/run/secrets/cargo_ca; fi; \
    cd /build; \
    cargo build --release --locked --target-dir /tmp/target -p rorchestrator-server; \
    install -Dm755 /tmp/target/release/rorchestrator /out/rorchestrator; \
    mkdir -p /out/data

FROM debian:trixie-slim
ARG APP_VERSION=unknown
LABEL org.opencontainers.image.title="ROrchestrator" \
      org.opencontainers.image.licenses="MIT" \
      org.opencontainers.image.description="Fork of 9Router by decolua and contributors" \
      org.opencontainers.image.version="${APP_VERSION}"
ENV DATA_DIR=/app/data HOME=/app/data PORT=20128
WORKDIR /app
COPY LICENSE /app/LICENSE
COPY --from=builder /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=builder --chown=1000:1000 /out/data/ /app/data/
COPY --from=builder /out/rorchestrator /usr/local/bin/rorchestrator
USER 1000:1000
EXPOSE 20128
ENTRYPOINT ["/usr/local/bin/rorchestrator"]
CMD ["--host", "0.0.0.0", "--no-browser"]
