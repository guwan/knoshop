# BEGIN knoshop-capabilities (managed by scripts/lib/sync.sh; do not edit inline)
# ---------- knoshop OS capability probe & unified package manager adapter (POSIX sh) ----------
# 设计原则：按实际能力（可执行文件/目录）探测，而不是按发行版名称堆叠分支。
# 统一 apt-get / dnf / yum / zypper / apk 的安装、卸载、刷新与候选版本查询。
# 本块由 scripts/lib/sync.sh 同步嵌入到各安装脚本中，避免运行时依赖外部文件。

export DEBIAN_FRONTEND=noninteractive
_kcap_bin=""

ksh_cap_detect_pkg() {
  case "${KSHOP_PKG_MANAGER:-}" in
    apt|dnf|yum|zypper|apk)
      _kcap_bin="${KSHOP_PKG_BIN:-}"
      if [ -z "$_kcap_bin" ]; then
        case "$KSHOP_PKG_MANAGER" in
          apt) _kcap_bin="apt-get" ;;
          *) _kcap_bin="$KSHOP_PKG_MANAGER" ;;
        esac
      fi
      command -v "$_kcap_bin" >/dev/null 2>&1 || return 1
      return 0
      ;;
    ""|unknown) ;;
    *)
      printf 'unsupported KSHOP_PKG_MANAGER: %s\n' "$KSHOP_PKG_MANAGER" >&2
      return 1
      ;;
  esac
  # dnf 优先于 yum（RHEL 8+ 的 yum 通常是 dnf 兼容链接）
  for _kcap_mgr in apt-get dnf yum zypper apk; do
    if command -v "$_kcap_mgr" >/dev/null 2>&1; then
      _kcap_bin="$_kcap_mgr"
      case "$_kcap_mgr" in
        apt-get) KSHOP_PKG_MANAGER="apt" ;;
        *) KSHOP_PKG_MANAGER="$_kcap_mgr" ;;
      esac
      return 0
    fi
  done
  KSHOP_PKG_MANAGER="unknown"
  _kcap_bin=""
  return 1
}

ksh_cap_run() {
  _kcap_seconds="$1"
  shift
  if [ "${KSHOP_DRY_RUN:-0}" = "1" ]; then
    printf '[dry-run] %s\n' "$*"
    return 0
  fi
  if [ -n "$_kcap_seconds" ] && command -v timeout >/dev/null 2>&1; then
    timeout --kill-after=10s "${_kcap_seconds}s" "$@"
  else
    "$@"
  fi
}

ksh_cap_pkg_update() {
  ksh_cap_detect_pkg || return 1
  case "$_kcap_bin" in
    apt-get) ksh_cap_run "${KSHOP_PKG_UPDATE_TIMEOUT:-600}" "$_kcap_bin" update -y ;;
    dnf)     ksh_cap_run "${KSHOP_PKG_UPDATE_TIMEOUT:-600}" "$_kcap_bin" makecache -y ;;
    yum)     ksh_cap_run "${KSHOP_PKG_UPDATE_TIMEOUT:-600}" "$_kcap_bin" makecache -y ;;
    zypper)  ksh_cap_run "${KSHOP_PKG_UPDATE_TIMEOUT:-600}" "$_kcap_bin" --non-interactive refresh ;;
    apk)     ksh_cap_run "${KSHOP_PKG_UPDATE_TIMEOUT:-600}" "$_kcap_bin" update ;;
    *) return 1 ;;
  esac
}

ksh_cap_pkg_install() {
  _kcap_pkg="$1"
  ksh_cap_detect_pkg || return 1
  case "$_kcap_bin" in
    apt-get) ksh_cap_run "${KSHOP_PKG_INSTALL_TIMEOUT:-900}" "$_kcap_bin" install -y --no-install-recommends "$_kcap_pkg" ;;
    # RHEL 9 系默认安装 curl-minimal，装 curl 会冲突；--allowerasing 允许替换冲突包
    dnf)     ksh_cap_run "${KSHOP_PKG_INSTALL_TIMEOUT:-900}" "$_kcap_bin" install -y --allowerasing "$_kcap_pkg" ;;
    yum)     ksh_cap_run "${KSHOP_PKG_INSTALL_TIMEOUT:-900}" "$_kcap_bin" install -y --allowerasing "$_kcap_pkg" ;;
    zypper)  ksh_cap_run "${KSHOP_PKG_INSTALL_TIMEOUT:-900}" "$_kcap_bin" --non-interactive install --no-recommends "$_kcap_pkg" ;;
    apk)     ksh_cap_run "${KSHOP_PKG_INSTALL_TIMEOUT:-900}" "$_kcap_bin" add --no-cache "$_kcap_pkg" ;;
    *) return 1 ;;
  esac
}

ksh_cap_pkg_remove() {
  _kcap_pkg="$1"
  ksh_cap_detect_pkg || return 1
  case "$_kcap_bin" in
    apt-get) ksh_cap_run "${KSHOP_PKG_REMOVE_TIMEOUT:-600}" "$_kcap_bin" remove -y "$_kcap_pkg" ;;
    dnf)     ksh_cap_run "${KSHOP_PKG_REMOVE_TIMEOUT:-600}" "$_kcap_bin" remove -y "$_kcap_pkg" ;;
    yum)     ksh_cap_run "${KSHOP_PKG_REMOVE_TIMEOUT:-600}" "$_kcap_bin" remove -y "$_kcap_pkg" ;;
    zypper)  ksh_cap_run "${KSHOP_PKG_REMOVE_TIMEOUT:-600}" "$_kcap_bin" --non-interactive remove "$_kcap_pkg" ;;
    apk)     ksh_cap_run "${KSHOP_PKG_REMOVE_TIMEOUT:-600}" "$_kcap_bin" del "$_kcap_pkg" ;;
    *) return 1 ;;
  esac
}

# 候选版本查询：仅用于预检与日志，不支持时返回空串而不报错。
ksh_cap_pkg_candidate() {
  _kcap_pkg="$1"
  ksh_cap_detect_pkg || return 0
  case "$_kcap_bin" in
    apt-get) apt-cache policy "$_kcap_pkg" 2>/dev/null | awk '/Candidate:/{print $2}' || true ;;
    dnf)     dnf repoquery --qf '%{version}' "$_kcap_pkg" 2>/dev/null | head -n 1 || true ;;
    yum)     yum info "$_kcap_pkg" 2>/dev/null | awk '/^Version/{print $3; exit}' || true ;;
    zypper)  zypper --non-interactive info "$_kcap_pkg" 2>/dev/null | awk '/^Version/{print $3; exit}' || true ;;
    apk)     apk info "$_kcap_pkg" 2>/dev/null | head -n 1 || true ;;
  esac
  return 0
}

# 执行前验证：按候选版本/已安装状态判断包是否可用，避免半安装。
ksh_cap_pkg_available() {
  _kcap_pkg="$1"
  ksh_cap_detect_pkg || return 1
  if [ -n "$(ksh_cap_pkg_candidate "$_kcap_pkg")" ]; then
    return 0
  fi
  command -v "$_kcap_pkg" >/dev/null 2>&1
}

# 组件名 -> 包名：按实际可用仓库候选解析，不按发行版硬编码。
# 用法：ksh_cap_pkg_for <component-key> <candidate1> [candidate2 ...]
ksh_cap_pkg_for() {
  _kcap_key="$1"
  shift
  _kcap_first=""
  for _kcap_candidate in "$@"; do
    [ -n "$_kcap_first" ] || _kcap_first="$_kcap_candidate"
    if ksh_cap_pkg_available "$_kcap_candidate"; then
      printf '%s\n' "$_kcap_candidate"
      return 0
    fi
  done
  printf 'no installable package found for %s (tried: %s)\n' "$_kcap_key" "$*" >&2
  return 1
}

ksh_cap_summary() {
  ksh_cap_detect_pkg || true
  _kcap_systemd="no"
  if [ -d /etc/systemd/system ] && command -v systemctl >/dev/null 2>&1; then
    _kcap_systemd="yes"
  fi
  _kcap_running="no"
  [ -d /run/systemd/system ] && _kcap_running="yes"
  _kcap_firewall="unknown"
  if command -v ufw >/dev/null 2>&1; then
    _kcap_firewall="ufw"
  elif command -v firewall-cmd >/dev/null 2>&1; then
    _kcap_firewall="firewalld"
  fi
  printf 'pkg_manager=%s systemd=%s systemd_running=%s firewall=%s arch=%s\n' \
    "${KSHOP_PKG_MANAGER:-unknown}" "$_kcap_systemd" "$_kcap_running" \
    "$_kcap_firewall" "$(uname -m)"
}
# END knoshop-capabilities
