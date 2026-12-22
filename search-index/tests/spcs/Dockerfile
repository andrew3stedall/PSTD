# Load-test image for Snowpark Container Services. Build from the repository root:
# docker build --platform linux/amd64 -f search-index/tests/spcs/Dockerfile -t mail-index-bench .
FROM rust:1.94-bookworm AS build
WORKDIR /build
COPY search-index/ .
RUN cargo build --locked --release --bin mail-index --example gen_corpus \
  && cc -O2 -shared -fPIC -o target/release/slow_read.so tests/slow_read.c

FROM python:3.12-slim-bookworm
COPY --from=build /build/target/release/mail-index /bench/target/release/mail-index
COPY --from=build /build/target/release/examples/gen_corpus /bench/target/release/examples/gen_corpus
COPY --from=build /build/target/release/slow_read.so /bench/target/release/slow_read.so
COPY search-index/tests/bench.py search-index/tests/service_load.py search-index/tests/service_offered.py search-index/tests/find_all.py /bench/tests/
COPY search-index/tests/spcs/run.sh search-index/tests/spcs/probe.sh search-index/tests/spcs/serve.sh search-index/tests/spcs/remote.sh search-index/tests/spcs/volume.sh /bench/
COPY search-index/tests/spcs/stage_probe.py search-index/tests/spcs/hydrate.py search-index/tests/spcs/relay.py search-index/tests/spcs/remote_load.py search-index/tests/spcs/volume_probe.py search-index/tests/spcs/large_index.py search-index/tests/spcs/disk_index.py search-index/tests/spcs/compare_index.py /bench/tests/
ENV PYTHONDONTWRITEBYTECODE=1
ENTRYPOINT ["/bin/sh", "/bench/run.sh"]
