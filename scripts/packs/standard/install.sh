#!/usr/bin/env bash
set -Eeuo pipefail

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
DRY_RUN="${KSHOP_DRY_RUN:-0}"
FORCE="${KSHOP_FORCE:-0}"

step_begin() { printf '::knoshop:step:begin:%s:%s\n' "$1" "$2"; }
step_end()   { printf '::knoshop:step:end:%s:%s\n' "$1" "$2"; }
log_info()   { printf '::knoshop:log:info:%s\n' "$1"; }
log_warn()   { printf '::knoshop:log:warn:%s\n' "$1"; }
log_error()  { printf '::knoshop:log:error:%s\n' "$1" >&2; }

die_step() {
  local key="$1"
  shift
  log_error "$*"
  step_end "$key" fail
  exit "${2:-14}"
}

plan_item() {
  python3 - "$KSHOP_PLAN_FILE" "$1" "$2" <<'PY'
import json, sys
plan = json.load(open(sys.argv[1], encoding="utf-8"))
key, field = sys.argv[2], sys.argv[3]
item = next((i for i in plan.get("items", []) if i.get("key") == key), {})
value = item.get(field, "")
if isinstance(value, list):
    print(",".join(str(v) for v in value))
else:
    print(value)
PY
}

# 安装计划中的全部条目键：单组件包/自定义包只装计划内条目，不再逐项兜底扫描
plan_keys() {
  python3 - "$KSHOP_PLAN_FILE" <<'PY'
import json, sys
plan = json.load(open(sys.argv[1], encoding="utf-8"))
for item in plan.get("items", []):
    print(item.get("key", ""))
PY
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
    exec sudo -n --preserve-env=KSHOP_JOB_ID,KSHOP_PACK_CODE,KSHOP_PLAN_FILE,KSHOP_OS_FAMILY,KSHOP_OS_VERSION,KSHOP_ARCH,KSHOP_DRY_RUN,KSHOP_FORCE,DEBIAN_FRONTEND bash "$0"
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
  if [ -e "$path" ] && [ "$DRY_RUN" != "1" ]; then
    mkdir -p "$BACKUP_DIR"
    cp -a "$path" "$BACKUP_DIR/"
    log_info "backed up $path"
  fi
}

do_check_os() {
  step_begin s0 "检查系统与依赖"
  case "$KSHOP_OS_FAMILY" in
    ubuntu|debian) ;;
    *) die_step s0 "unsupported OS family: $KSHOP_OS_FAMILY" 10 ;;
  esac
  command -v python3 >/dev/null 2>&1 || die_step s0 "python3 is required to read the install plan" 14
  require_root s0
  step_end s0 ok
}

do_apt_install() {
  local key="$1"
  local label="$2"
  local package="$3"
  step_begin "$key" "$label"
  if command -v "$4" >/dev/null 2>&1 && [ "$FORCE" != "1" ]; then
    log_info "$4 already installed; skipped"
    step_end "$key" skip
    return
  fi
  if [ "$DRY_RUN" != "1" ]; then
    local candidate
    candidate="$(apt-cache policy "$package" 2>/dev/null | awk '/Candidate:/{print $2}')"
    log_info "apt candidate for $package: ${candidate:-none}"
  fi
  run_cmd_timeout 600 apt-get update -y || die_step "$key" "apt-get update failed or timed out (600s)" 14
  run_cmd_timeout 900 apt-get install -y --no-install-recommends "$package" || die_step "$key" "apt-get install $package failed or timed out (900s)" 14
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
  # npm 拉包可能很慢；先打日志，再限制重试/超时，避免作业静默挂死。
  # 官方源超时后自动回退 npmmirror，兼顾国内网络。
  log_info "installing $binary via npm registry (this may take a while)"
  if ! run_cmd_timeout 180 npm install -g --fetch-retries=1 --fetch-timeout=30000 "$binary"; then
    log_warn "npm 官方源安装 $binary 失败或超时，尝试 npmmirror 镜像"
    run_cmd_timeout 180 npm install -g --registry=https://registry.npmmirror.com --fetch-retries=1 --fetch-timeout=30000 "$binary" \
      || die_step "$key" "npm install -g $binary failed or timed out (official + npmmirror)" 14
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
    ln -sfn "/usr/local/${key}-${version}/bin/${binary}" "/usr/local/bin/${binary}"
    if [ "$key" = "node" ]; then
      ln -sfn "/usr/local/${key}-${version}/bin/npm" /usr/local/bin/npm
      ln -sfn "/usr/local/${key}-${version}/bin/npx" /usr/local/bin/npx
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

# Caddy：官方 apt 仓库（dl.cloudsmith.io），自动 HTTPS；apt 发行版自带源版本过旧或缺包。
install_caddy() {
  step_begin caddy "安装 Caddy (官方 apt 仓库)"
  if command -v caddy >/dev/null 2>&1 && [ "$FORCE" != "1" ]; then
    log_info "caddy already installed; skipped"
    step_end caddy skip
    return
  fi
  if [ "$DRY_RUN" = "1" ]; then
    log_info "[dry-run] 配置 Caddy 官方 apt 仓库并安装 caddy"
    step_end caddy ok
    return
  fi
  run_cmd_timeout 300 apt-get install -y --no-install-recommends debian-keyring debian-archive-keyring apt-transport-https curl \
    || die_step caddy "apt 依赖安装失败" 14
  mkdir -p /usr/share/keyrings /etc/apt/sources.list.d
  curl -1sLf --connect-timeout 20 --max-time 120 'https://dl.cloudsmith.io/public/caddy/stable/gpg.key' -o /usr/share/keyrings/caddy-stable-archive-keyring.asc \
    || die_step caddy "下载 Caddy GPG key 失败" 14
  curl -1sLf --connect-timeout 20 --max-time 120 'https://dl.cloudsmith.io/public/caddy/stable/debian.deb.txt' -o /etc/apt/sources.list.d/caddy-stable.list \
    || die_step caddy "下载 Caddy apt 源失败" 14
  run_cmd_timeout 600 apt-get update -y || die_step caddy "apt-get update 失败或超时 (600s)" 14
  run_cmd_timeout 900 apt-get install -y --no-install-recommends caddy || die_step caddy "apt-get install caddy 失败或超时 (900s)" 14
  step_end caddy ok
}

# 按 plan 中 item 的 method 分发：apt | binary | tarball | npm_global | bundled
install_item() {
  local key="$1"
  local label="$2"
  local binary="$3"
  local method
  method="$(plan_item "$key" method)"
  case "$method" in
    apt) do_apt_install "$key" "$label" "$(plan_item "$key" package)" "$binary" ;;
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
