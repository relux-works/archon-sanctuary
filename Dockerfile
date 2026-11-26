# syntax=docker/dockerfile:1
FROM golang:1.25-bookworm AS builder

WORKDIR /src
COPY go.mod go.sum ./
RUN go mod download
COPY . .

ENV CGO_ENABLED=1
RUN go build -trimpath -ldflags="-s -w" -o /out/curator-session-host ./cmd/curator-session-host && \
    go build -trimpath -ldflags="-s -w" -o /out/swarma-session-host ./cmd/swarma-session-host && \
    go build -trimpath -ldflags="-s -w" -o /out/swarma-session-runner ./cmd/swarma-session-runner

FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    git \
    ripgrep \
    tmux \
    && rm -rf /var/lib/apt/lists/*

RUN groupadd -r curator && useradd -r -g curator -d /var/lib/curator-session-host -m -s /bin/sh curator && \
    mkdir -p /var/lib/curator-session-host/sessions /workspaces && \
    chown -R curator:curator /var/lib/curator-session-host /workspaces && \
    chmod 0700 /var/lib/curator-session-host

COPY --from=builder /out/curator-session-host /usr/local/bin/curator-session-host
COPY --from=builder /out/swarma-session-host /usr/local/bin/swarma-session-host
COPY --from=builder /out/swarma-session-runner /usr/local/bin/swarma-session-runner

USER curator
WORKDIR /workspaces

ENV CURATOR_SESSION_HOST_HOME=/var/lib/curator-session-host
ENV CURATOR_UNSTUCK_CONFIG=/var/lib/curator-session-host/unstuck.toml

VOLUME ["/var/lib/curator-session-host", "/workspaces"]
EXPOSE 9443

ENTRYPOINT ["curator-session-host", "serve"]
