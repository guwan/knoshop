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
    die_step "$1" "root privileges are required" 4
  fi
}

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
  run_cmd apt-get update -y
  run_cmd apt-get install -y --no-install-recommends "$package"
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
  arch="$KSHOP_ARCH"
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

  local url="${source}/dist/v${version}/node-v${version}-linux-${arch}.tar.xz"
  case "$key" in
    java) url="${source}/jdk-${version}/jdk-${version}_linux-${arch}.tar.gz" ;;
  esac

  local tmp
  tmp="$(mktemp -d)"
  # shellcheck disable=SC2064
  trap 'rm -rf "$tmp"' RETURN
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

main() {
  do_check_os
  do_apt_install nginx "安装 nginx" "$(plan_item nginx package)" nginx
  do_tarball_install node "安装 Node.js" node
  step_begin s3 "安装 npm"
  if command -v npm >/dev/null 2>&1; then
    log_info "npm is bundled with Node.js; skipped"
    step_end s3 skip
  else
    die_step s3 "npm not found after Node.js installation" 14
  fi
  do_tarball_install java "安装 Java (Temurin)" java
  do_apt_install git "安装 git" "$(plan_item git package)" git
  log_info "standard pack installation finished"
}

main "$@"
