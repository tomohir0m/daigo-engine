FROM rust:1-bookworm AS builder

WORKDIR /src
COPY Cargo.toml Cargo.lock ./
COPY src ./src

ARG CARGO_ARGS=""
RUN cargo build --release ${CARGO_ARGS}

FROM ubuntu:24.04

RUN apt-get update \
    && apt-get install -y --no-install-recommends gringo z3 ca-certificates \
    && rm -rf /var/lib/apt/lists/*

COPY --from=builder /src/target/release/daigo /usr/local/bin/daigo

WORKDIR /work
COPY packs ./packs
COPY schemas ./schemas

ENTRYPOINT ["daigo"]
CMD ["--help"]
