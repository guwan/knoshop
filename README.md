# knoshop

单机自托管的服务器软件安装器——**执行体**（四个仓库之一）。

一条命令安装自己（systemd 常驻、监听 8899 端口），打开 Web 控制台完成首次初始化；在控制台选择服务包（standard = nginx + node + npm + java + git）一键安装，可落本机，也可通过 SSH 落到远程机（免 Agent）。

> 配套仓库：`knoshop-web`（控制台前端）、`knoshop-server`（版本知识中台）、`knoshop-server-web`（中台管理端）。

## 技术栈

Rust（tokio + axum + rusqlite + russh）+ SQLite（WAL）。本仓库内含：

- `contracts/ts/index.ts` —— 四侧共享的 DTO 与错误码契约（单一事实来源，web 仓库内联各自的子集）
- `scripts/` —— 安装引导脚本与服务包脚本（执行体按 中台返回的 `repo/ref/path/sha256` 拉取并校验）

## 构建

```bash
cargo build --release
# 产物: target/release/knoshop(.exe)
```

## 运行

```bash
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
```

## 安全

- 密码 argon2id；会话 Cookie HttpOnly + SameSite=Strict，双提交 CSRF
- SSH 凭据 AES-256-GCM 落库，主密钥 `dataDir/master.key`（0600）或 `KSHOP_MASTER_KEY`
- SSH 强制 host key 指纹校验（SHA256），变更即拒绝 `KSH-3202`
- 脚本只允许固定 ref + sha256，校验失败即终止作业

## License

Apache-2.0
