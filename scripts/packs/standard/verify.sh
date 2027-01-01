#!/usr/bin/env bash
set -Eeuo pipefail

# BEGIN knoshop-agent-client
# ---------- knoshop-agent 薄客户端（POSIX sh，由 scripts/lib/sync.sh 同步嵌入） ----------
# 仅负责定位静态 agent 二进制并转发调用；不含任何业务逻辑。
# ksh_agent_call：输出统一协议（--text-protocol），用于作业流；
# ksh_agent_query：输出纯数据（无事件前缀），用于 shell 变量捕获。

ksh_agent_bin() {
  for _ka_candidate in \
    "$(command -v knoshop-agent 2>/dev/null || true)" \
    /usr/local/bin/knoshop-agent \
    "$HOME/.local/bin/knoshop-agent" \
    "${KSHOP_AGENT_BIN:-}"
  do
    if [ -n "$_ka_candidate" ] && [ -x "$_ka_candidate" ]; then
      printf '%s\n' "$_ka_candidate"
      return 0
    fi
  done
  return 1
}

ksh_agent_call() {
  _ka_bin="$(ksh_agent_bin)" || { printf 'knoshop-agent 未安装，请由控制端下发\n' >&2; return 2; }
  if [ -n "${KSHOP_PLAN_FILE:-}" ]; then
    "$_ka_bin" --text-protocol --plan "$KSHOP_PLAN_FILE" "$@"
  else
    "$_ka_bin" --text-protocol "$@"
  fi
}

ksh_agent_query() {
  _ka_bin="$(ksh_agent_bin)" || return 2
  "$_ka_bin" "$@"
}
# END knoshop-agent-client

# 验证标准服务包安装结果。版本从 KSHOP_PLAN_FILE 读取。
: "${KSHOP_PLAN_FILE:?KSHOP_PLAN_FILE is required}"

plan_item() {
  ksh_agent_query pack get --plan "$KSHOP_PLAN_FILE" --key "$1" --field version
}

failed=0
check() {
  local name="$1"
  local expected="$2"
  local binary="$3"
  if ! command -v "$binary" >/dev/null 2>&1; then
    printf '::knoshop:log:error:%s is missing\n' "$name"
    failed=1
    return
  fi
  local actual
  actual="$("$binary" --version 2>&1 | head -n 1 || true)"
  if [ -n "$expected" ] && [[ "$actual" != *"$expected"* ]]; then
    printf '::knoshop:log:warn:%s expected %s, got %s\n' "$name" "$expected" "$actual"
  else
    printf '::knoshop:log:info:%s ok: %s\n' "$name" "$actual"
  fi
}

check nginx "$(plan_item nginx)" nginx
check node "$(plan_item node)" node
check npm "$(plan_item node)" npm
check java "$(plan_item java)" java
check git "$(plan_item git)" git

if [ "$failed" -ne 0 ]; then
  printf '::knoshop:log:error:verification failed\n'
  exit 1
fi
printf '::knoshop:log:info:verification passed\n'
