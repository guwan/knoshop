#!/bin/sh
# 统一管理组件探测/操作脚本：POSIX sh 语法，可用 bash/sh/dash/zsh 执行（fish 由执行体回退到 sh）。
# 结构化结果通过 ::knoshop:result:<json> 回传，由 runner.rs 解析并写入作业结果缓存。
set -eu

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

KEY="${KSHOP_COMPONENT_KEY:-}"
ACTION="${KSHOP_COMPONENT_ACTION:-probe}"
PARAM_VERSION="${KSHOP_PARAM_VERSION:-}"
PARAM_PORT="${KSHOP_PARAM_PORT:-}"
PARAM_IP="${KSHOP_PARAM_IP:-}"
PARAM_JAIL="${KSHOP_PARAM_JAIL:-sshd}"
PARAM_SHELL="${KSHOP_PARAM_SHELL:-bash}"
PARAM_OPTION="${KSHOP_PARAM_OPTION:-}"
PARAM_VALUE="${KSHOP_PARAM_VALUE:-}"
PARAM_SITE="${KSHOP_PARAM_SITE:-}"
OPT_DIR="${KSHOP_OPT_DIR:-/opt/knoshop}"
STATE_DIR="${KSHOP_STATE_DIR:-/var/lib/knoshop}"
BIN_DIR="${KSHOP_BIN_DIR:-/usr/local/bin}"
NGINX_AVAILABLE_DIR="${KSHOP_NGINX_AVAILABLE_DIR:-}"
NGINX_ENABLED_DIR="${KSHOP_NGINX_ENABLED_DIR:-}"
NGINX_BIN="${KSHOP_NGINX_BIN:-nginx}"
# 布局自动探测：Debian 系用 sites-available/sites-enabled；仅 conf.d 布局的发行版
# （CentOS/Fedora 官方包等）统一落到 conf.d，保证组件配置与应用部署写同一位置。
if [ -z "$NGINX_AVAILABLE_DIR" ]; then
  if [ -d /etc/nginx/sites-available ]; then
    NGINX_AVAILABLE_DIR="/etc/nginx/sites-available"
    NGINX_ENABLED_DIR="${NGINX_ENABLED_DIR:-/etc/nginx/sites-enabled}"
  else
    NGINX_AVAILABLE_DIR="/etc/nginx/conf.d"
    NGINX_ENABLED_DIR="${NGINX_ENABLED_DIR:-/etc/nginx/conf.d}"
  fi
fi
NGINX_ENABLED_DIR="${NGINX_ENABLED_DIR:-$NGINX_AVAILABLE_DIR}"
NGINX_CONF_D_DIR="${KSHOP_NGINX_CONF_D_DIR:-/etc/nginx/conf.d}"
ARCH="$(uname -m)"
case "$ARCH" in
  aarch64|arm64) DL_ARCH="arm64" ;;
  *) DL_ARCH="x64" ;;
esac

log() { printf '%s\n' "$*"; }
warn() { printf '%s\n' "$*" >&2; }

json_escape() {
  printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g'
}

emit() {
  printf '::knoshop:result:%s\n' "$1"
}

result() {
  # $1 installed $2 version $3 path $4 running $5 detail
  _v="$(json_escape "${2:-}")"
  _p="$(json_escape "${3:-}")"
  _d="$(json_escape "${5:-}")"
  emit "{\"installed\":$1,\"version\":\"$_v\",\"path\":\"$_p\",\"running\":$4,\"detail\":\"$_d\"}"
}

fail() {
  warn "$1"
  result false "" "" false "$1"
  exit 1
}

need_param() {
  # $1 名称 $2 值
  [ -n "$2" ] || fail "缺少参数：$1"
}

detect_version() {
  # $1 命令 $2 取版本参数
  "$1" "$2" 2>/dev/null | head -n 1 | tr -d 'v' | tr -d '\r' || true
}

# ---------- 组件契约 v2：多版本运行时（node / jdk） ----------

version_prefix() {
  case "$KEY" in
    node|npm) printf 'node' ;;
    jdk|java) printf 'jdk' ;;
    *) return 1 ;;
  esac
}

runtime_bin() {
  case "$KEY" in
    node|npm) printf 'node' ;;
    *) printf 'java' ;;
  esac
}

version_entries() {
  _vp="$(version_prefix 2>/dev/null || true)"
  [ -n "$_vp" ] || return 0
  for _dir in "$OPT_DIR/${_vp}-"* "/usr/local/${_vp}-"*; do
    [ -d "$_dir" ] || continue
    _ver="${_dir##*-}"
    case "$_ver" in
      ''|*[!A-Za-z0-9._+-]*) continue ;;
    esac
    _src="component"
    case "$_dir" in
      /usr/local/*) _src="pack" ;;
    esac
    printf '%s|%s|%s\n' "$_ver" "$_dir" "$_src"
  done
}

find_version_path() {
  _want="$1"
  while IFS='|' read -r _v _p _src; do
    if [ "$_v" = "$_want" ]; then
      printf '%s|%s\n' "$_p" "$_src"
      return 0
    fi
  done <<EOF
$(version_entries)
EOF
  return 1
}

active_version() {
  _ap="$(version_prefix 2>/dev/null || true)"
  [ -n "$_ap" ] || return 0
  _abin="$(runtime_bin)"
  _target="$(readlink "$OPT_DIR/$_ap" 2>/dev/null || true)"
  if [ -n "$_target" ]; then
    _base="${_target##*/}"
    case "$_base" in
      "$_ap"-*)
        printf '%s' "${_base#$_ap-}"
        return 0
        ;;
    esac
  fi
  _target="$(readlink "$BIN_DIR/$_abin" 2>/dev/null || true)"
  case "$_target" in
    /usr/local/$_ap-*/bin/$_abin)
      _rest="${_target#/usr/local/$_ap-}"
      printf '%s' "${_rest%%/*}"
      ;;
  esac
}

default_version() {
  _marker="$STATE_DIR/components/$KEY/default"
  if [ -f "$_marker" ]; then
    _v="$(head -n 1 "$_marker" 2>/dev/null || true)"
    if [ -n "$_v" ]; then
      printf '%s' "$_v"
      return 0
    fi
  fi
  printf '%s' "${KSHOP_DEFAULT_VERSION:-}"
}

versions_json() {
  _active="$(active_version)"
  _default="$(default_version)"
  _out='['
  _first=1
  while IFS='|' read -r _v _p _src; do
    [ -n "$_v" ] || continue
    if [ "$_first" -eq 0 ]; then _out="$_out,"; fi
    _first=0
    _af=false; [ "$_v" = "$_active" ] && _af=true
    _df=false; [ "$_v" = "$_default" ] && _df=true
    _out="$_out{\"version\":\"$(json_escape "$_v")\",\"installPath\":\"$(json_escape "$_p")\",\"source\":\"$_src\",\"active\":$_af,\"default\":$_df}"
  done <<EOF
$(version_entries)
EOF
  printf '%s]' "$_out"
}

runtime_result() {
  _rv="$(json_escape "${2:-}")"
  _rp="$(json_escape "${3:-}")"
  _rd="$(json_escape "${5:-}")"
  _active="$(json_escape "$(active_version)")"
  _default="$(json_escape "$(default_version)")"
  emit "{\"installed\":$1,\"version\":\"$_rv\",\"path\":\"$_rp\",\"running\":$4,\"detail\":\"$_rd\",\"versions\":$(versions_json),\"activeVersion\":\"$_active\",\"defaultVersion\":\"$_default\"}"
}

need_root() {
  _uid="$(id -u 2>/dev/null || echo 1)"
  [ "$_uid" = "0" ] || fail "需要 root 权限才能修改版本软链"
}

activate_version() {
  _want="$1"
  _vp="$(version_prefix 2>/dev/null || true)"
  [ -n "$_vp" ] || return 1
  if _found="$(find_version_path "$_want")"; then
    _path="${_found%%|*}"
  else
    return 1
  fi
  mkdir -p "$OPT_DIR" || return 1
  ln -sfn "$_path" "$OPT_DIR/$_vp" 2>/dev/null || true
  case "$_vp" in
    jdk) _bins="java javac jar jps" ;;
    node) _bins="node npm npx corepack" ;;
  esac
  for _bin in $_bins; do
    if [ -x "$_path/bin/$_bin" ]; then
      ln -sfn "$_path/bin/$_bin" "$BIN_DIR/$_bin" 2>/dev/null || true
    fi
  done
  return 0
}

probe_versioned_runtime() {
  _pp="$(version_prefix 2>/dev/null || true)"
  [ -n "$_pp" ] || return 0
  _pbin="$(runtime_bin)"
  _active="$(active_version)"
  if [ -n "$_active" ] && _found="$(find_version_path "$_active")"; then
    _path="${_found%%|*}"
    runtime_result true "$_active" "$_path/bin/$_pbin" true "$KEY 多版本注册表已刷新"
    return 0
  fi
  _cmd="$(command -v "$_pbin" 2>/dev/null || true)"
  if [ -n "$_cmd" ]; then
    if [ "$_pp" = "jdk" ]; then
      _ver="$(java -version 2>&1 | head -n 1 | sed 's/.*"\([^"]*\)".*/\1/' || true)"
    else
      _ver="$(detect_version node --version)"
    fi
    runtime_result true "$_ver" "$_cmd" true "$KEY 已安装"
  else
    runtime_result false "" "" false "未检测到 $KEY"
  fi
}

version_action() {
  case "$ACTION" in
    versions)
      _active="$(active_version)"
      _found=""
      if [ -n "$_active" ]; then
        _found="$(find_version_path "$_active" 2>/dev/null || true)"
      fi
      if [ -n "$_found" ]; then
        runtime_result true "$_active" "${_found%%|*}/bin/$(runtime_bin)" true "已发现本地安装版本"
      else
        runtime_result false "" "" false "未发现本地安装版本"
      fi
      ;;
    use)
      need_param version "$PARAM_VERSION"
      need_root
      if ! activate_version "$PARAM_VERSION"; then
        fail "版本未安装：$PARAM_VERSION"
      fi
      _found="$(find_version_path "$PARAM_VERSION")"
      runtime_result true "$PARAM_VERSION" "${_found%%|*}/bin/$(runtime_bin)" true "已切换到 $KEY $PARAM_VERSION"
      ;;
    default)
      need_param version "$PARAM_VERSION"
      need_root
      find_version_path "$PARAM_VERSION" >/dev/null 2>&1 || fail "版本未安装：$PARAM_VERSION"
      mkdir -p "$STATE_DIR/components/$KEY"
      printf '%s\n' "$PARAM_VERSION" > "$STATE_DIR/components/$KEY/default" || fail "记录默认版本失败"
      _active="$(active_version)"
      _found="$(find_version_path "$_active" 2>/dev/null || true)"
      _path=""; [ -n "$_found" ] && _path="${_found%%|*}/bin/$(runtime_bin)"
      runtime_result true "$_active" "$_path" true "已记录默认版本：$PARAM_VERSION"
      ;;
    remove-version)
      need_param version "$PARAM_VERSION"
      need_root
      find_version_path "$PARAM_VERSION" >/dev/null 2>&1 || fail "版本未安装：$PARAM_VERSION"
      _active="$(active_version)"
      _default="$(default_version)"
      _fallback=""
      if [ "$PARAM_VERSION" = "$_active" ]; then
        if [ -n "$_default" ] && [ "$_default" != "$PARAM_VERSION" ] \
          && find_version_path "$_default" >/dev/null 2>&1; then
          _fallback="$_default"
        else
          while IFS='|' read -r _v _p _src; do
            if [ -n "$_v" ] && [ "$_v" != "$PARAM_VERSION" ]; then
              _fallback="$_v"
              break
            fi
          done <<EOF
$(version_entries)
EOF
        fi
        [ -n "$_fallback" ] || fail "不能移除唯一已安装版本：$PARAM_VERSION"
        activate_version "$_fallback" || fail "回退版本切换失败：$_fallback"
      fi
      _vp="$(version_prefix)"
      for _dir in "$OPT_DIR/$_vp-$PARAM_VERSION" "/usr/local/$_vp-$PARAM_VERSION"; do
        if [ -d "$_dir" ]; then
          rm -rf "$_dir" || fail "移除版本目录失败：$_dir"
        fi
      done
      if [ "$PARAM_VERSION" = "$_default" ]; then
        rm -f "$STATE_DIR/components/$KEY/default"
      fi
      _after="$(active_version)"
      _found="$(find_version_path "$_after" 2>/dev/null || true)"
      _after_path=""
      [ -n "$_found" ] && _after_path="${_found%%|*}/bin/$(runtime_bin)"
      runtime_result true "$_after" "$_after_path" true "已移除版本 $PARAM_VERSION${_fallback:+，回退到 $_fallback}"
      ;;
    *) fail "不支持的版本动作：$ACTION" ;;
  esac
}

probe_runtime() {
  case "$KEY" in
    node|npm|jdk|java)
      probe_versioned_runtime
      ;;
    python)
      _bin="$(command -v python3 2>/dev/null || true)"
      if [ -n "$_bin" ]; then
        result true "$("$_bin" --version 2>&1 | awk '{print $2}')" "$_bin" true "Python3 已安装"
      else
        result false "" "" false "未检测到 python3"
      fi
      ;;
    git|nginx|redis|mariadb|docker)
      case "$KEY" in
        redis) _cmd="redis-server" ;;
        mariadb) _cmd="mariadb" ;;
        *) _cmd="$KEY" ;;
      esac
      _bin="$(command -v "$_cmd" 2>/dev/null || true)"
      if [ -n "$_bin" ]; then
        # nginx 仅支持 -v（--version 会报 invalid option）；输出形如
        # "nginx version: nginx/1.28.3 (Ubuntu)"，规范化为纯版本号 1.28.3
        case "$KEY" in
          nginx) _ver="$("$_bin" -v 2>&1 | head -n 1 | sed -n 's/^nginx version: nginx\/\([0-9][0-9.]*\).*/\1/p')" ;;
          *) _ver="$("$_bin" --version 2>&1 | head -n 1 || true)" ;;
        esac
        result true "$_ver" "$_bin" true "$KEY 已安装"
      else
        result false "" "" false "未检测到 $KEY"
      fi
      ;;
    *)
      result false "" "" false "未知运行时：$KEY"
      ;;
  esac
}

probe_service() {
  case "$KEY" in
    ufw)
      _bin="$(command -v ufw 2>/dev/null || true)"
      if [ -n "$_bin" ]; then
        _status="$(ufw status 2>/dev/null | head -n 1 || true)"
        case "$_status" in *active*) _running="true" ;; *) _running="false" ;; esac
        result true "$(ufw --version 2>/dev/null | head -n 1 | awk '{print $2}' || true)" "$_bin" "$_running" "$_status"
      else
        result false "" "" false "未检测到 ufw"
      fi
      ;;
    firewalld)
      _bin="$(command -v firewall-cmd 2>/dev/null || true)"
      if [ -n "$_bin" ]; then
        _status="$(systemctl is-active firewalld 2>/dev/null || true)"
        case "$_status" in active) _running="true" ;; *) _running="false" ;; esac
        result true "$(firewall-cmd --version 2>/dev/null | head -n 1 | awk '{print $2}' || true)" "$_bin" "$_running" "firewalld $_status"
      else
        result false "" "" false "未检测到 firewalld"
      fi
      ;;
    fail2ban)
      _bin="$(command -v fail2ban-client 2>/dev/null || true)"
      if [ -n "$_bin" ]; then
        _status="$(systemctl is-active fail2ban 2>/dev/null || true)"
        case "$_status" in active) _running="true" ;; *) _running="false" ;; esac
        _jails="$(fail2ban-client status 2>/dev/null | sed -n 's/.*Jail list:[[:space:]]*//p' || true)"
        result true "$(fail2ban-client version 2>/dev/null || true)" "$_bin" "$_running" "jails: $_jails"
      else
        result false "" "" false "未检测到 fail2ban-client"
      fi
      ;;
    system)
      result true "$(uname -r)" "$(hostname)" true "系统监控组件"
      ;;
    *)
      result false "" "" false "未知服务：$KEY"
      ;;
  esac
}

install_runtime() {
  need_param version "$PARAM_VERSION"
  case "$KEY" in
    node)
      mkdir -p "$OPT_DIR"
      _tarball="node-v${PARAM_VERSION}-linux-${DL_ARCH}.tar.xz"
      _url="https://nodejs.org/dist/v${PARAM_VERSION}/${_tarball}"
      log "下载 $_url"
      curl -fsSL "$_url" -o "/tmp/$_tarball" || fail "node 版本下载失败：$PARAM_VERSION"
      rm -rf "$OPT_DIR/node-$PARAM_VERSION"
      mkdir -p "$OPT_DIR/node-$PARAM_VERSION"
      tar -xJf "/tmp/$_tarball" -C "$OPT_DIR/node-$PARAM_VERSION" --strip-components=1 || fail "node 解压失败"
      ln -sfn "$OPT_DIR/node-$PARAM_VERSION" "$OPT_DIR/node"
      for _b in node npm npx corepack; do ln -sfn "$OPT_DIR/node/bin/$_b" "$BIN_DIR/$_b" 2>/dev/null || true; done
      rm -f "/tmp/$_tarball"
      result true "$PARAM_VERSION" "$OPT_DIR/node/bin/node" true "node $PARAM_VERSION 已安装并切换"
      ;;
    jdk|java)
      mkdir -p "$OPT_DIR"
      _url="https://api.adoptium.net/v3/binary/latest/${PARAM_VERSION}/ga/linux/${DL_ARCH}/jdk/hotspot/normal/eclipse"
      log "下载 Temurin JDK $PARAM_VERSION"
      curl -fsSL "$_url" -o /tmp/knoshop-jdk.tar.gz || fail "JDK 版本下载失败：$PARAM_VERSION"
      rm -rf "$OPT_DIR/jdk-$PARAM_VERSION"
      mkdir -p "$OPT_DIR/jdk-$PARAM_VERSION"
      tar -xzf /tmp/knoshop-jdk.tar.gz -C "$OPT_DIR/jdk-$PARAM_VERSION" --strip-components=1 || fail "JDK 解压失败"
      ln -sfn "$OPT_DIR/jdk-$PARAM_VERSION" "$OPT_DIR/jdk"
      for _b in java javac jar jps; do ln -sfn "$OPT_DIR/jdk/bin/$_b" "$BIN_DIR/$_b" 2>/dev/null || true; done
      rm -f /tmp/knoshop-jdk.tar.gz
      result true "$PARAM_VERSION" "$OPT_DIR/jdk/bin/java" true "JDK $PARAM_VERSION 已安装并切换"
      ;;
    python|git|nginx|redis|mariadb|docker)
      ksh_cap_detect_pkg || fail "未检测到受支持的包管理器（apt-get/dnf/yum/zypper/apk）"
      case "$KEY" in
        python)  _pkg="$(ksh_cap_pkg_for python python3 python || true)" ;;
        redis)   _pkg="$(ksh_cap_pkg_for redis redis-server redis || true)" ;;
        mariadb) _pkg="$(ksh_cap_pkg_for mariadb mariadb-server || true)" ;;
        docker)  _pkg="$(ksh_cap_pkg_for docker docker.io docker-ce docker || true)" ;;
        *)       _pkg="$(ksh_cap_pkg_for "$KEY" "$KEY" || true)" ;;
      esac
      [ -n "$_pkg" ] || fail "仓库中没有可安装的 $KEY 包"
      ksh_cap_pkg_update || fail "${KSHOP_PKG_MANAGER} 刷新仓库失败"
      ksh_cap_pkg_install "$_pkg" || fail "${KSHOP_PKG_MANAGER} 安装 $_pkg 失败"
      result true "$PARAM_VERSION" "$(command -v "$KEY" 2>/dev/null || echo '')" true "$_pkg 已安装"
      ;;
    *)
      fail "该运行时暂不支持安装：$KEY"
      ;;
  esac
}

uninstall_runtime() {
  case "$KEY" in
    node|jdk|java)
      _prefix="node"
      [ "$KEY" = "jdk" ] || [ "$KEY" = "java" ] && _prefix="jdk"
      _removed=""
      if [ -e "$OPT_DIR/$_prefix" ]; then
        _ver="$(basename "$(readlink "$OPT_DIR/$_prefix" 2>/dev/null || echo "$_prefix-none")")"
        rm -rf "$OPT_DIR/$_prefix" "$OPT_DIR/$_ver"
        case "$_prefix" in
          node) for _b in node npm npx corepack; do rm -f "$BIN_DIR/$_b"; done ;;
          jdk) for _b in java javac jar jps; do rm -f "$BIN_DIR/$_b"; done ;;
        esac
        _removed="$OPT_DIR/$_prefix($_ver)"
      fi
      # 服务包 tarball 安装布局：/usr/local/<prefix>-<版本> + /usr/local/bin 符号链接
      _link="java"; [ "$_prefix" = "node" ] && _link="node"
      _target="$(readlink "$BIN_DIR/$_link" 2>/dev/null || true)"
      case "$_target" in
        /usr/local/${_prefix}-*)
          _dir="/$(printf '%s' "$_target" | cut -d/ -f2-4)"
          rm -rf "$_dir"
          case "$_prefix" in
            node) for _b in node npm npx corepack; do rm -f "$BIN_DIR/$_b"; done ;;
            jdk) for _b in java javac jar jps; do rm -f "$BIN_DIR/$_b"; done ;;
          esac
          _removed="$_removed $_dir"
          ;;
        *) ;;
      esac
      if [ -n "$_removed" ]; then
        result false "" "" false "已卸载：$_removed"
      else
        result false "" "" false "$_prefix 未由 knoshop 管理，跳过卸载"
      fi
      ;;
    python|git|nginx|redis|mariadb|docker)
      ksh_cap_detect_pkg || fail "未检测到受支持的包管理器（apt-get/dnf/yum/zypper/apk）"
      case "$KEY" in
        python)  _pkg="$(ksh_cap_pkg_for python python3 python || printf 'python3')" ;;
        redis)   _pkg="$(ksh_cap_pkg_for redis redis-server redis || printf 'redis-server')" ;;
        mariadb) _pkg="$(ksh_cap_pkg_for mariadb mariadb-server || printf 'mariadb-server')" ;;
        docker)  _pkg="$(ksh_cap_pkg_for docker docker.io docker-ce docker || printf 'docker.io')" ;;
        *)       _pkg="$KEY" ;;
      esac
      ksh_cap_pkg_remove "$_pkg" || fail "${KSHOP_PKG_MANAGER} 卸载 $_pkg 失败"
      result false "" "" false "$_pkg 已卸载"
      ;;
    *)
      fail "该运行时暂不支持卸载：$KEY"
      ;;
  esac
}

service_action() {
  case "$KEY" in
    ufw)
      case "$ACTION" in
        enable) ufw --force enable || fail "ufw enable 失败" ;;
        disable) ufw disable || fail "ufw disable 失败" ;;
        restart) ufw --force reload || fail "ufw reload 失败" ;;
        allow-port)
          need_param port "$PARAM_PORT"
          ufw allow "${PARAM_PORT}/tcp" || fail "ufw allow 失败"
          ;;
        deny-ip)
          need_param ip "$PARAM_IP"
          ufw deny from "$PARAM_IP" || fail "ufw deny 失败"
          ;;
        start) ufw --force enable || fail "ufw start 失败" ;;
        stop) ufw disable || fail "ufw stop 失败" ;;
        *) fail "ufw 不支持动作：$ACTION" ;;
      esac
      result true "" "$(command -v ufw 2>/dev/null || echo '')" true "ufw $ACTION 执行成功"
      ;;
    firewalld)
      case "$ACTION" in
        enable|start) systemctl enable --now firewalld || fail "firewalld 启用失败" ;;
        disable|stop) systemctl disable --now firewalld || fail "firewalld 停用失败" ;;
        restart) systemctl restart firewalld || fail "firewalld 重启失败" ;;
        allow-port)
          need_param port "$PARAM_PORT"
          firewall-cmd --permanent --add-port="${PARAM_PORT}/tcp" && firewall-cmd --reload || fail "firewalld 放行端口失败"
          ;;
        deny-ip)
          need_param ip "$PARAM_IP"
          firewall-cmd --permanent --add-rich-rule="rule family=\"ipv4\" source address=\"$PARAM_IP\" drop" && firewall-cmd --reload || fail "firewalld 封禁 IP 失败"
          ;;
        *) fail "firewalld 不支持动作：$ACTION" ;;
      esac
      result true "" "$(command -v firewall-cmd 2>/dev/null || echo '')" true "firewalld $ACTION 执行成功"
      ;;
    fail2ban)
      case "$ACTION" in
        enable|start) systemctl enable --now fail2ban || fail "fail2ban 启用失败" ;;
        disable|stop) systemctl stop fail2ban || fail "fail2ban 停用失败" ;;
        restart) systemctl restart fail2ban || fail "fail2ban 重启失败" ;;
        ban-ip)
          need_param ip "$PARAM_IP"
          fail2ban-client set "$PARAM_JAIL" banip "$PARAM_IP" || fail "封禁失败"
          ;;
        unban-ip)
          need_param ip "$PARAM_IP"
          fail2ban-client set "$PARAM_JAIL" unbanip "$PARAM_IP" || fail "解封失败"
          ;;
        set-option)
          need_param option "$PARAM_OPTION"
          need_param value "$PARAM_VALUE"
          case "$PARAM_OPTION" in
            bantime|maxretry|findtime) ;;
            *) fail "不允许修改的选项：$PARAM_OPTION" ;;
          esac
          fail2ban-client set "$PARAM_JAIL" "$PARAM_OPTION" "$PARAM_VALUE" || fail "设置失败"
          ;;
        *) fail "fail2ban 不支持动作：$ACTION" ;;
      esac
      result true "" "$(command -v fail2ban-client 2>/dev/null || echo '')" true "fail2ban $ACTION 执行成功"
      ;;
    nginx|redis|mariadb|docker)
      case "$KEY" in
        redis) _unit="redis-server" ;;
        *) _unit="$KEY" ;;
      esac
      case "$ACTION" in
        enable|start) systemctl enable --now "$_unit" || fail "$_unit 启动失败" ;;
        disable|stop) systemctl disable --now "$_unit" || fail "$_unit 停止失败" ;;
        restart) systemctl restart "$_unit" || fail "$_unit 重启失败" ;;
        *) fail "$_unit 不支持动作：$ACTION" ;;
      esac
      result true "" "$(command -v "$KEY" 2>/dev/null || echo '')" true "$_unit $ACTION 执行成功"
      ;;
    *)
      fail "未知系统服务：$KEY"
      ;;
  esac
}

probe_shell() {
  _available=""
  for _s in bash sh dash zsh fish; do
    if command -v "$_s" >/dev/null 2>&1; then _available="$_available $_s"; fi
  done
  if command -v "$PARAM_SHELL" >/dev/null 2>&1; then
    result true "$("$PARAM_SHELL" --version 2>&1 | head -n 1 || true)" "$(command -v "$PARAM_SHELL")" true "可用：$_available"
  else
    result false "" "" false "所选 Shell 不可用；可用：$_available"
  fi
}

probe_overview() {
  _load1="$(awk '{print $1}' /proc/loadavg 2>/dev/null || echo 0)"
  _mem_total_kb="$(awk '/MemTotal/ {print $2}' /proc/meminfo 2>/dev/null || echo 0)"
  _mem_avail_kb="$(awk '/MemAvailable/ {print $2}' /proc/meminfo 2>/dev/null || echo 0)"
  _mem_used_kb=$((_mem_total_kb - _mem_avail_kb))
  [ "$_mem_used_kb" -ge 0 ] 2>/dev/null || _mem_used_kb=0
  _mem_total_mb=$((_mem_total_kb / 1024))
  _mem_used_mb=$((_mem_used_kb / 1024))
  # 挂载点/文件系统名可能含空格（如 Git Bash 的 C:/Program Files/Git），
  # 因此定位第一对连续数字列（1024-blocks 与 Used）而不是固定列号。
  _df="$(df -Pk / 2>/dev/null | awk '{for (i = 1; i < NF; i++) if ($i ~ /^[0-9]+$/ && $(i+1) ~ /^[0-9]+$/) {print $i, $(i+1); exit}}' || true)"
  _df_total="$(printf '%s\n' "$_df" | awk '{print $1}')"
  _df_used="$(printf '%s\n' "$_df" | awk '{print $2}')"
  case "$_df_total" in ''|*[!0-9]*) _df_total=0 ;; esac
  case "$_df_used" in ''|*[!0-9]*) _df_used=0 ;; esac
  _disk_total_gb=$((_df_total / 1024 / 1024))
  _disk_used_gb=$((_df_used / 1024 / 1024))
  _uptime="$(awk '{print int($1)}' /proc/uptime 2>/dev/null || echo 0)"
  _hostname="$(hostname 2>/dev/null || echo unknown)"
  _cpu_cores="$(nproc 2>/dev/null || getconf _NPROCESSORS_ONLN 2>/dev/null || echo 1)"
  case "$_cpu_cores" in ''|*[!0-9]*) _cpu_cores=1 ;; esac
  [ "$_cpu_cores" -ge 1 ] 2>/dev/null || _cpu_cores=1
  _cpu_percent="$(awk -v l="$_load1" -v c="$_cpu_cores" 'BEGIN { p = (l / c) * 100; if (p > 100) p = 100; printf "%.1f", p }')"
  emit "{\"hostname\":\"$(json_escape "$_hostname")\",\"load1\":$_load1,\"cpuCores\":$_cpu_cores,\"cpuUsagePercent\":$_cpu_percent,\"memTotalMb\":$_mem_total_mb,\"memUsedMb\":$_mem_used_mb,\"diskTotalGb\":$_disk_total_gb,\"diskUsedGb\":$_disk_used_gb,\"uptimeSeconds\":$_uptime,\"shell\":\"$(json_escape "$PARAM_SHELL")\"}"
}

# ---------- 组件契约 v2：nginx 站点 adapter（薄引导层 → knoshop-agent） ----------
# nginx 扫描/导入/渲染/配置/回滚全部由 knoshop-agent 使用纯 Rust 实现；
# 此处仅定位并转发 agent，不再承载任何 Python heredoc 或配置业务逻辑。

nginx_render() { ksh_agent_call nginx render; }
nginx_scan() { ksh_agent_call nginx scan; }
nginx_import() {
  [ -n "${PARAM_FILE:-}" ] || fail "缺少导入文件参数"
  ksh_agent_call nginx import "$PARAM_FILE"
}
nginx_emit() { :; }
nginx_configure() { need_root; ksh_agent_call nginx configure; }
nginx_rollback() { need_root; ksh_agent_call nginx rollback; }
nginx_render_action() { ksh_agent_call nginx render; }
nginx_site_action() {
  need_root
  need_param site "$PARAM_SITE"
  case "$ACTION" in
    enable-site|disable-site|delete-site) ksh_agent_call nginx "$ACTION" "$PARAM_SITE" ;;
    *) fail "不支持的站点动作：$ACTION" ;;
  esac
}
probe_nginx() { ksh_agent_call nginx probe; }

# 组件契约 v2：通用配置与 journald 策略（薄引导层 → knoshop-agent）
config_action() {
  need_root
  nginx_agent_call config "$ACTION" --key "$KEY"
}

journald_config_action() {
  need_root
  nginx_agent_call config "$ACTION" --key journald
}


case "$ACTION" in
  probe)
    case "$KEY" in
      nginx) probe_nginx ;;
      node|jdk|java|python|git|redis|mariadb|docker) probe_runtime ;;
      journald) probe_journald ;;
      shell) probe_shell ;;
      system) probe_overview ;;
      *) probe_service ;;
    esac
    ;;
  install|switch-version) install_runtime ;;
  uninstall) uninstall_runtime ;;
  configure|render|rollback)
    case "$KEY" in
      nginx)
        case "$ACTION" in
          configure) nginx_configure ;;
          render) nginx_render_action ;;
          rollback) nginx_rollback ;;
        esac
        ;;
      journald) journald_config_action ;;
      *) config_action ;;
    esac
    ;;
  enable-site|disable-site|delete-site) nginx_site_action ;;
  import-site) nginx_import ;;
  select) probe_shell ;;
  versions|use|default|remove-version)
    case "$KEY" in
      node|jdk|java) version_action ;;
      *) fail "组件不支持版本管理：$KEY" ;;
    esac
    ;;
  *) service_action ;;
esac


