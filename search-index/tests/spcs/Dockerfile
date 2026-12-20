# Load-test image for Snowpark Container Services. Build from the repository root:
# docker build --platform linux/amd64 -f search-index/tests/spcs/Dockerfile -t mail-index-bench .
FROM rust:1.94-bookworm AS build
WORKDIR /build
COPY search-index/ .
RUN cargo build --locked --release --bin mail-index

FROM python:3.12-slim-bookworm
COPY --from=build /build/target/release/mail-index /bench/target/release/mail-index
COPY search-index/tests/bench.py search-index/tests/service_load.py /bench/tests/
COPY search-index/tests/spcs/run.sh /bench/run.sh
ENV PYTHONDONTWRITEBYTECODE=1
ENTRYPOINT ["/bin/sh", "/bench/run.sh"]
