# syntax=docker/dockerfile:1

# The React console is built here and embedded in the binary: the image ships no JavaScript runtime.
FROM --platform=$BUILDPLATFORM node:26.15.0-alpine3.24@sha256:5ad993aa6dbdfde1ee44f2e9d3cfba127e9985815965d4269b7ade77b54a8392 AS console
WORKDIR /src/console
COPY console/package.json console/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY console ./
COPY web/fonts ../web/fonts
RUN npm run build

# rust:1.99.1-alpine3.24: musl is the native target, so the binary is static.
FROM rust:1.99.1-alpine3.24@sha256:44819b27be4c97b0e4d7203bd2e02c4820f97700211b6a37fb4c246a2de59383 AS build
RUN apk add --no-cache musl-dev cmake
WORKDIR /src
ARG PROBE_FEATURES=
# Dependencies first, in their own layer, so that source changes rebuild fast.
COPY Cargo.toml Cargo.lock ./
RUN mkdir src && echo 'fn main() {}' > src/main.rs && touch src/lib.rs \
    && cargo build --release --locked --no-default-features --features "$PROBE_FEATURES" \
    && rm -rf src
COPY src ./src
COPY build.rs ./
COPY templates/admin ./templates/admin
COPY assets/admin ./assets/admin
COPY web/public-status ./web/public-status
COPY web/fonts ./web/fonts
COPY --from=console /src/console/dist ./console/dist
ARG STATUS_PAGE_COLLECTOR_IMAGE=ghcr.io/twtcloud/status-page:main
ARG VERSION
RUN if [ -n "$VERSION" ]; then export STATUS_PAGE_BUILD_VERSION="$VERSION"; fi \
    && touch src/main.rs src/lib.rs \
    && cargo build --release --locked --no-default-features --features "$PROBE_FEATURES" \
    && test -x ./target/release/status-page
# The data directory must exist in the image, private to the runtime
# account, so that a new named volume inherits its owner and mode.
# Restrict the directories distroless otherwise makes writable.
RUN install -d -m 0755 /rootfs/home/nonroot /rootfs/tmp /rootfs/var/lib /rootfs/var/lock /rootfs/var/tmp \
        /rootfs/etc/status-page \
    && install -d -m 0700 -o 65532 -g 65532 /rootfs/var/lib/status-page

# gcr.io/distroless/static-debian13:nonroot (uid and gid 65532), no shell.
FROM gcr.io/distroless/static-debian13:nonroot@sha256:8ce6dd87e9823c5b48dcfb2c8604714ccb351ce59607327bcc4957448da279b5
ARG VERSION=dev
ARG REVISION=unknown
ARG SOURCE=
LABEL org.opencontainers.image.title="status-page" \
      org.opencontainers.image.description="Multi-organisation monitoring and status pages" \
      org.opencontainers.image.licenses="MIT OR Apache-2.0" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}" \
      org.opencontainers.image.source="${SOURCE}"
COPY --from=build /src/target/release/status-page /usr/local/bin/status-page
COPY LICENSE-MIT LICENSE-APACHE /usr/share/doc/status-page/
COPY --from=build /rootfs/ /
USER 65532:65532
ENV TMPDIR=/var/lib/status-page STATUS_PAGE_CHANNEL=test
VOLUME ["/var/lib/status-page"]
EXPOSE 8787 8788
HEALTHCHECK --interval=10s --timeout=5s CMD ["/usr/local/bin/status-page", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/status-page"]
CMD ["server"]
