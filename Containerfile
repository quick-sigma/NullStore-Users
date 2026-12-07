# Build multi-stage: toolchain efimera, runtime scratch sin shell ni libc.
# El binario de Alpine es estatico (musl), apto para scratch.
FROM docker.io/library/rust:1.99-alpine AS builder
WORKDIR /build
COPY Cargo.toml Cargo.lock ./
COPY src ./src
RUN cargo build --release --locked

FROM scratch
COPY --from=builder /build/target/release/nullstore-users /nullstore-users
# Usuario numerico sin root; scratch no trae /etc/passwd.
USER 10001:10001
EXPOSE 3000
ENTRYPOINT ["/nullstore-users"]
