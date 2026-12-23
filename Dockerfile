# syntax=docker/dockerfile:1
# nginx-3x-ui-subscription-proxy, Rust build (v2.0.0, 2026-12-23): one static musl
# binary on scratch. Same env contract as the OpenResty/Lua build (v1.0.0).
# Pinned: rust minor + alpine minor of the official multi-arch image. Context: repo root.
ARG RUST_TAG=1.100-alpine3.22

# --- Stage 1: dependencies (cached layer, Cargo.lock unchanged) ---
FROM rust:${RUST_TAG} AS deps
WORKDIR /build
RUN apk add --no-cache ca-certificates
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && cargo build --release

# --- Stage 2: tests then release binary (a failed test fails the build) ---
FROM deps AS build
COPY src ./src
RUN touch src/main.rs \
    && cargo test --release \
    && cargo build --release \
    && test -s target/release/subscription-proxy

# --- Final image: binary + CA bundle, nothing else ---
FROM scratch
ARG GIT_REV=unknown
ARG SITE_PORT=443
LABEL org.opencontainers.image.title="nginx-3x-ui-subscription-proxy" \
      org.opencontainers.image.description="Rust proxy that merges 3x-ui subscriptions from multiple servers into one endpoint" \
      org.opencontainers.image.source="https://github.com/0x3654/nginx-3x-ui-subscription-proxy" \
      org.opencontainers.image.revision="${GIT_REV}" \
      org.opencontainers.image.licenses="MIT"

# Runtime configuration, same names and defaults as the OpenResty image
ENV SITE_HOST=localhost \
    SITE_PORT=${SITE_PORT} \
    SERVERS="" \
    SUB=sub \
    TLS_MODE=off \
    FETCH_TIMEOUT_MS=2000 \
    VERIFY_UPSTREAM_TLS=on

# upstream TLS is verified against the system bundle (rustls-native-certs)
COPY --from=deps /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=build /build/target/release/subscription-proxy /usr/local/bin/subscription-proxy

EXPOSE ${SITE_PORT}/tcp

# No shell for wget: the binary probes itself (plain first, then https).
HEALTHCHECK --interval=30s --timeout=3s --start-period=5s --retries=3 \
    CMD ["/usr/local/bin/subscription-proxy", "healthcheck"]

# Binds the port and reads the key as root when TLS is on (certbot's
# privkey.pem is 0600 root), then drops to 65534 before serving, the
# nginx master/workers model.
ENTRYPOINT ["/usr/local/bin/subscription-proxy"]
