FROM busybox:1.38.0 AS data
RUN mkdir -p /out/data && chmod 2770 /out/data

# The binary is static, so the image holds nothing else.
FROM scratch
COPY --chmod=755 dist/tbt-sync-server /tbt-sync-server
COPY --from=data --chown=10001:10001 /out/ /
VOLUME /data
EXPOSE 12847
HEALTHCHECK --interval=30s --timeout=5s --start-period=5s CMD ["/tbt-sync-server", "healthcheck"]
ENTRYPOINT ["/tbt-sync-server"]
