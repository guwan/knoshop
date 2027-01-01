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

# knoshop 自身安装脚本：架构识别 → 下载 release → 校验 sha256 → 建用户与目录 → 写 systemd → 启动
# 支持：KSHOP_VERSION、--uninstall、--port、--dry-run

# 默认自动跟随最新 release（GitHub API 解析 tag）；API 受限或失败时回退到固定兜底版本。
# 指定版本：curl … | KSHOP_VERSION=0.2.0 sudo bash  （或 --version 参数见下）
VERSION="${KSHOP_VERSION:-}"
PORT="8899"
UNINSTALL=0
DRY_RUN=0
BASE_URL="${KSHOP_DOWNLOAD_BASE:-https://github.com/guwan/knoshop/releases/download}"
INSTALL_DIR="/opt/knoshop"
DATA_DIR="/var/lib/knoshop"
LOG_DIR="/var/log/knoshop"
SERVICE_USER="knoshop"
UNIT_FILE="/etc/systemd/system/knoshop.service"

log() { printf '[knoshop] %s\n' "$*"; }
die() { printf '[knoshop] error: %s\n' "$*" >&2; exit 20; }

# 临时目录必须在脚本顶层（函数内 local 会让 EXIT trap 在返回后取不到变量）
TMP_DIR=""
trap 'if [ -n "$TMP_DIR" ]; then rm -rf "$TMP_DIR"; fi' EXIT

while [ "$#" -gt 0 ]; do
  case "$1" in
    --uninstall) UNINSTALL=1; shift ;;
    --port) PORT="${2:?--port requires a value}"; shift 2 ;;
    --dry-run) DRY_RUN=1; shift ;;
    --help)
      printf 'Usage: install.sh [--uninstall] [--port <port>] [--dry-run]\n'
      exit 0
      ;;
    *) die "unknown argument: $1" ;;
  esac
done

[ "$(id -u)" -eq 0 ] || die "root privileges are required"

case "$(uname -s)" in
  Linux) ;;
  *) die "only Linux is supported" ;;
esac

ARCH="$(uname -m)"
case "$ARCH" in
  x86_64) TARGET="linux-x64" ;;
  aarch64|arm64) TARGET="linux-arm64" ;;
  *) die "unsupported architecture: $ARCH" ;;
esac

# 未指定版本时查询最新 release tag（knoshop-vX.Y.Z → X.Y.Z）；查询失败回退兜底版本
if [ -z "$VERSION" ]; then
  VERSION="$(curl -fsSL --connect-timeout 15 --max-time 30 \
    https://api.github.com/repos/guwan/knoshop/releases/latest 2>/dev/null \
    | sed -n 's/.*"tag_name"[[:space:]]*:[[:space:]]*"knoshop-v\([^"]*\)".*/\1/p' | head -n 1 || true)"
  if [ -z "$VERSION" ]; then
    VERSION="0.2.0"
    log "无法解析最新版本，回退到固定版本 ${VERSION}（可用 KSHOP_VERSION=x.y.z 指定）"
  fi
fi
log "installing knoshop ${VERSION} for ${TARGET}"

run() {
  if [ "$DRY_RUN" -eq 1 ]; then
    printf '[dry-run] %s\n' "$*"
  else
    "$@"
  fi
}

do_uninstall() {
  log "stopping knoshop service"
  run systemctl stop knoshop || true
  run systemctl disable knoshop || true
  run rm -f "$UNIT_FILE"
  run systemctl daemon-reload
  log "service removed; data kept at $DATA_DIR (remove manually if desired)"
}

do_install() {
  log "capability probe: $(ksh_cap_summary)"
  _os_id="$(sed -n 's/^ID="\?\([^"]*\)"\?/\1/p' /etc/os-release 2>/dev/null | head -n 1 || true)"
  _os_ver="$(sed -n 's/^VERSION_ID="\?\([^"]*\)"\?/\1/p' /etc/os-release 2>/dev/null | head -n 1 || true)"
  case "$_os_id" in
    ubuntu|debian|rocky|rockylinux|almalinux)
      log "OS: ${_os_id:-unknown} ${_os_ver:-unknown} (declared compatibility matrix; see doc/兼容性矩阵.md for CI status)"
      ;;
    *)
      log "WARNING: OS ${_os_id:-unknown} ${_os_ver:-unknown} is UNTESTED and not in the declared compatibility matrix; proceeding by capability probe"
      ;;
  esac
  command -v curl >/dev/null 2>&1 || die "curl is required"
  command -v systemctl >/dev/null 2>&1 || die "systemd is required (no systemd environment detected)"
  ksh_cap_detect_pkg || die "no supported package manager detected (apt-get/dnf/yum/zypper/apk)"

  local archive="knoshop-${VERSION}-${TARGET}.tar.gz"
  local url="${BASE_URL}/knoshop-v${VERSION}/${archive}"
  TMP_DIR="$(mktemp -d)"

  log "downloading $url"
  run curl -fsSL "$url" -o "$TMP_DIR/$archive"
  log "downloading sha256sums.txt"
  run curl -fsSL "${BASE_URL}/knoshop-v${VERSION}/sha256sums.txt" -o "$TMP_DIR/sha256sums.txt"

  if [ "$DRY_RUN" -eq 0 ]; then
    (cd "$TMP_DIR" && grep " ${archive}\$" sha256sums.txt | sha256sum -c -) \
      || die "checksum verification failed"
  fi

  log "creating user and directories"
  run id -u "$SERVICE_USER" >/dev/null 2>&1 || run useradd --system --no-create-home --shell /usr/sbin/nologin "$SERVICE_USER"
  run mkdir -p "$INSTALL_DIR" "$DATA_DIR" "$LOG_DIR/jobs"
  run tar -xzf "$TMP_DIR/$archive" -C "$INSTALL_DIR"
  run chown -R "$SERVICE_USER:$SERVICE_USER" "$INSTALL_DIR" "$DATA_DIR" "$LOG_DIR"

  # 服务作业（服务包安装/应用部署/nginx 配置）需要 root 权限，为服务用户
  # 开免密 sudo（knoshop 以专用系统用户运行，不出现在登录口令面）。
  # 若不接受可改 systemd 单元 User=root，随后删除本文件。
  log "configuring passwordless sudo for $SERVICE_USER"
  if [ "$DRY_RUN" -eq 0 ] && ! command -v sudo >/dev/null 2>&1; then
    ksh_cap_pkg_install sudo || die "failed to install sudo via ${KSHOP_PKG_MANAGER}"
  fi
  local sudoers="/etc/sudoers.d/knoshop"
  if [ "$DRY_RUN" -eq 0 ]; then
    echo "$SERVICE_USER ALL=(ALL) NOPASSWD:ALL" > "$sudoers"
    chmod 440 "$sudoers"
    visudo -c -f "$sudoers" >/dev/null || { rm -f "$sudoers"; die "sudoers validation failed"; }
  fi

  local token=""
  if [ "$DRY_RUN" -eq 0 ]; then
    # 仅全新安装（无既有数据库）生成一次性初始化令牌；升级时保持现状，
    # 避免在已初始化的服务器上复活 token 造成「未初始化」的误导。
    if [ ! -f "$DATA_DIR/knoshop.db" ]; then
      token="$(openssl rand -hex 24 2>/dev/null || tr -dc 'a-f0-9' </dev/urandom | head -c 48)"
      printf '%s\n' "$token" > "$DATA_DIR/first-run.token"
      chown "$SERVICE_USER:$SERVICE_USER" "$DATA_DIR/first-run.token"
      chmod 600 "$DATA_DIR/first-run.token"
    fi
  fi

  log "writing systemd unit ($UNIT_FILE)"
  if [ "$DRY_RUN" -eq 0 ]; then
    cat > "$UNIT_FILE" <<EOF
[Unit]
Description=knoshop server installer
After=network-online.target
Wants=network-online.target

[Service]
Type=simple
User=$SERVICE_USER
Group=$SERVICE_USER
WorkingDirectory=$DATA_DIR
Environment=KSHOP_DATA_DIR=$DATA_DIR
Environment=KSHOP_ASSETS_DIR=$INSTALL_DIR/assets/web
ExecStart=$INSTALL_DIR/knoshop serve --host 0.0.0.0 --port $PORT
Restart=on-failure
RestartSec=3
# 注：不加 NoNewPrivileges/ProtectSystem 等沙箱限制——
# 服务作业需通过 sudo 提权写 /app、/usr/local、/etc/nginx 等系统路径，
# 这些选项会静默阻断提权与写入（表现为作业莫名失败）。

[Install]
WantedBy=multi-user.target
EOF
  fi

  run systemctl daemon-reload
  run systemctl enable knoshop
  run systemctl restart knoshop

  log "knoshop installed; open http://<this-host>:$PORT"
  if [ -n "$token" ]; then
    log "one-time initialization token: $token"
  fi
}

if [ "$UNINSTALL" -eq 1 ]; then
  do_uninstall
else
  do_install
fi


