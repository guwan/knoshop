#!/usr/bin/env bash
# ============================================================
#  knoshop 应用部署脚本（非交互版，移植自 doc/deploy.sh）
#  由执行体内嵌下发（include_str!），不经过供应链下载。
#  通过 KSHOP_DEPLOY_* 环境变量驱动，输出走 ::knoshop: 协议
#  （手册 §10.2）：日志/步骤实时回传作业控制台。
#
#  支持：
#    backend  = Java/Spring Boot jar（git 拉取 → 编译 → 重启）
#    kotlin   = Kotlin/JVM jar（构建链同 backend，Gradle/Maven 自动识别）
#    go       = Go 服务（git 拉取 → go build → 二进制守护）
#    python   = Python 服务（git 拉取 → pip 安装依赖 → 入口脚本守护）
#    node-service = Node 常驻服务（git 拉取 → 安装依赖 → 构建 → node 入口守护）
#    frontend = Node 静态站点（git 拉取 → 安装依赖 → 构建 → 发布）
#  动作：deploy | start | stop | restart | status
#    frontend 仅支持 deploy（无守护进程）。
#  自动装配：git / 指定版本 JDK(Temurin) / Node / pnpm|yarn 缺失时自动安装；
#    支持 Gradle 发行版、Java 依赖仓库、npm registry 三类镜像切换。
# ============================================================
set -Eeuo pipefail

ACTION="${KSHOP_DEPLOY_ACTION:?KSHOP_DEPLOY_ACTION required}"
APP="${KSHOP_DEPLOY_APP_NAME:?KSHOP_DEPLOY_APP_NAME required}"
PROJECT_TYPE="${KSHOP_DEPLOY_PROJECT_TYPE:?KSHOP_DEPLOY_PROJECT_TYPE required}"
CODE_PATH="${KSHOP_DEPLOY_CODE_PATH:?KSHOP_DEPLOY_CODE_PATH required}"
APP_HOME="${KSHOP_DEPLOY_APP_HOME:?KSHOP_DEPLOY_APP_HOME required}"
CODE_DIR="${CODE_PATH%/}/${APP}"
LOG_PATH="${KSHOP_DEPLOY_LOG_PATH:-/var/backend/logs}"
LOG_FILE="${LOG_PATH%/}/${APP}.log"
NODE_PID_FILE="${LOG_PATH%/}/${APP}.node.pid"

# 本机非 root 执行时自提权（sudo NOPASSWD），保留 KSHOP_DEPLOY_* 配置。
# 部署涉及 /app、/var/backend/logs、/usr/local 安装目录与 nginx 配置，均需 root；
# 无 NOPASSWD 权限时按原样继续，各步骤会给出明确的权限错误提示。
if [ "$(id -u)" -ne 0 ] && [ -z "${KSHOP_DEPLOY_ELEVATED:-}" ]; then
    if sudo -n true 2>/dev/null; then
        export KSHOP_DEPLOY_ELEVATED=1
        exec sudo -n --preserve-env=$(compgen -e | grep '^KSHOP_DEPLOY' | tr '\n' ',' | sed 's/,$//') bash "$0"
    fi
fi

# ---------- 输出协议（手册 §10.2） ----------
log()  { echo "::knoshop:log:info:$*"; }
warn() { echo "::knoshop:log:warn:$*"; }
err()  { echo "::knoshop:log:error:$*"; }
step_begin() { echo "::knoshop:step:begin:$1:$2"; }
step_ok()    { echo "::knoshop:step:end:$1:ok"; }
step_skip()  { echo "::knoshop:step:end:$1:skip"; }
step_fail()  { echo "::knoshop:step:end:$1:fail"; }

require_server_side() {
    case "$PROJECT_TYPE" in
        backend|kotlin|go|python|node-service) ;;
        *) err "前端项目无需 ${ACTION}（仅支持 deploy）"; exit 1 ;;
    esac
}

# 守护进程识别：按项目类型返回 pgrep -f 匹配模式（每应用唯一）。
daemon_pattern() {
    case "$PROJECT_TYPE" in
        backend|kotlin) echo "${APP}.jar" ;;
        go)             echo "${APP_HOME%/}/${APP}" ;;
        python)         echo "${CODE_PATH%/}/${APP}" ;;
        *)              echo "${APP}.jar" ;;
    esac
}

# Node 服务用 PID 文件精确识别（pgrep 无法可靠匹配 npm 拉起的进程树）。
node_pid() {
    [ -f "$NODE_PID_FILE" ] || return 0
    local pid
    pid="$(cat "$NODE_PID_FILE" 2>/dev/null || true)"
    case "$pid" in
        ''|*[!0-9]*) return 0 ;;
    esac
    kill -0 "$pid" 2>/dev/null && printf '%s\n' "$pid" || true
}

jar_pid() {
    if [ "$PROJECT_TYPE" = "node-service" ]; then
        node_pid
        return 0
    fi
    pgrep -f "$(daemon_pattern)" 2>/dev/null | head -1 || true
}

arch_for_dist() {
    case "$(uname -m)" in
        aarch64|arm64) echo "aarch64" ;;
        *) echo "x64" ;;
    esac
}

ensure_git() {
    command -v git >/dev/null 2>&1 && return 0
    step_begin "git" "安装 git"
    if [ "$(id -u)" -eq 0 ]; then
        apt-get update -y && apt-get install -y git
    elif sudo -n true 2>/dev/null; then
        sudo -n apt-get update -y && sudo -n apt-get install -y git
    else
        step_fail "git"
        err "未安装 git 且无 root/sudo 权限，无法自动安装"
        return 1
    fi
    step_ok "git"
}

# JDK 解析顺序：显式 javaHome > 指定版本（缺失自动装 Temurin）> 目标机 PATH 中的 java
ensure_java() {
    if [ -n "${KSHOP_DEPLOY_JAVA_HOME:-}" ] && [ -x "${KSHOP_DEPLOY_JAVA_HOME}/bin/java" ]; then
        export JAVA_HOME="${KSHOP_DEPLOY_JAVA_HOME}"
        return 0
    fi
    local want="${KSHOP_DEPLOY_JDK_VERSION:-}"
    if [ -z "$want" ]; then
        if command -v java >/dev/null 2>&1; then return 0; fi
        err "未找到 java：请先安装 java 服务包，或在应用配置中指定 JDK 版本 / javaHome"
        return 1
    fi
    local jdk_root="/usr/local/knoshop/jdk/${want}"
    if [ -x "${jdk_root}/bin/java" ]; then
        export JAVA_HOME="$jdk_root"
        log "使用已安装 JDK: ${jdk_root}"
        return 0
    fi
    step_begin "jdk" "安装 JDK ${want} (Temurin)"
    local arch
    arch="$(arch_for_dist)"
    local url="https://api.adoptium.net/v3/binary/latest/${want}/ga/linux/${arch}/jdk/hotspot/normal/eclipse"
    # RETURN trap 在函数返回后求值，局部 tmp 届时已失效；用全局路径避免 set -u 下 unbound variable。
    KSHOP_TMP_DIR="$(mktemp -d)"
    local tmp="$KSHOP_TMP_DIR"
    trap 'rm -rf -- "$KSHOP_TMP_DIR"' RETURN
    log "下载 ${url}"
    curl -fsSL "$url" -o "$tmp/jdk.tar.gz"
    mkdir -p "$jdk_root"
    tar -xzf "$tmp/jdk.tar.gz" -C "$jdk_root" --strip-components=1
    export JAVA_HOME="$jdk_root"
    log "JDK ${want} 已安装: ${jdk_root}（经 JAVA_HOME 引用）"
    step_ok "jdk"
}

# Java 依赖仓库镜像（Maven settings.xml / Gradle init script）与 Gradle 发行版镜像
apply_java_mirrors() {
    local dir="$1"
    local repo_url=""
    case "${KSHOP_DEPLOY_JAVA_REPO_MIRROR:-official}" in
        tencent) repo_url="https://mirrors.cloud.tencent.com/nexus/repository/maven-public/" ;;
        aliyun) repo_url="https://maven.aliyun.com/repository/public" ;;
    esac
    if [ -n "$repo_url" ]; then
        if [ -f pom.xml ]; then
            cat > "$dir/.knoshop-maven-settings.xml" <<XML
<settings xmlns="http://maven.apache.org/SETTINGS/1.0.0">
  <mirrors>
    <mirror><id>knoshop-mirror</id><mirrorOf>central</mirrorOf><url>${repo_url}</url></mirror>
  </mirrors>
</settings>
XML
            log "Maven central → ${repo_url}"
        fi
        if ls build.gradle* >/dev/null 2>&1; then
            cat > "$dir/.knoshop-init.gradle" <<GRADLE
allprojects {
    repositories {
        maven { url '${repo_url}' }
    }
}
GRADLE
            log "Gradle 依赖仓库（前置）→ ${repo_url}"
        fi
    fi
    if [ "${KSHOP_DEPLOY_GRADLE_MIRROR:-official}" = "tencent" ] \
        && [ -f gradle/wrapper/gradle-wrapper.properties ]; then
        sed -i 's#https://services.gradle.org/distributions#https://mirrors.cloud.tencent.com/gradle#g' \
            gradle/wrapper/gradle-wrapper.properties
        log "Gradle Wrapper 发行版 → 腾讯云镜像"
    fi
}

# ---------- 动作实现 ----------

do_status() {
    local pid
    pid="$(jar_pid)"
    if [ -n "$pid" ]; then
        log "STATUS=RUNNING pid=${pid}"
    else
        log "STATUS=NOT_RUNNING"
    fi
}

do_stop() {
    local pid
    pid="$(jar_pid)"
    if [ -z "$pid" ]; then
        warn "${APP} 未在运行"
        step_begin "stop" "停止 ${APP}"
        step_skip "stop"
        return 0
    fi
    step_begin "stop" "停止 ${APP} (PID: ${pid})"
    kill "$pid" 2>/dev/null || true
    local i
    for i in $(seq 1 10); do
        [ -z "$(jar_pid)" ] && break
        sleep 1
    done
    if [ -n "$(jar_pid)" ]; then
        warn "进程未正常退出，强制 kill -9"
        kill -9 "$pid" 2>/dev/null || true
    fi
    [ "$PROJECT_TYPE" = "node-service" ] && rm -f "$NODE_PID_FILE"
    step_ok "stop"
    log "✅ ${APP} 已停止 (PID: ${pid})"
}

is_java_type() {
    case "$PROJECT_TYPE" in
        backend|kotlin) return 0 ;;
        *) return 1 ;;
    esac
}

start_node_service() {
    step_begin "node-start" "启动 Node 服务 ${APP}"
    if [ ! -d "$CODE_DIR" ]; then
        err "代码目录不存在: ${CODE_DIR}（请先执行 deploy）"
        return 1
    fi
    ensure_node || return 1
    local pm="${KSHOP_DEPLOY_PKG_MANAGER:-npm}"
    local port="${KSHOP_DEPLOY_APP_PORT:-3000}"

    # 入口：优先 package.json 的 start 脚本，通过 npm run start 启动；
    # 进程以唯一标记启动，便于 pgrep 精确识别（避免误杀其它 node 进程）。
    local cwd="${CODE_DIR}"
    cd "$cwd"
    local new_pid
    KNOSHOP_NODE_MARKER="knoshop-node-${APP}" PORT="$port" \
        nohup "$pm" run start >> "$LOG_FILE" 2>&1 &
    new_pid=$!
    printf '%s\n' "$new_pid" > "$NODE_PID_FILE"
    log "启动命令: PORT=${port} ${pm} run start（工作目录 ${cwd}，PID: ${new_pid}）"
    log "日志: ${LOG_FILE}"

    local i
    for i in $(seq 1 15); do
        kill -0 "$new_pid" 2>/dev/null || { err "${APP} 启动后立即退出，日志："; tail -n 30 "$LOG_FILE" 2>/dev/null || true; return 1; }
        sleep 1
    done
    step_ok "node-start"
    log "✅ ${APP} Node 服务已启动 (PID: ${new_pid})"
}

build_node_service() {
    ensure_node || return 1
    ensure_pkg_manager
    local pm="${KSHOP_DEPLOY_PKG_MANAGER:-npm}"
    if ! command -v "$pm" >/dev/null 2>&1; then
        err "未找到包管理器 ${pm}，请检查配置"
        return 1
    fi
    cd "$CODE_DIR"
    step_begin "deps" "安装依赖 (${pm} install)"
    pm_install_deps
    step_ok "deps"
    if grep -q '"build"' package.json 2>/dev/null; then
        step_begin "build" "构建项目 (${pm} build)"
        "$pm" build
        step_ok "build"
    else
        step_skip "build"
    fi
}

start_go() {
    local bin="${APP_HOME%/}/${APP}"
    if [ ! -x "$bin" ]; then
        err "可执行文件不存在: ${bin}（请先执行 deploy 编译）"
        return 1
    fi
    cd "$APP_HOME"
    log "启动命令: PORT=${KSHOP_DEPLOY_APP_PORT:-} ${bin}"
    nohup env PORT="${KSHOP_DEPLOY_APP_PORT:-8080}" "$bin" >> "$LOG_FILE" 2>&1 &
    local new_pid=$!
    log "等待启动 (PID: ${new_pid})，日志: ${LOG_FILE}"
    local i
    for i in $(seq 1 15); do
        kill -0 "$new_pid" 2>/dev/null || { err "${APP} 启动后立即退出，日志："; tail -n 30 "$LOG_FILE" 2>/dev/null || true; return 1; }
        sleep 1
    done
    log "✅ ${APP} 已启动 (PID: ${new_pid})"
}

# Python 入口：按 main.py / app.py / run.py / manage.py 顺序探测。
python_entry() {
    local candidate
    for candidate in main.py app.py run.py manage.py; do
        [ -f "${CODE_PATH%/}/${APP}/${candidate}" ] && { echo "${candidate}"; return 0; }
    done
    return 1
}

start_python() {
    local entry
    entry="$(python_entry)" || { err "未找到 Python 入口（main.py / app.py / run.py / manage.py）"; return 1; }
    command -v python3 >/dev/null 2>&1 || { err "未找到 python3：请先安装 python 服务包"; return 1; }
    cd "${CODE_PATH%/}/${APP}"
    log "启动命令: python3 ${entry}（工作目录 ${CODE_PATH%/}/${APP}）"
    nohup python3 "$entry" >> "$LOG_FILE" 2>&1 &
    local new_pid=$!
    log "等待启动 (PID: ${new_pid})，日志: ${LOG_FILE}"
    local i
    for i in $(seq 1 15); do
        kill -0 "$new_pid" 2>/dev/null || { err "${APP} 启动后立即退出，日志："; tail -n 30 "$LOG_FILE" 2>/dev/null || true; return 1; }
        sleep 1
    done
    log "✅ ${APP} 已启动 (PID: ${new_pid})"
}

do_start() {
    local pid
    pid="$(jar_pid)"
    if [ -n "$pid" ]; then
        warn "${APP} 已在运行，PID: ${pid}"
        return 0
    fi

    if ! is_java_type; then
        case "$PROJECT_TYPE" in
            go)     start_go ;;
            python) start_python ;;
            node-service) start_node_service ;;
        esac
        return $?
    fi

    ensure_java || return 1
    local java_bin
    if [ -n "${JAVA_HOME:-}" ] && [ -x "${JAVA_HOME}/bin/java" ]; then
        java_bin="${JAVA_HOME}/bin/java"
    else
        java_bin="$(command -v java 2>/dev/null || true)"
    fi
    if [ -z "$java_bin" ] || [ ! -x "$java_bin" ]; then
        err "未找到可执行 java：请先安装 java 服务包，或在应用配置中指定 JDK 版本 / javaHome"
        return 1
    fi

    local jvm_memory=""
    [ -n "${KSHOP_DEPLOY_JVM_XMS:-}" ] && jvm_memory="-Xms${KSHOP_DEPLOY_JVM_XMS}"
    [ -n "${KSHOP_DEPLOY_JVM_XMX:-}" ] && jvm_memory="${jvm_memory} -Xmx${KSHOP_DEPLOY_JVM_XMX}"

    # 外部配置（application-secret.yml 等）：通过 SPRING_CONFIG_IMPORT 走
    # Config Data API 合并加载，避免 --xxx=yyy 命令行参数被 JVM 误解析
    local import_items=()
    local default_secret="${APP_HOME}/application-secret.yml"
    if [ -f "$default_secret" ]; then
        import_items+=("file:${default_secret}")
        log "外部配置（默认）: ${default_secret}"
    fi
    if [ -n "${KSHOP_DEPLOY_APP_CONFIG_FILE:-}" ]; then
        local abs_config="${KSHOP_DEPLOY_APP_CONFIG_FILE}"
        if [[ "$abs_config" != /* ]]; then
            abs_config="${APP_HOME%/}/${abs_config}"
        fi
        if [ -f "$abs_config" ]; then
            import_items+=("file:${abs_config}")
            log "外部配置（自定义）: ${abs_config}"
        else
            warn "外部配置文件不存在，跳过: ${abs_config}"
        fi
    fi

    cd "$APP_HOME"
    if [ ${#import_items[@]} -gt 0 ]; then
        export SPRING_CONFIG_IMPORT="${import_items[*]}"
    fi

    local profile="${KSHOP_DEPLOY_SPRING_PROFILE:-prod}"
    log "启动命令: java ${jvm_memory} ${KSHOP_DEPLOY_JVM_EXTRA_OPTS:-} -Dspring.profiles.active=${profile} -jar ${APP}.jar"
    nohup "$java_bin" ${jvm_memory} ${KSHOP_DEPLOY_JVM_EXTRA_OPTS:-} \
        "-Dspring.profiles.active=${profile}" \
        -jar "${APP}.jar" >> "$LOG_FILE" 2>&1 &
    local new_pid=$!
    log "等待启动 (PID: ${new_pid})，日志: ${LOG_FILE}"

    local timeout="${KSHOP_DEPLOY_START_TIMEOUT:-180}"
    local i
    for i in $(seq 1 "$timeout"); do
        if grep -qE 'Started [^ ]+ in [0-9.]+ seconds' "$LOG_FILE" 2>/dev/null; then
            log "✅ ${APP} 启动成功 (${i}s)"
            return 0
        fi
        if ! kill -0 "$new_pid" 2>/dev/null; then
            err "${APP} 启动失败，最近日志："
            tail -n 30 "$LOG_FILE" 2>/dev/null || true
            return 1
        fi
        sleep 1
    done
    err "启动超时（>${timeout}s），进程仍在运行，请检查日志: ${LOG_FILE}"
    return 1
}

make_dirs() {
    step_begin "dirs" "准备目录"
    mkdir -p "$APP_HOME" "$CODE_PATH"
    case "$PROJECT_TYPE" in
        backend|kotlin|go|python) mkdir -p "$LOG_PATH" ;;
    esac
    step_ok "dirs"
}

# 私有仓库鉴权：token 从执行体注入的环境变量构造带凭据的 URL，
# 仅在内存中使用，不落盘、不写日志、不进入审计。
git_auth_url() {
    local token="${KSHOP_DEPLOY_GIT_TOKEN:-}"
    local repo="$KSHOP_DEPLOY_GIT_REPO"
    [ -z "$token" ] && { printf '%s' "$repo"; return 0; }
    case "$repo" in
        https://*) printf '%s' "${repo/https:\/\//https:\/\/oauth2:${token}@}" ;;
        http://*)  printf '%s' "${repo/http:\/\//http:\/\/oauth2:${token}@}" ;;
        *)         printf '%s' "$repo" ;;
    esac
}

pull_code() {
    local branch="${KSHOP_DEPLOY_GIT_BRANCH:-main}"
    step_begin "pull" "拉取代码 (branch: ${branch})"
    local auth_url
    auth_url="$(git_auth_url)"
    if [ ! -d "${CODE_DIR}/.git" ]; then
        log "首次部署，克隆仓库 ${KSHOP_DEPLOY_GIT_REPO}"
        mkdir -p "$CODE_PATH"
        # 带凭据克隆后，把远端改写为不含 token 的原始 URL，避免 token 落盘到 .git/config。
        git clone --branch "$branch" "$auth_url" "$CODE_DIR"
        git -C "$CODE_DIR" remote set-url origin "$KSHOP_DEPLOY_GIT_REPO"
    else
        log "拉取最新代码..."
        local current_remote
        current_remote="$(git -C "$CODE_DIR" remote get-url origin 2>/dev/null || true)"
        if [ -n "$current_remote" ] && [ "$current_remote" != "$KSHOP_DEPLOY_GIT_REPO" ]; then
            log "接管已有部署目录：origin ${current_remote} → ${KSHOP_DEPLOY_GIT_REPO}"
            git -C "$CODE_DIR" remote set-url origin "$KSHOP_DEPLOY_GIT_REPO"
        fi
        git -C "$CODE_DIR" fetch "$auth_url" "$branch"
        if ! git -C "$CODE_DIR" pull --ff-only "$auth_url" "$branch" 2>/dev/null; then
            log "本地分支与远端不一致，暂存本地差异并切换到远端 ${branch}"
            git -C "$CODE_DIR" stash push -u -m "knoshop-pre-deploy-$(date -u +%Y%m%dT%H%M%SZ)" >/dev/null 2>&1 || true
            git -C "$CODE_DIR" reset --hard FETCH_HEAD
        fi
    fi
    step_ok "pull"
}

# 用 curl 预取 Gradle 发行包到 wrapper 缓存目录：
# 腾讯云 EdgeOne 等对 Java HttpURLConnection 会返回反爬 JS 挑战页（被 wrapper
# 当成 zip 缓存，导致 "zip END header not found"）；curl 可拿到真实 zip。
# 缓存目录名与 Gradle PathAssembler 一致：<dist 名>/<MD5(url) 的 base36>/<zip>。
gradle_prefetch_distribution() {
    command -v curl >/dev/null 2>&1 || return 0
    command -v python3 >/dev/null 2>&1 || return 0
    local props="$CODE_DIR/gradle/wrapper/gradle-wrapper.properties"
    [ -f "$props" ] || return 0
    local url zip_name dist_name hash root target tmp
    url="$(grep -E '^distributionUrl=' "$props" | tail -1 | sed 's/^distributionUrl=//; s/\\:/:/g' | tr -d '\r')"
    [ -n "$url" ] || return 0
    zip_name="${url##*/}"
    dist_name="${zip_name%.zip}"
    hash="$(python3 - "$url" <<'PY'
import hashlib, sys
n = int.from_bytes(hashlib.md5(sys.argv[1].encode()).digest(), "big")
digits = "0123456789abcdefghijklmnopqrstuvwxyz"
out = ""
while n:
    n, r = divmod(n, 36)
    out = digits[r] + out
print(out or "0")
PY
)" || return 0
    root="${GRADLE_USER_HOME:-${HOME}/.gradle}/wrapper/dists"
    target="$root/$dist_name/$hash/$zip_name"
    if [ -f "$target" ] && python3 -c 'import sys, zipfile; z=zipfile.ZipFile(sys.argv[1]); assert z.testzip() is None' "$target" >/dev/null 2>&1; then
        return 0
    fi
    tmp="$(mktemp)"
    log "预取 Gradle 发行包: ${url}"
    if curl -fsSL --retry 3 --max-time 600 "$url" -o "$tmp" \
        && python3 -c 'import sys, zipfile; z=zipfile.ZipFile(sys.argv[1]); assert z.testzip() is None' "$tmp" >/dev/null 2>&1; then
        mkdir -p "$(dirname "$target")"
        rm -f "$target" "$target.part" "$target.lck"
        mv -f "$tmp" "$target"
        log "Gradle 发行包已就绪: ${target}"
    else
        rm -f "$tmp"
        log "预取失败，交由 Gradle Wrapper 自行下载"
    fi
}

# 清理损坏的 Gradle wrapper 发行包：镜像偶发返回的 HTML/截断响应会被 wrapper
# 缓存成 .zip，后续每次都报 "zip END header not found" 且不会自动重下。
gradle_clean_corrupt_cache() {
    local root="${GRADLE_USER_HOME:-${HOME}/.gradle}/wrapper/dists"
    [ -d "$root" ] || return 0
    local zip size bad
    while IFS= read -r zip; do
        [ -n "$zip" ] || continue
        size="$(wc -c < "$zip" 2>/dev/null || echo 0)"
        bad=0
        if [ "$size" -lt 1048576 ]; then
            bad=1
        elif command -v python3 >/dev/null 2>&1; then
            python3 -c 'import sys, zipfile; z = zipfile.ZipFile(sys.argv[1]); assert z.testzip() is None' "$zip" >/dev/null 2>&1 || bad=1
        elif command -v unzip >/dev/null 2>&1; then
            unzip -tq "$zip" >/dev/null 2>&1 || bad=1
        fi
        if [ "$bad" -eq 1 ]; then
            log "清理损坏的 Gradle 发行包缓存: ${zip} (${size} bytes)"
            rm -f "$zip" "$zip.part" "$zip.lck"
        fi
    done < <(find "$root" -mindepth 2 -maxdepth 2 -type f -name '*.zip' 2>/dev/null)
}

build_backend_jar() {
    cd "$CODE_DIR"
    local jar_name=""
    apply_java_mirrors "$CODE_DIR"
    local gradle_init=""
    [ -f "$CODE_DIR/.knoshop-init.gradle" ] && gradle_init="-I $CODE_DIR/.knoshop-init.gradle"
    local maven_settings=""
    [ -f "$CODE_DIR/.knoshop-maven-settings.xml" ] && maven_settings="-s $CODE_DIR/.knoshop-maven-settings.xml"

    if [ -f "./gradlew" ]; then
        step_begin "build" "Gradle Wrapper 编译"
        [ ! -x ./gradlew ] && chmod +x ./gradlew
        gradle_prefetch_distribution
        gradle_clean_corrupt_cache
        local build_log
        build_log="$(mktemp)"
        # shellcheck disable=SC2086
        if ! ./gradlew clean build --no-daemon -x test $gradle_init 2>&1 | tee "$build_log"; then
            if grep -qE 'ZipException|zip END header not found|Could not unzip' "$build_log"; then
                log "Gradle 发行包下载损坏，清理缓存后重试一次..."
                gradle_clean_corrupt_cache
                # shellcheck disable=SC2086
                ./gradlew clean build --no-daemon -x test $gradle_init
            else
                rm -f "$build_log"
                return 1
            fi
        fi
        rm -f "$build_log"
        jar_name="$(ls build/libs/*.jar 2>/dev/null | grep -v plain | head -1 || true)"
    elif [ -f "./mvnw" ]; then
        step_begin "build" "Maven Wrapper 编译"
        [ ! -x ./mvnw ] && chmod +x ./mvnw
        # shellcheck disable=SC2086
        ./mvnw clean install -Dmaven.test.skip=true $maven_settings -P "${KSHOP_DEPLOY_SPRING_PROFILE:-prod}"
        jar_name="$(ls "target/${APP}"*.jar 2>/dev/null | grep -v plain | head -1 || true)"
    elif [ -f "pom.xml" ]; then
        step_begin "build" "Maven 编译"
        # shellcheck disable=SC2086
        mvn clean install -Dmaven.test.skip=true $maven_settings
        jar_name="$(ls "target/${APP}"*.jar 2>/dev/null | grep -v plain | head -1 || true)"
    elif [ -f "build.gradle" ] || [ -f "build.gradle.kts" ]; then
        step_begin "build" "Gradle 编译"
        # shellcheck disable=SC2086
        gradle clean build --no-daemon $gradle_init
        jar_name="$(ls build/libs/*.jar 2>/dev/null | grep -v plain | head -1 || true)"
    else
        step_begin "build" "识别构建工具"
        step_fail "build"
        err "无法识别构建工具（gradlew / mvnw / pom.xml / build.gradle[kts]）"
        return 1
    fi

    if [ -z "$jar_name" ]; then
        step_fail "build"
        err "未找到编译产物 jar，请检查编译日志"
        return 1
    fi
    step_ok "build"

    log "编译产物: ${jar_name}"
    cp -f "$jar_name" "${APP_HOME}/${APP}.jar"
    log "已复制到: ${APP_HOME}/${APP}.jar"
}

# Go：需要 go.mod；产物二进制固定为 ${APP_HOME}/${APP}。
build_go() {
    cd "$CODE_DIR"
    if [ ! -f go.mod ]; then
        err "仓库根目录缺少 go.mod，无法识别为 Go 项目"
        return 1
    fi
    if ! command -v go >/dev/null 2>&1; then
        step_begin "go" "安装 golang"
        if [ "$(id -u)" -eq 0 ]; then
            apt-get update -y && apt-get install -y golang-go
        elif sudo -n true 2>/dev/null; then
            sudo -n apt-get update -y && sudo -n apt-get install -y golang-go
        else
            step_fail "go"
            err "未安装 go 且无 root/sudo 权限，无法自动安装"
            return 1
        fi
        step_ok "go"
    fi
    log "Go → $(go version)"
    step_begin "build" "go build"
    go build -o "${APP_HOME%/}/${APP}" .
    step_ok "build"
    log "编译产物: ${APP_HOME%/}/${APP}"
}

# Python：需要 requirements.txt；安装依赖后由入口脚本守护。
build_python() {
    cd "$CODE_DIR"
    command -v python3 >/dev/null 2>&1 || { err "未找到 python3：请先安装 python 服务包"; return 1; }
    if [ -f requirements.txt ]; then
        step_begin "deps" "pip install -r requirements.txt"
        python3 -m pip install -r requirements.txt
        step_ok "deps"
    else
        warn "仓库根目录没有 requirements.txt，跳过依赖安装"
    fi
    python_entry >/dev/null || { err "未找到 Python 入口（main.py / app.py / run.py / manage.py）"; return 1; }
    log "Python 入口: $(python_entry)"
}

npm_registry_url() {
    case "${KSHOP_DEPLOY_NPM_REGISTRY_MIRROR:-official}" in
        npmmirror) echo "https://registry.npmmirror.com" ;;
        tencent) echo "https://mirrors.cloud.tencent.com/npm/" ;;
        *) echo "" ;;
    esac
}

# 安装项目依赖（pnpm/npm 通用）：
#   - 镜像必须走 CLI --registry：npm_config_registry 环境变量在 pnpm 部分版本下
#     对 tarball 下载不生效（实测仍从 registry.npmjs.org 拉取，速度极慢）。
#   - pnpm ≥10 默认拦截依赖的构建脚本，pnpm 12 更是直接报 ERR_PNPM_IGNORED_BUILDS
#     非零退出；应用部署无法预知构建脚本白名单，统一 --dangerously-allow-all-builds 放行。
pm_install_deps() {
    local pm="${KSHOP_DEPLOY_PKG_MANAGER:-pnpm}"
    local reg
    reg="$(npm_registry_url)"
    local args=()
    [ -n "$reg" ] && args+=(--registry="$reg")
    [ "$pm" = "pnpm" ] && args+=(--dangerously-allow-all-builds)
    "$pm" install "${args[@]}"
}

# Node 解析顺序：显式 nodeHome > 指定版本（缺失自动装，PATH 前置引用）> 目标机 PATH
ensure_node() {
    local node_home="${KSHOP_DEPLOY_NODE_HOME:-}"
    if [ -n "$node_home" ] && [ -x "${node_home}/bin/node" ]; then
        export PATH="${node_home}/bin:$PATH"
        log "Node → $("${node_home}/bin/node" --version)（指定路径）"
        return 0
    fi
    local want="${KSHOP_DEPLOY_NODE_VERSION:-}"
    if [ -z "$want" ]; then
        command -v node >/dev/null 2>&1 || { err "未找到 node：请先安装 node 服务包，或在应用配置中指定 Node 版本"; return 1; }
        return 0
    fi
    local node_root="/usr/local/knoshop/node/${want}"
    if [ -x "${node_root}/bin/node" ]; then
        export PATH="${node_root}/bin:$PATH"
        log "使用已安装 Node $(node --version)（PATH 前置）"
        return 0
    fi
    step_begin "node" "安装 Node ${want}"
    local arch
    arch="$(arch_for_dist)"
    local url="https://nodejs.org/dist/v${want}/node-v${want}-linux-${arch}.tar.xz"
    # RETURN trap 在函数返回后求值，局部 tmp 届时已失效；用全局路径避免 set -u 下 unbound variable。
    KSHOP_TMP_DIR="$(mktemp -d)"
    local tmp="$KSHOP_TMP_DIR"
    trap 'rm -rf -- "$KSHOP_TMP_DIR"' RETURN
    log "下载 ${url}"
    curl -fsSL "$url" -o "$tmp/node.tar.xz"
    mkdir -p "$node_root"
    tar -xJf "$tmp/node.tar.xz" -C "$node_root" --strip-components=1
    export PATH="${node_root}/bin:$PATH"
    log "Node ${want} 已安装: ${node_root}（PATH 前置引用，不改全局软链）"
    step_ok "node"
}

# pnpm/yarn 解析：目标机已有 → 直接用；指定版本 → 版本不符时重装；缺失 → npm -g 安装
ensure_pkg_manager() {
    local pm="${KSHOP_DEPLOY_PKG_MANAGER:-pnpm}"
    local want="${KSHOP_DEPLOY_PKG_VERSION:-}"
    local reg
    reg="$(npm_registry_url)"
    if [ -n "$reg" ]; then
        export npm_config_registry="$reg"
        export NPM_CONFIG_REGISTRY="$reg"
        log "npm registry → ${reg}"
    fi
    if command -v "$pm" >/dev/null 2>&1; then
        if [ -z "$want" ]; then
            log "${pm} → $("${pm}" --version 2>/dev/null || echo 已有版本)"
            return 0
        fi
        local current
        current="$("$pm" --version 2>/dev/null || true)"
        if [ "$current" = "$want" ]; then
            log "${pm} ${want} 已就绪"
            return 0
        fi
        log "${pm} 当前 ${current:-未知}，切换到指定版本 ${want}"
    elif ! command -v npm >/dev/null 2>&1; then
        err "未找到 npm（需先安装 node），无法安装 ${pm}"
        return 1
    fi
    step_begin "pkgmgr" "安装 ${pm}${want:+@${want}}"
    if [ "$pm" = "pnpm" ]; then
        # npm ≥11 默认拦截全局包安装脚本，pnpm 的 postinstall 必须放行
        if [ -n "$reg" ]; then
            npm install -g "${pm}${want:+@${want}}" --registry="$reg" --allow-scripts=pnpm,@pnpm/exe
        else
            npm install -g "${pm}${want:+@${want}}" --allow-scripts=pnpm,@pnpm/exe
        fi
    elif [ -n "$reg" ]; then
        npm install -g "${pm}${want:+@${want}}" --registry="$reg"
    else
        npm install -g "${pm}${want:+@${want}}"
    fi
    step_ok "pkgmgr"
}

build_frontend_dist() {
    ensure_node || return 1
    ensure_pkg_manager
    local pm="${KSHOP_DEPLOY_PKG_MANAGER:-pnpm}"
    if ! command -v "$pm" >/dev/null 2>&1; then
        err "未找到包管理器 ${pm}，请检查配置"
        return 1
    fi

    cd "$CODE_DIR"
    step_begin "deps" "安装依赖 (${pm} install)"
    pm_install_deps
    step_ok "deps"

    step_begin "build" "构建项目 (${pm} build)"
    "$pm" build
    step_ok "build"

    local dist="${KSHOP_DEPLOY_DIST_DIR:-dist}"
    if [ ! -d "$dist" ]; then
        err "构建输出目录不存在: ${CODE_DIR}/${dist}"
        return 1
    fi

    step_begin "release" "发布到 ${APP_HOME}"
    mkdir -p "$APP_HOME"
    rm -rf "${APP_HOME:?}"/*
    cp -R "${dist}/"* "${APP_HOME}/"
    step_ok "release"
    log "✅ 前端文件已发布到: ${APP_HOME}"
}

# 需要 root 的命令：root 直接执行，否则回退 sudo -n
run_root() {
    if [ "$(id -u)" -eq 0 ]; then
        "$@"
    else
        sudo -n "$@"
    fi
}

# 生成并启用 nginx 站点配置：
#   frontend = 静态站点（root=APP_HOME，SPA try_files 回退 index.html）
#   backend/kotlin = 反向代理 127.0.0.1:APP_PORT（含 WebSocket 升级头）
do_nginx() {
    step_begin "nginx" "配置 nginx（${APP}）"
    if ! command -v nginx >/dev/null 2>&1; then
        log "nginx 未安装，尝试自动安装..."
        if [ "$(id -u)" -eq 0 ]; then
            apt-get update -y && apt-get install -y nginx
        elif sudo -n true 2>/dev/null; then
            sudo -n apt-get update -y && sudo -n apt-get install -y nginx
        else
            step_fail "nginx"
            err "未安装 nginx 且无 root/sudo 权限，无法自动安装"
            return 1
        fi
    fi

    local server_name="${KSHOP_DEPLOY_DOMAIN:-_}"
    # 与组件配置页（scripts/components/manage.sh）统一布局：
    #   Debian 系 → sites-available/knoshop-app-<APP> + sites-enabled 软链；
    #   仅 conf.d 布局 → conf.d/knoshop-app-<APP>.conf。
    # knoshop- 前缀保证 nginx 组件配置页的站点扫描能发现该站点。
    local site_name="knoshop-app-${APP}"
    local conf link=""
    if [ -d /etc/nginx/sites-available ]; then
        conf="/etc/nginx/sites-available/${site_name}"
        link="/etc/nginx/sites-enabled/${site_name}"
    else
        conf="/etc/nginx/conf.d/${site_name}.conf"
    fi

    # 已有 knoshop 托管站点（例如从手工部署导入接管的 8000 端口、gzip、/api 代理配置）：
    # 后续自动部署直接沿用，不覆盖，避免丢失原有的定制化 nginx 配置。
    local existing=""
    for candidate in /etc/nginx/sites-available/knoshop-* /etc/nginx/conf.d/knoshop-*.conf; do
        [ -f "$candidate" ] || continue
        if [ "$candidate" = "$conf" ] \
            || grep -Fq "root ${APP_HOME}" "$candidate" \
            || grep -Fq "site=${APP}" "$candidate" \
            || grep -Fq "knoshop-${APP}" "$candidate" \
            || { [ "${KSHOP_DEPLOY_APP_PORT:-0}" != "0" ] && grep -Fq "127.0.0.1:${KSHOP_DEPLOY_APP_PORT}" "$candidate"; }; then
            existing="$candidate"
            break
        fi
    done
    if [ -n "$existing" ]; then
        if [ -d /etc/nginx/sites-available ] && [ -d /etc/nginx/sites-enabled ]; then
            run_root ln -sfn "$existing" "/etc/nginx/sites-enabled/$(basename "$existing")" || true
        fi
        log "沿用已有托管站点配置: ${existing}（保留自定义端口/location/代理，不覆盖）"
        if ! run_root nginx -t; then
            step_fail "nginx"
            err "nginx 配置校验失败（nginx -t），请检查 ${existing}"
            return 1
        fi
        if run_root systemctl reload nginx 2>/dev/null || run_root nginx -s reload 2>/dev/null; then
            log "nginx 已重载"
            step_ok "nginx"
            log "✅ nginx 配置完成（沿用已有配置）"
            return 0
        fi
        step_fail "nginx"
        err "nginx 重载失败，请手动执行: systemctl reload nginx"
        return 1
    fi

    KSHOP_NGINX_TMP="$(mktemp)"
    local tmp="$KSHOP_NGINX_TMP"
    trap 'rm -f -- "$KSHOP_NGINX_TMP"' RETURN

    if [ "$PROJECT_TYPE" = "frontend" ]; then
        cat > "$tmp" <<EOF
# knoshop generated for ${APP}
server {
    listen 80;
    server_name ${server_name};
    root ${APP_HOME};
    index index.html;

    location / {
        try_files \$uri \$uri/ /index.html;
    }
}
EOF
    else
        local port="${KSHOP_DEPLOY_APP_PORT:-0}"
        if [ -z "$port" ] || [ "$port" = "0" ]; then
            step_fail "nginx"
            err "后端反向代理需要先在应用配置中填写“应用端口”"
            return 1
        fi
        cat > "$tmp" <<EOF
# knoshop generated for ${APP}
server {
    listen 80;
    server_name ${server_name};
    client_max_body_size 64m;

    location / {
        proxy_pass http://127.0.0.1:${port};
        proxy_set_header Host \$host;
        proxy_set_header X-Real-IP \$remote_addr;
        proxy_set_header X-Forwarded-For \$proxy_add_x_forwarded_for;
        proxy_set_header X-Forwarded-Proto \$scheme;
        proxy_http_version 1.1;
        proxy_set_header Upgrade \$http_upgrade;
        proxy_set_header Connection "upgrade";
        proxy_read_timeout 300s;
    }
}
EOF
    fi

    run_root mkdir -p "$(dirname "$conf")" || { step_fail "nginx"; err "无法创建 nginx 配置目录（需要 root/sudo）"; return 1; }
    run_root cp "$tmp" "$conf" || { step_fail "nginx"; err "无法写入 ${conf}（需要 root/sudo）"; return 1; }
    if [ -n "$link" ]; then
        run_root ln -sfn "$conf" "$link"
    fi
    log "站点配置已写入: ${conf}"
    # 清理旧版布局遗留（conf.d/knoshop-<APP>.conf），避免同一 server_name 重复定义
    if [ -f "/etc/nginx/conf.d/knoshop-${APP}.conf" ] && [ "/etc/nginx/conf.d/knoshop-${APP}.conf" != "$conf" ]; then
        run_root rm -f "/etc/nginx/conf.d/knoshop-${APP}.conf"
        log "已移除旧布局配置 /etc/nginx/conf.d/knoshop-${APP}.conf"
    fi

    if ! run_root nginx -t; then
        step_fail "nginx"
        err "nginx 配置校验失败（nginx -t），请检查配置"
        return 1
    fi
    if run_root systemctl reload nginx 2>/dev/null || run_root nginx -s reload 2>/dev/null; then
        log "nginx 已重载（server_name: ${server_name}）"
        step_ok "nginx"
        log "✅ nginx 配置完成"
    else
        step_fail "nginx"
        err "nginx 重载失败，请手动执行: systemctl reload nginx"
        return 1
    fi
}

# ---------- 入口 ----------

case "$ACTION" in
    status)
        require_server_side
        do_status
        ;;
    stop)
        require_server_side
        do_stop
        ;;
    start)
        require_server_side
        do_start
        ;;
    restart)
        require_server_side
        do_stop
        do_start
        ;;
    deploy)
        make_dirs
        ensure_git
        pull_code
        case "$PROJECT_TYPE" in
            backend|kotlin)
                build_backend_jar
                do_stop
                do_start
                ;;
            go)
                build_go
                do_stop
                do_start
                ;;
            python)
                build_python
                do_stop
                do_start
                ;;
            node-service)
                build_node_service
                do_stop
                do_start
                ;;
            *)
                build_frontend_dist
                ;;
        esac
        log "🎉 部署完成"
        ;;
    nginx)
        do_nginx
        ;;
    *)
        err "未知动作: ${ACTION}（可用: deploy | start | stop | restart | nginx | status）"
        exit 1
        ;;
esac
