FROM rust:alpine AS builder
RUN apk add --no-cache musl-dev
WORKDIR /app
COPY . .
RUN cargo build --release

FROM alpine:latest
COPY --from=builder /app/target/release/proxy-cuckoo /usr/local/bin/proxy-cuckoo
CMD ["proxy-cuckoo"]
