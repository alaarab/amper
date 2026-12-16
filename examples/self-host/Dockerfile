FROM rust:1.100-bookworm AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY crates crates
COPY LICENSE-APACHE LICENSE-MIT README.md ./
ARG CARGO_BUILD_JOBS=3
RUN cargo build --locked --release -p amper_accounts --features service -p amper_lobby

COPY examples/self-host/check-server.sh examples/self-host/
RUN bash examples/self-host/check-server.sh
RUN cargo build --locked --release -p amper_server --no-default-features && strip target/release/amper_server

FROM debian:bookworm-slim
COPY --from=build /src/target/release/amper_accounts /src/target/release/amper_lobby /src/target/release/amper_server /usr/local/bin/
USER 65534:65534
CMD ["amper_accounts"]
