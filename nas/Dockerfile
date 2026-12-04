FROM --platform=$BUILDPLATFORM node:22-bookworm-slim AS frontend
WORKDIR /frontend
COPY package.json package-lock.json ./
RUN npm ci --include=dev
COPY index.html vite.config.ts tsconfig*.json ./
COPY src/ src/
COPY public/ public/
COPY website/dit-pro-negative.svg website/
RUN npm run build

FROM --platform=$BUILDPLATFORM rust:1.93.1-bookworm AS toolchain
ARG BUILDARCH
ARG TARGETARCH
WORKDIR /build
RUN set -eu; \
    case "$TARGETARCH" in amd64) arch=x86_64; compiler=gcc-x86-64-linux-gnu ;; arm64) arch=aarch64; compiler=gcc-aarch64-linux-gnu ;; *) exit 1 ;; esac; \
    echo "$arch" > /build-arch; \
    if [ "$BUILDARCH" != "$TARGETARCH" ]; then \
      apt-get update && apt-get install -y --no-install-recommends "$compiler" "libc6-dev-$TARGETARCH-cross"; \
      rustup target add "$arch-unknown-linux-gnu"; \
    fi

FROM toolchain AS build
COPY Cargo.toml Cargo.lock rust-toolchain.toml ./
COPY src-tauri/Cargo.toml src-tauri/build.rs src-tauri/
COPY src-tauri/src/ src-tauri/src/
RUN set -eu; \
    arch=$(cat /build-arch); \
    if [ "$BUILDARCH" != "$TARGETARCH" ]; then \
      export TARGET_CC="$arch-linux-gnu-gcc" TARGET_AR="$arch-linux-gnu-ar"; \
      case "$TARGETARCH" in \
        amd64) export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_LINKER="$TARGET_CC" ;; \
        arm64) export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_GNU_LINKER="$TARGET_CC" ;; \
      esac; \
    fi; \
    cargo build --locked --release --target "$arch-unknown-linux-gnu" -p dit-pro --no-default-features --features nas --bin dit-nas; \
    cp "target/$arch-unknown-linux-gnu/release/dit-nas" /dit-nas

FROM python:3.12-slim-bookworm
LABEL org.opencontainers.image.version="2.0.0"
RUN apt-get update && apt-get install -y --no-install-recommends fonts-liberation fonts-wqy-microhei && \
    rm -rf /var/lib/apt/lists/* && \
    groupadd -g 10001 dit && useradd -u 10001 -g dit --no-create-home dit
COPY --from=build /dit-nas /usr/local/bin/dit-nas
WORKDIR /app
COPY nas/server.py nas/presets.py nas/desktop_api.py nas/nas_readouts.py ./
COPY --from=frontend /frontend/dist/ desktop-dist/
ENV PYTHONDONTWRITEBYTECODE=1 PYTHONUNBUFFERED=1
USER 10001:10001
EXPOSE 8080
HEALTHCHECK --interval=30s --timeout=4s --start-period=8s CMD ["python", "-c", "import urllib.request; urllib.request.urlopen('http://127.0.0.1:8080/health', timeout=2).close()"]
ENTRYPOINT ["python", "/app/server.py"]
