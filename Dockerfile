ARG RUNTIME_IMAGE=docker.io/library/debian:trixie-slim@sha256:faa19aad47c2bab02ff384beff2e98af8a452d6a089015a639b502e123d48979
FROM docker.io/library/rust:1.100.0-slim-bookworm@sha256:bb875b0f8ce726053e259034848c471840e96bfe591fd52556178ae9a05e6126 AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src/ src/
RUN cargo build --release --locked --bin azforge

FROM ${RUNTIME_IMAGE} AS runtime
COPY LICENSE-APACHE LICENSE-MIT /usr/share/doc/azforge/
RUN apt-get update \
    && apt-get install -y --no-install-recommends git curl \
    && test -x "$(git --exec-path)/git-http-backend" \
    && rm -rf /var/lib/apt/lists/* \
    && install -d -o 65534 -g 65534 /data
ARG VERSION=0.1.5
ARG REVISION
LABEL org.opencontainers.image.source="https://github.com/monk-eee/azforge" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0"
USER 65534:65534
ENV GIT_CONFIG_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0
EXPOSE 10070
HEALTHCHECK --interval=5s --timeout=3s --start-period=15s --retries=3 \
    CMD curl -q --noproxy '*' --max-time 2 -fsS http://127.0.0.1:10071/healthz | grep -Fxq '{"status":"ok"}'
ENTRYPOINT ["azforge"]
CMD ["serve"]

FROM runtime AS prebuilt
ARG TARGETARCH
COPY --chmod=0755 dist/linux/${TARGETARCH}/azforge /usr/local/bin/azforge
# A published port can't reach the container's loopback address. Set this here,
# not in CMD, so that it still applies when someone passes their own arguments.
ENV AZFORGE_BIND=0.0.0.0

FROM runtime AS source
COPY --from=build /build/target/release/azforge /usr/local/bin/azforge
