# syntax=docker/dockerfile:1

# The React console is built here and embedded in the binary: the image ships no JavaScript runtime.
FROM --platform=$BUILDPLATFORM node:26.15.0-alpine3.24@sha256:5ad993aa6dbdfde1ee44f2e9d3cfba127e9985815965d4269b7ade77b54a8392 AS console
WORKDIR /src/console
COPY console/package.json console/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY console ./
COPY web/fonts ../web/fonts
RUN npm run build

# So is the public status page.
FROM --platform=$BUILDPLATFORM node:26.15.0-alpine3.24@sha256:5ad993aa6dbdfde1ee44f2e9d3cfba127e9985815965d4269b7ade77b54a8392 AS page
WORKDIR /src/web/public-status
COPY web/public-status/package.json web/public-status/package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY web/public-status ./
RUN npm run build

# rust:1.99.1-alpine3.24: musl is the native target, so the binary is static.
FROM rust:1.99.1-alpine3.24@sha256:44819b27be4c97b0e4d7203bd2e02c4820f97700211b6a37fb4c246a2de59383 AS build
RUN apk add --no-cache musl-dev cmake python3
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
COPY templates/public ./templates/public
COPY assets/admin ./assets/admin
COPY web/public-status ./web/public-status
COPY --from=page /src/web/public-status/dist ./web/public-status/dist
COPY web/fonts ./web/fonts
COPY --from=console /src/console/dist ./console/dist
COPY console/src/assets/fonts/OFL-jetbrainsmono.txt ./console/src/assets/fonts/
COPY packaging/third-party-notices.py ./packaging/
COPY packaging/notices ./packaging/notices
RUN python3 packaging/third-party-notices.py /third-party "$PROBE_FEATURES"
ARG TWT_STATUS_COLLECTOR_IMAGE=ghcr.io/twtcloud/twt-status:main
ARG VERSION
ARG REVISION
# The console links to this source. A modified version names its own repository.
ARG SOURCE
RUN if [ -n "$VERSION" ]; then export TWT_STATUS_BUILD_VERSION="$VERSION"; fi \
    && if [ -n "$SOURCE" ]; then export TWT_STATUS_SOURCE_URL="$SOURCE${REVISION:+/tree/$REVISION}"; fi \
    && touch src/main.rs src/lib.rs \
    && cargo build --release --locked --no-default-features --features "$PROBE_FEATURES" \
    && test -x ./target/release/twt-status
# The data directory must exist in the image, private to the runtime
# account, so that a new named volume inherits its owner and mode.
# Containers created up to 1.3.0 start the program and mount their volume by the former name.
# Restrict the directories distroless otherwise makes writable.
RUN install -d -m 0755 /rootfs/home/nonroot /rootfs/tmp /rootfs/var/lib /rootfs/var/lock /rootfs/var/tmp \
        /rootfs/etc/twt-status \
    && install -d -m 0700 -o 65532 -g 65532 /rootfs/var/lib/twt-status /rootfs/var/lib/status-page \
    && install -d -m 0755 /rootfs/usr/local/bin \
    && ln -s twt-status /rootfs/usr/local/bin/status-page

# gcr.io/distroless/static-debian13:nonroot (uid and gid 65532), no shell.
FROM gcr.io/distroless/static-debian13:nonroot@sha256:8ce6dd87e9823c5b48dcfb2c8604714ccb351ce59607327bcc4957448da279b5
ARG VERSION=dev
ARG REVISION=unknown
ARG SOURCE=
LABEL org.opencontainers.image.title="twt-status" \
      org.opencontainers.image.description="Multi-organisation monitoring and status pages" \
      org.opencontainers.image.licenses="AGPL-3.0-only" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}" \
      org.opencontainers.image.source="${SOURCE}"
COPY --from=build /src/target/release/twt-status /usr/local/bin/twt-status
COPY LICENSE LICENSE_ADDITIONAL_TERMS web/public-status/LICENSE-widget /usr/share/doc/twt-status/
COPY --from=build /third-party /usr/share/doc/twt-status/third-party
COPY --from=build /rootfs/ /
USER 65532:65532
ENV TMPDIR=/var/lib/twt-status TWT_STATUS_CHANNEL=test
VOLUME ["/var/lib/twt-status"]
EXPOSE 8787 8788
HEALTHCHECK --interval=10s --timeout=5s CMD ["/usr/local/bin/twt-status", "healthcheck"]
ENTRYPOINT ["/usr/local/bin/twt-status"]
CMD ["server"]
