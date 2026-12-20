# syntax=docker/dockerfile:1

# ---------------------------------------------------------------------------
# Build stage
# ---------------------------------------------------------------------------
FROM rust:1.94-bookworm AS builder

WORKDIR /build

# Install build dependencies
RUN apt-get update && apt-get install -y --no-install-recommends \
    pkg-config \
    libssl-dev \
    && rm -rf /var/lib/apt/lists/*

# Copy workspace manifests first for dependency caching
COPY Cargo.toml Cargo.lock ./
COPY crates/favetto-wire/Cargo.toml crates/favetto-wire/
COPY crates/favetto-core/Cargo.toml crates/favetto-core/
COPY crates/favetto-cron/Cargo.toml crates/favetto-cron/
COPY crates/favetto-providers/Cargo.toml crates/favetto-providers/
COPY crates/favetto-tui/Cargo.toml crates/favetto-tui/
COPY crates/favetto-mcp/Cargo.toml crates/favetto-mcp/
COPY crates/favetto/Cargo.toml crates/favetto/

# Create dummy source files to cache dependencies
RUN mkdir -p crates/favetto-wire/src crates/favetto-core/src crates/favetto-cron/src \
    crates/favetto-providers/src crates/favetto-tui/src crates/favetto-mcp/src crates/favetto/src && \
    echo "fn main() {}" > crates/favetto/src/main.rs && \
    echo "" > crates/favetto/src/lib.rs && \
    echo "" > crates/favetto-wire/src/lib.rs && \
    echo "" > crates/favetto-core/src/lib.rs && \
    echo "" > crates/favetto-cron/src/lib.rs && \
    echo "" > crates/favetto-providers/src/lib.rs && \
    echo "" > crates/favetto-tui/src/lib.rs && \
    echo "" > crates/favetto-mcp/src/lib.rs

# Build dependencies (this layer is cached unless Cargo.toml/lock changes)
RUN cargo build --locked --release --workspace || true

# Copy actual source code
COPY crates/ crates/

# Build the favetto binary
RUN touch crates/favetto/src/main.rs crates/favetto/src/lib.rs && \
    cargo build --locked --release -p favetto

# ---------------------------------------------------------------------------
# Runtime stage
# ---------------------------------------------------------------------------
FROM debian:bookworm-slim

# Install runtime dependencies
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates \
    git \
    openssh-client \
    && rm -rf /var/lib/apt/lists/*

# Create a non-root user
RUN groupadd -r favetto && useradd -r -g favetto -d /data -s /sbin/nologin favetto

# Copy the binary from the builder
COPY --from=builder /build/target/release/favetto /usr/local/bin/favetto

# Create directories for data and config
RUN mkdir -p /data /config /work && \
    chown -R favetto:favetto /data /config /work

USER favetto

ENV FAVETTO_DATA_DIR=/data \
    FAVetto_CONFIG=/config/config.toml \
    FAVETTO_TASKS_DIR=/config/tasks \
    RUST_LOG=favetto=info

VOLUME ["/data", "/config", "/work"]

EXPOSE 7878

ENTRYPOINT ["/usr/local/bin/favetto"]
CMD ["daemon"]
