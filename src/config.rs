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

/// 作业终态 Webhook 通知：kind = raw | wecom | dingtalk | feishu。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(default)]
pub struct NotifyConfig {
    #[serde(rename = "webhookUrl")]
    pub webhook_url: String,
    #[serde(rename = "webhookKind")]
    pub webhook_kind: String,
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
    pub mirrors: MirrorsConfig,
    #[serde(skip)]
    pub dev: bool,
}

pub fn defaults() -> AppConfig {
    let data_dir = std::env::var("KSHOP_DATA_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from(".data"));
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
        notify: NotifyConfig {
            webhook_url: String::new(),
            webhook_kind: "raw".into(),
        },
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

pub fn persist(config: &AppConfig) -> crate::error::AppResult<()> {
    let path = config_path(None);
    std::fs::write(path, serde_yaml::to_string(config)?)?;
    Ok(())
}
