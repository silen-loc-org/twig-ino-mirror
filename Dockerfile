FROM rust:1-bookworm AS builder

RUN apt-get update \
    && apt-get install -y --no-install-recommends pkg-config libssl-dev \
    && rm -rf /var/lib/apt/lists/*

WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
COPY skills ./skills
# Resolve a stale workspace lock entry in the disposable build stage, then
# require the release compile to use the resulting lock exactly.
RUN cargo metadata --format-version 1 >/dev/null \
    && cargo build --release --locked

FROM debian:bookworm-slim

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates libssl3 \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /build/target/release/ino /usr/local/bin/ino

ENV PORT=80
EXPOSE 80
LABEL remote="silenloc/ino" \
      ino.deploy.server="https://ino.silenlocatelli.ch" \
      ino.deploy.host="ino.silenlocatelli.ch"
CMD ["ino", "once", "server", "serve"]
