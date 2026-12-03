# knoshop 技术规范手册

> 版本：v1.0（开发基线）  适用：knoshop / knoshop-web / knoshop-server / knoshop-server-web

## 0. 术语与约定

| 术语 | 含义 |
|---|---|
| 目标机 | 执行安装的服务器。分为 `local`（knoshop 所在机器）与 `ssh`（远程机） |
| 服务包 pack | 一组可一键安装的软件集合，如 `standard` = nginx + node + npm + java + git |
| 作业 job | 一次“在某个目标机上安装某个 pack”的执行实例，具备独立 ID、状态、日志 |
| 清单 manifest | `pack.yaml`，描述 pack 的软件项、参数、脚本路径与校验和 |
| 中台 | knoshop-server 及其管理端 knoshop-server-web，负责“什么系统装什么版本”的知识 |
| 侧 | 四个工程：knoshop（执行体）、knoshop-web（执行体界面）、knoshop-server（知识中台）、knoshop-server-web（中台管理端） |

**总原则**：knoshop 只做“执行与编排”，不内置版本知识；版本知识全部来自 knoshop-server。knoshop 断网时可降级到本地缓存快照。

## 1. 产品定义与整体架构

### 1.1 产品形态

knoshop 是一个**单机自托管的服务器软件安装器**：

1. 用户执行一条命令从 GitHub 拉取 `install.sh` 并执行，完成 knoshop 自身安装；
2. knoshop 注册为 systemd 服务并自启动，监听指定端口（默认 `8899`），提供 Web 控制台；
3. 用户浏览器打开控制台，首次进入引导创建管理员账号密码；
4. 在控制台选择服务包（`standard` / `web-node` / `java-service`），点击安装；
5. 安装可以落在本机，也可以落在已配置的远程服务器上（SSH 免 Agent 模式）；
6. 右上角服务器切换器决定“当前操作的目标机”。

### 1.2 组件关系

```
浏览器
  │  HTTPS/HTTP
  ▼
knoshop (Node/TS, 单进程)
  ├── 静态资源：knoshop-web 构建产物（同进程内置）
  ├── REST API + SSE：认证 / 服务器 / 服务包 / 作业 / 日志
  ├── 执行器：本地 bash 子进程  |  远程 ssh2 通道
  ├── 本地状态库：SQLite（账号、服务器、作业、日志索引）
  └── HTTP 客户端 ──▶ knoshop-server（版本解析 / 清单 / 脚本校验和）
                        │
                        ▼
                   PostgreSQL
                        ▲
                        │ REST
              knoshop-server-web（管理端，独立部署）
```

**关键决策**

| 决策 | 结论 | 理由 |
|---|---|---|
| 远程机是否需要装 Agent | 不装，纯 SSH 免 Agent | 降低接入成本；远程机零残留 |
| knoshop 自身数据库 | SQLite（WAL） | 单机零依赖，装完即用；中台才用 PG |
| 版本知识位置 | 全部在 knoshop-server，knoshop 只缓存 | 换系统/换版本只改中台，不动执行体 |
| 脚本来源 | GitHub 仓库 + 固定 ref + sha256 校验 | 可审计、可回滚、防篡改 |
| Web 打包方式 | 构建期把 `knoshop-web/dist` 复制进 knoshop 并随二进制发布 | 单文件分发，无二次部署 |

### 1.3 四条主流程

**A. 安装 knoshop 自身**

```
curl -fsSL https://raw.githubusercontent.com/<org>/knoshop/main/install.sh | bash
```

`install.sh` 完成：架构识别 → 下载 release 包 → 校验 sha256 → 建用户与目录 → 写 systemd unit → 启动 → 打印访问地址与一次性初始化令牌。

**B. 本地安装服务包**

Web 选包 → 调 `POST /api/jobs`（`serverId=local`）→ 本地执行 `bash install.sh` → 逐行采集日志 → SSE 推送 → 更新状态。

**C. 远程安装服务包**

同上，但执行器走 SSH：SFTP 上传脚本与清单到 `/tmp/knoshop-<jobId>/` → 远端 `bash run.sh` → 通道输出映射为日志流。

**D. 中台解析版本**

knoshop 采集目标机指纹（`/etc/os-release` + `uname -m`）→ 调 `GET /api/v1/resolve` → 得到该系统的软件版本、安装方式、脚本地址与校验和 → 渲染成 Web 上的“即将安装清单”。

## 2. 仓库结构

### 2.1 单仓四目录（推荐）

一个 GitHub 仓库，`main` 为唯一发布分支，四个产品目录平级，另有两个非产品目录。

```
knoshop-repo/
├── knoshop/                    # 项目一：执行体（Node + TS + Rush 项目）
├── knoshop-web/                # 项目二：执行体界面（Vite + React + antd）
├── knoshop-server/             # 项目三：中台（Java 27 + Spring Boot）
├── knoshop-server-web/         # 项目四：中台管理端（Vite + React + antd）
├── contracts/                  # 非产品：OpenAPI 契约与生成脚本
├── scripts/                    # 非产品：install.sh 与服务包脚本
│   ├── bootstrap/install.sh
│   └── packs/standard/{pack.yaml,install.sh,verify.sh}
├── rush.json                   # 只登记 Node 项目，Java 不参与 Rush
└── .github/workflows/
```

`contracts/` 与 `scripts/` 是共享资产，不单独成项目；若团队坚持四仓分离，按 2.3 处理。

### 2.2 Rush 登记范围

Rush 只管理两个 Node 工程与一个共享类型包：

```json
// rush.json
{
  "$schema": "https://developer.microsoft.com/json-schemas/rush/v5/rush.schema.json",
  "rushVersion": "5.150.0",
  "pnpmVersion": "10.18.0",
  "nodeSupportedVersionRange": ">=22.12.0 <25.0.0",
  "projects": [
    { "packageName": "@knoshop/contracts", "projectFolder": "contracts/ts", "shouldPublish": false },
    { "packageName": "knoshop", "projectFolder": "knoshop", "versionPolicyName": "knoshop" },
    { "packageName": "knoshop-web", "projectFolder": "knoshop-web", "shouldPublish": false }
  ]
}
```

`knoshop-web` 在 `knoshop` 的 `devDependencies` 中声明为 `workspace:*`，Rush 会先构建 UI 再构建执行体，无需手写顺序。

### 2.3 若拆为四仓

- 四仓各自 `main`，发布打 tag：`knoshop-v0.1.0`、`server-v0.1.0`；
- 契约以 git submodule 或 npm 包 `@knoshop/contracts` 消费；
- 跨仓联调靠 `contracts` 的版本号对齐，不做源码级依赖。
- **不建议**在 v1 拆仓：四仓会让契约漂移成本远高于收益。

## 3. 技术栈与版本基线

| 项 | 选型 | 说明 |
|---|---|---|
| Node | 24 LTS | Rush/pnpm/Vite 均兼容；发布产物用 Node SEA |
| 包管理 | pnpm（Rush 内置） | 单一 lockfile，禁止 npm/yarn |
| 语言 | TypeScript 5.x，`strict: true` | 禁止 `any` 逃逸 |
| Rush | 最新稳定版 | 负责依赖与阶段式构建，不做发布 |
| 执行体 HTTP | Fastify 5 | 原生 SSE、schema 校验、插件生态 |
| 执行体 DB | SQLite + Drizzle ORM | WAL 模式；迁移用 drizzle-kit |
| SSH | ssh2 | 纯 JS，支持 key/password/跳板（v1 不做跳板） |
| 前端框架 | Vite（>=7）+ React 19 | SPA，不做 SSR |
| UI | antd 6.x + `@ant-design/pro-components` | 见 3.1 关于“Ant Design Pro”的说明 |
| 前端数据 | TanStack Query + React Router 7 | 服务端状态与路由分离 |
| Java | JDK 27（Temurin） | Gradle toolchain 固定 27 |
| 构建 | Gradle Kotlin DSL | 版本目录 `libs.versions.toml` |
| 框架 | Spring Boot 4.2.0 | MVC + Validation + Actuator |
| 持久化 | Spring Data JPA + Hibernate + PostgreSQL 17 | 迁移用 Flyway |
| 文档 | springdoc-openapi | 管理端接口自动出文档 |

### 3.1 关于“最新 Ant Design Pro 初始化”的落地口径

Ant Design Pro 有两层含义，必须拆开，否则会和“Vite”冲突：

- **脚手架层**（`pro create`，基于 UmiJS Max）：自带路由、布局、权限、国际化，但构建链是 Umi，**不是 Vite**；
- **组件层**（`@ant-design/pro-components`：ProLayout / ProTable / ProForm / ProCard）：可独立用于任何 React 工程。

**本项目采用组件层**：Vite + React + ProComponents，目录与页面组织**沿用 Pro 的习惯**（`src/pages`、`src/services`、`src/components`、`config/`），但不引入 Umi。这样才能同时满足“Vite”和“Pro 的观感与表单能力”。

两个 Web 工程都是**中台系统**，共享同一套规范：ProLayout 顶栏 + 侧边菜单 + 权限点 + 统一请求层 + 统一错误码提示。

## 4. knoshop（执行体）规范

### 4.1 职责边界

**做**：进程与端口管理、认证、服务器 CRUD、SSH 连接、脚本拉取与校验、作业调度、日志采集与推送、静态资源托管、配置读写。

**不做**：版本决策、脚本内容维护、数据库建模、用户权限体系（v1 单管理员）。

### 4.2 目录结构

```
knoshop/
├── package.json            # bin: { "knoshop": "dist/cli.js" }
├── src/
│   ├── cli/                # 命令解析：serve / install / doctor / reset-password
│   ├── http/               # Fastify 路由、schema、SSE、错误中间件
│   ├── core/
│   │   ├── resolver.ts     # 调 knoshop-server，带缓存与降级
│   │   ├── fetcher.ts      # 拉取脚本，sha256 校验，落盘
│   │   ├── runner.ts       # 本地子进程执行
│   │   └── job.ts          # 作业状态机
│   ├── ssh/                # 连接池、指纹校验、SFTP、远程执行
│   ├── store/              # Drizzle schema + 迁移 + repository
│   ├── security/           # argon2、会话、CSRF、AES-GCM 加密
│   └── static/             # knoshop-web 产物挂载
├── assets/web/             # 构建期从 knoshop-web/dist 复制而来（gitignore）
└── test/
```

### 4.3 CLI 契约

```bash
knoshop serve [--config /etc/knoshop/config.yaml] [--port 8899] [--host 0.0.0.0]
knoshop install --pack standard [--server local|<id>] [--yes]
knoshop doctor                 # 环境自检：root、systemd、端口、目录权限、中台连通
knoshop reset-password         # 交互式重置管理员密码
knoshop version
```

退出码：`0` 成功，`2` 参数错误，`3` 配置错误，`4` 权限不足，`5` 中台不可达，`6` 作业失败。

### 4.4 运行时约束

- 单进程，启动到可服务 < 2s；常驻内存目标 < 200MB；
- 作业并发：**同一目标机同时只允许 1 个作业**（按 serverId 互斥），全局最多 4 个；
- 日志：内存环形缓冲 5000 行/作业 + 文件 `/var/log/knoshop/jobs/<jobId>.log`，保留 30 天；
- 断线重连：SSE 支持 `Last-Event-ID` 续传，从文件偏移继续读；
- 所有时间戳存 UTC ISO-8601，展示按浏览器时区。

### 4.5 配置（YAML）

```yaml
server:
  host: 0.0.0.0
  port: 8899
  publicUrl: ""            # 为空则按请求 Host 推断
catalog:
  baseUrl: "https://catalog.example.com"
  apiKey: "${KSHOP_CATALOG_KEY}"
  timeoutMs: 5000
  cacheTtlSeconds: 300
  offlineFallback: true    # 中台不可达时用本地快照
scripts:
  baseUrl: "https://raw.githubusercontent.com/<org>/knoshop"
  ref: "v0.4.2"            # 只允许 tag 或 commit sha，禁止 main
  verifySha256: true
storage:
  dataDir: "/var/lib/knoshop"
security:
  sessionTtlHours: 12
  loginRateLimit: "10/5m"
  allowRemoteWithoutTls: false   # true 时页面显著告警
```

## 5. knoshop-web 规范

### 5.1 工程结构

```
knoshop-web/
├── index.html
├── vite.config.ts          # base: '/', 构建产物 dist/
├── src/
│   ├── main.tsx
│   ├── app/                # 路由表、ProLayout 配置、全局 Provider
│   ├── pages/
│   │   ├── setup/          # 首次引导
│   │   ├── login/
│   │   ├── dashboard/      # 服务器概览卡片
│   │   ├── marketplace/    # 服务包市场
│   │   ├── jobs/           # 作业中心
│   │   ├── servers/        # 服务器管理
│   │   └── settings/
│   ├── components/         # ServerSwitcher、JobLogDrawer、PackCard
│   ├── services/           # api client（统一 fetch 封装）
│   ├── hooks/
│   └── types/              # 由 contracts 生成，勿手改
└── public/
```

### 5.2 页面与交互要求

| 页面 | 必备元素 | 关键交互 |
|---|---|---|
| 首次引导 `/setup` | 用户名、密码、确认密码、密码强度条 | 提交后自动登录并跳转仪表盘；已初始化时该路由 404 |
| 登录 `/login` | 账号、密码、记住我 | 连续失败 5 次锁定 5 分钟，提示剩余次数 |
| 仪表盘 `/` | 目标机卡片（主机名、OS、架构、knoshop 版本、在线状态） | 卡片点击切换当前目标机 |
| 服务包 `/marketplace` | 包卡片：名称、包含软件、解析后的版本徽标 | “安装”打开确认抽屉，可展开每项版本与来源 |
| 作业 `/jobs` | 表格：目标机、包、状态、耗时、发起人 | 行内“查看日志”打开 Drawer，SSE 实时滚动 |
| 服务器 `/servers` | 表格 + 新增/编辑抽屉 | “测试连接”返回耗时与指纹；指纹变更强提示 |
| 设置 `/settings` | 修改密码、端口、中台地址、会话时长 | 改端口提示需重启服务 |

**服务器切换器**：固定右上角，数据来自 `GET /api/servers`，当前值存 `localStorage` 并在每个请求带 `X-Knoshop-Server`。切换时无需刷新页面，仅刷新列表与市场数据。

**状态与错误**：统一 `AppError` 组件；错误码前缀 `KSH-` 可点击跳转帮助页；作业失败展示最后 20 行日志与“重试”按钮。

### 5.3 构建与打包

```bash
pnpm build          # vite build → dist/
pnpm build:knoshop  # 复制 dist → ../knoshop/assets/web（由 Rush 阶段触发）
```

- `base: '/'`，路由用 history 模式，knoshop 需做 SPA fallback；
- 产物必须自包含，禁止运行时访问外部 CDN（内网可用）；
- 体积预算：首屏 JS < 600KB gzip，超出需拆包。

## 6. knoshop-server 规范

### 6.1 工程结构

```
knoshop-server/
├── build.gradle.kts
├── settings.gradle.kts
├── gradle/libs.versions.toml
└── src/main/
    ├── kotlin/dev/knoshop/server/
    │   ├── KnoshopServerApplication.kt
    │   ├── api/            # controller + dto（record）
    │   ├── domain/         # entity + service + 解析规则
    │   ├── infra/          # repository、config、security、openapi
    │   └── support/        # 异常、错误码、审计
    └── resources/
        ├── application.yml
        └── db/migration/V1__init.sql
```

### 6.2 构建要点

```kotlin
// build.gradle.kts（要点）
plugins {
    kotlin("jvm") version "2.2.20"
    kotlin("plugin.spring") version "2.2.20"
    kotlin("plugin.jpa") version "2.2.20"
    id("org.springframework.boot") version "4.2.0"
    id("io.spring.dependency-management") version "1.1.7"
}
kotlin { jvmToolchain(27) }
```

- 依赖版本全部进 `libs.versions.toml`，禁止裸版本号；
- 启用 `-Xjsr305=strict`，DTO 用 `data class` 或 `record`；
- 包结构 `dev.knoshop.server`，不按层拆模块（v1 单模块，避免过度设计）。

### 6.3 配置

```yaml
spring:
  datasource:
    url: ${KSHOP_DB_URL:jdbc:postgresql://localhost:5432/knoshop}
    username: ${KSHOP_DB_USER:knoshop}
    password: ${KSHOP_DB_PASSWORD}
  jpa:
    hibernate.ddl-auto: validate
    open-in-view: false
  flyway:
    enabled: true
knoshop:
  api-key: ${KSHOP_API_KEY}          # knoshop 机器调用凭证
  admin:
    bootstrap-username: ${KSHOP_ADMIN_USER:admin}
    bootstrap-password: ${KSHOP_ADMIN_PASSWORD}
  resolve:
    cache-ttl: 5m
    fallback-enabled: true
```

### 6.4 解析服务核心规则

见第 12 章。实现要求：`@Cacheable` + Caffeine，命中率与耗时进 Micrometer；每次解析写 `audit_log`（请求指纹、命中行、是否回退）。

### 6.5 安全

- 机器接口（`/api/v1/resolve` 等）用 `X-Api-Key` 常量时间比较；
- 管理端用 JWT（access 30min + refresh 7d），密码 BCrypt(cost=12)；
- 只暴露必要端点，Actuator 仅 `health,info`；
- 所有写接口做 Bean Validation，禁止拼接 SQL。

## 7. knoshop-server-web 规范

### 7.1 定位

中台的**运营后台**，只给内部人员用，不对公网匿名开放。技术栈与 knoshop-web 完全一致（Vite + React + ProComponents），但信息密度更高。

### 7.2 页面

| 页面 | 能力 |
|---|---|
| OS 矩阵 | 表格式维护 `os_release`：发行版、版本、架构、EOL、是否启用 |
| 软件与版本 | 每个 OS 行下挂版本清单：版本号、来源、安装方式、包名、备注 |
| 服务包编排 | 拖拽/勾选把软件项组合成 pack，设置默认版本与可选版本 |
| 脚本管理 | 脚本仓库、ref、path、sha256、生效范围；支持“校验和比对” |
| 解析测试台 | 输入 family/version/arch/pack → 实时展示解析结果与命中规则 |
| 审计日志 | 谁在什么时候改了哪条版本映射 |

### 7.3 关键交互

- 表格行内编辑，保存即生效（写库 + 失效缓存），必须二次确认；
- “解析测试台”与生产同一套服务代码，不允许前端模拟；
- 发布动作：`draft → published`，只有 published 的版本参与解析；
- 所有变更记录 `operator`、`before/after` JSON。

## 8. 接口契约

### 8.1 通用约定

- 前缀：knoshop `/api`，中台 `/api/v1`；
- 内容类型 `application/json; charset=utf-8`；
- 时间 UTC ISO-8601；ID 为 UUIDv7（有序，便于分页）；
- 统一错误体：

```json
{ "code": "KSH-3201", "message": "目标机不可达", "details": {"host":"10.0.0.5"}, "traceId": "..." }
```

### 8.2 knoshop 端点

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/setup/status` | 是否已初始化 |
| POST | `/api/setup/init` | 创建管理员，返回会话 |
| POST | `/api/auth/login` / `logout` | 登录登出 |
| GET | `/api/auth/me` | 当前用户 |
| POST | `/api/auth/password` | 修改密码 |
| GET/POST | `/api/servers` | 列表 / 新增 |
| PATCH/DELETE | `/api/servers/{id}` | 编辑 / 删除（local 不可删） |
| POST | `/api/servers/{id}/test` | 连通性测试，返回耗时、指纹、sudo 可用性 |
| GET | `/api/packs?serverId=` | 服务包列表（含解析版本） |
| GET | `/api/packs/{code}?serverId=` | 单个包详情与安装清单 |
| POST | `/api/jobs` | 创建作业 `{serverId, packCode, overrides}` |
| GET | `/api/jobs` | 作业列表（分页、状态过滤） |
| GET | `/api/jobs/{id}` | 作业详情与步骤 |
| GET | `/api/jobs/{id}/stream` | SSE 日志流 |
| POST | `/api/jobs/{id}/cancel` | 取消（尽力而为） |
| GET | `/api/system/info` | 本机 OS、架构、版本、端口 |
| GET/PATCH | `/api/settings` | 运行配置 |

SSE 事件格式：

```
event: log
id: 10231
data: {"seq":10231,"stream":"stdout","line":"::knoshop:step:begin:s1:安装 nginx","ts":"..."}

event: state
data: {"status":"running","step":"s1"}
```

### 8.3 中台端点

| 方法 | 路径 | 说明 |
|---|---|---|
| GET | `/api/v1/resolve` | 解析：`osFamily/osVersion/arch/packCode` |
| GET | `/api/v1/packs` | 已发布服务包 |
| GET | `/api/v1/packages?osFamily=&osVersion=&arch=` | 该系统的可用软件版本 |
| GET | `/api/v1/scripts/{packCode}` | 脚本地址与 sha256 |
| POST | `/api/v1/admin/os-releases` 等 | 管理端 CRUD（JWT） |
| POST | `/api/v1/admin/resolve/test` | 测试台 |
| GET | `/actuator/health` | 健康检查 |

### 8.4 解析响应示例

```json
{
  "traceId": "01J...",
  "os": {"family":"ubuntu","version":"26.04","arch":"x86_64","matched":"exact"},
  "pack": {"code":"standard","name":"标准 Web 服务包"},
  "items": [
    {"key":"nginx","version":"1.28.0","method":"apt","source":"nginx.org","package":"nginx"},
    {"key":"node","version":"24.11.0","method":"tarball","source":"nodejs.org","alternatives":["22.21.0"]},
    {"key":"npm","version":"11.6.0","method":"bundled","source":"node"},
    {"key":"java","version":"25.0.2","method":"tarball","source":"temurin","vendor":"temurin-25"},
    {"key":"git","version":"2.47.1","method":"apt","source":"ubuntu"}
  ],
  "script": {
    "repo":"github.com/<org>/knoshop",
    "ref":"v0.4.2",
    "path":"scripts/packs/standard/install.sh",
    "sha256":"9f2c..."
  }
}
```

`matched` 取值：`exact` / `fallback-version` / `fallback-arch` / `unsupported`。

## 9. 数据模型

### 9.1 knoshop（SQLite）

| 表 | 关键字段 | 说明 |
|---|---|---|
| `user` | id, username, password_hash(argon2id), role, created_at | v1 单管理员，role 预留 |
| `session` | id, user_id, token_hash, expires_at, ip, ua | 只存 token 的 sha256 |
| `server` | id, name, kind(local/ssh), host, port, username, auth_type, secret_enc, sudo_mode, host_key_fp, status, last_checked_at, tags | `secret_enc` 为 AES-256-GCM 密文 |
| `job` | id, server_id, pack_code, status, params_json, exit_code, started_at, finished_at, created_by | 状态见 9.3 |
| `job_step` | id, job_id, seq, key, label, status, started_at, finished_at | 由脚本协议解析生成 |
| `job_log` | id, job_id, seq, stream, line, ts | 超 5000 行转文件，表内保留索引 |
| `setting` | key, value | 端口、中台地址等 |
| `audit_log` | id, actor, action, target, detail_json, ts | 登录、改密、增删服务器 |

作业状态机：`queued → running → succeeded | failed | cancelled`，不可回退；`running` 超时（默认 60min）置 `failed` 并释放锁。

### 9.2 中台（PostgreSQL）

| 表 | 字段要点 |
|---|---|
| `os_release` | id, family, version, codename, arch, eol_date, enabled, unique(family,version,arch) |
| `software` | id, key, display_name, category |
| `software_version` | id, software_id, os_release_id, version, method, source, package_name, vendor, notes, published |
| `pack` | id, code, name, description, enabled |
| `pack_item` | id, pack_id, software_id, required, default_version, alternatives_csv, sort_order |
| `script` | id, pack_id, repo, ref, path, sha256, published_at |
| `audit_log` | id, operator, action, target, before_json, after_json, ts |

索引：`software_version(os_release_id, software_id)`、`pack_item(pack_id, sort_order)`、`script(pack_id, ref)`。

## 10. 脚本协议

### 10.1 服务包目录

```
scripts/packs/standard/
├── pack.yaml
├── install.sh
└── verify.sh
```

```yaml
# pack.yaml
code: standard
name: 标准 Web 服务包
description: nginx + node + npm + java + git
os:
  family: [ubuntu, debian]
  minVersion: "22.04"
items:
  - key: nginx
    required: true
  - key: node
    required: true
  - key: java
    required: true
script:
  install: install.sh
  verify: verify.sh
```

### 10.2 install.sh 契约（强制）

```bash
#!/usr/bin/env bash
set -Eeuo pipefail
```

**输入（环境变量，禁止位置参数）**

| 变量 | 含义 |
|---|---|
| `KSHOP_JOB_ID` | 作业 ID |
| `KSHOP_PACK_CODE` | 包代码 |
| `KSHOP_OS_FAMILY` / `KSHOP_OS_VERSION` / `KSHOP_ARCH` | 目标机指纹 |
| `KSHOP_PLAN_FILE` | 解析结果 JSON 的本地路径 |
| `KSHOP_DRY_RUN` | `1` 时只打印动作 |
| `KSHOP_FORCE` | `1` 时忽略已安装直接重装 |

**输出协议（stdout，供 knoshop 解析）**

```
::knoshop:step:begin:<stepKey>:<label>
::knoshop:log:<level>:<message>
::knoshop:step:end:<stepKey>:<ok|skip|fail>
```

**退出码**

| 码 | 含义 |
|---|---|
| 0 | 成功 |
| 10 | 系统不支持 |
| 11 | 下载失败 |
| 12 | 校验和不匹配 |
| 13 | 服务启动失败 |
| 14 | 依赖缺失 |

**硬性要求**

1. **幂等**：先探测（`command -v` / 版本比对），已满足则 `step:end:skip`，不重复下载；
2. **非交互**：不得出现 `read`、`apt-get` 无 `-y`、`dpkg` 无 `DEBIAN_FRONTEND=noninteractive`；
3. **可回滚**：写入前备份到 `/var/lib/knoshop/packs/<code>/backup/<ts>/`；
4. **不写死版本**：版本从 `KSHOP_PLAN_FILE` 读取，禁止在脚本里硬编码 `jdk-21`；
5. **不落密文**：日志中禁止输出密码、密钥；
6. **shellcheck 零告警**，`bash -n` 通过。

### 10.3 本地执行

```ts
spawn('bash', [scriptPath], {
  env: { ...process.env, KSHOP_JOB_ID, KSHOP_PLAN_FILE, ... },
  stdio: ['ignore', 'pipe', 'pipe'],
});
```

进程组隔离（`detached: true`），取消时 `kill(-pgid, SIGTERM)`，10s 后 `SIGKILL`。

### 10.4 远程执行

1. `ssh2` 建连，校验 `host_key_fp`（SHA256），不匹配直接拒绝并提示指纹变更；
2. SFTP 上传 `install.sh`、`verify.sh`、`plan.json`、`run.sh` 到 `/tmp/knoshop-<jobId>/`；
3. `run.sh` 内容固定为：

```bash
cd /tmp/knoshop-$KSHOP_JOB_ID
export KSHOP_JOB_ID=... KSHOP_PLAN_FILE=./plan.json ...
exec sudo -n bash ./install.sh   # 无 NOPASSWD 时改 sudo -S，密码走 stdin
```

4. 执行 `bash /tmp/knoshop-<jobId>/run.sh`，stdout/stderr 按行回传；
5. 结束删除临时目录（失败保留 24h 供排查）。

**不做**：远程机不安装任何常驻组件；不写远程机 crontab；不改远程机 SSH 配置。

## 11. 安全规范

| 面 | 要求 |
|---|---|
| 首次初始化 | `/api/setup/*` 仅在未初始化时可访问；初始化令牌一次性，落盘 `/var/lib/knoshop/first-run.token` 权限 0600 |
| 密码 | argon2id（m=64MB, t=3, p=1）；长度 ≥ 10，禁用常见弱口令表 |
| 会话 | HttpOnly + Secure + SameSite=Strict Cookie；服务端存 token 哈希；12h 过期，改密即失效全部会话 |
| CSRF | 变更类接口校验双提交 token |
| 限流 | 登录 10 次/5 分钟/IP，全局 100 req/s |
| 敏感字段 | SSH 密码/私钥/口令 AES-256-GCM，主密钥 `/etc/knoshop/master.key`（0600）或 `KSHOP_MASTER_KEY` 环境变量；**禁止**回显明文 |
| SSH | 强制 host key 指纹校验；默认禁用 `ssh-rsa`，仅 `rsa-sha2-256/512`、`ed25519` |
| 脚本供应链 | 只允许 tag/commit + sha256；校验失败终止作业；ref 变更需管理员确认 |
| 命令注入 | 用户输入不进 shell；参数经白名单正则 + 以环境变量传递 |
| 传输 | 默认 HTTP；公网部署必须前置 TLS，`allowRemoteWithoutTls=false` 时启动告警并禁用远程新增 |
| 审计 | 登录、改密、服务器增删改、作业发起与取消全记录 |

## 12. 版本解析规则（中台核心）

**输入**：`family, version, arch, packCode`（可带 `overrides`）。

**匹配顺序**

1. `os_release` 精确匹配 `(family, version, arch)` → `matched=exact`；
2. 同 family、同 arch、version ≤ 输入的最大版本 → `fallback-version`，响应带 `fromVersion`；
3. 无同 arch 则取 `arch=any` 行 → `fallback-arch`；
4. 仍无 → `KSH-4404`，附该 family 的可用版本列表；
5. 命中的 `software_version.published=false` 一律跳过。

**约束**

- 同一 `(os_release, software)` 允许多版本并存，`pack_item.default_version` 决定默认值，`alternatives` 供用户覆盖；
- `method` 枚举：`apt | yum | apk | tarball | binary | bundled`；
- 版本号必须与上游发布号一致，禁止“近似”；
- 解析结果按 `(family,version,arch,pack)` 缓存 5 分钟，管理端写操作立即失效；
- 示例数据（Ubuntu 26.04 / x86_64 / standard）：nginx 1.28.x、node 24.x、java temurin-25、git 2.4x、npm 随 node。**上线前以实测替换，不得凭记忆填写。**

**OS 指纹采集**

```bash
. /etc/os-release && echo "$ID|$VERSION_ID"
uname -m   # x86_64 / aarch64，统一映射为 x86_64 / arm64
```

Debian 系读 `VERSION_ID`（如 `26.04`），RHEL 系读 `VERSION_ID` 主版本（如 `10`）。

## 13. 构建、发布与 CI

### 13.1 本地开发

```bash
rush install
rush build                 # 依赖顺序构建
rush build --to knoshop    # 只到执行体
rush dev:knoshop           # 并行：vite dev + knoshop serve --dev
```

`knoshop serve --dev`：监听 `8899`，API 走真实逻辑，静态资源代理到 `5173`。

### 13.2 发布流水线（GitHub Actions）

| 触发 | 任务 |
|---|---|
| PR | `rush build` + `rush lint` + `vitest` + `shellcheck` + `./gradlew test` + Playwright 冒烟 |
| push main | 同上 + 镜像构建（`ubuntu:26.04` 容器内跑 `install.sh` 冒烟） |
| tag `knoshop-v*` | 构建 linux-x64 / linux-arm64 二进制（Node SEA）+ 生成 `sha256sums.txt` + Release |
| tag `server-v*` | `bootJar` + 多架构镜像 + Flyway 校验 |

### 13.3 发布产物

```
knoshop-0.1.0-linux-x64.tar.gz
knoshop-0.1.0-linux-arm64.tar.gz
sha256sums.txt
install.sh
```

`install.sh` 必须支持 `KSHOP_VERSION`、`--uninstall`、`--port`、`--dry-run`，并在无 systemd 环境下明确报错退出（码 20）。

### 13.4 版本号

- 四工程独立语义化版本，tag 前缀区分：`knoshop-v*`、`web-v*`、`server-v*`、`server-web-v*`；
- `main` 受保护：必须 PR + 1 人 review + CI 绿；
- 契约变更视为**破坏性变更**，需在 PR 描述里标注 `contract: breaking`。

## 14. 编码规范

| 面 | 规则 |
|---|---|
| TS | `strict`；禁止 `any`（用 `unknown` + 收窄）；导出显式返回类型；文件 kebab-case |
| React | 函数组件 + hooks；禁止在渲染期发请求；组件目录就近 test |
| Java | 4 空格缩进；类 PascalCase，包全小写；DTO 用 record；Service 不返回 Entity |
| SQL | 迁移只增不改；列名 snake_case；必须有 `created_at/updated_at` |
| 脚本 | `shellcheck` 零告警；`set -Eeuo pipefail`；函数命名 `do_*` |
| 提交 | Conventional Commits，scope 用工程名：`feat(knoshop-server): ...` |
| 日志 | 结构化 JSON；字段 `ts, level, module, jobId, serverId, msg`；禁止打印敏感值 |

## 15. 里程碑与验收

| 阶段 | 交付 | 验收标准 |
|---|---|---|
| M0 骨架 | 四工程可构建、CI 绿、`main` 保护 | `rush build` + `gradlew build` 全通过 |
| M1 自身安装 | `install.sh` + systemd + 首次引导 | 干净 Ubuntu 26.04 上一条命令完成安装并打开控制台 |
| M2 本地安装闭环 | 解析 → 拉脚本 → 执行 → SSE 日志 | 本机装 `standard` 成功，nginx/node/java/git 版本与解析一致 |
| M3 远程安装 | 服务器 CRUD + SSH + 指纹校验 + 远程作业 | 远程机零残留完成安装，指纹变更被拦截 |
| M4 中台 | 解析 API + 管理端 CRUD + 测试台 | 改一条版本映射，knoshop 5 分钟内生效 |
| M5 发布 | Release + 升级/卸载 | `--uninstall` 干净移除，升级保留账号与服务器数据 |

**验收硬指标**

1. 同一 pack 重复安装两次，第二次全部 `skip`，无重复下载；
2. 断网时用本地快照仍可展示版本，作业可执行；
3. 作业日志从第 1 行到最后 1 行不丢行、不乱序；
4. 远程 SSH 密码/私钥在数据库中不可逆读；
5. 首次初始化页面在已初始化后被服务端拒绝（403），不是仅前端隐藏。

## 16. 风险与待决

| 风险 | 影响 | 处置 |
|---|---|---|
| JDK 27 + Spring Boot 4.2 生态较新 | 部分库不兼容 | M0 先跑通最小依赖，锁定版本目录 |
| Ant Design Pro 脚手架基于 Umi | 与 Vite 冲突 | 已定为 ProComponents 方案，不引 Umi |
| Node SEA 跨平台构建 | arm64 产物需对应 runner | CI 用 matrix，各自原生构建 |
| `raw.githubusercontent.com` 在国内不稳 | 拉取失败 | 支持 `KSHOP_SCRIPT_MIRROR`，并允许打包内置脚本 |
| 脚本供应链 | 恶意脚本提权执行 | 固定 ref + sha256 + 管理端审批 |
| 远程 sudo 无免密 | 安装中断 | 支持 `sudoMode=password`，密码仅内存使用 |

**待决事项（开发前需确认）**

1. 仓库是单仓四目录（推荐）还是四仓分离？
2. 远程机是否允许 v1 就支持密钥 + 口令两种认证，还是先只做密钥？
3. 端口默认 `8899` 是否与现有环境冲突？
4. `knoshop` 是否需要 Windows 支持（v1 建议仅 Linux）。

> （注：部分内容由豆包 AI 生成）