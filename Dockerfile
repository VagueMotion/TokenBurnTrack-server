FROM rust:1.100-alpine AS build
WORKDIR /src
COPY Cargo.toml Cargo.lock ./
# Dependencies in their own layer, so a source change does not rebuild SQLite.
RUN mkdir src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs \
    && cargo build --release --locked && rm -r src
COPY src src
COPY web web
RUN touch src/main.rs src/lib.rs && cargo build --release --locked \
    && cp target/release/tbt-sync-server /tbt-sync-server \
    && mkdir -p /out/data && chmod 2770 /out/data

# The binary is static, so the image holds nothing else.
FROM scratch
COPY --from=build /tbt-sync-server /tbt-sync-server
COPY --from=build --chown=10001:10001 /out/ /
USER 10001:10001
VOLUME /data
EXPOSE 12847
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s CMD ["/tbt-sync-server", "healthcheck"]
ENTRYPOINT ["/tbt-sync-server"]
