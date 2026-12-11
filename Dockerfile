# syntax=docker/dockerfile:1

# rust:1.99.1-alpine3.24: musl is the native target, so the binary is static.
FROM rust:1.99.1-alpine3.24@sha256:44819b27be4c97b0e4d7203bd2e02c4820f97700211b6a37fb4c246a2de59383 AS build
RUN apk add --no-cache musl-dev
WORKDIR /src
# Dependencies first, in their own layer, so that source changes rebuild fast.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs \
    && cargo build --release --locked \
    && rm -rf src
COPY src ./src
RUN touch src/main.rs src/lib.rs \
    && cargo build --release --locked \
    && ./target/release/status-page 2>/dev/null; test $? -eq 2
# The data directory must exist in the image, private to the runtime
# account, so that a new named volume inherits its owner and mode.
RUN install -d -m 0700 /rootfs/var/lib/status-page

# gcr.io/distroless/static-debian13:nonroot (uid and gid 65532), no shell.
FROM gcr.io/distroless/static-debian13:nonroot@sha256:8ce6dd87e9823c5b48dcfb2c8604714ccb351ce59607327bcc4957448da279b5
ARG VERSION=dev
ARG REVISION=unknown
ARG SOURCE=
LABEL org.opencontainers.image.title="status-page" \
      org.opencontainers.image.description="Multi-tenant status page collector and read-only JSON server" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}" \
      org.opencontainers.image.source="${SOURCE}"
COPY --from=build /src/target/release/status-page /usr/local/bin/status-page
COPY web/index.html web/status.js web/status-config.js web/style.css /usr/share/status-page/web/
COPY web/fonts /usr/share/status-page/web/fonts/
COPY LICENSE-MIT LICENSE-APACHE /usr/share/doc/status-page/
# Copy the parent: a copied directory keeps its mode, while a destination
# created by COPY would get 0755.
COPY --from=build --chown=65532:65532 /rootfs/var/lib/ /var/lib/
USER 65532:65532
VOLUME ["/var/lib/status-page"]
EXPOSE 8787
# Ready when a collection pass ran recently and the current JSON is fresh;
# reads the health file in the shared data volume.
HEALTHCHECK --interval=60s --timeout=5s --start-period=120s --retries=3 \
    CMD ["/usr/local/bin/status-page", "health"]
ENTRYPOINT ["/usr/local/bin/status-page"]
CMD ["serve"]
