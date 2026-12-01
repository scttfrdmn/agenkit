# ============================================================
# Agenkit Go Agent - Production Dockerfile
# ============================================================
#
# Build context is the REPOSITORY ROOT, not this directory; see the agenkit-go
# service in ../docker-compose.yml. go.mod `replace`s agenkit-go with
# ../../../../agenkit-go, and a context of ./go would put that target outside
# the context, so `go mod download` could not find it (#857, #861).
#
# Must be >= the `go` directive in go.mod (1.26.11). The official image sets
# GOTOOLCHAIN=local, so an older image cannot fetch a newer toolchain. A locally
# cached golang:1.26-alpine older than 1.26.11 fails `go mod download`; build
# with --pull.
FROM golang:1.26-alpine AS builder

# Install build dependencies
RUN apk add --no-cache ca-certificates tzdata

WORKDIR /src

# Copy the replace target and this module's manifests first, so the dependency
# download stays cached independently of the source.
COPY agenkit-go/ ./agenkit-go/
COPY examples/deployment/docker-compose/go/go.mod examples/deployment/docker-compose/go/go.sum ./examples/deployment/docker-compose/go/
WORKDIR /src/examples/deployment/docker-compose/go

# Download dependencies
RUN go mod download && go mod verify

# Copy source code
COPY examples/deployment/docker-compose/go/ ./

# Build the application for the image's platform
RUN CGO_ENABLED=0 GOOS=linux go build \
    -trimpath -ldflags='-w -s' \
    -o /build/agenkit-agent \
    ./cmd/agent

# ============================================================
# Runtime Stage
# ============================================================

# Alpine rather than scratch: the compose healthcheck runs `wget`, which
# scratch does not have.
FROM alpine:3

# Copy timezone data and SSL certificates
COPY --from=builder /usr/share/zoneinfo /usr/share/zoneinfo
COPY --from=builder /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/

# Copy the binary
COPY --from=builder /build/agenkit-agent /agenkit-agent

# Run as nobody
USER 65534:65534

# API (8000) and Prometheus metrics (8002)
EXPOSE 8000 8002

# Run the application
ENTRYPOINT ["/agenkit-agent"]
