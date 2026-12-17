#!/bin/sh
# 统一管理组件探测/操作脚本：POSIX sh 语法，可用 bash/sh/dash/zsh 执行（fish 由执行体回退到 sh）。
# 结构化结果通过 ::knoshop:result:<json> 回传，由 runner.rs 解析并写入作业结果缓存。
set -eu

KEY="${KSHOP_COMPONENT_KEY:-}"
ACTION="${KSHOP_COMPONENT_ACTION:-probe}"
PARAM_VERSION="${KSHOP_PARAM_VERSION:-}"
PARAM_PORT="${KSHOP_PARAM_PORT:-}"
PARAM_IP="${KSHOP_PARAM_IP:-}"
PARAM_JAIL="${KSHOP_PARAM_JAIL:-sshd}"
PARAM_SHELL="${KSHOP_PARAM_SHELL:-bash}"
PARAM_OPTION="${KSHOP_PARAM_OPTION:-}"
PARAM_VALUE="${KSHOP_PARAM_VALUE:-}"
OPT_DIR="/opt/knoshop"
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

probe_runtime() {
  case "$KEY" in
    node|npm)
      _bin="$(command -v node 2>/dev/null || true)"
      if [ -n "$_bin" ]; then
        result true "$(detect_version node --version)" "$_bin" true "node 运行时已安装"
      else
        result false "" "" false "未检测到 node"
      fi
      ;;
    jdk|java)
      _bin="$(command -v java 2>/dev/null || true)"
      if [ -n "$_bin" ]; then
        _ver="$(java -version 2>&1 | head -n 1 | sed 's/.*"\([^"]*\)".*/\1/' || true)"
        result true "$_ver" "$_bin" true "JDK 已安装"
      else
        result false "" "" false "未检测到 java"
      fi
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
        # nginx 仅支持 -v（--version 会报 invalid option）
        case "$KEY" in
          nginx) _ver="$("$_bin" -v 2>&1 | head -n 1 || true)" ;;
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
        result true "$(ufw --version 2>/dev/null | head -n 1 || true)" "$_bin" "$_running" "$_status"
      else
        result false "" "" false "未检测到 ufw"
      fi
      ;;
    firewalld)
      _bin="$(command -v firewall-cmd 2>/dev/null || true)"
      if [ -n "$_bin" ]; then
        _status="$(systemctl is-active firewalld 2>/dev/null || true)"
        case "$_status" in active) _running="true" ;; *) _running="false" ;; esac
        result true "$(firewall-cmd --version 2>/dev/null || true)" "$_bin" "$_running" "firewalld $_status"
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
      for _b in node npm npx corepack; do ln -sfn "$OPT_DIR/node/bin/$_b" "/usr/local/bin/$_b" 2>/dev/null || true; done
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
      for _b in java javac jar jps; do ln -sfn "$OPT_DIR/jdk/bin/$_b" "/usr/local/bin/$_b" 2>/dev/null || true; done
      rm -f /tmp/knoshop-jdk.tar.gz
      result true "$PARAM_VERSION" "$OPT_DIR/jdk/bin/java" true "JDK $PARAM_VERSION 已安装并切换"
      ;;
    python|git|nginx|redis|mariadb|docker)
      case "$KEY" in
        redis) _pkg="redis-server" ;;
        mariadb) _pkg="mariadb-server" ;;
        *) _pkg="$KEY" ;;
      esac
      if command -v apt-get >/dev/null 2>&1; then
        DEBIAN_FRONTEND=noninteractive apt-get update -qq && DEBIAN_FRONTEND=noninteractive apt-get install -y "$_pkg" || fail "apt 安装 $_pkg 失败"
      elif command -v yum >/dev/null 2>&1; then
        yum install -y "$_pkg" || fail "yum 安装 $_pkg 失败"
      elif command -v apk >/dev/null 2>&1; then
        apk add --no-cache "$_pkg" || fail "apk 安装 $_pkg 失败"
      else
        fail "不支持的包管理器"
      fi
      result true "$PARAM_VERSION" "$(command -v "$_pkg" 2>/dev/null || echo '')" true "$_pkg 已安装"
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
          node) for _b in node npm npx corepack; do rm -f "/usr/local/bin/$_b"; done ;;
          jdk) for _b in java javac jar jps; do rm -f "/usr/local/bin/$_b"; done ;;
        esac
        _removed="$OPT_DIR/$_prefix($_ver)"
      fi
      # 服务包 tarball 安装布局：/usr/local/<prefix>-<版本> + /usr/local/bin 符号链接
      _link="java"; [ "$_prefix" = "node" ] && _link="node"
      _target="$(readlink "/usr/local/bin/$_link" 2>/dev/null || true)"
      case "$_target" in
        /usr/local/${_prefix}-*)
          _dir="/$(printf '%s' "$_target" | cut -d/ -f2-4)"
          rm -rf "$_dir"
          case "$_prefix" in
            node) for _b in node npm npx corepack; do rm -f "/usr/local/bin/$_b"; done ;;
            jdk) for _b in java javac jar jps; do rm -f "/usr/local/bin/$_b"; done ;;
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
      case "$KEY" in
        redis) _pkg="redis-server" ;;
        mariadb) _pkg="mariadb-server" ;;
        *) _pkg="$KEY" ;;
      esac
      if command -v apt-get >/dev/null 2>&1; then
        apt-get remove -y "$_pkg" || fail "apt 卸载 $_pkg 失败"
      elif command -v yum >/dev/null 2>&1; then
        yum remove -y "$_pkg" || fail "yum 卸载 $_pkg 失败"
      else
        fail "不支持的包管理器"
      fi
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
  emit "{\"hostname\":\"$(json_escape "$_hostname")\",\"load1\":$_load1,\"memTotalMb\":$_mem_total_mb,\"memUsedMb\":$_mem_used_mb,\"diskTotalGb\":$_disk_total_gb,\"diskUsedGb\":$_disk_used_gb,\"uptimeSeconds\":$_uptime,\"shell\":\"$(json_escape "$PARAM_SHELL")\"}"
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
      result true "" "" false "渲染预览（未落盘）"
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
import json, sys
key, path, checksum, backup = sys.argv[1:5]
print("::knoshop:result:" + json.dumps({
    "installed": True, "detail": "配置已应用（通用适配器）",
    "appliedConfigPath": path, "checksum": checksum, "backedUpTo": backup,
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
import json, sys
key, path, checksum, source = sys.argv[1:5]
print("::knoshop:result:" + json.dumps({
    "installed": True, "detail": "配置已回滚",
    "appliedConfigPath": path, "checksum": checksum, "backedUpTo": source,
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
      node|jdk|java|python|git|nginx|redis|mariadb|docker) probe_runtime ;;
      shell) probe_shell ;;
      system) probe_overview ;;
      *) probe_service ;;
    esac
    ;;
  install|switch-version) install_runtime ;;
  uninstall) uninstall_runtime ;;
  configure|render|rollback) config_action ;;
  select) probe_shell ;;
  versions|use|default|remove-version)
    fail "版本管理动作将在 Step 2（JDK 多版本）中实现"
    ;;
  *) service_action ;;
esac
