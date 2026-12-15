#!/usr/bin/env bash
# ============================================================
#  knoshop 应用部署脚本（非交互版，移植自 doc/deploy.sh）
#  由执行体内嵌下发（include_str!），不经过供应链下载。
#  通过 KSHOP_DEPLOY_* 环境变量驱动，输出走 ::knoshop: 协议
#  （手册 §10.2）：日志/步骤实时回传作业控制台。
#
#  支持：
#    backend  = Java/Spring Boot jar（git 拉取 → 编译 → 重启）
#    frontend = Node 静态站点（git 拉取 → 安装依赖 → 构建 → 发布）
#  动作：deploy | start | stop | restart | status
#    frontend 仅支持 deploy（无守护进程）。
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

# ---------- 输出协议（手册 §10.2） ----------
log()  { echo "::knoshop:log:info:$*"; }
warn() { echo "::knoshop:log:warn:$*"; }
err()  { echo "::knoshop:log:error:$*"; }
step_begin() { echo "::knoshop:step:begin:$1:$2"; }
step_ok()    { echo "::knoshop:step:end:$1:ok"; }
step_skip()  { echo "::knoshop:step:end:$1:skip"; }
step_fail()  { echo "::knoshop:step:end:$1:fail"; }

require_backend() {
    if [ "$PROJECT_TYPE" != "backend" ]; then
        err "前端项目无需 ${ACTION}（仅支持 deploy）"
        exit 1
    fi
}

jar_pid() {
    pgrep -f "${APP}.jar" 2>/dev/null | head -1 || true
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
        warn "${APP}.jar 未在运行"
        step_begin "stop" "停止 ${APP}.jar"
        step_skip "stop"
        return 0
    fi
    step_begin "stop" "停止 ${APP}.jar (PID: ${pid})"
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
    step_ok "stop"
    log "✅ ${APP} 已停止 (PID: ${pid})"
}

do_start() {
    local pid
    pid="$(jar_pid)"
    if [ -n "$pid" ]; then
        warn "${APP}.jar 已在运行，PID: ${pid}"
        return 0
    fi

    local java_bin="${KSHOP_DEPLOY_JAVA_HOME:-}/bin/java"
    if [ ! -x "$java_bin" ]; then
        java_bin="$(command -v java 2>/dev/null || true)"
    fi
    if [ -z "$java_bin" ] || [ ! -x "$java_bin" ]; then
        err "未找到可执行 java：请先安装 java 服务包，或在应用配置中填写 javaHome"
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
    if [ "$PROJECT_TYPE" = "backend" ]; then
        mkdir -p "$LOG_PATH"
    fi
    step_ok "dirs"
}

pull_code() {
    local branch="${KSHOP_DEPLOY_GIT_BRANCH:-main}"
    step_begin "pull" "拉取代码 (branch: ${branch})"
    if [ ! -d "${CODE_DIR}/.git" ]; then
        log "首次部署，克隆仓库 ${KSHOP_DEPLOY_GIT_REPO}"
        mkdir -p "$CODE_PATH"
        git config --global credential.helper store || true
        git clone --branch "$branch" "$KSHOP_DEPLOY_GIT_REPO" "$CODE_DIR"
    else
        log "拉取最新代码..."
        git -C "$CODE_DIR" pull origin "$branch"
    fi
    step_ok "pull"
}

build_backend_jar() {
    cd "$CODE_DIR"
    local jar_name=""

    if [ -f "./gradlew" ]; then
        step_begin "build" "Gradle Wrapper 编译"
        [ ! -x ./gradlew ] && chmod +x ./gradlew
        ./gradlew clean build --no-daemon -x test
        jar_name="$(ls build/libs/*.jar 2>/dev/null | grep -v plain | head -1 || true)"
    elif [ -f "./mvnw" ]; then
        step_begin "build" "Maven Wrapper 编译"
        [ ! -x ./mvnw ] && chmod +x ./mvnw
        ./mvnw clean install -Dmaven.test.skip=true -P "${KSHOP_DEPLOY_SPRING_PROFILE:-dev}"
        jar_name="$(ls "target/${APP}"*.jar 2>/dev/null | grep -v plain | head -1 || true)"
    elif [ -f "pom.xml" ]; then
        step_begin "build" "Maven 编译"
        mvn clean install -Dmaven.test.skip=true
        jar_name="$(ls "target/${APP}"*.jar 2>/dev/null | grep -v plain | head -1 || true)"
    elif [ -f "build.gradle" ] || [ -f "build.gradle.kts" ]; then
        step_begin "build" "Gradle 编译"
        gradle clean build --no-daemon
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

build_frontend_dist() {
    local pm="${KSHOP_DEPLOY_PKG_MANAGER:-pnpm}"
    local node_home="${KSHOP_DEPLOY_NODE_HOME:-}"
    if [ -n "$node_home" ] && [ -x "${node_home}/bin/node" ]; then
        export PATH="${node_home}/bin:$PATH"
        log "Node → $("${node_home}/bin/node" --version)"
    fi
    if ! command -v "$pm" >/dev/null 2>&1; then
        err "未找到包管理器 ${pm}，请先安装 node 服务包或调整配置"
        return 1
    fi

    cd "$CODE_DIR"
    step_begin "deps" "安装依赖 (${pm} install)"
    "$pm" install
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

# ---------- 入口 ----------

case "$ACTION" in
    status)
        require_backend
        do_status
        ;;
    stop)
        require_backend
        do_stop
        ;;
    start)
        require_backend
        do_start
        ;;
    restart)
        require_backend
        do_stop
        do_start
        ;;
    deploy)
        make_dirs
        pull_code
        if [ "$PROJECT_TYPE" = "backend" ]; then
            build_backend_jar
            do_stop
            do_start
        else
            build_frontend_dist
        fi
        log "🎉 部署完成"
        ;;
    *)
        err "未知动作: ${ACTION}（可用: deploy | start | stop | restart | status）"
        exit 1
        ;;
esac
