# Stage 1: Build
FROM rust:1.91-alpine AS builder

# Build phase dependencies
RUN apk add openssl-dev openssl-libs-static musl-dev libgcrypt-static

WORKDIR /app

COPY Cargo.toml Cargo.lock ./
COPY . .

RUN cargo build --release

# Clean-up
RUN find ./target/release -maxdepth 1 -type d -not -name "release" -exec rm -rf {} +

# Stage 2: Runtime
FROM scratch

COPY --from=builder /app/target/release/proxy-cuckoo /usr/local/bin/proxy-cuckoo

# CA certificates, in case of need
COPY --from=builder /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/

ENTRYPOINT ["proxy-cuckoo"]
