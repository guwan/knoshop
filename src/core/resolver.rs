//! 版本解析：调用中台 /api/v1/resolve，带内存 TTL 缓存与 SQLite 离线快照降级。

use crate::config::AppConfig;
use crate::contracts::{CatalogComponentConfig, OsFingerprint, PackInfo, ResolveResponse};
use crate::error::{AppError, AppResult, CODE_CATALOG_UNAVAILABLE};
use crate::store::Store;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct Resolver {
    memory: Mutex<HashMap<String, (ResolveResponse, Instant)>>,
    config_memory: Mutex<HashMap<String, (CatalogComponentConfig, Instant)>>,
    store: Arc<Store>,
    http: reqwest::Client,
}

pub fn normalize_arch(arch: &str) -> &'static str {
    match arch {
        "aarch64" | "arm64" => "arm64",
        "x86_64" | "amd64" => "x86_64",
        _ => "any",
    }
}

impl Resolver {
    pub fn new(store: Arc<Store>) -> Self {
        Self {
            memory: Mutex::new(HashMap::new()),
            config_memory: Mutex::new(HashMap::new()),
            store,
            http: reqwest::Client::new(),
        }
    }

    pub async fn resolve(
        &self,
        config: &AppConfig,
        fingerprint: &OsFingerprint,
        pack_code: &str,
        overrides: &HashMap<String, String>,
    ) -> AppResult<ResolveResponse> {
        let key = Self::cache_key(fingerprint, pack_code, overrides);
        let ttl = Duration::from_secs(config.catalog.cache_ttl_seconds.max(1));

        if let Some((value, at)) = self.memory.lock().unwrap().get(&key) {
            if at.elapsed() < ttl {
                let mut cached = value.clone();
                cached.cached = true;
                return Ok(cached);
            }
        }

        match self.fetch(config, fingerprint, pack_code, overrides).await {
            Ok(value) => {
                self.memory
                    .lock()
                    .unwrap()
                    .insert(key.clone(), (value.clone(), Instant::now()));
                let _ = self.store.put_resolve_snapshot(
                    &key,
                    &serde_json::to_string(&value)?,
                    &crate::store::now_iso(),
                );
                Ok(value)
            }
            Err(error) => {
                tracing::warn!(key = %key, error = %error, "catalog resolve failed");
                if config.catalog.offline_fallback {
                    if let Some((value, _)) = self.memory.lock().unwrap().get(&key) {
                        let mut cached = value.clone();
                        cached.cached = true;
                        return Ok(cached);
                    }
                    if let Ok(Some(snapshot)) = self.store.get_resolve_snapshot(&key) {
                        if let Ok(value) = serde_json::from_str::<ResolveResponse>(&snapshot) {
                            let mut cached = value;
                            cached.cached = true;
                            return Ok(cached);
                        }
                    }
                    // 中台不可达且无历史快照：先试用户自定义包，再降级到内嵌清单
                    if let Ok(Some(custom)) = self.store.get_custom_pack_by_code(pack_code) {
                        return crate::core::local_packs::resolve_custom(
                            &custom.yaml,
                            fingerprint,
                            overrides,
                        );
                    }
                    if let Some(manifest) = crate::core::local_packs::find(pack_code) {
                        return Ok(crate::core::local_packs::resolve_local(
                            &manifest,
                            fingerprint,
                            overrides,
                        ));
                    }
                }
                Err(error)
            }
        }
    }

    /// 组件配置目录：按服务器 OS 拉取中台的全量 schema 与默认配置。
    /// 内存 TTL 缓存 + SQLite 快照兜底；中台不可达、未匹配或离线快照缺失时返回 None，
    /// 由调用方回退执行体内置 schema（离线默认行为）。
    pub async fn component_config(
        &self,
        config: &AppConfig,
        fingerprint: &OsFingerprint,
        key: &str,
    ) -> Option<CatalogComponentConfig> {
        let ttl = Duration::from_secs(config.catalog.cache_ttl_seconds.max(1));
        let cache_key = format!(
            "cfg|{}|{}|{}|{}",
            fingerprint.family.to_lowercase(),
            fingerprint.version,
            normalize_arch(&fingerprint.arch),
            key.to_lowercase()
        );
        if let Some((value, at)) = self.config_memory.lock().unwrap().get(&cache_key) {
            if at.elapsed() < ttl {
                return Some(value.clone());
            }
        }

        // 中台不可达时先用 SQLite 快照兜底，再尝试在线拉取刷新
        if let Ok(Some(snapshot)) = self.store.get_resolve_snapshot(&cache_key) {
            if let Ok(value) = serde_json::from_str::<CatalogComponentConfig>(&snapshot) {
                return Some(value);
            }
        }

        let value = self
            .fetch_component_config(config, fingerprint, key)
            .await?;
        if let Ok(json) = serde_json::to_string(&value) {
            let _ = self
                .store
                .put_resolve_snapshot(&cache_key, &json, &crate::store::now_iso());
        }
        self.config_memory
            .lock()
            .unwrap()
            .insert(cache_key, (value.clone(), Instant::now()));
        Some(value)
    }

    async fn fetch_component_config(
        &self,
        config: &AppConfig,
        fingerprint: &OsFingerprint,
        key: &str,
    ) -> Option<CatalogComponentConfig> {
        let base = reqwest::Url::parse(&config.catalog.base_url).ok()?;
        let mut url = base
            .join(&format!("/api/v1/components/{key}/config"))
            .ok()?;
        url.query_pairs_mut()
            .append_pair("osFamily", &fingerprint.family)
            .append_pair("osVersion", &fingerprint.version)
            .append_pair("arch", &normalize_arch(&fingerprint.arch));

        let response = self
            .http
            .get(url)
            .timeout(Duration::from_millis(config.catalog.timeout_ms.max(1)))
            .header("X-Api-Key", &config.catalog.api_key)
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            tracing::info!(component = %key, status = %response.status(), "no catalog component config");
            return None;
        }
        match response.json::<CatalogComponentConfig>().await {
            Ok(value) => Some(value),
            Err(error) => {
                tracing::warn!(component = %key, error = %error, "invalid catalog component config payload");
                None
            }
        }
    }

    async fn fetch(
        &self,
        config: &AppConfig,
        fingerprint: &OsFingerprint,
        pack_code: &str,
        overrides: &HashMap<String, String>,
    ) -> AppResult<ResolveResponse> {
        let base = reqwest::Url::parse(&config.catalog.base_url)
            .map_err(|e| AppError::internal(format!("invalid catalog baseUrl: {e}")))?;
        let mut url = base.join("/api/v1/resolve")?;
        url.query_pairs_mut()
            .append_pair("osFamily", &fingerprint.family)
            .append_pair("osVersion", &fingerprint.version)
            .append_pair("arch", &normalize_arch(&fingerprint.arch))
            .append_pair("packCode", pack_code);
        if !overrides.is_empty() {
            url.query_pairs_mut()
                .append_pair("overrides", &serde_json::to_string(overrides)?);
        }

        let response = self
            .http
            .get(url)
            .timeout(Duration::from_millis(config.catalog.timeout_ms.max(1)))
            .header("X-Api-Key", &config.catalog.api_key)
            .send()
            .await;

        let response = match response {
            Ok(response) => response,
            Err(error) => {
                return Err(AppError::new(
                    axum::http::StatusCode::SERVICE_UNAVAILABLE,
                    CODE_CATALOG_UNAVAILABLE,
                    format!("catalog unreachable: {error}"),
                ))
            }
        };

        if !response.status().is_success() {
            let status = response.status();
            let body: Result<serde_json::Value, _> = response.json().await;
            let (code, message) = match body {
                Ok(value) => (
                    value
                        .get("code")
                        .and_then(|v| v.as_str())
                        .unwrap_or("KSH-5301")
                        .to_string(),
                    value
                        .get("message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("catalog error")
                        .to_string(),
                ),
                Err(_) => ("KSH-5301".to_string(), format!("catalog returned {status}")),
            };
            let http_status = axum::http::StatusCode::from_u16(status.as_u16())
                .unwrap_or(axum::http::StatusCode::BAD_GATEWAY);
            return Err(
                AppError::new(http_status, &code, message).with_detail("packCode", pack_code)
            );
        }

        response
            .json::<ResolveResponse>()
            .await
            .map_err(|e| AppError::internal(format!("invalid resolve payload: {e}")))
    }

    /// 自定义包 + （在线包 或 内置包），按 code 去重（自定义 > 在线 > 内置）。
    pub async fn list_packs(&self, config: &AppConfig) -> Vec<PackInfo> {
        let mut result: Vec<PackInfo> = Vec::new();
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        let push = |pack: PackInfo,
                    result: &mut Vec<PackInfo>,
                    seen: &mut std::collections::HashSet<String>| {
            if seen.insert(pack.code.clone()) {
                result.push(pack);
            }
        };

        if let Ok(customs) = self.store.list_custom_packs() {
            for row in customs {
                if let Ok(manifest) = crate::core::local_packs::parse_manifest(&row.yaml) {
                    push(
                        PackInfo {
                            code: manifest.code,
                            name: manifest.name,
                            description: (!manifest.description.is_empty())
                                .then_some(manifest.description),
                        },
                        &mut result,
                        &mut seen,
                    );
                }
            }
        }

        let online = self.list_online_packs(config).await;
        for pack in online {
            push(pack, &mut result, &mut seen);
        }
        for pack in crate::core::local_packs::pack_infos() {
            push(pack, &mut result, &mut seen);
        }
        result
    }

    async fn list_online_packs(&self, config: &AppConfig) -> Vec<PackInfo> {
        let base = match reqwest::Url::parse(&config.catalog.base_url) {
            Ok(base) => base,
            Err(_) => return Vec::new(),
        };
        let url = match base.join("/api/v1/packs") {
            Ok(url) => url,
            Err(_) => return Vec::new(),
        };
        let response = self
            .http
            .get(url)
            .timeout(Duration::from_millis(config.catalog.timeout_ms.max(1)))
            .header("X-Api-Key", &config.catalog.api_key)
            .send()
            .await;
        match response {
            Ok(response) if response.status().is_success() => {
                response.json::<Vec<PackInfo>>().await.unwrap_or_default()
            }
            _ => Vec::new(),
        }
    }

    pub fn clear(&self) {
        self.memory.lock().unwrap().clear();
        self.config_memory.lock().unwrap().clear();
    }

    fn cache_key(
        fingerprint: &OsFingerprint,
        pack_code: &str,
        overrides: &HashMap<String, String>,
    ) -> String {
        let mut suffix: Vec<String> = overrides.iter().map(|(k, v)| format!("{k}={v}")).collect();
        suffix.sort();
        format!(
            "{}|{}|{}|{}|{}",
            fingerprint.family.to_lowercase(),
            fingerprint.version,
            normalize_arch(&fingerprint.arch),
            pack_code.to_lowercase(),
            suffix.join(",")
        )
    }
}
