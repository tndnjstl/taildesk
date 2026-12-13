# syntax=docker/dockerfile:1
# TailDesk 서버(taildesk-server) 이미지 — han-ubuntu 에서 scripts/deploy-server.sh 가 빌드한다.
# 빌드 문맥 = 저장소 루트. client/dist(웹 대시보드)가 바이너리에 내장되므로 미리 빌드돼 있어야 한다.

FROM rust:1-bookworm AS build
WORKDIR /src
COPY . .
RUN --mount=type=cache,id=taildesk-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=taildesk-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=taildesk-server-target,target=/src/target \
    test -f client/dist/index.html || echo "⚠ client/dist 없음 — 웹 대시보드 없이 빌드"; \
    cargo build --release --locked -p taildesk-server \
    && cp target/release/taildesk-server /usr/local/bin/taildesk-server

FROM debian:bookworm-slim
RUN apt-get update \
    && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/*
COPY --from=build /usr/local/bin/taildesk-server /usr/local/bin/taildesk-server
ENV TAILDESK_DATA=/data \
    RUST_LOG=info,turn=warn,webrtc_util=warn,stun=warn
VOLUME /data
# HTTP·WebSocket 47900/tcp, TURN 3478/udp+tcp, 릴레이 49160-49200/udp (network_mode: host 로 쓴다)
EXPOSE 47900/tcp 3478/udp 3478/tcp
ENTRYPOINT ["/usr/local/bin/taildesk-server"]
