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
  run_cmd apt-get update -y
  run_cmd apt-get install -y --no-install-recommends "$package"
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
  run_cmd npm install -g "$binary"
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
  run_cmd curl -fsSL "$url" -o "$tmp/package.tar"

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

# 按 plan 中 item 的 method 分发：apt | tarball | npm_global | bundled
install_item() {
  local key="$1"
  local label="$2"
  local binary="$3"
  local method
  method="$(plan_item "$key" method)"
  case "$method" in
    apt) do_apt_install "$key" "$label" "$(plan_item "$key" package)" "$binary" ;;
    tarball) do_tarball_install "$key" "$label" "$binary" ;;
    npm_global) do_npm_global "$key" "$label" "$binary" ;;
    *)
      if command -v "$binary" >/dev/null 2>&1; then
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
  install_item nginx "安装 nginx" nginx
  install_item node "安装 Node.js" node
  install_item npm "安装 npm" npm
  install_item pnpm "安装 pnpm" pnpm
  install_item java "安装 Java (Temurin)" java
  install_item git "安装 git" git
  install_item postgresql "安装 PostgreSQL" psql
  install_item mysql "安装 MySQL" mysql
  install_item mariadb "安装 MariaDB" mariadbd
  install_item redis "安装 Redis" redis-server
  log_info "standard pack installation finished"
}

main "$@"
