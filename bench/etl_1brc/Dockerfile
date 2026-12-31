# Multi-stage image for B-2373 caged container benchmarks (caiman_etl_1brc + rust_ref + go_ref).
# Build from repository root:
#   docker build -f bench/etl_1brc/Dockerfile -t caiman-etl:local .

FROM caiman-vm:local AS caiman-builder
USER root
ENV CARGO_TARGET_DIR=/tmp/cargo_target
WORKDIR /src
COPY prototype /src/prototype
COPY std /src/std
COPY runtime /src/runtime
COPY tools /src/tools
COPY bench/etl_1brc/caiman_etl_1brc.cm /src/bench/etl_1brc/caiman_etl_1brc.cm
COPY bench/etl_1brc/rust_ref /src/bench/etl_1brc/rust_ref

RUN cargo build --release --manifest-path /src/prototype/Cargo.toml -j 3 \
    && /tmp/cargo_target/release/caiman-proto --from-mir --emit-c /src/bench/etl_1brc/caiman_etl_1brc.cm > /tmp/caiman_etl_1brc.c \
    && gcc -O2 -ffp-contract=off -lm -pthread -o /tmp/caiman_etl_1brc /tmp/caiman_etl_1brc.c \
    && cargo build --release --manifest-path /src/bench/etl_1brc/rust_ref/Cargo.toml -j 3

FROM golang:1.27.4 AS go-builder
USER root
WORKDIR /src
COPY bench/etl_1brc/go_ref /src/go_ref
RUN cd /src/go_ref && CGO_ENABLED=0 go build -o /tmp/go_ref .

FROM caiman-vm:local
USER root
COPY --from=caiman-builder /tmp/caiman_etl_1brc /usr/local/bin/caiman_etl_1brc
COPY --from=caiman-builder /tmp/cargo_target/release/etl_1brc_rust_ref /usr/local/bin/rust_ref
COPY --from=go-builder /tmp/go_ref /usr/local/bin/go_ref
COPY bench/etl_1brc/docker-entrypoint.sh /usr/local/bin/etl-entrypoint.sh
RUN chmod 755 /usr/local/bin/caiman_etl_1brc /usr/local/bin/rust_ref /usr/local/bin/go_ref /usr/local/bin/etl-entrypoint.sh

ENTRYPOINT ["/usr/local/bin/etl-entrypoint.sh"]
