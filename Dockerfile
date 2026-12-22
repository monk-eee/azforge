FROM rust:1.100.0-slim-bookworm AS build
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src/ src/
RUN cargo build --release --locked --bin azforge

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends git curl \
    && test -x "$(git --exec-path)/git-http-backend" \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /build/target/release/azforge /usr/local/bin/azforge
USER 65534:65534
ENV GIT_CONFIG_NOSYSTEM=1 GIT_TERMINAL_PROMPT=0
EXPOSE 10070
HEALTHCHECK --interval=5s --timeout=3s --start-period=15s --retries=3 \
    CMD curl -q --noproxy '*' --max-time 2 -fsS http://127.0.0.1:10071/health | grep -Fxq '{"status":"ok"}'
ENTRYPOINT ["azforge"]
CMD ["serve"]
