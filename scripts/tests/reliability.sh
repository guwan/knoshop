#!/usr/bin/env bash
# 执行可靠性自检：回滚日志逆序回放、文件恢复、新增包卸载与回滚脚本生成。
set -Eeuo pipefail

ROOT="$(cd "$(dirname "$0")/../.." && pwd)"
cd "$ROOT"

fail() { printf '[reliability] FAIL: %s\n' "$*" >&2; exit 1; }
ok()   { printf '[reliability] ok: %s\n' "$*"; }

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

# 提供最小调用方上下文后直接加载共享回滚库
export ROLLBACK_JOURNAL="$TMP/journal"
export DRY_RUN=0
log_info() { printf 'INFO %s\n' "$*"; }
log_warn() { printf 'WARN %s\n' "$*"; }
ksh_cap_pkg_remove() { printf 'removed-package:%s\n' "$1" >> "$TMP/actions"; }
# shellcheck disable=SC1091
. scripts/lib/rollback.sh

# 构造执行前备份与执行中新增文件
printf 'original-config' > "$TMP/backup.cfg"
printf 'new-config' > "$TMP/target.cfg"
printf 'new-binary' > "$TMP/new-binary"
mkdir -p "$TMP/dir"

PROTOCOL="$({
  record_rollback file "$TMP/target.cfg" "$TMP/backup.cfg"
  record_rollback file "$TMP/new-binary" ""
  record_rollback package "nginx" ""
  record_rollback npm_global "pnpm" ""
})"

printf '%s\n' "$PROTOCOL" | grep -Fq '::knoshop:rollback:file|' || fail "rollback protocol not emitted"
ok "rollback journal records emitted"

rollback_steps
[ "$(cat "$TMP/target.cfg")" = "original-config" ] || fail "file backup not restored"
[ ! -e "$TMP/new-binary" ] || fail "newly created file not removed"
grep -q 'removed-package:nginx' "$TMP/actions" || fail "package removal not invoked"
ok "reverse rollback restores files and removes new artifacts"

# 记录重放应产生幂等日志且不会在 dry-run 下写日志
: > "$TMP/journal"
DRY_RUN=1 record_rollback file "$TMP/dir/x" ""
[ ! -s "$TMP/journal" ] || fail "dry-run wrote to rollback journal"
ok "dry-run does not mutate rollback journal"

printf '[reliability] ALL PASSED\n'
