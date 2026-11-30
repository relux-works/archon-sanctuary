# syntax=docker/dockerfile:1
FROM golang:1.25-bookworm AS builder

WORKDIR /src
COPY go.mod go.sum ./
RUN go mod download
COPY . .

ENV CGO_ENABLED=1
RUN go build -trimpath -ldflags="-s -w" -o /out/haligward-sanctuary ./cmd/haligward-sanctuary && \
    go build -trimpath -ldflags="-s -w" -o /out/swarma-session-runner ./cmd/swarma-session-runner

FROM debian:bookworm-slim

RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    git \
    ripgrep \
    tmux \
    && rm -rf /var/lib/apt/lists/*

RUN groupadd -r haligward && useradd -r -g haligward -d /var/lib/haligward-sanctuary -m -s /bin/sh haligward && \
    mkdir -p /var/lib/haligward-sanctuary/sessions /workspaces && \
    chown -R haligward:haligward /var/lib/haligward-sanctuary /workspaces && \
    chmod 0700 /var/lib/haligward-sanctuary

COPY --from=builder /out/haligward-sanctuary /usr/local/bin/haligward-sanctuary
COPY --from=builder /out/swarma-session-runner /usr/local/bin/swarma-session-runner
RUN for alias in archon-sanctuary curator-session-host swarma-session-host; do \
      ln -s haligward-sanctuary "/usr/local/bin/$alias"; \
    done

USER haligward
WORKDIR /workspaces

ENV HALIGWARD_SANCTUARY_HOME=/var/lib/haligward-sanctuary
ENV HALIGWARD_UNSTUCK_CONFIG=/var/lib/haligward-sanctuary/unstuck.toml

VOLUME ["/var/lib/haligward-sanctuary", "/workspaces"]
EXPOSE 9443

ENTRYPOINT ["haligward-sanctuary", "serve"]
