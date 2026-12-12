# syntax=docker/dockerfile:1
#
# The image uses the pre-built static Linux binaries from GitHub Releases
# (they already embed sing-box), so there is no Rust toolchain inside Docker
# and multi-arch builds are fast and reproducible.

FROM debian:bookworm-slim

ARG TARGETARCH=amd64
# "latest" downloads the newest release; pass a tag (e.g. v2.1.2) to pin.
ARG AURORABOX_RELEASE=latest

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl \
    && rm -rf /var/lib/apt/lists/*

RUN set -eux; \
    case "${TARGETARCH}" in \
      amd64) A=amd64 ;; \
      arm64) A=arm64 ;; \
      *) echo "unsupported TARGETARCH: ${TARGETARCH}" >&2; exit 1 ;; \
    esac; \
    if [ "${AURORABOX_RELEASE}" = "latest" ]; then \
      URL="https://github.com/guaixian/aurorabox-cli/releases/latest/download/aurorabox-linux-${A}.tar.gz"; \
    else \
      URL="https://github.com/guaixian/aurorabox-cli/releases/download/${AURORABOX_RELEASE}/aurorabox-linux-${A}.tar.gz"; \
    fi; \
    curl -fsSL --retry 5 --retry-delay 2 -o /tmp/ab.tar.gz "${URL}"; \
    tar xzf /tmp/ab.tar.gz -C /usr/local/bin aurorabox; \
    chmod +x /usr/local/bin/aurorabox; \
    rm -f /tmp/ab.tar.gz; \
    /usr/local/bin/aurorabox --version

ENV AURORABOX_WEB_HOST=0.0.0.0
VOLUME ["/root/.config/aurorabox"]
EXPOSE 8080

# sing-box is embedded in the binary. Enable login with:
#   docker run -p 8080:8080 -e AURORABOX_WEB_PASSWORD=secret \
#     -v aurorabox-data:/root/.config/aurorabox guaixian/aurorabox-cli:latest
ENTRYPOINT ["aurorabox", "web", "--host", "0.0.0.0", "--port", "8080"]
