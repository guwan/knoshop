#!/usr/bin/env bash
set -Eeuo pipefail

# knoshop 自身安装脚本：架构识别 → 下载 release → 校验 sha256 → 建用户与目录 → 写 systemd → 启动
# 支持：KSHOP_VERSION、--uninstall、--port、--dry-run

VERSION="${KSHOP_VERSION:-0.1.10}"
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
  command -v curl >/dev/null 2>&1 || die "curl is required"
  command -v systemctl >/dev/null 2>&1 || die "systemd is required (no systemd environment detected)"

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

  local token=""
  if [ "$DRY_RUN" -eq 0 ]; then
    token="$(openssl rand -hex 24 2>/dev/null || tr -dc 'a-f0-9' </dev/urandom | head -c 48)"
    printf '%s\n' "$token" > "$DATA_DIR/first-run.token"
    chown "$SERVICE_USER:$SERVICE_USER" "$DATA_DIR/first-run.token"
    chmod 600 "$DATA_DIR/first-run.token"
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
NoNewPrivileges=true
ProtectSystem=strict
ReadWritePaths=$DATA_DIR $LOG_DIR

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
