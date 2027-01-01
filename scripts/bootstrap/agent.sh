#!/usr/bin/env sh
# knoshop 薄引导层：仅负责探测环境、定位/校验 knoshop-agent 并转发参数。
# 不包含任何业务逻辑；业务全部在 knoshop-agent 静态二进制中（纯 Rust）。
set -eu

log() { printf '::knoshop:log:%s:%s\n' "$1" "$2"; }

detect_arch() {
  case "$(uname -m 2>/dev/null || echo unknown)" in
    x86_64|amd64) echo x86_64 ;;
    aarch64|arm64) echo aarch64 ;;
    *) echo "$(uname -m 2>/dev/null || echo unknown)" ;;
  esac
}

detect_libc() {
  if ldd --version 2>&1 | head -n 1 | grep -qi musl; then
    echo musl
  elif [ -f /lib/ld-musl-"$(detect_arch)".so.1 ]; then
    echo musl
  else
    echo gnu
  fi
}

find_agent() {
  if [ -n "${KSHOP_AGENT_BIN:-}" ] && [ -x "$KSHOP_AGENT_BIN" ]; then
    printf '%s\n' "$KSHOP_AGENT_BIN"
    return 0
  fi
  # musl 静态二进制同时覆盖 glibc 与 musl，优先选用；无 musl 构建时再回退 gnu
  for candidate in \
    "$(command -v knoshop-agent 2>/dev/null || true)" \
    /usr/local/bin/knoshop-agent \
    "$HOME/.local/bin/knoshop-agent" \
    "$(dirname "$0")/../../dist/agent/knoshop-agent-$(detect_arch)-unknown-linux-musl" \
    "$(dirname "$0")/../../dist/agent/knoshop-agent-$(detect_arch)-unknown-linux-gnu"
  do
    if [ -n "$candidate" ] && [ -x "$candidate" ]; then
      printf '%s\n' "$candidate"
      return 0
    fi
  done
  return 1
}

if ! agent="$(find_agent)"; then
  log error "knoshop-agent 未安装：请由控制端重新下发（架构 $(detect_arch) / libc $(detect_libc)）"
  exit 2
fi

# 控制端指定了期望版本时做一次校验；版本不一致由控制端自动升级，不在薄引导层做更新逻辑。
if [ -n "${KSHOP_AGENT_VERSION:-}" ]; then
  current="$("$agent" version --json 2>/dev/null | sed -n 's/.*"version":"\([^"]*\)".*/\1/p' || true)"
  if [ -n "$current" ] && [ "$current" != "$KSHOP_AGENT_VERSION" ]; then
    log error "knoshop-agent 版本不一致：目标机 $current，期望 $KSHOP_AGENT_VERSION"
    exit 2
  fi
fi

extra=""
if [ -n "${KSHOP_PLAN_FILE:-}" ] && [ -f "$KSHOP_PLAN_FILE" ]; then
  extra="--plan $KSHOP_PLAN_FILE"
fi
# 薄层固定输出旧版文本协议，供 shell 调用方与作业流统一解析。
# shellcheck disable=SC2086
exec "$agent" --text-protocol $extra "$@"
