#!/bin/sh
# 统一管理组件探测/操作脚本：POSIX sh 语法，可用 bash/sh/dash/zsh 执行（fish 由执行体回退到 sh）。
# 结构化结果通过 ::knoshop:result:<json> 回传，由 runner.rs 解析并写入作业结果缓存。
set -eu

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

# ---------- 组件契约 v2：nginx 站点 adapter ----------

nginx_render() {
  python3 - "$KSHOP_PLAN_FILE" "$NGINX_AVAILABLE_DIR" <<'PY'
import datetime, json, os, re, sys
plan = json.load(open(sys.argv[1], encoding="utf-8"))
available = sys.argv[2]
cfg = plan.get("config") or {}
sites = cfg.get("sites") or []
now = datetime.datetime.now(datetime.timezone.utc).isoformat(timespec="seconds")
esc = lambda value: str(value).replace("\\", "\\\\").replace('"', '\\"')
blocks, meta, site_texts = [], [], {}
for site in sites:
    name = str(site.get("name") or "")
    domain = str(site.get("domain") or "")
    if not name or not domain:
        continue
    mode = site.get("mode") or "static"
    listen = site.get("listen") or [80, 443]
    cert = str(site.get("sslCertId") or "")
    # 多 upstream 生成 upstream 负载均衡块（server 指令不带 http:// 前缀）；
    # 单 upstream 保持直连 proxy_pass，兼容旧配置。
    upstream_block = ""
    proxy_pass = ""
    if mode == "proxy":
        upstreams = [str(u).strip() for u in (site.get("upstreams") or []) if str(u).strip()]
        if len(upstreams) > 1:
            group = "knoshop_" + re.sub(r"[^a-z0-9-]", "-", name.lower())
            servers = "".join(
                "    server " + (u[len("http://"):] if u.startswith("http://") else u) + ";\n"
                for u in upstreams
            )
            upstream_block = f"upstream {group} {{\n{servers}}}\n\n"
            proxy_pass = f"http://{group}"
        elif upstreams:
            proxy_pass = upstreams[0]
    lines = [f"# managed by knoshop: component=nginx site={name} generated_at={now}", "server {"]
    for port in listen:
        lines.append(f"    listen {port};")
    lines.append(f"    server_name {domain};")
    lines.append(f"    client_max_body_size {site.get('clientMaxBodySize') or '10m'};")
    for header, value in (site.get("headers") or {}).items():
        lines.append(f'    add_header {header} "{esc(value)}" always;')
    if cert:
        cert_dir = f"/etc/nginx/ssl/{domain}"
        lines.append(f"    ssl_certificate {cert_dir}/fullchain.pem;")
        lines.append(f"    ssl_certificate_key {cert_dir}/privkey.pem;")
    locations = [loc for loc in (site.get("locations") or []) if isinstance(loc, dict)]
    if locations:
        # 同一 server 内混合部署：静态前台 + 多个 location 代理（/api 等）。
        if site.get("root"):
            lines.append(f"    root {site['root']};")
        if site.get("index"):
            lines.append(f"    index {site['index']};")
        for loc in locations:
            lpath = str(loc.get("path") or "/")
            lines.append(f"    location {lpath} {{")
            if str(loc.get("type") or "proxy") == "proxy":
                proxy_target = str(loc.get("proxyPass") or "")
                if proxy_target:
                    lines.append(f"        proxy_pass {proxy_target};")
                lines.append("        proxy_set_header Host $host;")
                lines.append("        proxy_set_header X-Real-IP $remote_addr;")
                lines.append("        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;")
                lines.append("        proxy_set_header X-Forwarded-Proto $scheme;")
            else:
                if loc.get("root"):
                    lines.append(f"        root {loc['root']};")
                if loc.get("alias"):
                    lines.append(f"        alias {loc['alias']};")
                if loc.get("index"):
                    lines.append(f"        index {loc['index']};")
                if loc.get("tryFiles"):
                    lines.append(f"        try_files {loc['tryFiles']};")
            for header, value in (loc.get("headers") or {}).items():
                lines.append(f'        add_header {header} "{esc(value)}" always;')
            for line in str(loc.get("extra") or "").splitlines():
                lines.append("        " + line)
            lines.append("    }")
    elif mode == "proxy" and proxy_pass:
        lines.append("    location / {")
        lines.append(f"        proxy_pass {proxy_pass};")
        lines.append("        proxy_set_header Host $host;")
        lines.append("        proxy_set_header X-Real-IP $remote_addr;")
        lines.append("        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;")
        lines.append("        proxy_set_header X-Forwarded-Proto $scheme;")
        lines.append("    }")
    else:
        lines.append(f"    root {site.get('root') or '/var/www/html'};")
        lines.append(f"    index {site.get('index') or 'index.html'};")
        lines.append("    location / {\n        try_files $uri $uri/ =404;\n    }")
    extra = site.get("extra") or ""
    for line in str(extra).splitlines():
        lines.append("    " + line)
    lines.append("}")
    block = upstream_block + "\n".join(lines) + "\n"
    if cert and site.get("sslOnly") and 443 in listen:
        blocks.append("server {\n    listen 80;\n    server_name " + domain + ";\n    return 301 https://$host$request_uri;\n}")
    blocks.append(block)
    site_texts[name] = block
    meta.append({
        "name": name,
        "domain": domain,
        "enabled": bool(site.get("enabled", True)),
        "configPath": os.path.join(available, "knoshop-" + name),
        "sslCertId": cert,
    })
print(json.dumps({
    "configText": "\n".join(blocks),
    "sites": meta,
    "siteTexts": site_texts,
}, ensure_ascii=False))
PY
}

nginx_scan() {
  # 全量站点扫描：knoshop- 托管文件 + 其余外部配置（含应用部署写入 conf.d 的站点、
  # 手工配置、发行版默认站点），解析 server 块供组件页展示与"导入"接管。
  python3 - "$NGINX_AVAILABLE_DIR" "$NGINX_ENABLED_DIR" "$NGINX_CONF_D_DIR" "$NGINX_BIN" <<'PY'
import glob, hashlib, json, os, re, shutil, sys
available, enabled, confd, binary = sys.argv[1:5]

def match_block(text, open_idx):
    # 从 '{' 起做花括号配对，返回匹配 '}' 的下标（location/server 可正确嵌套）。
    depth = 0
    for i in range(open_idx, len(text)):
        char = text[i]
        if char == '{':
            depth += 1
        elif char == '}':
            depth -= 1
            if depth == 0:
                return i
    return len(text) - 1

def parse_locations(block):
    # 解析 server 内的 location 块：静态资源与 proxy_pass 混合部署（前台 + /api 等）。
    locs = []
    for m in re.finditer(r'(?m)^\s*location\s+(.+?)\s*\{', block):
        open_idx = block.index('{', m.start())
        body = block[m.end():match_block(block, open_idx)]
        path = m.group(1).strip()
        def lfind(pat, default=''):
            mm = re.search(pat, body)
            return mm.group(1).strip() if mm else default
        proxy = lfind(r'\bproxy_pass\s+([^;]+);')
        loc = {'path': path}
        if proxy:
            loc['type'] = 'proxy'
            loc['proxyPass'] = proxy
        else:
            loc['type'] = 'static'
            for key, pat in (('root', r'\broot\s+([^;]+);'), ('alias', r'\balias\s+([^;]+);'),
                             ('index', r'\bindex\s+([^;]+);'), ('tryFiles', r'\btry_files\s+([^;]+);')):
                value = lfind(pat)
                if value:
                    loc[key] = value
        locs.append(loc)
    return locs

def parse_server_blocks(text):
    out = []
    for m in re.finditer(r'(?m)^\s*server\s*\{', text):
        open_idx = text.index('{', m.start())
        block = text[m.start():match_block(text, open_idx) + 1]
        def find(pat, default=''):
            mm = re.search(pat, block)
            return mm.group(1).strip() if mm else default
        ports = sorted({int(p) for p in re.findall(
            r'(?m)^\s*listen\s+(?:\[[^\]]*\]:)?(\d+)', block) if 0 < int(p) < 65536})
        names = find(r'\bserver_name\s+([^;]+);')
        proxy = find(r'\bproxy_pass\s+([^;]+);')
        root = find(r'\broot\s+([^;]+);')
        locations = parse_locations(block)
        proxy_locs = [loc for loc in locations if loc.get('type') == 'proxy']
        if locations and root and proxy_locs:
            mode = 'mixed'
        elif proxy or proxy_locs:
            mode = 'proxy'
        else:
            mode = 'static'
        out.append({
            'domain': names,
            'listen': ports or [443 if 'ssl_certificate' in block else 80],
            'mode': mode,
            'root': root,
            'index': find(r'\bindex\s+([^;]+);'),
            'upstreams': [proxy] if proxy else [loc['proxyPass'] for loc in proxy_locs],
            'locations': locations,
            'ssl': 'ssl_certificate' in block,
        })
    return out

def included(path, base):
    if path.startswith(confd + os.sep) or path == confd:
        return True  # conf.d/*.conf 始终被 http 块 include
    link = os.path.join(enabled, base)
    return os.path.exists(link)  # sites-enabled 里的符号链接或拷贝

entries, texts = [], []
seen = set()
dirs = [(available, True)]
if os.path.realpath(confd) != os.path.realpath(available):
    dirs.append((confd, False))
for d, _ in dirs:
    if not os.path.isdir(d):
        continue
    for path in sorted(glob.glob(os.path.join(d, '*'))):
        if not os.path.isfile(path):
            continue
        base = os.path.basename(path)
        if base.startswith('.') or base in seen:
            continue
        seen.add(base)
        try:
            text = open(path, encoding='utf-8', errors='replace').read()
        except OSError:
            continue
        managed = base.startswith('knoshop-')
        name = base[len('knoshop-'):] if managed else base
        if name.endswith('.conf'):
            name = name[:-4]
        parsed = parse_server_blocks(text)
        first = parsed[0] if parsed else {}
        entries.append({
            'name': name,
            'file': base,
            'domain': first.get('domain', ''),
            'enabled': included(path, base),
            'configPath': path,
            'checksum': hashlib.sha256(text.encode('utf-8')).hexdigest(),
            'origin': 'managed' if managed else 'external',
            'mode': first.get('mode', 'static'),
            'listen': first.get('listen', [80]),
            'root': first.get('root', ''),
            'index': first.get('index', ''),
            'upstreams': first.get('upstreams', []),
            'locations': first.get('locations', []),
            'ssl': first.get('ssl', False),
            'importable': not managed,
        })
        texts.append(text)
print(json.dumps({
    'installed': bool(shutil.which(binary) or os.path.exists(binary)),
    'sites': entries,
    'configText': '\n'.join(texts),
}, ensure_ascii=False))
PY
}

# 导入外部站点文件：解析为 v2 sites 配置草稿，前端预填后由"应用配置"接管原文件
# （configure 时备份并移除 importSources，避免同一 server_name 重复定义）。
nginx_import() {
  _ni_base="${PARAM_FILE:-}"
  [ -n "$_ni_base" ] || fail "缺少导入文件参数"
  _ni_path=""
  for _ni_dir in "$NGINX_AVAILABLE_DIR" "$NGINX_ENABLED_DIR" "$NGINX_CONF_D_DIR"; do
    if [ -f "$_ni_dir/$_ni_base" ]; then
      _ni_path="$_ni_dir/$_ni_base"
      break
    fi
  done
  [ -n "$_ni_path" ] || fail "站点文件不存在：$_ni_base"
  _ni_json="$(python3 - "$_ni_path" <<'PY'
import hashlib, json, os, re, sys
path = sys.argv[1]
base = os.path.basename(path)
text = open(path, encoding='utf-8', errors='replace').read()
def match_block(t, open_idx):
    depth = 0
    for i in range(open_idx, len(t)):
        char = t[i]
        if char == '{':
            depth += 1
        elif char == '}':
            depth -= 1
            if depth == 0:
                return i
    return len(t) - 1

sm = re.search(r'(?m)^\s*server\s*\{', text)
block = ''
if sm:
    sopen = text.index('{', sm.start())
    block = text[sm.start():match_block(text, sopen) + 1]
def find(pat, default=''):
    mm = re.search(pat, block)
    return mm.group(1).strip() if mm else default
ports = sorted({int(p) for p in re.findall(
    r'(?m)^\s*listen\s+(?:\[[^\]]*\]:)?(\d+)', block) if 0 < int(p) < 65536})
proxy = find(r'\bproxy_pass\s+([^;]+);')
locations = []
for lm in re.finditer(r'(?m)^\s*location\s+(.+?)\s*\{', block):
    lopen = block.index('{', lm.start())
    body = block[lm.end():match_block(block, lopen)]
    lpath, = (lm.group(1).strip(),)
    def lfind(pat, default=''):
        mm = re.search(pat, body)
        return mm.group(1).strip() if mm else default
    lproxy = lfind(r'\bproxy_pass\s+([^;]+);')
    loc = {'path': lpath}
    if lproxy:
        loc['type'] = 'proxy'
        loc['proxyPass'] = lproxy
        if not proxy:
            proxy = lproxy
    else:
        loc['type'] = 'static'
        for key, pat in (('root', r'\broot\s+([^;]+);'), ('alias', r'\balias\s+([^;]+);'),
                         ('index', r'\bindex\s+([^;]+);'), ('tryFiles', r'\btry_files\s+([^;]+);')):
            value = lfind(pat)
            if value:
                loc[key] = value
    locations.append(loc)
root = find(r'\broot\s+([^;]+);')
mode = 'mixed' if root and any(loc.get('type') == 'proxy' for loc in locations) \
    else ('proxy' if proxy else 'static')
name = base[len('knoshop-'):] if base.startswith('knoshop-') else base
if name.endswith('.conf'):
    name = name[:-4]
site = {
    'name': name,
    'domain': find(r'\bserver_name\s+([^;]+);') or '',
    'listen': ports or [80],
    'mode': mode,
    'root': root or '/var/www/html',
    'index': find(r'\bindex\s+([^;]+);') or 'index.html',
    'upstreams': [proxy] if proxy else [],
    'locations': locations,
    'clientMaxBodySize': find(r'\bclient_max_body_size\s+([^;]+);') or '10m',
    'sslOnly': 'return 301 https://' in text,
    'enabled': True,
    'importSource': path,
}
print(json.dumps({'installed': True, 'sites': [site], 'importSource': path,
                  'configText': text}, ensure_ascii=False))
PY
)"
  _ni_file="${KSHOP_PLAN_FILE:-/dev/null}.import.json"
  printf '%s\n' "$_ni_json" > "$_ni_file"
  nginx_emit true "" "" false "站点导入解析完成" "$_ni_file"
}

nginx_emit() {
  _ne_json="${6:-}"
  _ne_files="${7:-[]}"
  python3 - "$1" "${2:-}" "${3:-}" "${4:-false}" "${5:-}" "$_ne_json" "$_ne_files" <<'PY'
import json, os, sys
installed, version, path, running, detail, json_file, files_raw = sys.argv[1:8]
data = {}
if json_file and os.path.exists(json_file):
    try:
        data = json.load(open(json_file, encoding="utf-8"))
    except Exception:
        data = {}
try:
    files = json.loads(files_raw)
except Exception:
    files = []
print("::knoshop:result:" + json.dumps({
    "installed": installed.lower() == "true",
    "version": version,
    "path": path,
    "running": running.lower() == "true",
    "detail": detail,
    "sites": data.get("sites", []),
    "configText": data.get("configText", ""),
    "files": files,
}, ensure_ascii=False))
PY
}

nginx_record_link() {
  _nrl_name="$1"
  _nrl_link="$NGINX_ENABLED_DIR/knoshop-$_nrl_name"
  if [ -L "$_nrl_link" ]; then
    printf '%s|%s\n' "$_nrl_name" "$(readlink "$_nrl_link")" >> "$_link_state"
  else
    printf '%s|none\n' "$_nrl_name" >> "$_link_state"
  fi
}

nginx_restore() {
  while IFS='|' read -r _nr_name _nr_target; do
    [ -n "$_nr_name" ] || continue
    _nr_file="$NGINX_AVAILABLE_DIR/knoshop-$_nr_name"
    _nr_link="$NGINX_ENABLED_DIR/knoshop-$_nr_name"
    _nr_backup="$_backup_root/knoshop-$_nr_name"
    if [ -f "$_nr_backup" ]; then
      cp "$_nr_backup" "$_nr_file.tmp.$$" && mv -f "$_nr_file.tmp.$$" "$_nr_file" || true
    else
      rm -f "$_nr_file"
    fi
    if [ "$_nr_target" = "none" ]; then
      rm -f "$_nr_link"
    else
      mkdir -p "$NGINX_ENABLED_DIR"
      ln -sfn "$_nr_target" "$_nr_link"
    fi
  done < "$_link_state"
}

nginx_configure() {
  need_root
  _render_file="${KSHOP_PLAN_FILE}.nginx.json"
  nginx_render > "$_render_file" || fail "nginx 配置渲染失败"
  _staging="$STATE_DIR/components/nginx/staging.$$"
  _backup_root="$STATE_DIR/components/nginx/backups/$(date -u +%Y%m%dT%H%M%SZ)"
  _link_state="${_render_file}.links"
  _targets="${_render_file}.targets"
  _prev_file="${_render_file}.prev"
  rm -rf "$_staging"
  mkdir -p "$_staging" "$_backup_root" "$NGINX_AVAILABLE_DIR" "$NGINX_ENABLED_DIR"
  : > "$_link_state"

  python3 - "$_render_file" "$_staging" "$NGINX_AVAILABLE_DIR" <<'PY'
import json, os, sys
data = json.load(open(sys.argv[1], encoding="utf-8"))
staging, available = sys.argv[2:4]
for name, text in (data.get("siteTexts") or {}).items():
    open(os.path.join(staging, name), "w", encoding="utf-8").write(text)
with open(sys.argv[1] + ".targets", "w", encoding="utf-8") as handle:
    for site in data.get("sites", []):
        handle.write("%s|%s|%s\n" % (site["name"], site["configPath"], "true" if site.get("enabled") else "false"))
# 导入接管源：外部配置文件，应用配置时备份并移除，避免重复 server_name
cfg = data.get("config") or {}
with open(sys.argv[1] + ".imports", "w", encoding="utf-8") as handle:
    for src in cfg.get("importSources") or []:
        handle.write(str(src) + "\n")
PY

  python3 - "$KSHOP_PLAN_FILE" > "$_prev_file" <<'PY'
import json, sys
plan = json.load(open(sys.argv[1], encoding="utf-8"))
for item in plan.get("prevFiles") or []:
    print("%s|%s" % (item.get("path", ""), item.get("checksum", "")))
PY

  # 冲突检测：托管文件被手工修改时拒绝覆盖（exit 3）。
  while IFS='|' read -r _nc_path _nc_checksum; do
    [ -n "$_nc_path" ] || continue
    if [ -f "$_nc_path" ] && [ -n "$_nc_checksum" ]; then
      _nc_current="$(sha256sum "$_nc_path" 2>/dev/null | cut -d' ' -f1 || true)"
      if [ "$_nc_current" != "$_nc_checksum" ]; then
        printf '%s\n' "托管文件已被手工修改（$_nc_path），拒绝覆盖；请先 diff 确认。"
        exit 3
      fi
    fi
  done < "$_prev_file"

  while IFS='|' read -r _nc_name _nc_target _nc_enabled; do
    [ -n "$_nc_name" ] || continue
    nginx_record_link "$_nc_name"
    if [ -f "$_nc_target" ]; then
      cp "$_nc_target" "$_backup_root/knoshop-$_nc_name"
    fi
    cp "$_staging/$_nc_name" "$_nc_target.tmp.$$" && mv -f "$_nc_target.tmp.$$" "$_nc_target" || fail "写入站点配置失败：$_nc_name"
    if [ "$_nc_enabled" = "true" ]; then
      ln -sfn "$_nc_target" "$NGINX_ENABLED_DIR/knoshop-$_nc_name"
    else
      rm -f "$NGINX_ENABLED_DIR/knoshop-$_nc_name"
    fi
  done < "$_targets"

  # 删除已从配置中移除的站点（仍先备份，可被 rollback 恢复）。
  while IFS='|' read -r _nc_path _nc_checksum; do
    [ -n "$_nc_path" ] || continue
    if grep -Fq "|$_nc_path|" "$_targets"; then continue; fi
    case "$(basename "$_nc_path")" in
      knoshop-*) _nc_name="$(basename "$_nc_path" | sed 's/^knoshop-//')" ;;
      *) continue ;;
    esac
    nginx_record_link "$_nc_name"
    if [ -f "$_nc_path" ]; then
      cp "$_nc_path" "$_backup_root/knoshop-$_nc_name"
      rm -f "$_nc_path"
    fi
    rm -f "$NGINX_ENABLED_DIR/knoshop-$_nc_name"
  done < "$_prev_file"

  # 接管导入源：备份后移除原文件；备份路径记录到 files JSON，回滚时自动恢复。
  : > "${_render_file}.imports-removed"
  while IFS= read -r _nc_isrc; do
    [ -n "$_nc_isrc" ] || continue
    _nc_ibase="$(basename "$_nc_isrc")"
    case "$_nc_ibase" in
      '' | *[!A-Za-z0-9._-]*) continue ;;
      knoshop-*) continue ;;
    esac
    _nc_ifound=""
    for _nc_idir in "$NGINX_AVAILABLE_DIR" "$NGINX_ENABLED_DIR" "$NGINX_CONF_D_DIR"; do
      if [ -f "$_nc_idir/$_nc_ibase" ]; then
        _nc_ifound="$_nc_idir/$_nc_ibase"
        break
      fi
    done
    [ -n "$_nc_ifound" ] || continue
    if grep -Fq "|$_nc_ifound|" "$_targets"; then continue; fi
    _nc_iback="$_backup_root/import-$_nc_ibase"
    cp "$_nc_ifound" "$_nc_iback"
    rm -f "$_nc_ifound"
    printf '%s|%s\n' "$_nc_ifound" "$_nc_iback" >> "${_render_file}.imports-removed"
  done < "${_render_file}.imports"

  if ! "$NGINX_BIN" -t >/dev/null 2>&1; then
    nginx_restore
    rm -rf "$_staging"
    fail "nginx -t 校验失败，已回滚"
  fi
  if ! "$NGINX_BIN" -s reload >/dev/null 2>&1; then
    nginx_restore
    "$NGINX_BIN" -s reload >/dev/null 2>&1 || true
    rm -rf "$_staging"
    fail "nginx reload 失败，已回滚"
  fi

  _files_json="$(python3 - "$_targets" "$_backup_root" "$NGINX_ENABLED_DIR" "${_render_file}.imports-removed" <<'PY'
import hashlib, json, os, sys
targets, backup_root, enabled_dir, removed_file = sys.argv[1:5]
files = []
for line in open(targets, encoding="utf-8"):
    name, path, enabled = line.rstrip("\n").split("|")
    backup = os.path.join(backup_root, "knoshop-" + name)
    checksum = ""
    if os.path.exists(path):
        checksum = hashlib.sha256(open(path, "rb").read()).hexdigest()
    files.append({
        "path": path, "checksum": checksum,
        "backupPath": backup if os.path.exists(backup) else "",
        "linkPath": os.path.join(enabled_dir, "knoshop-" + name),
        "enabled": enabled == "true",
    })
for line in open(removed_file, encoding="utf-8"):
    path, backup = line.rstrip("\n").split("|")
    files.append({
        "path": path, "checksum": "",
        "backupPath": backup if os.path.exists(backup) else "",
        "linkPath": "", "enabled": False,
    })
print(json.dumps(files, ensure_ascii=False))
PY
)"
  rm -rf "$_staging"
  nginx_emit true "" "$NGINX_BIN" true "nginx 站点配置已应用" "$_render_file" "$_files_json"
}

nginx_rollback() {
  need_root
  _render_file="${KSHOP_PLAN_FILE}.nginx.json"
  _rollback_lines="${_render_file}.rollback"
  nginx_render > "$_render_file" || fail "nginx 配置渲染失败"
  python3 - "$KSHOP_PLAN_FILE" > "$_rollback_lines" <<'PY'
import json, sys
plan = json.load(open(sys.argv[1], encoding="utf-8"))
for item in plan.get("backupFiles") or []:
    print("%s|%s|%s|%s" % (
        item.get("path", ""), item.get("backupPath", ""),
        item.get("linkPath", ""), "true" if item.get("enabled") else "false"))
PY
  while IFS='|' read -r _nr_path _nr_backup _nr_link _nr_enabled; do
    [ -n "$_nr_path" ] || continue
    if [ -n "$_nr_backup" ] && [ -f "$_nr_backup" ]; then
      mkdir -p "$(dirname "$_nr_path")"
      cp "$_nr_backup" "$_nr_path.tmp.$$" && mv -f "$_nr_path.tmp.$$" "$_nr_path" || fail "回滚文件失败：$_nr_path"
    else
      rm -f "$_nr_path"
    fi
    if [ -n "$_nr_link" ]; then
      if [ "$_nr_enabled" = "true" ] && [ -f "$_nr_path" ]; then
        mkdir -p "$(dirname "$_nr_link")"
        ln -sfn "$_nr_path" "$_nr_link"
      else
        rm -f "$_nr_link"
      fi
    fi
  done < "$_rollback_lines"
  "$NGINX_BIN" -t >/dev/null 2>&1 || fail "回滚后 nginx -t 校验失败"
  "$NGINX_BIN" -s reload >/dev/null 2>&1 || fail "回滚后 nginx reload 失败"
  _files_json="$(python3 - "$KSHOP_PLAN_FILE" <<'PY'
import json, sys
plan = json.load(open(sys.argv[1], encoding="utf-8"))
print(json.dumps(plan.get("backupFiles") or [], ensure_ascii=False))
PY
)"
  nginx_emit true "" "$NGINX_BIN" true "nginx 站点配置已回滚" "$_render_file" "$_files_json"
}

nginx_render_action() {
  _nra_file="${KSHOP_PLAN_FILE}.nginx.json"
  nginx_render > "$_nra_file" || fail "nginx 配置渲染失败"
  nginx_emit true "" "" false "渲染预览（未落盘）" "$_nra_file"
  python3 - "$_nra_file" <<'PY'
import json, sys
data = json.load(open(sys.argv[1], encoding="utf-8"))
print("::knoshop:log:info:generated config:\n" + data.get("configText", ""))
PY
}

nginx_site_action() {
  need_root
  need_param site "$PARAM_SITE"
  _ns_file="$NGINX_AVAILABLE_DIR/knoshop-$PARAM_SITE"
  _ns_link="$NGINX_ENABLED_DIR/knoshop-$PARAM_SITE"
  case "$ACTION" in
    enable-site)
      [ -f "$_ns_file" ] || fail "站点不存在：$PARAM_SITE"
      mkdir -p "$NGINX_ENABLED_DIR"
      ln -sfn "$_ns_file" "$_ns_link"
      "$NGINX_BIN" -t >/dev/null 2>&1 || fail "nginx -t 校验失败"
      "$NGINX_BIN" -s reload >/dev/null 2>&1 || fail "nginx reload 失败"
      ;;
    disable-site)
      rm -f "$_ns_link"
      "$NGINX_BIN" -s reload >/dev/null 2>&1 || fail "nginx reload 失败"
      ;;
    delete-site)
      [ -f "$_ns_file" ] || fail "站点不存在：$PARAM_SITE"
      head -n 1 "$_ns_file" | grep -q "managed by knoshop" || fail "仅可删除 knoshop 托管站点"
      _ns_backup="$STATE_DIR/components/nginx/backups/$(date -u +%Y%m%dT%H%M%SZ)/knoshop-$PARAM_SITE"
      mkdir -p "$(dirname "$_ns_backup")"
      cp "$_ns_file" "$_ns_backup"
      rm -f "$_ns_file" "$_ns_link"
      "$NGINX_BIN" -s reload >/dev/null 2>&1 || fail "nginx reload 失败"
      ;;
    *) fail "不支持的站点动作：$ACTION" ;;
  esac
  _ns_scan="${KSHOP_PLAN_FILE}.scan.json"
  nginx_scan > "$_ns_scan"
  nginx_emit true "" "$NGINX_BIN" true "$KEY $ACTION 执行成功" "$_ns_scan"
}

probe_nginx() {
  _pn_scan="${KSHOP_PLAN_FILE:-/dev/null}.scan.json"
  nginx_scan > "$_pn_scan"
  _pn_data="$(cat "$_pn_scan")"
  case "$_pn_data" in
    *'"installed": true'*) _pn_installed=true ;;
    *) _pn_installed=false ;;
  esac
  # nginx -v 输出形如 "nginx version: nginx/1.28.3 (Ubuntu)"，提取纯版本号 1.28.3
  _pn_ver="$("$NGINX_BIN" -v 2>&1 | head -n 1 | sed -n 's/^nginx version: nginx\/\([0-9][0-9.]*\).*/\1/p')"
  nginx_emit "$_pn_installed" "$_pn_ver" "$NGINX_BIN" "$_pn_installed" "nginx 站点状态已刷新" "$_pn_scan"
}

# 组件契约 v2：通用配置动作。配置文档由后端写入 plan.json（KSHOP_PLAN_FILE）。
# render 只输出预览文本不落盘；configure 备份后原子写入并校验；rollback 从备份恢复。
config_action() {
  _target="/var/lib/knoshop/components/${KEY}/config.generated"
  _backup_root="/var/lib/knoshop/components/${KEY}/backups"
  _rendered="$(python3 - "$KSHOP_PLAN_FILE" <<'PY'
import json, sys
plan = json.load(open(sys.argv[1], encoding="utf-8"))
print(json.dumps(plan.get("config", {}), ensure_ascii=False, sort_keys=True, indent=2))
PY
)" || fail "配置文档解析失败"

  case "$ACTION" in
    render)
      python3 - "$_rendered" <<'PY'
import json, sys
print("::knoshop:result:" + json.dumps({
    "installed": True, "version": "", "path": "", "running": False,
    "detail": "渲染预览（未落盘）", "configText": sys.argv[1],
}, ensure_ascii=False))
PY
      printf '::knoshop:log:info:generated config:\n%s\n' "$_rendered"
      ;;
    configure)
      _prev="${KSHOP_PREV_CHECKSUM:-}"
      if [ -n "$_prev" ] && [ -f "$_target" ]; then
        _current="$(sha256sum "$_target" 2>/dev/null | cut -d' ' -f1 || true)"
        if [ "$_current" != "$_prev" ]; then
          printf '%s\n' "配置文件已被手工修改（checksum 不匹配），拒绝覆盖；请先 diff 确认。"
          exit 3
        fi
      fi
      mkdir -p "$(dirname "$_target")" "$_backup_root"
      _backup=""
      if [ -f "$_target" ]; then
        _backup="${_backup_root}/$(date -u +%Y%m%dT%H%M%SZ)/config.generated"
        mkdir -p "$(dirname "$_backup")"
        cp "$_target" "$_backup"
      fi
      _tmp="${_target}.tmp.$$"
      printf '%s\n' "$_rendered" > "$_tmp"
      mv -f "$_tmp" "$_target"
      _checksum="$(sha256sum "$_target" 2>/dev/null | cut -d' ' -f1 || true)"
      python3 - "$KEY" "$_target" "$_checksum" "$_backup" <<'PY'
import json, os, sys
key, path, checksum, backup = sys.argv[1:5]
text = open(path, encoding="utf-8", errors="replace").read() if os.path.exists(path) else ""
print("::knoshop:result:" + json.dumps({
    "installed": True, "detail": "配置已应用（通用适配器）",
    "appliedConfigPath": path, "checksum": checksum, "backedUpTo": backup,
    "configText": text,
    "files": [{"path": path, "checksum": checksum, "backupPath": backup}],
}, ensure_ascii=False))
PY
      ;;
    rollback)
      _source="$(python3 - "$KSHOP_PLAN_FILE" <<'PY'
import json, sys
plan = json.load(open(sys.argv[1], encoding="utf-8"))
print(plan.get("backupPath", ""))
PY
)" || fail "备份路径解析失败"
      [ -n "$_source" ] && [ -f "$_source" ] || fail "备份文件不存在或未提供：$_source"
      mkdir -p "$(dirname "$_target")"
      _tmp="${_target}.tmp.$$"
      cp "$_source" "$_tmp" && mv -f "$_tmp" "$_target" || fail "回滚失败"
      _checksum="$(sha256sum "$_target" 2>/dev/null | cut -d' ' -f1 || true)"
      python3 - "$KEY" "$_target" "$_checksum" "$_source" <<'PY'
import json, os, sys
key, path, checksum, source = sys.argv[1:5]
text = open(path, encoding="utf-8", errors="replace").read() if os.path.exists(path) else ""
print("::knoshop:result:" + json.dumps({
    "installed": True, "detail": "配置已回滚",
    "appliedConfigPath": path, "checksum": checksum, "backedUpTo": source,
    "configText": text,
    "files": [{"path": path, "checksum": checksum, "backupPath": source}],
}, ensure_ascii=False))
PY
      ;;
    *) fail "不支持的配置动作：$ACTION" ;;
  esac
}

# ---------- 组件契约 v2：journald 日志策略 adapter（SOP §8 示范：仅 schema + adapter） ----------

probe_journald() {
  _conf="/etc/systemd/journald.conf.d/knoshop.conf"
  _installed=false
  if command -v journalctl >/dev/null 2>&1; then _installed=true; fi
  _ver="$(journalctl --version 2>/dev/null | awk 'NR==1 {print $2; exit}')" || true
  _running=false
  if [ "$_installed" = true ] && systemctl is-active systemd-journald >/dev/null 2>&1; then
    _running=true
  fi
  _detail="使用系统默认 journald 配置"
  if [ -f "$_conf" ]; then _detail="knoshop 托管配置已应用"; fi
  result "$_installed" "$_ver" "" "$_running" "$_detail"
}

# 配置写入 /etc/systemd/journald.conf.d/knoshop.conf：备份 → 原子落盘 →
# systemd-analyze 语法检查 → 重启 systemd-journald；失败自动回滚备份。
journald_config_action() {
  _target="/etc/systemd/journald.conf.d/knoshop.conf"
  _backup_root="/var/lib/knoshop/components/journald/backups"
  _rendered="$(python3 - "$KSHOP_PLAN_FILE" <<'PY'
import json, sys
plan = json.load(open(sys.argv[1], encoding="utf-8"))
cfg = plan.get("config", {})
lines = ["# managed by knoshop: component=journald", "[Journal]"]
if cfg.get("storage"):
    lines.append(f"Storage={cfg.get('storage')}")
if cfg.get("compress") is not None:
    lines.append("Compress=" + ("yes" if cfg.get("compress") else "no"))
if cfg.get("forwardToSyslog") is not None:
    lines.append("ForwardToSyslog=" + ("yes" if cfg.get("forwardToSyslog") else "no"))
if cfg.get("maxUse"):
    lines.append(f"SystemMaxUse={cfg.get('maxUse')}")
try:
    days = int(cfg.get("keepDays") or 0)
except (TypeError, ValueError):
    days = 0
if days > 0:
    lines.append(f"MaxRetentionSec={days}day")
print("\n".join(lines))
PY
)" || fail "配置文档解析失败"

  _rollback_write() {
    if [ -n "$_backup" ]; then cp "$_backup" "$_target"; else rm -f "$_target"; fi
  }

  case "$ACTION" in
    render)
      python3 - "$_rendered" <<'PY'
import json, sys
print("::knoshop:result:" + json.dumps({
    "installed": True, "version": "", "path": "", "running": False,
    "detail": "渲染预览（未落盘）", "configText": sys.argv[1],
}, ensure_ascii=False))
PY
      printf '::knoshop:log:info:generated config:\n%s\n' "$_rendered"
      ;;
    configure)
      _prev="${KSHOP_PREV_CHECKSUM:-}"
      if [ -n "$_prev" ] && [ -f "$_target" ]; then
        _current="$(sha256sum "$_target" 2>/dev/null | cut -d' ' -f1 || true)"
        if [ "$_current" != "$_prev" ]; then
          printf '%s\n' "配置文件已被手工修改（checksum 不匹配），拒绝覆盖；请先 diff 确认。"
          exit 3
        fi
      fi
      mkdir -p "$(dirname "$_target")" "$_backup_root"
      _backup=""
      if [ -f "$_target" ]; then
        _backup="${_backup_root}/$(date -u +%Y%m%dT%H%M%SZ)/journald-knoshop.conf"
        mkdir -p "$(dirname "$_backup")"
        cp "$_target" "$_backup"
      fi
      _tmp="${_target}.tmp.$$"
      printf '%s\n' "$_rendered" > "$_tmp"
      mv -f "$_tmp" "$_target"
      if command -v systemd-analyze >/dev/null 2>&1; then
        if ! systemd-analyze cat-config systemd/journald.conf >/dev/null 2>&1; then
          _rollback_write
          fail "journald 配置语法检查未通过，已回滚"
        fi
      fi
      if command -v systemctl >/dev/null 2>&1 && systemctl is-active systemd-journald >/dev/null 2>&1; then
        if ! systemctl restart systemd-journald >/dev/null 2>&1; then
          _rollback_write
          fail "systemd-journald 重启失败，已回滚配置"
        fi
      fi
      _checksum="$(sha256sum "$_target" 2>/dev/null | cut -d' ' -f1 || true)"
      python3 - "$_target" "$_checksum" "$_backup" <<'PY'
import json, os, sys
path, checksum, backup = sys.argv[1:4]
text = open(path, encoding="utf-8", errors="replace").read() if os.path.exists(path) else ""
print("::knoshop:result:" + json.dumps({
    "installed": True, "detail": "journald 配置已应用",
    "appliedConfigPath": path, "checksum": checksum, "backedUpTo": backup,
    "configText": text,
    "files": [{"path": path, "checksum": checksum, "backupPath": backup}],
}, ensure_ascii=False))
PY
      ;;
    rollback)
      _source="$(python3 - "$KSHOP_PLAN_FILE" <<'PY'
import json, sys
plan = json.load(open(sys.argv[1], encoding="utf-8"))
print(plan.get("backupPath", ""))
PY
)" || fail "备份路径解析失败"
      [ -n "$_source" ] && [ -f "$_source" ] || fail "备份文件不存在或未提供：$_source"
      mkdir -p "$(dirname "$_target")"
      _tmp="${_target}.tmp.$$"
      cp "$_source" "$_tmp" && mv -f "$_tmp" "$_target" || fail "回滚失败"
      if command -v systemctl >/dev/null 2>&1 && systemctl is-active systemd-journald >/dev/null 2>&1; then
        systemctl restart systemd-journald >/dev/null 2>&1 || true
      fi
      _checksum="$(sha256sum "$_target" 2>/dev/null | cut -d' ' -f1 || true)"
      python3 - "$_target" "$_checksum" "$_source" <<'PY'
import json, os, sys
path, checksum, source = sys.argv[1:4]
text = open(path, encoding="utf-8", errors="replace").read() if os.path.exists(path) else ""
print("::knoshop:result:" + json.dumps({
    "installed": True, "detail": "journald 配置已回滚",
    "appliedConfigPath": path, "checksum": checksum, "backedUpTo": source,
    "configText": text,
    "files": [{"path": path, "checksum": checksum, "backupPath": source}],
}, ensure_ascii=False))
PY
      ;;
    *) fail "不支持的配置动作：$ACTION" ;;
  esac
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


