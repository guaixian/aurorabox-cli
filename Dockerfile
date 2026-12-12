# syntax=docker/dockerfile:1

# ── Build stage ────────────────────────────────────────────────
FROM rust:1-slim-bookworm AS builder
ARG TARGETARCH=amd64
ARG SING_BOX_VERSION=1.13.13

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /src
COPY Cargo.toml Cargo.lock build.rs ./
COPY src ./src
COPY static ./static
COPY download-srs ./download-srs

# Download the matching sing-box binary for the target arch and embed it.
RUN set -eux; \
    case "${TARGETARCH:-amd64}" in \
      amd64) SBP=linux-amd64 ;; \
      arm64) SBP=linux-arm64 ;; \
      *) echo "unsupported TARGETARCH: ${TARGETARCH}" >&2; exit 1 ;; \
    esac; \
    curl -fsSL --retry 5 --retry-delay 2 -o /tmp/sb.tar.gz \
      "https://github.com/SagerNet/sing-box/releases/download/v${SING_BOX_VERSION}/sing-box-${SING_BOX_VERSION}-${SBP}.tar.gz"; \
    tar xzf /tmp/sb.tar.gz -C /tmp; \
    cp "/tmp/sing-box-${SING_BOX_VERSION}-${SBP}/sing-box" /src/sing-box; \
    chmod +x /src/sing-box; \
    rm -rf /tmp/sb.tar.gz "/tmp/sing-box-${SING_BOX_VERSION}-${SBP}"

RUN cargo build --release

# ── Runtime stage ──────────────────────────────────────────────
FROM debian:bookworm-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /src/target/release/aurorabox /usr/local/bin/aurorabox

ENV AURORABOX_WEB_HOST=0.0.0.0
VOLUME ["/root/.config/aurorabox"]
EXPOSE 8080

# sing-box is embedded in the binary; set AURORABOX_WEB_USER / AURORABOX_WEB_PASSWORD
# to require login, e.g.:
#   docker run -p 8080:8080 -e AURORABOX_WEB_PASSWORD=secret -v ab:/root/.config/aurorabox ghcr.io/guaixian/aurorabox-cli:latest
ENTRYPOINT ["aurorabox", "web", "--host", "0.0.0.0", "--port", "8080"]
