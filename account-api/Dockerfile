FROM rust:1-bookworm AS build
WORKDIR /build/account-api
COPY --from=sync-source Cargo.toml /build/mcbrowser-sync/Cargo.toml
COPY --from=sync-source src/ /build/mcbrowser-sync/src/
COPY Cargo.toml Cargo.lock ./
COPY migrations/ migrations/
COPY src/ src/
RUN --mount=type=cache,target=/usr/local/cargo/registry --mount=type=cache,target=/build/account-api/target \
    cargo build --locked --release --jobs 3 && cp target/release/mcbrowser-accounts /accounts

FROM debian:bookworm-slim
COPY --from=build /etc/ssl/certs/ca-certificates.crt /etc/ssl/certs/ca-certificates.crt
COPY --from=build /accounts /usr/local/bin/accounts
USER 65532:65532
ENTRYPOINT ["/usr/local/bin/accounts"]
