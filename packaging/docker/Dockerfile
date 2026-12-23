# Lodestar image (architecture §11): a static musl `lodestar` on distroless.
# Build context is the repository root:
#
#   docker buildx build -f packaging/docker/Dockerfile -t lodestar .
#   docker buildx build --platform linux/amd64,linux/arm64 -f packaging/docker/Dockerfile .
#
# Both stages that compile run on the *build* platform (--platform=
# $BUILDPLATFORM). The arm64 binary is cross-compiled with cargo-zigbuild,
# so nothing runs under QEMU, and the final stage only copies a file.

# ---- 1. Web UI -------------------------------------------------------------
# Node 22 (web/package.json: engines >= 22). The binary embeds web/build at
# compile time (crates/lodestar/build.rs), so this stage runs first. The
# build's `assets` step reads ../brand/source and writes ../packaging/icons,
# so web/ sits at the same depth as in the repository.
FROM --platform=$BUILDPLATFORM node:22-bookworm-slim@sha256:de170b39439eb0e5a3444ad7d60b015614a381e10fecae2e30ec9e735122f38d AS web
WORKDIR /src/web
COPY brand/source /src/brand/source
COPY web/package.json web/package-lock.json ./
RUN --mount=type=cache,target=/root/.npm \
    npm ci --no-audit --no-fund
COPY web/ ./
# The UI's version name is the package version plus this short SHA (web/scripts/build-version.mjs).
ARG REVISION=
RUN GITHUB_SHA="$REVISION" npm run build

# ---- 2. Rust binary --------------------------------------------------------
FROM --platform=$BUILDPLATFORM rust:1.100.1-bookworm@sha256:e8e9a26557403bec5a37ba8b0c3f57ec0992f984ade7dee820071ab418a86b85 AS build
ARG TARGETARCH
SHELL ["/bin/bash", "-o", "pipefail", "-c"]
# The image's toolchain is rust-toolchain.toml's exact version (INFRA-08): the
# tag above must equal its `channel`, which CI's `changes` job checks, and so
# must the RUSTUP_TOOLCHAIN below (kept in step by hand), so the image and the
# release packages build with one compiler.
# The release profile keeps line tables (Cargo.toml); the image drops them
# (~100 MB).
# Built without the `fixture` feature (`serve --fixture` test data), like every
# release artifact.
ENV RUSTUP_TOOLCHAIN=1.100.1 \
    CARGO_TERM_COLOR=never \
    CARGO_INCREMENTAL=0 \
    CARGO_PROFILE_RELEASE_DEBUG=false \
    CARGO_PROFILE_RELEASE_STRIP=symbols

# zig is the C compiler and linker for the musl targets (ring needs a C
# compiler). It comes from the PyPI `ziglang` wheel (a zip holding a static zig
# binary), checked against a pinned SHA-256. No apt or pip is needed.
# The download is tried again after any error, a cut TLS connection included.
ARG ZIG_WHEEL_AMD64=https://files.pythonhosted.org/packages/fe/6f/e1c380fe61db36cb464d5d4d18c557338812500986885373e2550d4ebf6b/ziglang-0.17.0-py3-none-manylinux_2_12_x86_64.manylinux2010_x86_64.musllinux_1_1_x86_64.whl
ARG ZIG_SHA256_AMD64=97079827064a7492cce5541ceb438ae8003ce1e54e399676da2d62fb7a5dc08b
ARG ZIG_WHEEL_ARM64=https://files.pythonhosted.org/packages/02/21/abee2f0524f54fe3e8783748b9df79bb07d4b955e6b465677d1cfbda335c/ziglang-0.17.0-py3-none-manylinux_2_17_aarch64.manylinux2014_aarch64.musllinux_1_1_aarch64.whl
ARG ZIG_SHA256_ARM64=d2804f94f54f7fcf8169f4b212a619ad688a4e2e6592e976f0cf2e58e2cd8af3
ARG BUILDARCH
RUN case "$BUILDARCH" in \
      amd64) url=$ZIG_WHEEL_AMD64; sha=$ZIG_SHA256_AMD64 ;; \
      arm64) url=$ZIG_WHEEL_ARM64; sha=$ZIG_SHA256_ARM64 ;; \
      *) echo "unsupported BUILDARCH: $BUILDARCH" >&2; exit 1 ;; \
    esac \
    && curl --fail --silent --show-error --location --retry 5 --retry-all-errors \
         --connect-timeout 30 --max-time 300 --output /tmp/ziglang.whl "$url" \
    && echo "$sha  /tmp/ziglang.whl" | sha256sum --check - \
    && unzip -q /tmp/ziglang.whl 'ziglang/*' -d /opt \
    && chmod +x /opt/ziglang/zig \
    && ln -s /opt/ziglang/zig /usr/local/bin/zig \
    && rm /tmp/ziglang.whl \
    && zig version

RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=private \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=private \
    CARGO_TARGET_DIR=/tmp/zigbuild-target cargo install --locked cargo-zigbuild@0.24.0

RUN rustup target add --toolchain "$RUSTUP_TOOLCHAIN" x86_64-unknown-linux-musl aarch64-unknown-linux-musl

WORKDIR /src
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY crates ./crates
COPY bench ./bench
COPY --from=web /src/web/build ./web/build

# The version the binary reports and the updater compares, and its channel
# (build.rs reads both from the environment); release.yml passes them, other
# builds leave them empty (`dev`, which never updates itself).
ARG LODESTAR_VERSION=
ARG LODESTAR_CHANNEL=
# The build date the binary reports (System page, the updater): the built
# commit's time in Unix seconds, which the cargo build below hands to build.rs
# as SOURCE_DATE_EPOCH. build.rs falls back to `git log`, but the build
# context has no .git, so release.yml passes it; unset, the date is unknown.
# The same commit gives the same value, so the build stays reproducible.
# Not named SOURCE_DATE_EPOCH itself: as a build-arg BuildKit would stamp
# every layer with it (costing the web stage its npm cache each commit), and
# set empty, clang (zig cc) refuses to compile the C dependencies.
ARG LODESTAR_BUILD_EPOCH

# The target dir is a cache mount, so the binary is copied out in the same RUN.
RUN --mount=type=cache,target=/usr/local/cargo/registry,sharing=private \
    --mount=type=cache,target=/usr/local/cargo/git,sharing=private \
    --mount=type=cache,target=/src/target,id=lodestar-target-${TARGETARCH} \
    case "$TARGETARCH" in \
      amd64) triple=x86_64-unknown-linux-musl ;; \
      arm64) triple=aarch64-unknown-linux-musl ;; \
      *) echo "unsupported TARGETARCH: $TARGETARCH" >&2; exit 1 ;; \
    esac \
    && if [ -n "$LODESTAR_BUILD_EPOCH" ]; then export SOURCE_DATE_EPOCH="$LODESTAR_BUILD_EPOCH"; fi \
    && cargo zigbuild --locked --release -p lodestar --bin lodestar --no-default-features --features web --target "$triple" \
    && install -D "target/$triple/release/lodestar" /out/lodestar \
    && install -d -m 0700 /out/data \
    && install -d -m 0700 /out/witness

# ---- 3. Runtime ------------------------------------------------------------
# distroless/static-debian12:nonroot, no shell. It starts as root (USER below)
# only so the binary can apply PUID/PGID: before it reads the config, binds a
# socket or starts a thread, it hands /data to PUID:PGID (default 65532,
# "nonroot") and drops root for good (crates/lodestar/src/privdrop.rs).
FROM gcr.io/distroless/static-debian12:nonroot@sha256:afa5c872c891853ca7fcf1f12c3edb23f7eeef36189728842dd51042ff57f7ab

ARG VERSION=dev
ARG REVISION=unknown
ARG CREATED=unknown
LABEL org.opencontainers.image.title="Lodestar" \
      org.opencontainers.image.description="A DHT crawler and torrent-metadata search engine" \
      org.opencontainers.image.source="https://github.com/dvortsis/lodestar-v2" \
      org.opencontainers.image.url="https://github.com/dvortsis/lodestar-v2" \
      org.opencontainers.image.licenses="AGPL-3.0-or-later" \
      org.opencontainers.image.version="${VERSION}" \
      org.opencontainers.image.revision="${REVISION}" \
      org.opencontainers.image.created="${CREATED}"

COPY --from=build /out/lodestar /lodestar
# An empty /data owned by nonroot: a new named volume copies this ownership,
# so the default PUID/PGID start without a chown. (Bind mounts keep the host's
# owner until the binary changes it.)
COPY --from=build --chown=65532:65532 /out/data /data
# The restart proof's witness (dht.safe_restart, CR-0d): in the container
# layer, outside /data, so restoring a backup of /data can't roll it back.
# The binary hands it to PUID:PGID like /data. Recreating the container
# (every image update) loses it: the first start after an update restores
# nothing, but it doesn't wait to sample (CR-0w), and it may re-ask nodes
# it had already sampled.
COPY --from=build --chown=65532:65532 /out/witness /var/lib/lodestar-witness

# 0.0.0.0 so the published port reaches it (config.rs: a SocketAddr);
# `lodestar healthcheck` probes 127.0.0.1 at the same port.
ENV LODESTAR_DATA_DIR=/data \
    LODESTAR_DHT_WITNESS_DIR=/var/lib/lodestar-witness \
    LODESTAR_HTTP_BIND=0.0.0.0:8090

# Root, so PUID/PGID can be applied; the binary drops it at once. `--user`
# (or compose `user:`) starts it unprivileged instead, which skips the drop.
USER 0:0

VOLUME /data
EXPOSE 8090/tcp 6881/udp 6881/tcp

# Exec form: there is no shell in this image. It runs as the image's user
# (root) and drops to PUID/PGID like the server; it needs no privilege.
HEALTHCHECK --interval=30s --timeout=5s --start-period=30s --retries=3 \
    CMD ["/lodestar", "healthcheck"]

ENTRYPOINT ["/lodestar"]
CMD ["serve"]
