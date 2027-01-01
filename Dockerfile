# Build Quantforge
FROM rust:1-bookworm AS builder

WORKDIR /app

# Install required build dependencies
RUN apt-get update && \
    apt-get install -y \
    pkg-config \
    libssl-dev \
    build-essential \
    && rm -rf /var/lib/apt/lists/*

# Copy project
COPY . .

# Compile Quantforge
RUN cargo build --release --bin quantforge-agent

# Production image
FROM debian:bookworm-slim

WORKDIR /app

# Install runtime certificates
RUN apt-get update && \
    apt-get install -y ca-certificates && \
    rm -rf /var/lib/apt/lists/*

# Copy executable
COPY --from=builder \
    /app/target/release/quantforge-agent \
    /usr/local/bin/quantforge-agent

# Start Quantforge
CMD ["/usr/local/bin/quantforge-agent", "--serve"]