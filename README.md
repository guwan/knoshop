# knoshop

单机自托管的服务器软件安装器：**一条命令安装自己，然后在 Web 上一键安装 nginx / Node / Java / Git 等服务包**，可落本机，也可通过 SSH 落到远程机（免 Agent）。

> 本仓库按 [`knoshop-技术规范手册.md`](./knoshop-技术规范手册.md) 落地，采用规范推荐的**单仓四目录**结构。

## 四个工程

| 目录 | 角色 | 技术栈 |
|---|---|---|
| `knoshop/` | 执行体：认证、服务器、作业、SSH、日志、静态托管 | Node 22+ / TypeScript / Fastify 5 / SQLite + Drizzle |
| `knoshop-web/` | 执行体控制台 | Vite 7 / React 19 / antd 6 / ProComponents |
| `knoshop-server/` | 版本知识中台：解析、清单、脚本校验和 | Java 26 / Kotlin / Spring Boot 4.2 / PostgreSQL + Flyway |
| `knoshop-server-web/` | 中台运营后台 | Vite 7 / React 19 / antd 6 / ProComponents |
| `contracts/ts/` | 四侧共享的 DTO 与错误码 | TypeScript |
| `scripts/` | 安装脚本与服务包脚本 | Bash（shellcheck 零告警） |

## 快速开始

Node 侧（本仓库 `knoshop`、`knoshop-web`、`knoshop-server-web`、`contracts/ts`）：

```bash
pnpm install
pnpm build
pnpm dev:knoshop          # knoshop serve --dev，API 真实逻辑，静态资源代理到 5173
```

中台（需要 JDK 26+ 与 PostgreSQL 17）：

```bash
cd knoshop-server
./gradlew bootRun
```

首次启动执行体后访问 `http://localhost:8899`，按引导创建管理员账号。

## 与规范的偏差（M0 阶段决策）

1. **本地构建使用 pnpm workspace**，同时保留 `rush.json` 声明。Rush 可在团队确定后通过 `rush update` 接管；这样 M0 无需额外初始化 `common/config`。
2. **JDK 使用 26**（本环境可用版本）而非规范建议的 27；Spring Boot 4.2 在 JDK 26 上可运行。升级到 27 只需改 `gradle/libs.versions.toml` 与 toolchain。
3. 版本的**示例数据**来自规范文档的示意值，上线前必须用实测值替换（见 `knoshop-server/src/main/resources/db/migration/V1__init.sql`）。

## 关键设计

- 执行体不内置版本知识，只缓存中台解析结果；断网时用本地快照降级。
- 远程机不装 Agent：SFTP 上传脚本 → `sudo -n bash install.sh` → 通道日志回传 → 清理临时目录。
- 服务包脚本用 `::knoshop:*` 协议输出步骤与日志，执行体按协议驱动 SSE。
- 脚本只从固定 tag/commit 拉取，并校验 sha256。

## License

Apache-2.0
