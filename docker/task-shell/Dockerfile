# syntax=docker/dockerfile:1.7
FROM rust:1.98-bookworm AS rust-base
WORKDIR /build
RUN apt-get update && apt-get install -y --no-install-recommends libclang-dev \
    && rm -rf /var/lib/apt/lists/*
ENV CARGO_TARGET_DIR=/build/native/target \
    CARGO_BUILD_BUILD_DIR=/build/native/target \
    CARGO_INCREMENTAL=0
COPY .cargo ./.cargo
COPY native ./native
# gateway embeds the offline price seed via include_str! out of src/pricing.
COPY src/pricing ./src/pricing
COPY install.sh install.ps1 ./

# node-free-runtime 只需要 multicc-gateway 和 multicc-writer 两个二进制，
# 不需要编译 webrtc/remote/cdpd/desktop-agent 等整个 workspace。
FROM rust-base AS rust-build-node-free
RUN --mount=type=cache,id=multicc-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=multicc-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=multicc-rust-target-node-free,target=/build/native/target \
    cargo build --locked --release --manifest-path native/Cargo.toml \
      -p multicc-gateway --bin multicc-gateway \
      -p multicc-writer-launcher --bin multicc-writer \
    && mkdir -p /out \
    && cp /build/native/target/release/multicc-gateway /build/native/target/release/multicc-writer /out/

# clean-install 只需要打包 standalone 所需的 6 个原生二进制。
FROM rust-base AS rust-build-clean-install
RUN --mount=type=cache,id=multicc-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=multicc-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=multicc-rust-target-clean-install,target=/build/native/target \
    cargo build --locked --release --manifest-path native/Cargo.toml \
      -p multicc-gateway --bin multicc-gateway --bin multicc-standalone \
      -p multicc-core --bin restart-supervisor \
      -p multicc-writer-launcher --bin multicc-writer \
      -p multicc-remote --bin multicc-remote \
      -p multicc-cdpd --bin multicc-cdpd \
    && mkdir -p /out \
    && cp \
      /build/native/target/release/multicc-standalone \
      /build/native/target/release/multicc-writer \
      /build/native/target/release/multicc-remote \
      /build/native/target/release/multicc-cdpd \
      /build/native/target/release/multicc-gateway \
      /build/native/target/release/restart-supervisor \
      /out/

FROM rust-base AS rust-build
RUN --mount=type=cache,id=multicc-cargo-registry,target=/usr/local/cargo/registry \
    --mount=type=cache,id=multicc-cargo-git,target=/usr/local/cargo/git \
    --mount=type=cache,id=multicc-rust-target-workspace,target=/build/native/target \
    cargo build --locked --release --workspace --manifest-path native/Cargo.toml \
    && mkdir -p /out \
    && cp /build/native/target/release/multicc-remote \
      /build/native/target/release/multicc-cdpd \
      /build/native/target/release/multicc-gateway \
      /build/native/target/release/multicc-writer \
      /build/native/target/release/restart-supervisor \
      /out/ \
    && if [ -f /build/native/target/release/libmulticc_addon.so ]; then \
      cp /build/native/target/release/libmulticc_addon.so /out/; fi

# Node-free runtime: only the two Rust executables and the system CA store (rustls
# reads it for outbound TLS). Nothing in this image provides Node, and the front
# door runs with `serve --no-node`: it never spawns a child. Whatever it cannot
# serve without Node answers 503 `node_runtime_absent` — every forwarded route,
# and every native route that needs the authentication snapshot Node still owns
# (docs/gateway.md §8.1). The full feature set still needs `--node`, which only a
# Node-carrying image can offer.
FROM debian:bookworm-slim AS node-free-runtime
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --create-home --home-dir /var/lib/multicc --shell /bin/false multicc
COPY --from=rust-build-node-free /out/multicc-gateway /usr/local/bin/multicc-gateway
COPY --from=rust-build-node-free /out/multicc-writer /usr/local/bin/multicc-writer
COPY scripts/smoke-no-node-gateway.sh /usr/local/lib/multicc/smoke-no-node-gateway.sh
# Exit codes are the binaries' own documented contract: gateway with no
# arguments prints usage and exits 2; writer with no arguments exits 64 (EX_USAGE).
# curl exists only for the smoke probe's HTTP checks and is purged again in the
# same layer, so the shipped image still has no HTTP client beyond the front door.
RUN set -eu; \
    if command -v node >/dev/null 2>&1; then echo "node-free runtime must not contain node" >&2; exit 1; fi; \
    if [ -e /usr/bin/node ] || [ -e /usr/local/bin/node ]; then echo "node-free runtime must not contain node" >&2; exit 1; fi; \
    multicc-gateway --version | grep -Eq '^multicc-gateway [0-9]+ [0-9]+\.[0-9]+\.[0-9]+$'; \
    multicc-gateway --help | grep -q 'multicc-gateway serve --cwd'; \
    code=0; multicc-gateway >/dev/null 2>&1 || code=$?; [ "$code" -eq 2 ]; \
    code=0; multicc-writer >/dev/null 2>&1 || code=$?; [ "$code" -eq 64 ]; \
    apt-get update && apt-get install -y --no-install-recommends curl; \
    sh /usr/local/lib/multicc/smoke-no-node-gateway.sh /usr/local/bin/multicc-gateway; \
    apt-get purge -y --auto-remove curl; \
    rm -rf /var/lib/apt/lists/*; \
    if command -v curl >/dev/null 2>&1; then echo "curl must not ship in the node-free runtime" >&2; exit 1; fi; \
    echo "node-free runtime smoke passed"; \
    multicc-gateway --version
WORKDIR /srv/multicc
# The service routes need a writable data root; the front door must not try to
# write next to its (root-owned) working directory when it runs as `multicc`.
ENV MULTICC_DATA_DIR=/var/lib/multicc/data
RUN mkdir -p /var/lib/multicc/data && chown -R multicc /var/lib/multicc
USER multicc
# Default command: serve with no Node child at all. `docker run <image>
# --version` still runs the front door; a full-featured start passes
# `serve --cwd ... --node <node>` from an image that carries Node.
ENTRYPOINT ["/usr/local/bin/multicc-gateway"]
CMD ["serve", "--cwd", "/srv/multicc", "--no-node"]

FROM node:22-bookworm-slim AS tools

# curl + tar + unzip are the only tools install.sh is allowed to need: it
# downloads the standalone package and unpacks it, nothing else.
RUN apt-get update && apt-get install -y --no-install-recommends \
    ca-certificates git curl unzip python3 make g++ chromium fonts-noto-cjk tini tmux openssl \
    && rm -rf /var/lib/apt/lists/*

# The clean-install driver uses build-time Node. The archive contains the
# native launcher and backend executables assembled from this Cargo build.
FROM tools AS clean-install
WORKDIR /candidate
COPY . .
COPY --from=rust-build-clean-install /out/multicc-standalone /tmp/multicc-standalone
COPY --from=rust-build-clean-install /out/multicc-writer /tmp/multicc-writer
COPY --from=rust-build-clean-install /out/multicc-remote /tmp/multicc-remote
COPY --from=rust-build-clean-install /out/multicc-cdpd /tmp/multicc-cdpd
COPY --from=rust-build-clean-install /out/multicc-gateway /tmp/multicc-gateway
COPY --from=rust-build-clean-install /out/restart-supervisor /tmp/restart-supervisor
RUN arch="$(uname -m)"; case "$arch" in x86_64) arch=x64 ;; aarch64) arch=arm64 ;; *) exit 1 ;; esac; \
    mkdir -p "native/prebuilt/linux-$arch" && \
    install -m 0755 /tmp/multicc-standalone /tmp/multicc-writer /tmp/multicc-remote /tmp/multicc-cdpd /tmp/multicc-gateway /tmp/restart-supervisor "native/prebuilt/linux-$arch/"
RUN chown -R node:node /candidate
USER node
ENV NODE_ENV=test ASR_LOCAL=off MULTICC_CHROME_BIN=/usr/bin/chromium
ENTRYPOINT ["/usr/bin/tini", "--"]
CMD ["node", "docker/task-shell/install-and-test.js"]

FROM tools AS regression
WORKDIR /opt/multicc
COPY package.json package-lock.json ./
RUN npm ci --no-audit --no-fund
COPY . .
COPY --from=rust-build /out/ /tmp/rust-out/
RUN arch="$(uname -m)"; case "$arch" in x86_64) arch=x64 ;; aarch64) arch=arm64 ;; *) exit 1 ;; esac; \
    mkdir -p "native/prebuilt/linux-$arch" && \
    if [ -f /tmp/rust-out/libmulticc_addon.so ]; then mv /tmp/rust-out/libmulticc_addon.so "native/prebuilt/linux-$arch/multicc_core.node"; fi && \
    install -m 0755 \
      /tmp/rust-out/multicc-remote \
      /tmp/rust-out/multicc-cdpd \
      /tmp/rust-out/multicc-gateway \
      /tmp/rust-out/restart-supervisor \
      /tmp/rust-out/multicc-writer \
      "native/prebuilt/linux-$arch/" && \
    rm -rf /tmp/rust-out
RUN chmod +x docker/task-shell/fake-codex.js \
    && mkdir -p /var/lib/multicc \
    && chown -R node:node /opt/multicc /var/lib/multicc
USER node
RUN git config --global user.name 'MultiCC Docker Lab' \
    && git config --global user.email 'lab@multicc.invalid' \
    && git config --global init.defaultBranch main
ENV NODE_ENV=test ASR_LOCAL=off MULTICC_CHROME_BIN=/usr/bin/chromium \
    MULTICC_DATA_DIR=/var/lib/multicc/data \
    MULTICC_MEMORY_ROOT=/var/lib/multicc/data/memories \
    MULTICC_ENV_FILE=/var/lib/multicc/lab.env \
    CODEX_CMD=/opt/multicc/docker/task-shell/fake-codex.js \
    CLAUDE_CMD=/nonexistent/claude CLAUDE_BIN=/nonexistent/claude \
    OPENCODE_CMD=/nonexistent/opencode QODER_CMD=/nonexistent/qoder
ENTRYPOINT ["/usr/bin/tini", "--"]
CMD ["node", "docker/task-shell/run-tests.js"]

# Command Code 实验实例：独立数据卷，不读取宿主账号、会话或密钥文件。
FROM tools AS command-code-runtime
WORKDIR /opt/command-code
COPY docker/command-code/package.json docker/command-code/package-lock.json ./
RUN npm ci --legacy-peer-deps --no-audit --no-fund \
    && /opt/command-code/node_modules/.bin/command-code --version

FROM regression AS command-code
USER root
COPY --from=command-code-runtime /opt/command-code /opt/command-code
ENV COMMAND_CODE_CMD=/opt/command-code/node_modules/.bin/command-code \
    CMD_LOCAL_ONLY=1 DO_NOT_TRACK=1 CODEX_CMD=/nonexistent/codex
WORKDIR /opt/multicc
USER node
CMD ["node", "docker/command-code/start.js"]
