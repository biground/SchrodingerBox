# syntax=docker/dockerfile:1.7
# Multi-stage Dockerfile for Pocket4D self-hosted opaque WSS relay (`p4d-relay`).
# Build from repository root:
#   docker build -f crates/relay/Dockerfile -t p4d-relay:latest .
# For strict supply-chain pinning in CI, override with immutable image digests:
#   --build-arg RUST_IMAGE=rust:1.88-slim-bookworm@sha256:<digest>
#   --build-arg RUNTIME_IMAGE=debian:bookworm-slim@sha256:<digest>

ARG RUST_IMAGE=rust:1.88-slim-bookworm
ARG RUNTIME_IMAGE=debian:bookworm-slim

FROM ${RUST_IMAGE} AS builder

WORKDIR /build

# Copy only workspace metadata and crates/relay (p4d-relay has zero GPUI/SQLite dependencies).
COPY Cargo.toml Cargo.lock LICENSE ./
COPY crates/relay/Cargo.toml ./crates/relay/Cargo.toml

# Restrict workspace manifest to crates/relay and remove desktop-only [patch.crates-io]
# so Docker builds do not require third_party/gpui-pre or desktop crates.
# Cargo still resolves crates/relay dependency versions from the copied Cargo.lock.
RUN awk ' \
        BEGIN { skip_members = 0; skip_patch = 0 } \
        /^members = \[/ { print "members = [\"crates/relay\"]"; skip_members = 1; next } \
        skip_members { if (/^\]/) { skip_members = 0 }; next } \
        /^\[patch\.crates-io\]/ { skip_patch = 1; next } \
        skip_patch && /^\[/ { skip_patch = 0 } \
        !skip_patch { print } \
    ' Cargo.toml > Cargo.toml.relay && mv Cargo.toml.relay Cargo.toml

# Pre-compile third-party dependencies for better Docker layer caching.
RUN mkdir -p crates/relay/src \
    && printf 'pub fn _docker_cache_stub() {}\n' > crates/relay/src/lib.rs \
    && printf 'fn main() {}\n' > crates/relay/src/main.rs \
    && cargo build --release -p workbench-relay --bin p4d-relay \
    && rm -rf crates/relay/src

# Copy real p4d-relay source and build the final stripped release binary.
COPY crates/relay/src ./crates/relay/src
RUN touch crates/relay/src/lib.rs crates/relay/src/main.rs \
    && cargo build --release -p workbench-relay --bin p4d-relay

FROM ${RUNTIME_IMAGE} AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && groupadd --system --gid 10001 p4drelay \
    && useradd --system --uid 10001 --gid p4drelay --no-create-home --shell /usr/sbin/nologin p4drelay \
    && mkdir -p /etc/p4d-relay /var/lib/p4d-relay /certs \
    && chown -R p4drelay:p4drelay /etc/p4d-relay /var/lib/p4d-relay

COPY --from=builder --chown=root:root /build/target/release/p4d-relay /usr/local/bin/p4d-relay
RUN chmod 0755 /usr/local/bin/p4d-relay

# Default to unprivileged port 8443 inside container (map 443:8443 or put behind Caddy/Nginx).
ENV P4D_RELAY_LISTEN=0.0.0.0:8443

EXPOSE 8443

USER p4drelay:p4drelay

HEALTHCHECK --interval=30s --timeout=5s --start-period=10s --retries=3 \
    CMD ["/usr/local/bin/p4d-relay", "healthcheck"]

ENTRYPOINT ["/usr/local/bin/p4d-relay"]
