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

# 标准服务包安装脚本。版本一律从 KSHOP_PLAN_FILE 读取，禁止硬编码。
# 输入：KSHOP_JOB_ID / KSHOP_PACK_CODE / KSHOP_OS_FAMILY / KSHOP_OS_VERSION /
#       KSHOP_ARCH / KSHOP_PLAN_FILE / KSHOP_DRY_RUN / KSHOP_FORCE
# 输出：::knoshop:step:begin:<key>:<label> / ::knoshop:log:<level>:<msg> /
#       ::knoshop:step:end:<key>:<ok|skip|fail>

: "${KSHOP_JOB_ID:?KSHOP_JOB_ID is required}"
: "${KSHOP_PACK_CODE:?KSHOP_PACK_CODE is required}"
: "${KSHOP_PLAN_FILE:?KSHOP_PLAN_FILE is required}"
: "${KSHOP_OS_FAMILY:?KSHOP_OS_FAMILY is required}"
: "${KSHOP_OS_VERSION:?KSHOP_OS_VERSION is required}"
: "${KSHOP_ARCH:?KSHOP_ARCH is required}"

export DEBIAN_FRONTEND=noninteractive
BACKUP_DIR="/var/lib/knoshop/packs/${KSHOP_PACK_CODE}/backup/$(date -u +%Y%m%dT%H%M%SZ)"
ROLLBACK_JOURNAL="${KSHOP_ROLLBACK_FILE:-$BACKUP_DIR/rollback.journal}"
ROLLBACK_DONE=0
DRY_RUN="${KSHOP_DRY_RUN:-0}"
FORCE="${KSHOP_FORCE:-0}"

step_begin() { printf '::knoshop:step:begin:%s:%s\n' "$1" "$2"; }
step_end()   { printf '::knoshop:step:end:%s:%s\n' "$1" "$2"; }
log_info()   { printf '::knoshop:log:info:%s\n' "$1"; }
log_warn()   { printf '::knoshop:log:warn:%s\n' "$1"; }
log_error()  { printf '::knoshop:log:error:%s\n' "$1" >&2; }

# 失败、取消或 SSH 断线（SIGHUP/SIGTERM）时自动回放回滚日志，避免半安装状态。
on_script_exit() {
  local rc="$1"
  if [ "$rc" -ne 0 ] && [ "$DRY_RUN" != "1" ] && [ "${KSHOP_NO_ROLLBACK:-0}" != "1" ] && [ "$ROLLBACK_DONE" = "0" ]; then
    ROLLBACK_DONE=1
    rollback_steps || true
  fi
}
trap 'on_script_exit $?' EXIT
trap 'exit 130' HUP INT TERM

die_step() {
  local key="$1"
  shift
  log_error "$*"
  step_end "$key" fail
  exit "${2:-14}"
}

plan_item() {
  ksh_agent_query pack get --plan "$KSHOP_PLAN_FILE" --key "$1" --field "$2"
}

# 安装计划中的全部条目键：单组件包/自定义包只装计划内条目，不再逐项兜底扫描
plan_keys() {
  ksh_agent_query pack keys --plan "$KSHOP_PLAN_FILE"
}

require_root() {
  if [ "$(id -u)" -ne 0 ]; then
    die_step "$1" "root privileges required: run knoshop as root, or grant NOPASSWD sudo to the service user (visudo: knoshop ALL=(ALL) NOPASSWD:ALL)" 4
  fi
}

# 本机非 root 执行时自提权（sudo NOPASSWD），保留 KSHOP_* 供脚本读取。
# 远程 SSH 通道由 run.sh 的 sudo 包装处理，不会走到这里；无 NOPASSWD 时按原样失败并给出指引。
if [ "$(id -u)" -ne 0 ]; then
  if sudo -n true 2>/dev/null; then
    log_info() { printf '::knoshop:log:info:%s\n' "$1"; }
    log_info "current user is not root, re-executing via sudo..."
    exec sudo -n -H --preserve-env=KSHOP_JOB_ID,KSHOP_PACK_CODE,KSHOP_PLAN_FILE,KSHOP_OS_FAMILY,KSHOP_OS_VERSION,KSHOP_ARCH,KSHOP_DRY_RUN,KSHOP_FORCE,KSHOP_PKG_MANAGER,KSHOP_PKG_BIN,KSHOP_SUPPORT_STATUS,KSHOP_SYSTEMD,KSHOP_FIREWALL,DEBIAN_FRONTEND bash "$0"
  fi
fi

run_cmd() {
  if [ "$DRY_RUN" = "1" ]; then
    log_info "[dry-run] $*"
  else
    "$@"
  fi
}

# 网络类命令必须有超时，否则 npm/apt/curl 卡住会让作业永远停在某个步骤。
# 有 GNU timeout 时硬超时；没有时退化为直接执行（再由各命令自身的超时参数兜底）。
run_cmd_timeout() {
  local seconds="$1"
  shift
  if [ "$DRY_RUN" = "1" ]; then
    log_info "[dry-run] $*"
    return 0
  fi
  log_info "exec (timeout ${seconds}s): $*"
  if command -v timeout >/dev/null 2>&1; then
    timeout --kill-after=10s "${seconds}s" "$@"
  else
    "$@"
  fi
}

backup_file() {
  local path="$1"
  local backup
  backup="$BACKUP_DIR/$(basename "$path")"
  if [ -e "$path" ] && [ "$DRY_RUN" != "1" ]; then
    mkdir -p "$BACKUP_DIR"
    cp -a "$path" "$BACKUP_DIR/"
    log_info "backed up $path"
    record_rollback file "$path" "$backup"
  else
    record_rollback file "$path" ""
  fi
}

# 执行前能力与兼容性预检查：按能力而非发行版名称决定是否可执行。
# 未测试系统明确告警，不因标签直接阻断；缺少必需能力则直接失败。
do_check_os() {
  step_begin s0 "检查系统能力与依赖"
  log_info "target: ${KSHOP_OS_FAMILY} ${KSHOP_OS_VERSION} (${KSHOP_ARCH})"
  log_info "capabilities: $(ksh_cap_summary)"
  case "${KSHOP_SUPPORT_STATUS:-untested}" in
    tested) ;;
    untested|unsupported)
      log_warn "OS ${KSHOP_OS_FAMILY} ${KSHOP_OS_VERSION} is marked ${KSHOP_SUPPORT_STATUS:-untested}; compatibility is unverified"
      ;;
  esac
  ksh_cap_detect_pkg || die_step s0 "no supported package manager detected (apt-get/dnf/yum/zypper/apk)" 10
  [ -d /etc/systemd/system ] && command -v systemctl >/dev/null 2>&1 \
    || die_step s0 "systemd is required (systemctl + /etc/systemd/system)" 10
  ksh_agent_bin >/dev/null 2>&1 || die_step s0 "knoshop-agent is required to read the install plan" 14
  command -v curl >/dev/null 2>&1 || die_step s0 "curl is required to download artifacts" 14
  command -v tar >/dev/null 2>&1 || die_step s0 "tar is required to unpack tarballs" 14
  require_root s0
  step_end s0 ok
}

# 统一包安装：命令与超时由 scripts/lib/capabilities.sh 按实际包管理器生成。
do_package_install() {
  local key="$1"
  local label="$2"
  local package="$3"
  step_begin "$key" "$label"
  if [ -z "$package" ]; then
    die_step "$key" "no package name in install plan" 14
  fi
  if command -v "$4" >/dev/null 2>&1 && [ "$FORCE" != "1" ]; then
    log_info "$4 already installed; skipped"
    step_end "$key" skip
    return
  fi
  if [ "$DRY_RUN" != "1" ]; then
    local candidate
    candidate="$(ksh_cap_pkg_candidate "$package")"
    log_info "${KSHOP_PKG_MANAGER} candidate for $package: ${candidate:-none}"
  fi
  if ! command -v "$4" >/dev/null 2>&1; then
    record_rollback package "$package" ""
  fi
  ksh_cap_pkg_update || die_step "$key" "${KSHOP_PKG_MANAGER} metadata refresh failed or timed out (600s)" 14
  ksh_cap_pkg_install "$package" || die_step "$key" "${KSHOP_PKG_MANAGER} install $package failed or timed out (900s)" 14
  step_end "$key" ok
}

do_npm_global() {
  local key="$1"
  local label="$2"
  local binary="$3"
  step_begin "$key" "$label"
  if command -v "$binary" >/dev/null 2>&1 && [ "$FORCE" != "1" ]; then
    log_info "$binary already installed; skipped"
    step_end "$key" skip
    return
  fi
  if ! command -v npm >/dev/null 2>&1; then
    die_step "$key" "npm is required to install $binary (install node first)" 14
  fi
  if ! command -v "$binary" >/dev/null 2>&1; then
    record_rollback npm_global "$binary" ""
  fi
  # npm 12 起默认拦截全局包的 install scripts（allowScripts 白名单）。
  # pnpm@12 等 CLI 依赖 postinstall 生成可执行文件，必须显式放行对应包。
  local allow_scripts="$binary"
  if [ "$binary" = "pnpm" ]; then
    allow_scripts="pnpm,@pnpm/exe"
  fi
  # npm 拉包可能很慢；先打日志，再限制重试/超时，避免作业静默挂死。
  # 官方源超时后自动回退 npmmirror，兼顾国内网络。
  log_info "installing $binary via npm registry (this may take a while)"
  if ! run_cmd_timeout 180 npm install -g --prefix /usr/local --allow-scripts="$allow_scripts" \
      --fetch-retries=1 --fetch-timeout=30000 "$binary"; then
    log_warn "npm 官方源安装 $binary 失败或超时，尝试 npmmirror 镜像"
    run_cmd_timeout 180 npm install -g --prefix /usr/local --allow-scripts="$allow_scripts" \
      --registry=https://registry.npmmirror.com --fetch-retries=1 --fetch-timeout=30000 "$binary" \
      || die_step "$key" "npm install -g $binary failed or timed out (official + npmmirror)" 14
  fi
  # 安装成功但命令不可见时立即失败并给出原因，避免延迟到事务核实阶段误报。
  if ! command -v "$binary" >/dev/null 2>&1; then
    die_step "$key" "$binary installed but executable not found in PATH (check npm allowScripts / global prefix)" 14
  fi
  step_end "$key" ok
}

do_tarball_install() {
  local key="$1"
  local label="$2"
  local binary="$3"
  local version
  local source
  local arch
  version="$(plan_item "$key" version)"
  source="$(plan_item "$key" source)"
  case "$KSHOP_ARCH" in
    x86_64) arch="x64" ;;
    *) arch="$KSHOP_ARCH" ;;
  esac
  step_begin "$key" "$label"

  if [ -z "$version" ] || [ -z "$source" ]; then
    die_step "$key" "no $key version in install plan" 14
  fi

  if command -v "$binary" >/dev/null 2>&1 && [ "$FORCE" != "1" ]; then
    local current
    current="$("$binary" --version 2>&1 | head -n 1 || true)"
    case "$current" in
      *"$version"*) log_info "$binary $version already installed; skipped"; step_end "$key" skip; return ;;
    esac
    log_warn "$binary exists but version differs: $current"
  fi

  local url
  case "$key" in
    # Temurin 官方 API：按特性版本号解析最新 GA 二进制（跟随小版本更新）
    java) url="${source}/latest/${version}/ga/linux/${arch}/jdk/hotspot/normal/eclipse" ;;
    # source 即发行版根（https://nodejs.org/dist），其下直接是 v<版本>/ 归档
    *) url="${source}/v${version}/node-v${version}-linux-${arch}.tar.xz" ;;
  esac

  # RETURN trap 在函数返回后求值，局部 tmp 届时已失效；用全局路径避免 set -u 下 unbound variable。
  KSHOP_TMP_DIR="$(mktemp -d)"
  local tmp="$KSHOP_TMP_DIR"
  trap 'rm -rf -- "$KSHOP_TMP_DIR"' RETURN
  log_info "downloading $url"
  run_cmd_timeout 600 curl -fsSL --connect-timeout 20 --max-time 540 "$url" -o "$tmp/package.tar" \
    || die_step "$key" "download failed or timed out: $url" 14

  if [ "$DRY_RUN" != "1" ]; then
    backup_file "/usr/local/${key}-${version}"
    mkdir -p "/usr/local/${key}-${version}"
    tar -xf "$tmp/package.tar" -C "/usr/local/${key}-${version}" --strip-components=1
    # node 官方二进制动态链接 libatomic.so.1，部分系统未预装该库，直接使用会报
    # "error while loading shared libraries: libatomic.so.1"。解压后先试运行，
    # 失败时按包管理器安装 libatomic（libatomic1/libatomic）后重试。
    if [ "$key" = "node" ]; then
      if ! "/usr/local/${key}-${version}/bin/node" -e '' >/dev/null 2>&1; then
        log_warn "downloaded node failed to start; installing libatomic runtime"
        if pkg="$(ksh_cap_pkg_for libatomic libatomic1 libatomic)"; then
          ksh_cap_pkg_update || true
          ksh_cap_pkg_install "$pkg" \
            || die_step "$key" "install $pkg failed (required by the node binary)" 14
        else
          "/usr/local/${key}-${version}/bin/node" --version || true
          die_step "$key" "node binary failed to start and no libatomic package found" 14
        fi
        "/usr/local/${key}-${version}/bin/node" --version \
          || die_step "$key" "node still fails to start after installing libatomic" 14
      fi
      log_info "node runtime check: $(/usr/local/${key}-${version}/bin/node --version)"
    fi
    ln -sfn "/usr/local/${key}-${version}/bin/${binary}" "/usr/local/bin/${binary}"
    if [ "$key" = "node" ]; then
      ln -sfn "/usr/local/${key}-${version}/bin/npm" /usr/local/bin/npm
      ln -sfn "/usr/local/${key}-${version}/bin/npx" /usr/local/bin/npx
      # npm 按自身真实路径推导全局 prefix，会把 -g 装到 /usr/local/node-<ver> 下（不在默认 PATH）；
      # 固定到 /usr/local 后全局命令统一落在 /usr/local/bin，所有用户与核实脚本均可见。
      # 保留 /etc/npmrc 中已有配置，仅覆盖 prefix
      if [ -f /etc/npmrc ]; then
        sed -i '/^prefix=/d' /etc/npmrc
      fi
      printf 'prefix=/usr/local\n' >> /etc/npmrc
    fi
  fi
  step_end "$key" ok
}

# 通用单二进制安装：URL = <source>/linux-<arch>/<package>，落盘 /usr/local/bin/<binary>。
# 适用于官方分发单文件二进制的组件（如 MinIO 的 mc 客户端）。
do_binary_install() {
  local key="$1"
  local label="$2"
  local binary="$3"
  step_begin "$key" "$label"
  if command -v "$binary" >/dev/null 2>&1 && [ "$FORCE" != "1" ]; then
    log_info "$binary already installed; skipped"
    step_end "$key" skip
    return
  fi
  local source package arch url
  source="$(plan_item "$key" source)"
  package="$(plan_item "$key" package)"
  case "$KSHOP_ARCH" in
    x86_64) arch="amd64" ;;
    aarch64|arm64) arch="arm64" ;;
    *) die_step "$key" "unsupported arch for binary install: $KSHOP_ARCH" 14 ;;
  esac
  if [ -z "$source" ] || [ -z "$package" ]; then
    die_step "$key" "no $key source/package in install plan" 14
  fi
  url="${source}/linux-${arch}/${package}"
  log_info "downloading $url"
  run_cmd_timeout 600 curl -fsSL --connect-timeout 20 --max-time 540 "$url" -o "/usr/local/bin/${binary}.tmp" \
    || die_step "$key" "download failed or timed out: $url" 14
  if [ "$DRY_RUN" != "1" ]; then
    mkdir -p /usr/local/bin
    backup_file "/usr/local/bin/${binary}"
    chmod 755 "/usr/local/bin/${binary}.tmp"
    mv -f "/usr/local/bin/${binary}.tmp" "/usr/local/bin/${binary}"
  fi
  step_end "$key" ok
}

# MinIO Server：官方单二进制 + 专用系统用户 + systemd 服务。
# 凭据写入 /etc/default/minio（首次随机生成，之后不覆盖），数据目录 /var/lib/minio。
install_minio() {
  step_begin minio "安装 MinIO Server"
  if command -v minio >/dev/null 2>&1 && [ "$FORCE" != "1" ]; then
    log_info "minio already installed; skipped"
    step_end minio skip
    return
  fi
  local source package arch url
  source="$(plan_item minio source)"
  package="$(plan_item minio package)"
  case "$KSHOP_ARCH" in
    x86_64) arch="amd64" ;;
    aarch64|arm64) arch="arm64" ;;
    *) die_step minio "unsupported arch for minio install: $KSHOP_ARCH" 14 ;;
  esac
  if [ -z "$source" ]; then
    die_step minio "no minio source in install plan" 14
  fi
  url="${source}/linux-${arch}/${package:-minio}"
  log_info "downloading $url"
  run_cmd_timeout 600 curl -fsSL --connect-timeout 20 --max-time 540 "$url" -o /usr/local/bin/minio.tmp \
    || die_step minio "download failed or timed out: $url" 14
  if [ "$DRY_RUN" = "1" ]; then
    log_info "[dry-run] install minio binary and systemd service"
    step_end minio ok
    return
  fi
  mkdir -p /usr/local/bin
  backup_file /usr/local/bin/minio
  chmod 755 /usr/local/bin/minio.tmp
  mv -f /usr/local/bin/minio.tmp /usr/local/bin/minio
  id minio-user >/dev/null 2>&1 || useradd -r -s /usr/sbin/nologin minio-user
  mkdir -p /var/lib/minio
  chown -R minio-user:minio-user /var/lib/minio
  if [ ! -f /etc/default/minio ]; then
    local root_password
    root_password="$(head -c 32 /dev/urandom | od -An -tx1 | tr -d ' \n')"
    printf 'MINIO_ROOT_USER=minioadmin\nMINIO_ROOT_PASSWORD=%s\n' "$root_password" > /etc/default/minio
    chmod 600 /etc/default/minio
    log_warn "MinIO root 凭据已写入 /etc/default/minio（用户 minioadmin，密码随机生成），请及时查看并修改"
  fi
  record_rollback file /etc/systemd/system/minio.service ""
  cat > /etc/systemd/system/minio.service <<'UNIT'
[Unit]
Description=MinIO Object Storage
After=network-online.target
Wants=network-online.target

[Service]
User=minio-user
Group=minio-user
EnvironmentFile=/etc/default/minio
ExecStart=/usr/local/bin/minio server /var/lib/minio --console-address ":9001"
Restart=on-failure
LimitNOFILE=65536

[Install]
WantedBy=multi-user.target
UNIT
  systemctl daemon-reload
  systemctl enable --now minio
  step_end minio ok
}

# Caddy：优先使用已配置仓库；若 apt 能力可用但仓库缺包，则配置官方 Cloudsmith apt 源。
install_caddy() {
  step_begin caddy "安装 Caddy"
  if command -v caddy >/dev/null 2>&1 && [ "$FORCE" != "1" ]; then
    log_info "caddy already installed; skipped"
    step_end caddy skip
    return
  fi
  if [ "$DRY_RUN" = "1" ]; then
    log_info "[dry-run] 使用 ${KSHOP_PKG_MANAGER} 安装 caddy（必要时配置官方源）"
    step_end caddy ok
    return
  fi
  if ksh_cap_pkg_available caddy; then
    log_info "caddy is available in configured ${KSHOP_PKG_MANAGER} repositories"
    ksh_cap_pkg_update || die_step caddy "${KSHOP_PKG_MANAGER} metadata refresh failed" 14
    ksh_cap_pkg_install caddy || die_step caddy "${KSHOP_PKG_MANAGER} install caddy failed or timed out" 14
    step_end caddy ok
    return
  fi
  if [ "${KSHOP_PKG_MANAGER:-}" != "apt" ]; then
    die_step caddy "caddy is not available in configured ${KSHOP_PKG_MANAGER:-unknown} repositories; no verified repository bootstrap for this package manager" 14
  fi
  log_warn "caddy not found in apt repositories; configuring official Cloudsmith apt repository"
  ksh_cap_pkg_install debian-keyring || die_step caddy "apt 依赖安装失败" 14
  ksh_cap_pkg_install debian-archive-keyring || die_step caddy "apt 依赖安装失败" 14
  ksh_cap_pkg_install apt-transport-https || die_step caddy "apt 依赖安装失败" 14
  mkdir -p /usr/share/keyrings /etc/apt/sources.list.d
  curl -1sLf --connect-timeout 20 --max-time 120 'https://dl.cloudsmith.io/public/caddy/stable/gpg.key' -o /usr/share/keyrings/caddy-stable-archive-keyring.asc \
    || die_step caddy "下载 Caddy GPG key 失败" 14
  curl -1sLf --connect-timeout 20 --max-time 120 'https://dl.cloudsmith.io/public/caddy/stable/debian.deb.txt' -o /etc/apt/sources.list.d/caddy-stable.list \
    || die_step caddy "下载 Caddy apt 源失败" 14
  ksh_cap_pkg_update || die_step caddy "apt-get update 失败或超时 (600s)" 14
  ksh_cap_pkg_install caddy || die_step caddy "apt-get install caddy 失败或超时 (900s)" 14
  step_end caddy ok
}

# 按 plan 中 item 的 method 分发：apt/dnf/yum/zypper/apk | binary | tarball | npm_global | bundled
install_item() {
  local key="$1"
  local label="$2"
  local binary="$3"
  local method
  method="$(plan_item "$key" method)"
  case "$method" in
    apt|dnf|yum|zypper|apk|package) do_package_install "$key" "$label" "$(plan_item "$key" package)" "$binary" ;;
    binary) do_binary_install "$key" "$label" "$binary" ;;
    tarball) do_tarball_install "$key" "$label" "$binary" ;;
    npm_global) do_npm_global "$key" "$label" "$binary" ;;
    *)
      if [ -z "$method" ]; then
        # 该组件不在本包的安装计划中（standard 包不含数据库等可选项）：直接跳过
        log_info "$key not in install plan; skipped"
        step_begin "$key" "$label"
        step_end "$key" skip
      elif command -v "$binary" >/dev/null 2>&1; then
        log_info "$key ($method) already available; skipped"
        step_begin "$key" "$label"
        step_end "$key" skip
      else
        die_step "$key" "$key not found (method: $method)" 14
      fi
      ;;
  esac
}

main() {
  do_check_os
  # 按安装计划逐项分发：standard/单组件包/自定义包共用本脚本，计划里有什么装什么
  while IFS= read -r key; do
    [ -n "$key" ] || continue
    case "$key" in
      nginx) install_item nginx "安装 nginx" nginx ;;
      node) install_item node "安装 Node.js" node ;;
      npm) install_item npm "安装 npm" npm ;;
      pnpm) install_item pnpm "安装 pnpm" pnpm ;;
      java) install_item java "安装 Java (Temurin)" java ;;
      git) install_item git "安装 git" git ;;
      postgresql) install_item postgresql "安装 PostgreSQL" psql ;;
      mysql) install_item mysql "安装 MySQL" mysql ;;
      mariadb) install_item mariadb "安装 MariaDB" mariadbd ;;
      redis) install_item redis "安装 Redis" redis-server ;;
      docker) install_item docker "安装 Docker (docker.io)" docker ;;
      python3) install_item python3 "安装 Python 3" python3 ;;
      pip) install_item pip "安装 pip" pip3 ;;
      venv) install_item venv "安装 Python venv" python3 ;;
      pm2) install_item pm2 "安装 pm2 (npm 全局)" pm2 ;;
      ufw) install_item ufw "安装 UFW 防火墙" ufw ;;
      fail2ban) install_item fail2ban "安装 Fail2Ban" fail2ban-client ;;
      curl|wget|unzip|jq|htop|vnstat|ncdu|tree) install_item "$key" "安装 $key" "$key" ;;
      node-exporter) install_item node-exporter "安装 Node Exporter" prometheus-node-exporter ;;
      caddy) install_caddy ;;
      minio) install_minio ;;
      mc) install_item mc "安装 MinIO Client (mc)" mc ;;
      *) log_warn "unknown plan item: $key; skipped" ;;
    esac
  done < <(plan_keys)
  log_info "${KSHOP_PACK_CODE} pack installation finished"
}

main "$@"


