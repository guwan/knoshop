# BEGIN knoshop-rollback (managed by scripts/lib/sync.sh; do not edit inline)
# ---------- knoshop install transaction rollback journal (POSIX-compatible bash) ----------
# 依赖调用方定义：ROLLBACK_JOURNAL / DRY_RUN / log_info / log_warn / ksh_cap_pkg_remove。
# 每条日志格式：kind|target|backup，kind = file | package | npm_global。

record_rollback() {
  local kind="$1" target="$2" backup="${3:-}"
  [ "${DRY_RUN:-0}" = "1" ] && return 0
  mkdir -p "$(dirname "$ROLLBACK_JOURNAL")"
  printf '%s|%s|%s\n' "$kind" "$target" "$backup" >> "$ROLLBACK_JOURNAL"
  printf '::knoshop:rollback:%s|%s|%s\n' "$kind" "$target" "$backup"
}

rollback_line() {
  local line="$1" kind target backup rest
  [ -n "$line" ] || return 0
  kind="${line%%|*}"
  rest="${line#*|}"
  target="${rest%%|*}"
  backup="${rest#*|}"
  case "$kind" in
    file)
      if [ -n "$backup" ] && [ -e "$backup" ]; then
        mkdir -p "$(dirname "$target")"
        cp -a "$backup" "$target" || log_warn "rollback restore failed: $target"
        log_info "restored $target from $backup"
      elif [ -n "$target" ]; then
        rm -rf -- "$target" || log_warn "rollback remove failed: $target"
        log_info "removed newly created $target"
      fi
      ;;
    package)
      if [ -n "$target" ]; then
        ksh_cap_pkg_remove "$target" || log_warn "rollback package remove failed: $target"
        log_info "removed newly installed package $target"
      fi
      ;;
    npm_global)
      if [ -n "$target" ] && command -v npm >/dev/null 2>&1; then
        npm uninstall -g --prefix /usr/local "$target" || log_warn "rollback npm uninstall failed: $target"
        log_info "removed newly installed npm package $target"
      fi
      ;;
  esac
}

rollback_steps() {
  [ -f "$ROLLBACK_JOURNAL" ] || return 0
  log_warn "install failed; rolling back recorded changes"
  local line
  if command -v tac >/dev/null 2>&1; then
    while IFS= read -r line; do rollback_line "$line"; done < <(tac "$ROLLBACK_JOURNAL")
  else
    while IFS= read -r line; do rollback_line "$line"; done < <(awk '{a[NR]=$0} END {for (i=NR;i>=1;i--) print a[i]}' "$ROLLBACK_JOURNAL")
  fi
  log_warn "rollback finished"
}
# END knoshop-rollback
