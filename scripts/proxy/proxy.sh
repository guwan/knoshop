#!/usr/bin/env bash
#
# proxy.sh —— Ubuntu 一键开启 / 关闭 v2rayN 代理（HTTP + SOCKS5 混合端口）
#
# knoshop 面板集成版：由 knoshop 通过作业管线调用 `on <host> <port>` / `off` /
# `json`（机器可读状态），交互菜单仅供人工 SSH 使用。
#
# 直接运行不加参数，会进入交互菜单：
#     ./proxy.sh
#
# 也支持命令行参数（适合写进脚本或 ssh 远程调用）：
#     ./proxy.sh on              开启（用默认/上次记住的服务器）
#     ./proxy.sh on 1.2.3.4 10808 指定服务器和端口
#     ./proxy.sh off             关闭
#     ./proxy.sh status          查看状态
#     ./proxy.sh json            机器可读状态（JSON，供 knoshop 面板消费）
#     ./proxy.sh host 1.2.3.4    修改默认服务器地址
#     ./proxy.sh install         安装到 /usr/local/bin，之后任意目录直接用 proxy 命令
#
# v2rayN 的「混合端口」同时支持 HTTP 与 SOCKS5，一个端口（10808）即可覆盖两者。
#
set -uo pipefail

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

# ======================= 默认配置 =======================
DEFAULT_HOST=""                  # 默认留空：由 knoshop 面板显式传入，或用 host 子命令记住
DEFAULT_PORT="10808"             # v2rayN 混合监听端口

STATE_DIR="$HOME/.proxy_state"           # 状态与备份目录
CONF_HOST_FILE="$STATE_DIR/host"         # 记住的服务器地址
CONF_PORT_FILE="$STATE_DIR/port"         # 记住的端口
BYPASS_FILE="$STATE_DIR/bypass"          # 直连域名列表（逗号分隔，这些域名不走代理）
ENV_FILE="$STATE_DIR/env.sh"             # 代理环境变量文件
APPLIED_FILE="$STATE_DIR/applied"        # 本次已启用的模块列表
BAK_DIR="$STATE_DIR/bak"                 # 原始配置备份
BASHRC="$HOME/.bashrc"
ZSHRC="$HOME/.zshrc"
APT_FILE="/etc/apt/apt.conf.d/99proxy"
ENVIRONMENT_FILE="/etc/environment"
DOCKER_DROPIN_DIR="/etc/systemd/system/docker.service.d"
DOCKER_DROPIN="$DOCKER_DROPIN_DIR/http-proxy.conf"
NO_PROXY_BASE="localhost,127.0.0.1,::1,10.0.0.0/8,172.16.0.0/12,192.168.0.0/16,*.local,.local"
TEST_URL="https://www.gstatic.com/generate_204"

mkdir -p "$STATE_DIR" "$BAK_DIR" 2>/dev/null

# 脚本自身绝对路径（写进 shell 函数里用）
SELF_PATH="$(cd "$(dirname "${BASH_SOURCE[0]:-$0}")" 2>/dev/null && pwd)/$(basename "${BASH_SOURCE[0]:-$0}")"

if (return 0 2>/dev/null); then SOURCED=1; else SOURCED=0; fi

# ======================= 输出工具 =======================
msg()  { printf '%s\n' "$*"; }
ok()   { printf '  ✅ %s\n' "$*"; }
skip() { printf '  ➖ %s\n' "$*"; }
bad()  { printf '  ❌ %s\n' "$*"; }
err()  { printf '错误：%s\n' "$*" >&2; }
die()  { err "$*"; if [ "$SOURCED" -eq 1 ]; then return 1; else exit 1; fi; }
line() { printf '%s\n' "------------------------------------------------------------"; }

# ======================= sudo =======================
SUDO=""
init_sudo() {
  if [ "$(id -u)" -eq 0 ]; then SUDO=""; return 0; fi
  if command -v sudo >/dev/null 2>&1; then
    if sudo -n true 2>/dev/null; then SUDO="sudo"; return 0; fi
    if [ -t 0 ]; then
      msg "以下配置需要管理员权限（apt / 系统级代理），请输入 sudo 密码："
      if sudo -v; then SUDO="sudo"; return 0; fi
    fi
  fi
  SUDO="__none__"
  return 1
}
can_system() { [ "$SUDO" != "__none__" ]; }

root_write() {  # $1=目标路径 $2=内容
  mkdir -p "$(dirname "$1")" 2>/dev/null
  if [ -z "$SUDO" ]; then printf '%s\n' "$2" > "$1"; else printf '%s\n' "$2" | $SUDO tee "$1" >/dev/null; fi
}
root_rm() {
  [ -e "$1" ] || return 0
  if [ -z "$SUDO" ]; then rm -f "$1"; else $SUDO rm -f "$1"; fi
}

# ======================= 状态读写 =======================
cur_host() {
  if [ -s "$CONF_HOST_FILE" ]; then cat "$CONF_HOST_FILE"; else printf '%s' "$DEFAULT_HOST"; fi
}
cur_port() {
  if [ -s "$CONF_PORT_FILE" ]; then cat "$CONF_PORT_FILE"; else printf '%s' "$DEFAULT_PORT"; fi
}
save_target() { printf '%s' "$1" > "$CONF_HOST_FILE"; printf '%s' "$2" > "$CONF_PORT_FILE"; }
cur_bypass() { [ -s "$BYPASS_FILE" ] && cat "$BYPASS_FILE" || printf ''; }
save_bypass() { printf '%s' "$1" > "$BYPASS_FILE"; }
# 清理直连域名列表：按逗号拆分，去空白去空项，重新以逗号拼接
normalize_bypass() {
  printf '%s' "$1" | tr ',' '\n' | sed 's/^[[:space:]]*//; s/[[:space:]]*$//' \
    | grep -v '^$' | paste -sd, - 2>/dev/null || printf ''
}
record()   { printf '%s\n' "$1" >> "$APPLIED_FILE"; }
is_applied() { [ -f "$APPLIED_FILE" ] && grep -qxF "$1" "$APPLIED_FILE" 2>/dev/null; }
backup() {  # $1=源文件 $2=备份名
  [ -f "$1" ] || return 0
  # 已有备份绝不覆盖：否则重复执行 on 会把「已被改过的配置」当原始值存下来，
  # 之后 off 就还原成带代理的状态，越用越脏。
  [ -e "$BAK_DIR/$2" ] && return 0
  cp -a "$1" "$BAK_DIR/$2" 2>/dev/null
}

declare -a SUMMARY=()
note() { SUMMARY+=("$1|$2"); }

# ======================= 模块：环境变量 =======================
mod_env_on() {
  local http_url="$1" socks_url="$2" bypass="$3"
  local old_no_proxy="${no_proxy:-${NO_PROXY:-}}"
  [ -e "$BAK_DIR/no_proxy" ] || printf '%s' "$old_no_proxy" > "$BAK_DIR/no_proxy"
  local merged="$NO_PROXY_BASE"
  [ -n "$old_no_proxy" ] && merged="$merged,$old_no_proxy"
  [ -n "$bypass" ] && merged="$merged,$bypass"

  cat > "$ENV_FILE" <<EOF
# 由 proxy.sh 自动生成 —— 代理已开启（$3）
export http_proxy='$http_url'
export https_proxy='$http_url'
export ftp_proxy='$http_url'
export all_proxy='$socks_url'
export HTTP_PROXY='$http_url'
export HTTPS_PROXY='$http_url'
export FTP_PROXY='$http_url'
export ALL_PROXY='$socks_url'
export no_proxy='$merged'
export NO_PROXY='$merged'
EOF

  install_shell_hook

  if [ "$SOURCED" -eq 1 ]; then
    # shellcheck disable=SC1090
    . "$ENV_FILE"
  fi
  return 0
}

# 往 bash/zsh 配置里写两样东西：
#   1) 自动加载门面：新开终端直接就是带代理的状态
#   2) proxy() 函数：脚本本身改不了父 shell 的环境变量，
#      用函数包一层，跑完命令后立刻把 env.sh source 进当前终端
install_shell_hook() {
  local block
  block="$(cat <<EOF
# >>> proxy.sh >>>
[ -f "$ENV_FILE" ] && . "$ENV_FILE"
proxy() {
    local _s="$SELF_PATH" _rc=0
    if [ ! -f "\$_s" ]; then
        printf 'proxy: 找不到脚本 %s\n' "\$_s" >&2
        return 1
    fi
    bash "\$_s" "\$@"; _rc=\$?
    [ -f "$ENV_FILE" ] && . "$ENV_FILE"
    return \$_rc
}
# <<< proxy.sh <<<
EOF
)"

  local rc
  for rc in "$BASHRC" "$ZSHRC"; do
    if [ "$rc" = "$ZSHRC" ] && [ ! -f "$rc" ]; then continue; fi
    touch "$rc" 2>/dev/null || continue
    # 先删掉旧标记块（脚本升级后能自动替换），再写入新的
    if grep -qF "# >>> proxy.sh >>>" "$rc" 2>/dev/null; then
      sed -i '/^# >>> proxy\.sh >>>$/,/^# <<< proxy\.sh <<<$/d' "$rc"
    fi
    printf '\n%s\n' "$block" >> "$rc"
  done
  return 0
}
mod_env_off() {
  cat > "$ENV_FILE" <<'EOF'
# 由 proxy.sh 自动生成 —— 代理已关闭
unset http_proxy https_proxy ftp_proxy all_proxy
unset HTTP_PROXY HTTPS_PROXY FTP_PROXY ALL_PROXY
if [ -s "$HOME/.proxy_state/bak/no_proxy" ]; then
  export no_proxy="$(cat "$HOME/.proxy_state/bak/no_proxy")"
  export NO_PROXY="$no_proxy"
else
  unset no_proxy NO_PROXY
fi
EOF
  [ "$SOURCED" -eq 1 ] && . "$ENV_FILE"
  return 0
}

# ======================= 模块：apt =======================
mod_apt_on() {
  can_system || return 1
  local url="$1" bypass="$2"
  # 直连域名走 DIRECT（apt 支持按主机覆盖代理）
  local conf="Acquire::http::Proxy \"$url\";
Acquire::https::Proxy \"$url\";"
  if [ -n "$bypass" ]; then
    local d
    while IFS= read -r d; do
      [ -n "$d" ] || continue
      conf="$conf
Acquire::http::Proxy::$d \"DIRECT\";
Acquire::https::Proxy::$d \"DIRECT\";"
    done <<EOF
$(printf '%s' "$bypass" | tr ',' '\n')
EOF
  fi
  backup "$APT_FILE" apt.conf
  root_write "$APT_FILE" "$conf" || return 1
  return 0
}
mod_apt_off() { can_system || return 1; root_rm "$APT_FILE"; return 0; }

# ======================= 模块：git =======================
mod_git_on() {
  command -v git >/dev/null 2>&1 || return 1
  local bypass="$2"
  if [ ! -e "$BAK_DIR/git.proxy" ]; then
    git config --global --get http.proxy > "$BAK_DIR/git.proxy.tmp" 2>/dev/null
    mv -f "$BAK_DIR/git.proxy.tmp" "$BAK_DIR/git.proxy" 2>/dev/null
  fi
  git config --global http.proxy "$1" && git config --global https.proxy "$1"
  # 直连域名：git 支持按 URL 覆盖，空值 = 该域名不走代理
  if [ -n "$bypass" ]; then
    if [ ! -s "$BAK_DIR/bypass_list" ]; then
      printf '%s\n' "$(printf '%s' "$bypass" | tr ',' '\n')" > "$BAK_DIR/bypass_list"
    fi
    local d
    while IFS= read -r d; do
      [ -n "$d" ] || continue
      git config --global "http.https://$d/.proxy" "" 2>/dev/null
      git config --global "http.http://$d/.proxy" "" 2>/dev/null
    done <<EOF
$(printf '%s' "$bypass" | tr ',' '\n')
EOF
  fi
}
mod_git_off() {
  command -v git >/dev/null 2>&1 || return 1
  local old=""
  [ -s "$BAK_DIR/git.proxy" ] && old="$(cat "$BAK_DIR/git.proxy")"
  git config --global --unset http.proxy 2>/dev/null
  git config --global --unset https.proxy 2>/dev/null
  if [ -s "$BAK_DIR/bypass_list" ]; then
    local d
    while IFS= read -r d; do
      [ -n "$d" ] || continue
      git config --global --unset "http.https://$d/.proxy" 2>/dev/null
      git config --global --unset "http.http://$d/.proxy" 2>/dev/null
    done < "$BAK_DIR/bypass_list"
  fi
  [ -n "$old" ] && git config --global http.proxy "$old" 2>/dev/null
  return 0
}

# ======================= 模块：pip =======================
mod_pip_on() {
  local py=""
  command -v pip3 >/dev/null 2>&1 && py="pip3"
  [ -z "$py" ] && command -v pip >/dev/null 2>&1 && py="pip"
  [ -z "$py" ] && return 1
  if [ ! -e "$BAK_DIR/pip.proxy" ]; then
    $py config get global.proxy > "$BAK_DIR/pip.proxy.tmp" 2>/dev/null
    mv -f "$BAK_DIR/pip.proxy.tmp" "$BAK_DIR/pip.proxy" 2>/dev/null
  fi
  $py config set global.proxy "$1" >/dev/null 2>&1
}
mod_pip_off() {
  local py=""
  command -v pip3 >/dev/null 2>&1 && py="pip3"
  [ -z "$py" ] && command -v pip >/dev/null 2>&1 && py="pip"
  [ -z "$py" ] && return 1
  $py config unset global.proxy >/dev/null 2>&1
  local old=""
  [ -s "$BAK_DIR/pip.proxy" ] && old="$(cat "$BAK_DIR/pip.proxy")"
  if [ -n "$old" ] && [ "$old" != "null" ]; then $py config set global.proxy "$old" >/dev/null 2>&1; fi
  return 0
}

# ======================= 模块：npm =======================
mod_npm_on() {
  command -v npm >/dev/null 2>&1 || return 1
  local bypass="$2"
  if [ ! -e "$BAK_DIR/npm.http" ]; then
    npm config get proxy > "$BAK_DIR/npm.http" 2>/dev/null
    npm config get https-proxy > "$BAK_DIR/npm.https" 2>/dev/null
  fi
  npm config set proxy "$1" >/dev/null 2>&1
  npm config set https-proxy "$1" >/dev/null 2>&1
  if [ -n "$bypass" ]; then
    npm config set noproxy "$bypass" >/dev/null 2>&1
  fi
}
mod_npm_off() {
  command -v npm >/dev/null 2>&1 || return 1
  npm config delete proxy >/dev/null 2>&1
  npm config delete https-proxy >/dev/null 2>&1
  npm config delete noproxy >/dev/null 2>&1
  local v
  v="$(cat "$BAK_DIR/npm.http" 2>/dev/null)"
  [ -n "$v" ] && [ "$v" != "null" ] && npm config set proxy "$v" >/dev/null 2>&1
  v="$(cat "$BAK_DIR/npm.https" 2>/dev/null)"
  [ -n "$v" ] && [ "$v" != "null" ] && npm config set https-proxy "$v" >/dev/null 2>&1
  return 0
}

# ======================= 模块：docker =======================
mod_docker_on() {
  command -v docker >/dev/null 2>&1 || return 1
  local http_url="$1" socks_url="$2" bypass="$3"
  local cfg="$HOME/.docker/config.json"
  local no_proxy_hosts="localhost,127.0.0.1"
  [ -n "$bypass" ] && no_proxy_hosts="$no_proxy_hosts,$bypass"
  mkdir -p "$HOME/.docker" 2>/dev/null
  if ksh_agent_bin >/dev/null 2>&1; then
    backup "$cfg" docker-config.json
    ksh_agent_query util docker-proxy-set --path "$cfg" --http "$http_url" --no-proxy "$no_proxy_hosts" >/dev/null 2>&1 || true
  fi
  if can_system; then
    backup "$DOCKER_DROPIN" docker-dropin.conf
    root_write "$DOCKER_DROPIN" "[Service]
Environment=\"HTTP_PROXY=$http_url\"
Environment=\"HTTPS_PROXY=$http_url\"
Environment=\"NO_PROXY=$no_proxy_hosts\"" || true
    if command -v systemctl >/dev/null 2>&1; then
      $SUDO systemctl daemon-reload >/dev/null 2>&1
    fi
  fi
  return 0
}
mod_docker_off() {
  local cfg="$HOME/.docker/config.json"
  if [ -f "$cfg" ] && ksh_agent_bin >/dev/null 2>&1; then
    ksh_agent_query util docker-proxy-off --path "$cfg" >/dev/null 2>&1 || true
  fi
  if [ -f "$DOCKER_DROPIN" ] && can_system; then
    root_rm "$DOCKER_DROPIN"
    command -v systemctl >/dev/null 2>&1 && $SUDO systemctl daemon-reload >/dev/null 2>&1
  fi
  return 0
}

# ======================= 模块：snap =======================
# 注意：部分发行版的 snapd 没有 system 配置 schema，
# 执行 snap set 会返回 "No schemas installed"。所以设置后必须回读校验。
mod_snap_on() {
  command -v snap >/dev/null 2>&1 || return 1
  can_system || return 1
  if ! $SUDO snap set system proxy.http="$1" proxy.https="$1" >/dev/null 2>&1; then
    SNAP_ERR="$($SUDO snap set system proxy.http="$1" 2>&1 | head -1)"
    return 1
  fi
  local got
  got="$($SUDO snap get system proxy.http 2>/dev/null)"
  [ -n "$got" ] || return 1
  return 0
}
mod_snap_off() {
  command -v snap >/dev/null 2>&1 || return 1
  can_system || return 1
  $SUDO snap unset system proxy.http >/dev/null 2>&1
  $SUDO snap unset system proxy.https >/dev/null 2>&1
  return 0
}

# ======================= 模块：GNOME 桌面 =======================
mod_gnome_on() {
  command -v gsettings >/dev/null 2>&1 || return 1
  [ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ] || return 1
  local host="$1" port="$2"
  [ -e "$BAK_DIR/gnome.mode" ] || gsettings get org.gnome.system.proxy mode > "$BAK_DIR/gnome.mode" 2>/dev/null
  gsettings set org.gnome.system.proxy mode 'manual' || return 1
  gsettings set org.gnome.system.proxy.http host "$host"
  gsettings set org.gnome.system.proxy.http port "$port"
  gsettings set org.gnome.system.proxy.https host "$host"
  gsettings set org.gnome.system.proxy.https port "$port"
  gsettings set org.gnome.system.proxy.socks host "$host"
  gsettings set org.gnome.system.proxy.socks port "$port"
  gsettings set org.gnome.system.proxy ignore-hosts "['localhost','127.0.0.0/8','::1','10.0.0.0/8','172.16.0.0/12','192.168.0.0/16']"
}
mod_gnome_off() {
  command -v gsettings >/dev/null 2>&1 || return 1
  [ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ] || return 1
  local old="'none'"
  [ -s "$BAK_DIR/gnome.mode" ] && old="$(cat "$BAK_DIR/gnome.mode")"
  gsettings set org.gnome.system.proxy mode "$(printf '%s' "$old" | tr -d "'")" >/dev/null 2>&1
  return 0
}

# ======================= 模块：/etc/environment =======================
# 这个文件是 KEY=VALUE 形式，重复执行 on 必须保证不累积重复行，
# 所以写入前先清掉已有的 *_proxy 行，再追加本次的。
mod_systemenv_on() {
  can_system || return 1
  backup "$ENVIRONMENT_FILE" environment.bak
  local url="$1" bypass="$2"
  local noproxy_line="$NO_PROXY_BASE"
  [ -n "$bypass" ] && noproxy_line="$noproxy_line,$bypass"
  local body="http_proxy=$url
https_proxy=$url
all_proxy=$url
HTTP_PROXY=$url
HTTPS_PROXY=$url
ALL_PROXY=$url
no_proxy=$noproxy_line
NO_PROXY=$noproxy_line"

  local base=""
  if [ -f "$ENVIRONMENT_FILE" ]; then
    base="$(grep -iv '_proxy=' "$ENVIRONMENT_FILE" 2>/dev/null)"
  fi
  if [ -n "$base" ]; then
    body="$base
$body"
  fi
  root_write "$ENVIRONMENT_FILE" "$body" || return 1
  return 0
}
mod_systemenv_off() {
  can_system || return 1
  local url="http://$(cur_host):$(cur_port)"

  # 1) 有原始备份就整体还原
  if [ -f "$BAK_DIR/environment.bak" ]; then
    if [ -z "$SUDO" ]; then cp -a "$BAK_DIR/environment.bak" "$ENVIRONMENT_FILE"; else $SUDO cp -a "$BAK_DIR/environment.bak" "$ENVIRONMENT_FILE"; fi
  fi

  # 2) 兜底：把本次生成的代理行精确删掉（应对备份本身已被污染的历史情况）
  [ -f "$ENVIRONMENT_FILE" ] || return 0
  local pat out
  pat="$(mktemp)"
  out="$(mktemp)"
  printf '%s\n' \
    "http_proxy=$url" "https_proxy=$url" "all_proxy=$url" "ftp_proxy=$url" \
    "HTTP_PROXY=$url" "HTTPS_PROXY=$url" "ALL_PROXY=$url" "FTP_PROXY=$url" > "$pat"
  awk 'NR==FNR{p[$0]=1;next} !($0 in p)' "$pat" "$ENVIRONMENT_FILE" \
    | grep -iv '^no_proxy=localhost,127.0.0.1,::1' > "$out" 2>/dev/null
  if [ -s "$out" ]; then
    if [ -z "$SUDO" ]; then cp -f "$out" "$ENVIRONMENT_FILE"; else $SUDO cp -f "$out" "$ENVIRONMENT_FILE"; fi
  fi
  rm -f "$pat" "$out"
  return 0
}

# ======================= 模块：proxychains =======================
mod_proxychains_on() {
  local conf=""
  [ -f /etc/proxychains4.conf ] && conf=/etc/proxychains4.conf
  [ -z "$conf" ] && [ -f /etc/proxychains.conf ] && conf=/etc/proxychains.conf
  [ -z "$conf" ] && return 1
  can_system || return 1
  backup "$conf" proxychains.conf
  if [ -f "$BAK_DIR/proxychains.conf" ]; then
    local tmp
    tmp="$(mktemp)"
    # 保留原文件到 [ProxyList] 之前的部分，末行换成我们的代理
    sed '/^\[ProxyList\]/,$d' "$BAK_DIR/proxychains.conf" > "$tmp"
    printf '[ProxyList]\nsocks5 %s %s\n' "$1" "$2" >> "$tmp"
    if [ -z "$SUDO" ]; then cp -f "$tmp" "$conf"; else $SUDO cp -f "$tmp" "$conf"; fi
    rm -f "$tmp"
  fi
  return 0
}
mod_proxychains_off() {
  local conf=""
  [ -f /etc/proxychains4.conf ] && conf=/etc/proxychains4.conf
  [ -z "$conf" ] && [ -f /etc/proxychains.conf ] && conf=/etc/proxychains.conf
  [ -z "$conf" ] && return 1
  can_system || return 1
  if [ -f "$BAK_DIR/proxychains.conf" ]; then
    if [ -z "$SUDO" ]; then cp -a "$BAK_DIR/proxychains.conf" "$conf"; else $SUDO cp -a "$BAK_DIR/proxychains.conf" "$conf"; fi
  fi
  return 0
}

# ======================= 模块清单 =======================
MODULES_DESC="env:环境变量(bash/zsh)|apt:apt 装包|git:git|pip:pip|npm:npm|docker:docker|snap:snap|gnome:GNOME 桌面|systemenv:/etc/environment|proxychains:proxychains"

# ======================= 开启 =======================
do_on() {
  local host="${1:-}" port="${2:-}"
  [ -z "$host" ] && host="$(cur_host)"
  port="${port:-$(cur_port)}"
  [ -n "$host" ] || die "请提供代理服务器地址，例如：$0 on 1.2.3.4"
  [[ "$host" =~ ^[A-Za-z0-9._-]+$ ]] || die "服务器地址格式不正确：$host"
  [[ "$port" =~ ^[0-9]+$ ]] || die "端口不正确：$port"
  { [ "$port" -ge 1 ] && [ "$port" -le 65535 ]; } || die "端口超出范围：$port"

  local http_url="http://$host:$port" socks_url="socks5://$host:$port" target="$host:$port"
  save_target "$host" "$port"

  # 直连域名：KSHOP_PROXY_BYPASS 已设置时显式覆盖（含清空），否则沿用记住的列表
  local bypass=""
  if [ "${KSHOP_PROXY_BYPASS+x}" = "x" ]; then
    bypass="$(normalize_bypass "$KSHOP_PROXY_BYPASS")"
    save_bypass "$bypass"
  else
    bypass="$(normalize_bypass "$(cur_bypass)")"
  fi

  : > "$APPLIED_FILE"
  SUMMARY=()

  msg ""
  msg "开启代理 → $http_url（同端口也支持 $socks_url）"
  if [ -n "$bypass" ]; then
    msg "直连域名（不走代理）→ $bypass"
  fi
  line

  init_sudo >/dev/null 2>&1

  mod_env_on "$http_url" "$socks_url" "$bypass" && { record env; note "环境变量" "已写入 ~/.proxy_state/env.sh（no_proxy 含直连域名），bash/zsh 自动加载"; } || note "环境变量" "失败"

  mod_apt_on "$http_url" "$bypass" && { record apt; note "apt 装包" "已写 $APT_FILE（直连域名 DIRECT）"; } || note "apt 装包" "跳过（无 sudo 或无 apt）"

  mod_git_on "$http_url" "$bypass" && { record git; note "git" "http/https.proxy 已设置（直连域名按 URL 置空）"; } || note "git" "跳过（未安装 git）"

  mod_pip_on "$http_url" && { record pip; note "pip" "global.proxy 已设置"; } || note "pip" "跳过（未安装 pip）"

  mod_npm_on "$http_url" "$bypass" && { record npm; note "npm" "proxy/https-proxy/noproxy 已设置"; } || note "npm" "跳过（未安装 npm）"

  if mod_docker_on "$http_url" "$socks_url" "$bypass"; then
    record docker
    note "docker" "客户端 + daemon drop-in 已配置（noProxy 含直连域名，重启 docker 后生效）"
  else
    note "docker" "跳过（未安装 docker）"
  fi

  mod_snap_on "$http_url" && { record snap; note "snap" "system proxy 已设置"; } || note "snap" "跳过（snapd 不支持 system 配置或无 sudo）"

  mod_gnome_on "$host" "$port" && { record gnome; note "GNOME 桌面" "图形应用代理已设置"; } || note "GNOME 桌面" "跳过（无图形会话）"

  mod_systemenv_on "$http_url" "$bypass" && { record systemenv; note "/etc/environment" "已写入（no_proxy 含直连域名，新登录会话生效）"; } || note "/etc/environment" "跳过（无 sudo）"

  mod_proxychains_on "$host" "$port" && { record proxychains; note "proxychains" "socks5 已指向代理"; } || note "proxychains" "跳过（未安装 proxychains）"

  line
  local item name result
  for item in "${SUMMARY[@]}"; do
    name="${item%%|*}"; result="${item#*|}"
    if [[ "$result" == 跳过* || "$result" == 失败* ]]; then
      skip "$name：$result"
    else
      ok "$name：$result"
    fi
  done
  line

  if [ "$SOURCED" -eq 1 ]; then
    msg "✅ 当前终端已生效，直接 curl 就走代理。"
  else
    line
    msg "⛔ 重要：当前这个终端还没有代理变量（脚本是子进程，改不了父 shell）。"
    msg ""
    msg "   现在复制并执行这一行，本终端立刻可用："
    msg ""
    msg "       source $ENV_FILE"
    msg ""
    msg "   想以后一步到位，改用：source ./proxy.sh 打开菜单，"
    msg "   或用已注册的 'proxy on' / 'proxy off' 命令（会自动加载）。"
    line
  fi
  [ -f "$DOCKER_DROPIN" ] && msg "提示：docker 代理需执行 sudo systemctl restart docker 后才生效。"
  # knoshop 集成：连通性测试结果只展示，不影响退出码（模块是否配置成功看上方汇总）
  msg "下面这条是显式指定代理的测试，只证明代理本身通，不代表本终端已生效："
  test_proxy "$http_url" || true
  return 0
}

# ======================= 关闭 =======================
do_off() {
  msg ""
  msg "关闭代理"
  line
  init_sudo >/dev/null 2>&1

  local m
  if [ -f "$APPLIED_FILE" ]; then
    # 逆序还原
    while read -r m; do
      case "$m" in
        apt)         mod_apt_off        && ok "apt：已移除" || skip "apt：无需处理";;
        git)         mod_git_off        && ok "git：已清除" || skip "git：未安装";;
        pip)         mod_pip_off        && ok "pip：已清除" || skip "pip：未安装";;
        npm)         mod_npm_off        && ok "npm：已清除" || skip "npm：未安装";;
        docker)      mod_docker_off     && ok "docker：已清除" || skip "docker：无需处理";;
        snap)        mod_snap_off       && ok "snap：已清除" || skip "snap：无需处理";;
        gnome)       mod_gnome_off      && ok "GNOME：已还原" || skip "GNOME：无图形会话";;
        systemenv)   mod_systemenv_off  && ok "/etc/environment：已还原" || skip "/etc/environment：无 sudo";;
        proxychains) mod_proxychains_off && ok "proxychains：已还原" || skip "proxychains：无需处理";;
      esac
    done < "$APPLIED_FILE"
    : > "$APPLIED_FILE"
  else
    skip "没有开启记录，只做兜底清理"
    mod_apt_off >/dev/null 2>&1
    mod_git_off >/dev/null 2>&1
  fi

  mod_env_off && ok "环境变量：已清除"

  # 备份已消费完毕，清空以便下次开启重新采集「干净」的原始值
  rm -rf "$BAK_DIR"/* 2>/dev/null
  line
  msg "代理已关闭（新开终端生效）"
  if [ "$SOURCED" -eq 1 ]; then
    msg "当前终端已解除代理。"
  else
    msg "当前终端立即解除：source $ENV_FILE"
  fi
  return 0
}

# ======================= 状态 =======================
test_proxy() {
  local url="$1" code
  if ! command -v curl >/dev/null 2>&1; then
    msg "（未安装 curl，跳过连通性测试）"
    return 0
  fi
  msg "正在测试代理连通性 ..."
  code="$(curl -x "$url" -sS -m 12 -o /dev/null -w '%{http_code}' "$TEST_URL" 2>/dev/null)"
  if [ "$code" = "204" ]; then
    msg "✅ 代理可用（$TEST_URL 返回 204）"
    return 0
  fi
  msg "❌ 代理不通（返回码：${code:-无响应}）"
  msg "   排查顺序："
  msg "   1) v2rayN 是否勾选『允许来自局域网的连接』（设置 → 参数设置 → Core 基础设置）"
  msg "   2) Windows 防火墙 / 云安全组是否放行 $(cur_port)"
  msg "   3) 地址端口是否正确：$url"
  msg "   4) Ubuntu 能否 ping 通 $(cur_host)"
  return 1
}

do_status() {
  local host port
  host="$(cur_host)"; port="$(cur_port)"
  msg ""
  msg "== 当前配置 =="
  printf '  %-16s %s:%s\n' "服务器" "$host" "$port"
  printf '  %-16s %s\n' "http_proxy" "${http_proxy:-<未设置>}"
  printf '  %-16s %s\n' "all_proxy" "${all_proxy:-<未设置>}"

  msg "== 各程序配置 =="
  printf '  %-16s %s\n' "apt" "$([ -f "$APT_FILE" ] && echo 已配置 || echo 未配置)"
  printf '  %-16s %s\n' "git" "$(git config --global --get http.proxy 2>/dev/null || echo 未配置)"
  printf '  %-16s %s\n' "/etc/environment" "$(grep -c '_proxy' "$ENVIRONMENT_FILE" 2>/dev/null || echo 0)"
  printf '  %-16s %s\n' "docker drop-in" "$([ -f "$DOCKER_DROPIN" ] && echo 已配置 || echo 未配置)"
  if command -v gsettings >/dev/null 2>&1 && [ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ]; then
    printf '  %-16s %s\n' "GNOME" "$(gsettings get org.gnome.system.proxy mode 2>/dev/null)"
  else
    printf '  %-16s %s\n' "GNOME" "无图形会话"
  fi

  msg "== 已启用模块 =="
  if [ -s "$APPLIED_FILE" ]; then
    printf '  %s\n' "$(tr '\n' ' ' < "$APPLIED_FILE")"
  else
    printf '  无（未开启或已关闭）\n'
  fi

  if [ -n "${http_proxy:-}" ]; then
    test_proxy "$http_proxy"
  else
    msg ""
    msg "提示：当前终端未加载代理变量，用 './proxy.sh on' 开启，或 source 一下环境文件。"
  fi
}

# ======================= 机器可读状态（JSON） =======================
# 供 knoshop 面板消费：单行 JSON，值为 URL/路径，已做引号转义。
json_escape() { printf '%s' "$1" | sed 's/\\/\\\\/g; s/"/\\"/g; s/	/ /g'; }
json_mod() {  # $1=name $2=label $3=configured(1/0) $4=detail
  local c="false"
  [ "$3" = "1" ] && c="true"
  JSON_MODULES="${JSON_MODULES:+$JSON_MODULES,}{\"name\":\"$(json_escape "$1")\",\"label\":\"$(json_escape "$2")\",\"configured\":$c,\"detail\":\"$(json_escape "$4")\"}"
}
do_json() {
  local host port applied gitp pipp npmp snapp se pc_conf detail
  host="$(cur_host)"; port="$(cur_port)"
  applied=""
  [ -f "$APPLIED_FILE" ] && applied="$(tr '\n' ',' < "$APPLIED_FILE" | sed 's/,$//')"
  JSON_MODULES=""

  if [ -s "$ENV_FILE" ] && grep -q "代理已开启" "$ENV_FILE" 2>/dev/null; then
    detail="$(grep -m1 "^export http_proxy=" "$ENV_FILE" | sed "s/^export http_proxy='//;s/'$//")"
    json_mod env "环境变量(bash/zsh)" 1 "$detail"
  elif [ -s "$ENV_FILE" ]; then
    json_mod env "环境变量(bash/zsh)" 0 "已关闭"
  else
    json_mod env "环境变量(bash/zsh)" 0 "未初始化"
  fi

  if [ -f "$APT_FILE" ]; then
    detail="$(grep -m1 'Proxy ' "$APT_FILE" | sed 's/.*Proxy "//;s/".*//')"
    json_mod apt "apt 装包" 1 "$detail"
  else
    json_mod apt "apt 装包" 0 "未配置"
  fi

  gitp="$(git config --global --get http.proxy 2>/dev/null)"
  if [ -n "$gitp" ]; then json_mod git "git" 1 "$gitp"; else json_mod git "git" 0 "未配置"; fi

  pipp=""
  for f in "$HOME/.config/pip/pip.conf" "$HOME/.pip/pip.conf"; do
    if [ -f "$f" ]; then
      pipp="$(grep -m1 '^proxy' "$f" | sed 's/^proxy *= *//')"
      [ -n "$pipp" ] && break
    fi
  done
  if [ -n "$pipp" ]; then json_mod pip "pip" 1 "$pipp"; else json_mod pip "pip" 0 "未配置"; fi

  npmp=""
  [ -f "$HOME/.npmrc" ] && npmp="$(grep -m1 '^proxy=' "$HOME/.npmrc" | sed 's/^proxy=//')"
  if [ -n "$npmp" ]; then json_mod npm "npm" 1 "$npmp"; else json_mod npm "npm" 0 "未配置"; fi

  if [ -f "$DOCKER_DROPIN" ]; then
    json_mod docker "docker" 1 "daemon drop-in 已配置"
  elif [ -f "$HOME/.docker/config.json" ] && grep -q '"proxies"' "$HOME/.docker/config.json" 2>/dev/null; then
    json_mod docker "docker" 1 "客户端 proxies 已配置"
  else
    json_mod docker "docker" 0 "未配置"
  fi

  snapp=""
  command -v snap >/dev/null 2>&1 && snapp="$(snap get system proxy.http 2>/dev/null)"
  if [ -n "$snapp" ]; then json_mod snap "snap" 1 "$snapp"; else json_mod snap "snap" 0 "未配置"; fi

  if command -v gsettings >/dev/null 2>&1 && [ -n "${DBUS_SESSION_BUS_ADDRESS:-}" ]; then
    json_mod gnome "GNOME 桌面" 1 "$(gsettings get org.gnome.system.proxy mode 2>/dev/null)"
  else
    json_mod gnome "GNOME 桌面" 0 "无图形会话"
  fi

  se=""
  [ -f "$ENVIRONMENT_FILE" ] && se="$(grep -m1 '^https_proxy=' "$ENVIRONMENT_FILE" 2>/dev/null | sed 's/^https_proxy=//')"
  if [ -n "$se" ]; then json_mod systemenv "/etc/environment" 1 "$se"; else json_mod systemenv "/etc/environment" 0 "未配置"; fi

  pc_conf=""
  [ -f /etc/proxychains4.conf ] && pc_conf=/etc/proxychains4.conf
  [ -z "$pc_conf" ] && [ -f /etc/proxychains.conf ] && pc_conf=/etc/proxychains.conf
  if [ -n "$pc_conf" ] && [ -n "$host" ] && grep -q "socks5 $host $port" "$pc_conf" 2>/dev/null; then
    json_mod proxychains "proxychains" 1 "$pc_conf"
  else
    json_mod proxychains "proxychains" 0 "未配置"
  fi

  local env_on=false env_detail="未初始化" bypass_json=""
  if [ -s "$ENV_FILE" ] && grep -q "代理已开启" "$ENV_FILE" 2>/dev/null; then
    env_on=true
    env_detail="$(grep -m1 "^export http_proxy=" "$ENV_FILE" | sed "s/^export http_proxy='//;s/'$//")"
  fi
  while IFS= read -r d; do
    [ -n "$d" ] || continue
    bypass_json="$bypass_json\"$(json_escape "$d")\","
  done <<EOF
$(printf '%s' "$(cur_bypass)" | tr ',' '\n')
EOF
  bypass_json="[${bypass_json%,}]"

  printf '{"host":"%s","port":"%s","envOn":%s,"httpProxy":"%s","applied":"%s","bypass":%s,"modules":[%s]}\n' \
    "$(json_escape "$host")" "$(json_escape "$port")" \
    "$env_on" "$(json_escape "$env_detail")" \
    "$(json_escape "$applied")" "$bypass_json" "$JSON_MODULES"
}

# ======================= 修改地址 =======================
do_host() {
  local host="${1:-}" port="${2:-}"
  [ -n "$host" ] || die "用法：$0 host <服务器地址> [端口]"
  [[ "$host" =~ ^[A-Za-z0-9._-]+$ ]] || die "地址格式不正确：$host"
  port="${port:-$(cur_port)}"
  [[ "$port" =~ ^[0-9]+$ ]] || die "端口不正确：$port"
  save_target "$host" "$port"
  msg "已更新默认服务器：$host:$port"
  [ -s "$APPLIED_FILE" ] && msg "代理正在开启中，执行 './proxy.sh on' 重新应用新地址。"
}

# ======================= 安装到 PATH =======================
do_install() {
  local dst="/usr/local/bin/proxy"
  local src
  src="$(cd "$(dirname "$0")" 2>/dev/null && pwd)/$(basename "$0")"
  init_sudo >/dev/null 2>&1
  can_system || die "安装需要 sudo 权限"
  if [ -z "$SUDO" ]; then cp -f "$src" "$dst"; else $SUDO cp -f "$src" "$dst"; fi
  if [ -z "$SUDO" ]; then chmod +x "$dst"; else $SUDO chmod +x "$dst"; fi

  # 注册 shell 钩子，指向安装后的位置，避免原脚本被挪走后函数失效
  SELF_PATH="$dst"
  install_shell_hook

  msg "已安装：$dst"
  msg "shell 钩子已写入 shell 配置，当前终端执行 source ~/.bashrc 后即可使用："
  msg "    proxy          打开菜单"
  msg "    proxy on       开启（本终端立即生效）"
  msg "    proxy off      关闭（本终端立即生效）"
  msg "    proxy status   查看状态"
}

# ======================= 交互菜单 =======================
menu() {
  local host port choice
  host="$(cur_host)"; port="$(cur_port)"
  while true; do
    msg ""
    line
    msg "        Ubuntu 代理开关（v2rayN）"
    line
    msg "  当前服务器：$host:$port"
    if [ -s "$APPLIED_FILE" ]; then
      msg "  当前状态  ：已开启（$(tr '\n' ' ' < "$APPLIED_FILE")）"
    else
      msg "  当前状态  ：未开启"
    fi
    if [ "$SOURCED" -ne 1 ]; then
      msg "  本终端    ：未加载（用 source ./proxy.sh 启动即可开箱即用）"
    fi
    line
    msg "  1) 开启代理"
    msg "  2) 关闭代理"
    msg "  3) 查看状态 / 测试连通性"
    msg "  4) 修改服务器地址"
    msg "  5) 退出"
    line
    printf '请选择 [1-5]：'
    read -r choice || { [ "$SOURCED" -eq 1 ] && return 0; exit 0; }
    case "$choice" in
      1) do_on "$host" "$port"; printf '\n按回车返回菜单...'; read -r _ ;;
      2) do_off; printf '\n按回车返回菜单...'; read -r _ ;;
      3) do_status; printf '\n按回车返回菜单...'; read -r _ ;;
      4)
         printf '服务器地址 [%s]：' "$host"; read -r h
         [ -n "$h" ] && host="$h"
         printf '端口 [%s]：' "$port"; read -r p
         [ -n "$p" ] && port="$p"
         save_target "$host" "$port"
         msg "已保存：$host:$port"
         ;;
      5|q|Q|exit) msg "再见。"; if [ "$SOURCED" -eq 1 ]; then return 0; else exit 0; fi ;;
      *) msg "无效选择，请输入 1-5。" ;;
    esac
  done
}

usage() {
  cat <<'EOF'
用法：
  proxy.sh                 交互菜单（推荐）
  proxy.sh on [host] [port]   开启代理
  proxy.sh off                关闭代理
  proxy.sh status             查看状态 + 测试连通性
  proxy.sh json               机器可读状态（JSON）
  proxy.sh host <host> [port] 修改默认服务器
  proxy.sh install            安装到 /usr/local/bin/proxy
  proxy.sh help               显示帮助

示例：
  ./proxy.sh
  ./proxy.sh on
  ./proxy.sh on 192.16.17.122 10808
  source ./proxy.sh on
EOF
}

# ======================= 入口 =======================
cmd="${1:-}"
if [ $# -gt 0 ]; then shift; fi
case "$cmd" in
  "")                menu ;;
  on|enable|start)   do_on "$@" ;;
  off|disable|stop)  do_off ;;
  status|st)         do_status ;;
  json)              do_json ;;
  host)              do_host "$@" ;;
  install)           do_install ;;
  help|-h|--help)    usage ;;
  *)                 usage; if [ "$SOURCED" -eq 1 ]; then return 1; else exit 1; fi ;;
esac
