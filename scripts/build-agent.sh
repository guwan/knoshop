#!/usr/bin/env bash
# 构建 knoshop-agent 静态二进制（musl 一份覆盖 glibc/musl，支持 x86_64/aarch64）。
# 产物：dist/agent/knoshop-agent-<arch>-unknown-linux-musl + SHA256SUMS
set -Eeuo pipefail
cd "$(dirname "$0")/.."

VERSION="$(cargo metadata --no-deps --format-version 1 | sed -n 's/.*"version":"\([^"]*\)".*/\1/p' | head -1)"
OUT_DIR="dist/agent"
mkdir -p "$OUT_DIR"

for target in x86_64-unknown-linux-musl aarch64-unknown-linux-musl; do
  echo "building knoshop-agent $VERSION for $target ..."
  rustup target add "$target" >/dev/null 2>&1 || true
  # aarch64 交叉链接：优先 musl 交叉 gcc，否则用 Rust 自带 lld（无需额外安装交叉 gcc）
  if [ "$target" = "aarch64-unknown-linux-musl" ]; then
    if command -v aarch64-linux-musl-gcc >/dev/null 2>&1; then
      export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=aarch64-linux-musl-gcc
    else
      export CARGO_TARGET_AARCH64_UNKNOWN_LINUX_MUSL_LINKER=rust-lld
    fi
  fi
  CARGO_TARGET_DIR="${CARGO_TARGET_DIR:-target}" cargo build --release \
    --manifest-path agent/Cargo.toml --target "$target"
  src="target/$target/release/knoshop-agent"
  dst="$OUT_DIR/knoshop-agent-${target%%-*}-unknown-linux-musl"
  cp "$src" "$dst"
  chmod 0755 "$dst"
done

(cd "$OUT_DIR" && sha256sum knoshop-agent-* > SHA256SUMS)
printf '{"version":"%s","targets":["x86_64-unknown-linux-musl","aarch64-unknown-linux-musl"],"dir":"%s"}\n' "$VERSION" "$OUT_DIR"
