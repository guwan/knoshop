# knoshop

[![CI](https://github.com/guwan/knoshop/actions/workflows/ci.yml/badge.svg)](https://github.com/guwan/knoshop/actions/workflows/ci.yml)
[English](README.en.md)

> **官网 · 在线体验**：<https://guwan.github.io/knoshop-web/>
>
> 打开官网即可在浏览器操作完整控制台（纯模拟数据，无需安装、无需登录）；要纳管真实服务器请按下方[一键安装](#快速开始一键安装)。

单机自托管的服务器软件安装器——**执行体**（四个仓库之一）。

一条命令安装自己（systemd 常驻、监听 8899 端口），打开 Web 控制台完成首次初始化；在控制台选择服务包（standard = nginx + node + npm + java + git）一键安装，可落本机，也可通过 SSH 落到远程机（免 Agent）。还可以配置并部署自己的应用：Java/Spring Boot 后端 jar 或 Node.js 前端静态站点。

> 配套仓库：`knoshop-web`（控制台前端，官网与在线演示来源）、`knoshop-server`（版本知识中台）、`knoshop-server-web`（中台管理端）。
>
> 在线演示与本执行体共用同一套控制台页面，仅将数据层切换为前端 Mock API；Demo 中的作业、组件与应用状态不会写入本机，也不会发起任何真实 `/api` 请求。

## 快速开始：一键安装

在 Linux 主机上以 root 执行（需要 systemd、curl、openssl）：

```bash
curl -fsSL https://raw.githubusercontent.com/guwan/knoshop/main/scripts/bootstrap/install.sh | sudo bash
```

> 说明：安装脚本要求 root，所以在 curl 后面用 `sudo bash`。不要加 `-E`（`sudo -E` 在很多 Ubuntu 配置里会被忽略并报警告，且脚本不需要保留当前用户环境变量）。如果你需要传入 `KSHOP_VERSION` 等变量，推荐先下载再执行：
>
> ```bash
> curl -fsSL https://raw.githubusercontent.com/guwan/knoshop/main/scripts/bootstrap/install.sh -o /tmp/knoshop-install.sh
> sudo env KSHOP_VERSION=0.1.18 bash /tmp/knoshop-install.sh
> ```

安装脚本会：识别架构 → 从 GitHub Release 下载对应二进制 → 校验 sha256 → 创建 `knoshop` 系统用户与目录 → 写 systemd unit → 启动服务 → 打印访问地址与一次性初始化令牌。

打开 `http://<服务器IP>:8899`，用打印出的令牌完成管理员初始化（令牌在 `/var/lib/knoshop/first-run.token`，0600，初始化后自动删除）。

安装脚本参数与环境变量：

```bash
# 指定版本 / 端口
KSHOP_VERSION=0.1.18 bash install.sh --port 8899
# 只检查安装过程，不实际改动系统
bash install.sh --dry-run
# 卸载服务（保留数据目录）
bash install.sh --uninstall
```

## 功能

- **自身安装**：bootstrap 脚本 + systemd，支持 `KSHOP_VERSION`、`--port`、`--uninstall`、`--dry-run`
- **服务包安装**：Web 控制台选包 → 中台解析版本清单 → 下载带 sha256 校验的脚本 → 本机或 SSH 远程执行 → SSE 实时日志
- **应用部署**（`doc/deploy.sh` 的移植）：
  - backend（Java/Spring Boot）：git 拉取 → Gradle/Maven 编译 → 停旧进程 → `nohup java -jar` 启动 → 日志探活；支持外部 `application-secret.yml` 通过 `SPRING_CONFIG_IMPORT` 合并加载
  - frontend（Node.js）：pnpm/npm/yarn 安装依赖 → 构建 → 发布 `dist` 到 Nginx root
  - `GET/POST /api/deploy/apps`、`POST /api/deploy/apps/{id}/actions`（deploy/start/stop/restart，frontend 仅 deploy）、`GET /api/deploy/apps/{id}/status`
- **统一管理组件**：Node/JDK 等运行时（清单、安装/卸载/版本切换）与 UFW/firewalld/Fail2Ban 等系统服务共用一套契约；探测结果缓存、动作经作业管道执行并审计。配置表单由后端 `configSchema` 驱动，控制台无需为每种服务写专用页面。按服务器选择 Shell（bash/sh/dash/zsh/fish，fish 回退 sh），内置服务包与部署脚本仍固定 bash。
- **组件配置目录**：中台按 OS（多个版本的 Ubuntu/Debian/RHEL/CentOS 等）下发全量组件 schema 与默认配置（`GET /api/v1/components/{key}/config`），执行体在线时优先使用目录条目并按其校验保存的配置；中台不可达或未收录该 OS 时回退内置默认（离线行为），配置页会标注来源「中台目录 / 内置默认」。
- **服务器概况**：`/api/overview` 提供负载、内存、磁盘、运行时长、Shell 与组件统计；本机首次访问自动采集，远程由探测作业刷新（含 `cpuCores` 与 `cpuUsagePercent`）。
- **远程支持与后台监控**：SSH 直连探测远程机在线状态与资源使用率（`russh`，免 Agent），后台巡检服务器宕机、SSL 证书到期（≤7 天升级为 critical）、CPU / 内存 / 磁盘阈值；按 `alert_event` 冷却去重，恢复时写入 `alert_history` 并派发恢复通知。
- **通知渠道**：统一 Webhook（raw JSON / 企业微信 / 钉钉 / 飞书 / Slack / Discord / Telegram / ntfy / Pushover）、钉钉加签机器人、SMTP 邮件（none / STARTTLS / implicit TLS）、短信（Twilio 或自定义 JSON 网关）。密钥只写不回显，`GET /api/settings` 仅返回是否已配置；留空 PATCH 保留原值，显式 `*_clear=true` 才清除。
- **安全**：argon2id 密码、HttpOnly Cookie + CSRF、SSH 凭据加密落库、host key 指纹校验（变更即拒绝）、脚本固定 ref + sha256；组件动作参数白名单校验后经环境变量传入脚本，不接受任意命令字符串

通知与监控端点：`PATCH /api/settings`（`notify*` / `monitor*` 扁平字段）、`POST /api/settings/notify/test`、`GET /api/monitor/status`、`POST /api/monitor/check`、`GET /api/monitor/alerts`、`GET /api/monitor/history`。

组件相关端点：`GET /api/components?serverId=`、`GET /api/components/{key}`、`GET /api/components/{key}/versions`、`POST /api/components/{key}/actions`、`PATCH /api/components/{key}`、`GET /api/overview?serverId=`、`POST /api/overview/probe`。契约在 `contracts/ts/index.ts` 与 `src/contracts.rs` 之间一一对应，修改需同步 knoshop-web 的 `src/types.ts`。

## 技术栈

Rust（tokio + axum + rusqlite + russh）+ SQLite（WAL）。本仓库内含：

- `contracts/ts/index.ts` —— 四侧共享的 DTO 与错误码契约（单一事实来源，web 仓库内联各自的子集）
- `scripts/bootstrap/install.sh` —— 自身一键安装脚本
- `scripts/packs/` —— 服务包脚本（执行体按中台返回的 `repo/ref/path/sha256` 拉取并校验）
- `scripts/deploy/app.sh` —— 应用部署脚本（内嵌于二进制）

## 本地构建与运行

```bash
cargo build --release
# 产物: target/release/knoshop(.exe)

KSHOP_DATA_DIR=./.data cargo run -- serve --dev --port 8899
```

| 命令 | 说明 |
|---|---|
| `knoshop serve [--config <yaml>] [--port <n>] [--host <addr>] [--dev]` | 启动 Web 控制台 |
| `knoshop install --pack standard [--server local]` | CLI 触发安装作业 |
| `knoshop doctor` | 环境自检（root、systemd、目录、中台连通） |
| `knoshop reset-password` | 交互式重置管理员密码 |
| `knoshop version` | 打印版本 |

首次启动会写入默认 `config.yaml`（`catalog.baseUrl`、`scripts.ref` 等），修改后重启生效。

## CI / 发布

首次 clone 后执行 `bash scripts/install-hooks.sh` 启用本地校验钩子：`pre-commit` 跑 `scripts/check.sh fast`（格式、内嵌脚本同步、shell 语法），`pre-push` 跑 `scripts/check.sh full`（追加 `cargo clippy` 与 `cargo test`），与 CI 门禁对齐，避免推送后才在远端暴露可本地拦截的问题。

- `.github/workflows/ci.yml`：PR 与 push 到 main 时执行 `cargo fmt --check`、`cargo clippy`、`cargo build --release`、`cargo test`
- `.github/workflows/release.yml`：推送 `knoshop-v*` tag 时，原生 runner 构建 `linux-x64` / `linux-arm64` 包，生成 `sha256sums.txt` 并发布到 GitHub Release（一键安装脚本消费的产物）

版本 tag 格式：`knoshop-v0.1.18`（对应 `scripts/bootstrap/install.sh` 中的 `KSHOP_VERSION=0.1.18`）。发布包内含后端二进制与 Web 控制台静态资源（`assets/web/`）。

## 配置（YAML）

```yaml
server:
  host: 0.0.0.0
  port: 8899
catalog:
  baseUrl: "http://localhost:8081"
  apiKey: "${KSHOP_CATALOG_KEY}"
  timeoutMs: 5000
  cacheTtlSeconds: 300
  offlineFallback: true
scripts:
  baseUrl: "https://raw.githubusercontent.com/guwan/knoshop"
  ref: "v0.4.2"
  verifySha256: true
storage:
  dataDir: "/var/lib/knoshop"
security:
  sessionTtlHours: 12
  loginRateLimit: "10/5m"
notify:
  webhookUrl: ""
  webhookKind: "raw"          # raw / wecom / dingtalk / feishu / slack / discord / telegram / ntfy / pushover
  jobEvents: true
  alertEvents: true
  email:
    smtpHost: ""
    smtpPort: 587
    smtpSecurity: "starttls"  # none / starttls / tls
    smtpUser: ""
    smtpPassword: ""
    from: ""
    to: ""
  dingtalk:
    webhookUrl: ""
    secret: ""                # 可选，配置后自动按 timestamp + sign 加签
  sms:
    provider: "webhook"       # webhook / twilio
    webhookUrl: ""
    accountSid: ""
    authToken: ""
    apiKey: ""
    from: ""
    to: ""
monitor:
  enabled: true
  intervalSeconds: 300
  serverDown: true
  sslExpiryDays: 30
  cpuPercent: 85
  memPercent: 90
  diskPercent: 90
  cooldownSeconds: 3600
```

## 安全

- 密码 argon2id；会话 Cookie HttpOnly + SameSite=Strict，双提交 CSRF
- SSH 凭据 AES-256-GCM 落库，主密钥 `dataDir/master.key`（0600）或 `KSHOP_MASTER_KEY`
- SSH 强制 host key 指纹校验（SHA256），变更即拒绝 `KSH-3202`
- 脚本只允许固定 ref + sha256，校验失败即终止作业
- 应用名限制 `[A-Za-z0-9._-]`（用于进程匹配与文件名，防止注入）

## License

Apache-2.0
