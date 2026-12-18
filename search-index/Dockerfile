FROM rust:1.94-bookworm AS build
WORKDIR /build
COPY search-index/ .
RUN cargo build --locked --release --bin mail-index

FROM debian:bookworm-slim
COPY --from=build /build/target/release/mail-index /usr/local/bin/
USER 65532:65532
ENTRYPOINT ["mail-index"]
CMD ["serve", "--root", "/index", "--state", "/state", "--socket", "/run/mail-index/search.sock"]
