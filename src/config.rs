//! YAML 配置加载：支持 `${ENV:default}` 插值，首次启动落盘默认配置。

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ServerConfig {
    pub host: String,
    pub port: u16,
    #[serde(rename = "publicUrl")]
    pub public_url: String,
    /// TLS 证书 PEM 路径（fullchain）；与 tlsKey 同时配置时启用内置 HTTPS。
    #[serde(rename = "tlsCert")]
    pub tls_cert: String,
    /// TLS 私钥 PEM 路径（privkey）。
    #[serde(rename = "tlsKey")]
    pub tls_key: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct CatalogConfig {
    #[serde(rename = "baseUrl")]
    pub base_url: String,
    #[serde(rename = "apiKey")]
    pub api_key: String,
    #[serde(rename = "timeoutMs")]
    pub timeout_ms: u64,
    #[serde(rename = "cacheTtlSeconds")]
    pub cache_ttl_seconds: u64,
    #[serde(rename = "offlineFallback")]
    pub offline_fallback: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct ScriptsConfig {
    #[serde(rename = "baseUrl")]
    pub base_url: String,
    #[serde(rename = "ref")]
    pub script_ref: String,
    #[serde(rename = "verifySha256")]
    pub verify_sha256: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct StorageConfig {
    #[serde(rename = "dataDir")]
    pub data_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SecurityConfig {
    #[serde(rename = "sessionTtlHours")]
    pub session_ttl_hours: u64,
    #[serde(rename = "loginRateLimit")]
    pub login_rate_limit: String,
    #[serde(rename = "allowRemoteWithoutTls")]
    pub allow_remote_without_tls: bool,
}

/// 邮件通知（SMTP）：smtpSecurity = none | starttls | tls。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct EmailNotifyConfig {
    #[serde(rename = "smtpHost")]
    pub smtp_host: String,
    #[serde(rename = "smtpPort")]
    pub smtp_port: u16,
    #[serde(rename = "smtpUser")]
    pub smtp_user: String,
    #[serde(rename = "smtpPassword")]
    pub smtp_password: String,
    #[serde(rename = "smtpSecurity")]
    pub smtp_security: String,
    #[serde(rename = "from")]
    pub from: String,
    #[serde(rename = "to")]
    pub to: String,
}

/// 钉钉群机器人：配置 secret 时按加签规范生成 timestamp + sign。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct DingtalkNotifyConfig {
    #[serde(rename = "webhookUrl")]
    pub webhook_url: String,
    pub secret: String,
}

/// 短信通知：twilio = Twilio REST API；webhook = 自定义短信网关（POST JSON）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct SmsNotifyConfig {
    pub provider: String,
    #[serde(rename = "webhookUrl")]
    pub webhook_url: String,
    #[serde(rename = "accountSid")]
    pub account_sid: String,
    #[serde(rename = "authToken")]
    pub auth_token: String,
    #[serde(rename = "apiKey")]
    pub api_key: String,
    #[serde(rename = "from")]
    pub from: String,
    #[serde(rename = "to")]
    pub to: String,
}

/// 通知渠道：通用 Webhook（raw/wecom/dingtalk/feishu/slack/telegram/discord/ntfy/pushover）
/// + 邮件 SMTP + 钉钉机器人 + 短信。密钥只允许写入，GET /api/settings 不回显。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct NotifyConfig {
    #[serde(rename = "webhookUrl")]
    pub webhook_url: String,
    #[serde(rename = "webhookKind")]
    pub webhook_kind: String,
    #[serde(rename = "jobEvents")]
    pub job_events: bool,
    #[serde(rename = "alertEvents")]
    pub alert_events: bool,
    pub email: EmailNotifyConfig,
    pub dingtalk: DingtalkNotifyConfig,
    pub sms: SmsNotifyConfig,
}

impl Default for NotifyConfig {
    fn default() -> Self {
        Self {
            webhook_url: String::new(),
            webhook_kind: "raw".into(),
            job_events: true,
            alert_events: true,
            email: EmailNotifyConfig::default(),
            dingtalk: DingtalkNotifyConfig::default(),
            sms: SmsNotifyConfig::default(),
        }
    }
}

/// 后台监控阈值与冷却策略。
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct MonitorConfig {
    pub enabled: bool,
    #[serde(rename = "intervalSeconds")]
    pub interval_seconds: u64,
    #[serde(rename = "serverDown")]
    pub server_down: bool,
    #[serde(rename = "sslExpiryDays")]
    pub ssl_expiry_days: i64,
    #[serde(rename = "cpuPercent")]
    pub cpu_percent: u64,
    #[serde(rename = "memPercent")]
    pub mem_percent: u64,
    #[serde(rename = "diskPercent")]
    pub disk_percent: u64,
    #[serde(rename = "cooldownSeconds")]
    pub cooldown_seconds: u64,
}

impl Default for MonitorConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            interval_seconds: 300,
            server_down: true,
            ssl_expiry_days: 30,
            cpu_percent: 85,
            mem_percent: 90,
            disk_percent: 90,
            cooldown_seconds: 3600,
        }
    }
}

/// 部署镜像源全局默认：创建部署应用未显式指定时回退到这里。
/// gradle/javaRepo = official | tencent | aliyun；npmRegistry = official | npmmirror | tencent。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct MirrorsConfig {
    #[serde(rename = "gradle")]
    pub gradle: String,
    #[serde(rename = "javaRepo")]
    pub java_repo: String,
    #[serde(rename = "npmRegistry")]
    pub npm_registry: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct AppConfig {
    pub server: ServerConfig,
    pub catalog: CatalogConfig,
    pub scripts: ScriptsConfig,
    pub storage: StorageConfig,
    pub security: SecurityConfig,
    pub notify: NotifyConfig,
    pub monitor: MonitorConfig,
    pub mirrors: MirrorsConfig,
    #[serde(skip)]
    pub dev: bool,
}

/// 默认数据目录：优先 KSHOP_DATA_DIR；未设置时若存在 systemd 安装的标准目录
/// （/var/lib/knoshop）则使用它，否则回退 .data（本地开发）。避免在服务器上
/// 手动执行 CLI（如 reset-password）时因缺少环境变量而在当前目录创建空库。
fn default_data_dir() -> PathBuf {
    std::env::var("KSHOP_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            let system = PathBuf::from("/var/lib/knoshop");
            if system.join("knoshop.db").exists() || system.join("config.yaml").exists() {
                system
            } else {
                PathBuf::from(".data")
            }
        })
}

pub fn defaults() -> AppConfig {
    let data_dir = default_data_dir();
    AppConfig {
        server: ServerConfig {
            host: "0.0.0.0".into(),
            port: 8899,
            public_url: String::new(),
            tls_cert: String::new(),
            tls_key: String::new(),
        },
        catalog: CatalogConfig {
            base_url: "https://catalog.example.com".into(),
            api_key: String::new(),
            timeout_ms: 5000,
            cache_ttl_seconds: 300,
            offline_fallback: true,
        },
        scripts: ScriptsConfig {
            base_url: "https://raw.githubusercontent.com/guwan/knoshop".into(),
            script_ref: "v0.4.2".into(),
            verify_sha256: true,
        },
        storage: StorageConfig {
            data_dir: data_dir.clone(),
        },
        security: SecurityConfig {
            session_ttl_hours: 12,
            login_rate_limit: "10/5m".into(),
            allow_remote_without_tls: false,
        },
        notify: NotifyConfig::default(),
        monitor: MonitorConfig::default(),
        mirrors: MirrorsConfig {
            gradle: "official".into(),
            java_repo: "official".into(),
            npm_registry: "official".into(),
        },
        dev: false,
    }
}

fn substitute_env(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'$' && i + 1 < bytes.len() && bytes[i + 1] == b'{' {
            if let Some(end) = raw[i + 2..].find('}') {
                let expr = &raw[i + 2..i + 2 + end];
                let (name, fallback) = match expr.split_once(':') {
                    Some((n, f)) => (n, Some(f)),
                    None => (expr, None),
                };
                match std::env::var(name) {
                    Ok(value) => out.push_str(&value),
                    Err(_) => {
                        if let Some(fallback) = fallback {
                            out.push_str(fallback);
                        }
                    }
                }
                i += 2 + end + 1;
                continue;
            }
        }
        let ch = raw[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

pub fn config_path(explicit: Option<&str>) -> PathBuf {
    if let Some(p) = explicit {
        return PathBuf::from(p);
    }
    if let Ok(p) = std::env::var("KSHOP_CONFIG") {
        return PathBuf::from(p);
    }
    Path::new(&defaults().storage.data_dir).join("config.yaml")
}

pub fn load(
    explicit: Option<&str>,
    overrides: AppConfig,
) -> crate::error::AppResult<Arc<AppConfig>> {
    let path = config_path(explicit);
    let mut config = defaults();
    if path.exists() {
        let raw = std::fs::read_to_string(&path)?;
        let substituted = substitute_env(&raw);
        let parsed: AppConfig = serde_yaml::from_str(&substituted)?;
        config = merge(config, parsed);
    }
    config.storage.data_dir = std::env::var("KSHOP_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or(config.storage.data_dir);
    config = merge(config, overrides);
    std::fs::create_dir_all(&config.storage.data_dir)?;
    if !path.exists() {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        std::fs::write(&path, serde_yaml::to_string(&config)?)?;
    }
    Ok(Arc::new(config))
}

fn merge(base: AppConfig, over: AppConfig) -> AppConfig {
    AppConfig {
        server: ServerConfig {
            host: if over.server.host.is_empty() {
                base.server.host
            } else {
                over.server.host
            },
            port: if over.server.port == 0 {
                base.server.port
            } else {
                over.server.port
            },
            public_url: over.server.public_url,
            tls_cert: if over.server.tls_cert.is_empty() {
                base.server.tls_cert
            } else {
                over.server.tls_cert
            },
            tls_key: if over.server.tls_key.is_empty() {
                base.server.tls_key
            } else {
                over.server.tls_key
            },
        },
        catalog: CatalogConfig {
            base_url: if over.catalog.base_url.is_empty() {
                base.catalog.base_url
            } else {
                over.catalog.base_url
            },
            api_key: if over.catalog.api_key.is_empty() {
                base.catalog.api_key
            } else {
                over.catalog.api_key
            },
            timeout_ms: if over.catalog.timeout_ms == 0 {
                base.catalog.timeout_ms
            } else {
                over.catalog.timeout_ms
            },
            cache_ttl_seconds: if over.catalog.cache_ttl_seconds == 0 {
                base.catalog.cache_ttl_seconds
            } else {
                over.catalog.cache_ttl_seconds
            },
            offline_fallback: if !over.catalog.offline_fallback {
                base.catalog.offline_fallback
            } else {
                over.catalog.offline_fallback
            },
        },
        scripts: ScriptsConfig {
            base_url: if over.scripts.base_url.is_empty() {
                base.scripts.base_url
            } else {
                over.scripts.base_url
            },
            script_ref: if over.scripts.script_ref.is_empty() {
                base.scripts.script_ref
            } else {
                over.scripts.script_ref
            },
            verify_sha256: if !over.scripts.verify_sha256 {
                base.scripts.verify_sha256
            } else {
                over.scripts.verify_sha256
            },
        },
        storage: StorageConfig {
            data_dir: if over.storage.data_dir.as_os_str().is_empty() {
                base.storage.data_dir
            } else {
                over.storage.data_dir
            },
        },
        security: SecurityConfig {
            session_ttl_hours: if over.security.session_ttl_hours == 0 {
                base.security.session_ttl_hours
            } else {
                over.security.session_ttl_hours
            },
            login_rate_limit: if over.security.login_rate_limit.is_empty() {
                base.security.login_rate_limit
            } else {
                over.security.login_rate_limit
            },
            allow_remote_without_tls: over.security.allow_remote_without_tls
                || base.security.allow_remote_without_tls,
        },
        notify: NotifyConfig {
            webhook_url: if over.notify.webhook_url.is_empty() {
                base.notify.webhook_url
            } else {
                over.notify.webhook_url
            },
            webhook_kind: if over.notify.webhook_kind.is_empty() {
                base.notify.webhook_kind
            } else {
                over.notify.webhook_kind
            },
            job_events: over.notify.job_events,
            alert_events: over.notify.alert_events,
            email: EmailNotifyConfig {
                smtp_host: pick(over.notify.email.smtp_host, base.notify.email.smtp_host),
                smtp_port: if over.notify.email.smtp_port == 0 {
                    base.notify.email.smtp_port
                } else {
                    over.notify.email.smtp_port
                },
                smtp_user: pick(over.notify.email.smtp_user, base.notify.email.smtp_user),
                smtp_password: pick(
                    over.notify.email.smtp_password,
                    base.notify.email.smtp_password,
                ),
                smtp_security: pick(
                    over.notify.email.smtp_security,
                    base.notify.email.smtp_security,
                ),
                from: pick(over.notify.email.from, base.notify.email.from),
                to: pick(over.notify.email.to, base.notify.email.to),
            },
            dingtalk: DingtalkNotifyConfig {
                webhook_url: pick(
                    over.notify.dingtalk.webhook_url,
                    base.notify.dingtalk.webhook_url,
                ),
                secret: pick(over.notify.dingtalk.secret, base.notify.dingtalk.secret),
            },
            sms: SmsNotifyConfig {
                provider: pick(over.notify.sms.provider, base.notify.sms.provider),
                webhook_url: pick(over.notify.sms.webhook_url, base.notify.sms.webhook_url),
                account_sid: pick(over.notify.sms.account_sid, base.notify.sms.account_sid),
                auth_token: pick(over.notify.sms.auth_token, base.notify.sms.auth_token),
                api_key: pick(over.notify.sms.api_key, base.notify.sms.api_key),
                from: pick(over.notify.sms.from, base.notify.sms.from),
                to: pick(over.notify.sms.to, base.notify.sms.to),
            },
        },
        monitor: MonitorConfig {
            enabled: over.monitor.enabled,
            interval_seconds: if over.monitor.interval_seconds == 0 {
                base.monitor.interval_seconds
            } else {
                over.monitor.interval_seconds
            },
            server_down: over.monitor.server_down,
            ssl_expiry_days: if over.monitor.ssl_expiry_days == 0 {
                base.monitor.ssl_expiry_days
            } else {
                over.monitor.ssl_expiry_days
            },
            cpu_percent: if over.monitor.cpu_percent == 0 {
                base.monitor.cpu_percent
            } else {
                over.monitor.cpu_percent
            },
            mem_percent: if over.monitor.mem_percent == 0 {
                base.monitor.mem_percent
            } else {
                over.monitor.mem_percent
            },
            disk_percent: if over.monitor.disk_percent == 0 {
                base.monitor.disk_percent
            } else {
                over.monitor.disk_percent
            },
            cooldown_seconds: if over.monitor.cooldown_seconds == 0 {
                base.monitor.cooldown_seconds
            } else {
                over.monitor.cooldown_seconds
            },
        },
        mirrors: MirrorsConfig {
            gradle: if over.mirrors.gradle.is_empty() {
                base.mirrors.gradle
            } else {
                over.mirrors.gradle
            },
            java_repo: if over.mirrors.java_repo.is_empty() {
                base.mirrors.java_repo
            } else {
                over.mirrors.java_repo
            },
            npm_registry: if over.mirrors.npm_registry.is_empty() {
                base.mirrors.npm_registry
            } else {
                over.mirrors.npm_registry
            },
        },
        dev: over.dev || base.dev,
    }
}

fn pick(over: String, base: String) -> String {
    if over.is_empty() {
        base
    } else {
        over
    }
}

pub fn persist(config: &AppConfig) -> crate::error::AppResult<()> {
    let path = config_path(None);
    std::fs::write(path, serde_yaml::to_string(config)?)?;
    Ok(())
}
