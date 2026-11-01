FROM debian:bookworm-slim AS builder

ARG ZIG_VERSION=0.14.1

RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates curl xz-utils \
    && rm -rf /var/lib/apt/lists/*

RUN curl -fsSL "https://ziglang.org/download/${ZIG_VERSION}/zig-x86_64-linux-${ZIG_VERSION}.tar.xz" -o /tmp/zig.tar.xz \
    && tar -C /opt -xf /tmp/zig.tar.xz \
    && ln -s "/opt/zig-x86_64-linux-${ZIG_VERSION}/zig" /usr/local/bin/zig

WORKDIR /build
COPY build.zig build.zig.zon ./
COPY src-zig ./src-zig
COPY skills ./skills
RUN zig build -Dtarget=x86_64-linux-musl -Doptimize=ReleaseSafe

FROM docker:27-cli

RUN apk add --no-cache ca-certificates tar gzip

COPY --from=builder /build/zig-out/bin/ino /usr/local/bin/ino

ENV PORT=80
EXPOSE 80
LABEL remote="silenloc/ino" \
      ino.deploy.server="https://ino.silenlocatelli.ch" \
      ino.deploy.host="ino.silenlocatelli.ch"
ENTRYPOINT ["ino"]
CMD ["once", "server", "serve"]
