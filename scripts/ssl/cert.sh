#!/usr/bin/env bash
set -Eeuo pipefail

# SSL 证书管理脚本（服务端执行）：基于 acme.sh 支持 Let's Encrypt / ZeroSSL。
# 输入：KSHOP_SSL_ACTION(probe|issue|renew|nginx-config) / KSHOP_SSL_DOMAIN /
#       KSHOP_SSL_CA(letsencrypt|zerossl) / KSHOP_SSL_EMAIL / KSHOP_SSL_EAB_KID /
#       KSHOP_SSL_EAB_HMAC / KSHOP_SSL_APP_PORT
# 输出：::knoshop:step:* / ::knoshop:log:<level>:<msg> / ::knoshop:result:<json>

: "${KSHOP_SSL_ACTION:?KSHOP_SSL_ACTION is required}"
: "${KSHOP_SSL_DOMAIN:?KSHOP_SSL_DOMAIN is required}"

DOMAIN="${KSHOP_SSL_DOMAIN}"
CA="${KSHOP_SSL_CA:-letsencrypt}"
EMAIL="${KSHOP_SSL_EMAIL:-}"
EAB_KID="${KSHOP_SSL_EAB_KID:-}"
EAB_HMAC="${KSHOP_SSL_EAB_HMAC:-}"
APP_PORT="${KSHOP_SSL_APP_PORT:-0}"
CERT_DIR="/etc/nginx/ssl/${DOMAIN}"
FULLCHAIN="${CERT_DIR}/fullchain.pem"
PRIVKEY="${CERT_DIR}/privkey.pem"
ACME="${ACME_HOME:-/root/.acme.sh}/acme.sh"

step_begin() { printf '::knoshop:step:begin:%s:%s\n' "$1" "$2"; }
step_end()   { printf '::knoshop:step:end:%s:%s\n' "$1" "$2"; }
log_info()   { printf '::knoshop:log:info:%s\n' "$1"; }
log_warn()   { printf '::knoshop:log:warn:%s\n' "$1"; }
log_error()  { printf '::knoshop:log:error:%s\n' "$1" >&2; }

die() {
  log_error "$1"
  printf '::knoshop:result:%s\n' "{\"installed\":false,\"detail\":$(printf '%s' "$1" | python3 -c 'import json,sys; print(json.dumps(sys.stdin.read()))')}"
  exit 14
}

# 读取证书到期时间与签发者；无证书时 result.installed=false
check_cert() {
  if [ ! -f "$FULLCHAIN" ]; then
    printf '::knoshop:result:%s\n' '{"installed":false}'
    return 0
  fi
  local enddate issuer subject
  enddate="$(openssl x509 -in "$FULLCHAIN" -noout -enddate 2>/dev/null | sed 's/^notAfter=//' || true)"
  issuer="$(openssl x509 -in "$FULLCHAIN" -noout -issuer 2>/dev/null | sed 's/^issuer=//' || true)"
  subject="$(openssl x509 -in "$FULLCHAIN" -noout -subject 2>/dev/null | sed 's/^subject=//' || true)"
  local iso
  iso="$(python3 - "$enddate" <<'PY'
import sys, datetime
raw = sys.argv[1].strip()
try:
    dt = datetime.datetime.strptime(raw, "%b %d %H:%M:%S %Y %Z")
    print(dt.replace(tzinfo=datetime.timezone.utc).isoformat())
except Exception:
    print(raw)
PY
)"
  printf '::knoshop:result:%s\n' "{\"installed\":true,\"expiresAt\":\"$iso\",\"issuer\":\"$issuer\",\"subject\":\"$subject\",\"certPath\":\"$FULLCHAIN\"}"
}

ensure_acme() {
  step_begin "acme" "安装/检查 acme.sh"
  if [ ! -x "$ACME" ]; then
    log_info "installing acme.sh"
    curl -fsSL --connect-timeout 20 --max-time 120 https://get.acme.sh | sh -s email="${EMAIL:-admin@localhost}" >/dev/null 2>&1 \
      || die "acme.sh 安装失败"
  fi
  [ -x "$ACME" ] || die "acme.sh 不可执行：$ACME"
  step_end "acme" ok
}

register_account() {
  step_begin "account" "注册 ACME 账号（$CA）"
  local server_args=()
  case "$CA" in
    zerossl)
      server_args=(--server zerossl)
      if [ -n "$EAB_KID" ] && [ -n "$EAB_HMAC" ]; then
        server_args+=(--eab-kid "$EAB_KID" --eab-hmac-key "$EAB_HMAC")
      fi
      ;;
    *) server_args=(--server letsencrypt) ;;
  esac
  if [ ! -f "/root/.acme.sh/ca/${CA}/account.conf" ] && [ ! -f "$HOME/.acme.sh/ca/${CA}/account.conf" ]; then
    "$ACME" --register-account -m "${EMAIL:-admin@localhost}" "${server_args[@]}" || die "ACME 账号注册失败（ZeroSSL 需要 EAB kid/hmac）"
  fi
  step_end "account" ok
}

issue_cert() {
  step_begin "issue" "签发证书 $DOMAIN（$CA）"
  local server_arg=""
  [ "$CA" = "zerossl" ] && server_arg="--server zerossl"
  local mode="nginx"
  if ! command -v nginx >/dev/null 2>&1 || ! systemctl is-active nginx >/dev/null 2>&1; then
    mode="standalone"
  fi
  log_info "issue mode: $mode"
  local ok=0
  if [ "$mode" = "nginx" ]; then
    "$ACME" --issue -d "$DOMAIN" --nginx $server_arg && ok=1 \
      || log_warn "nginx mode failed, fallback to standalone"
  fi
  if [ "$ok" != "1" ]; then
    "$ACME" --issue -d "$DOMAIN" --standalone $server_arg || die "证书签发失败：$DOMAIN"
  fi
  step_end "issue" ok
}

install_cert() {
  step_begin "install" "安装证书到 $CERT_DIR 并重载 nginx"
  mkdir -p "$CERT_DIR"
  local reload_cmd="nginx -s reload 2>/dev/null || systemctl reload nginx 2>/dev/null || true"
  "$ACME" --install-cert -d "$DOMAIN" \
    --fullchain-file "$FULLCHAIN" \
    --key-file "$PRIVKEY" \
    --reloadcmd "$reload_cmd" || die "证书安装失败：$DOMAIN"
  chmod 600 "$PRIVKEY" 2>/dev/null || true
  # acme.sh 自带 cron 自动续期；确认存在，缺失则补装
  if ! crontab -l 2>/dev/null | grep -q "acme.sh"; then
    ("$ACME" --install-cron >/dev/null 2>&1) || log_warn "cron 安装失败，续期依赖执行体定时任务"
  fi
  step_end "install" ok
}

renew_cert() {
  step_begin "renew" "续期证书 $DOMAIN"
  local server_arg=""
  [ "$CA" = "zerossl" ] && server_arg="--server zerossl"
  "$ACME" --renew -d "$DOMAIN" --force $server_arg || die "证书续期失败：$DOMAIN"
  step_end "renew" ok
}

nginx_config() {
  step_begin "nginx" "写入 nginx SSL 配置"
  if [ ! -f "$FULLCHAIN" ]; then
    die "证书尚未签发，无法配置 nginx：$FULLCHAIN"
  fi
  local conf="/etc/nginx/conf.d/knoshop-ssl-${DOMAIN}.conf"
  local port="${APP_PORT:-0}"
  mkdir -p /etc/nginx/conf.d
  {
    if [ "$port" != "0" ]; then
      cat <<NGINX
server {
    listen 80;
    server_name ${DOMAIN};
    return 301 https://\$host\$request_uri;
}
server {
    listen 443 ssl;
    http2 on;
    server_name ${DOMAIN};
    ssl_certificate ${FULLCHAIN};
    ssl_certificate_key ${PRIVKEY};
    ssl_protocols TLSv1.2 TLSv1.3;
    ssl_ciphers HIGH:!aNULL:!MD5;
    ssl_session_cache shared:SSL:10m;
    location / {
        proxy_pass http://127.0.0.1:${port};
        proxy_set_header Host \$host;
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto \$scheme;
    }
}
NGINX
    else
      cat <<NGINX
server {
    listen 80;
    server_name ${DOMAIN};
    return 301 https://\$host\$request_uri;
}
server {
    listen 443 ssl;
    http2 on;
    server_name ${DOMAIN};
    ssl_certificate ${FULLCHAIN};
    ssl_certificate_key ${PRIVKEY};
    ssl_protocols TLSv1.2 TLSv1.3;
    ssl_ciphers HIGH:!aNULL:!MD5;
    ssl_session_cache shared:SSL:10m;
}
NGINX
    fi
  } > "$conf"
  nginx -t || die "nginx 配置校验失败：$conf"
  nginx -s reload 2>/dev/null || systemctl reload nginx 2>/dev/null || die "nginx 重载失败"
  log_info "nginx 配置已写入 $conf"
  step_end "nginx" ok
}

case "$KSHOP_SSL_ACTION" in
  probe) check_cert ;;
  issue)
    ensure_acme
    register_account
    issue_cert
    install_cert
    check_cert
    ;;
  renew)
    ensure_acme
    renew_cert
    install_cert
    check_cert
    ;;
  nginx-config) nginx_config ;;
  *) die "未知动作：$KSHOP_SSL_ACTION" ;;
esac
