//! 离线内置服务包：无中台（catalog 不可达）时的本地解析与脚本来源。
//!
//! 清单与脚本均 `include_str!` 编译进二进制（同 deploy.rs 的 app.sh），
//! knoshop 单独安装即可完成服务包解析与安装，不依赖在线中台。

use crate::contracts::{
    OsFingerprint, OsMatch, PackInfo, ResolveResponse, ResolvedItem, ResolvedScript,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const PACK_MANIFESTS: &[(&str, &str)] = &[(
    "standard",
    include_str!("../../scripts/packs/standard/pack.yaml"),
)];

const PACK_SCRIPTS: &[(&str, &str)] = &[
    (
        "packs/standard/install.sh",
        include_str!("../../scripts/packs/standard/install.sh"),
    ),
    (
        "packs/standard/verify.sh",
        include_str!("../../scripts/packs/standard/verify.sh"),
    ),
];

#[derive(Debug, Deserialize)]
pub struct PackManifest {
    pub code: String,
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub items: Vec<ManifestItem>,
    #[serde(default)]
    pub script: ManifestScript,
}

#[derive(Debug, Deserialize)]
pub struct ManifestItem {
    pub key: String,
    #[serde(default)]
    pub defaults: BTreeMap<String, serde_yaml::Value>,
}

#[derive(Debug, Default, Deserialize)]
pub struct ManifestScript {
    #[serde(default)]
    pub install: String,
    /// 预留：后续安装后校验流程使用（当前 job 仅执行 install.sh）
    #[serde(default)]
    #[allow(dead_code)]
    pub verify: String,
}

pub fn manifests() -> Vec<PackManifest> {
    PACK_MANIFESTS
        .iter()
        .filter_map(|(code, raw)| {
            let manifest: PackManifest = serde_yaml::from_str(raw).unwrap_or_else(|error| {
                tracing::error!(pack = code, error = %error, "embedded pack manifest invalid");
                panic!("embedded pack manifest invalid: {code}");
            });
            Some(manifest)
        })
        .collect()
}

pub fn pack_infos() -> Vec<PackInfo> {
    manifests()
        .into_iter()
        .map(|manifest| PackInfo {
            code: manifest.code,
            name: manifest.name,
            description: (!manifest.description.is_empty()).then_some(manifest.description),
        })
        .collect()
}

pub fn find(code: &str) -> Option<PackManifest> {
    manifests()
        .into_iter()
        .find(|manifest| manifest.code == code)
}

/// 内嵌脚本内容：路径约定 `packs/<code>/<file>`（与 plan.script.path 一致）。
pub fn script_content(path: &str) -> Option<&'static str> {
    PACK_SCRIPTS
        .iter()
        .find(|(known, _)| *known == path)
        .map(|(_, content)| *content)
}

fn yaml_str(value: Option<&serde_yaml::Value>) -> String {
    match value {
        Some(serde_yaml::Value::String(text)) => text.clone(),
        Some(serde_yaml::Value::Number(number)) => number.to_string(),
        Some(serde_yaml::Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

/// 由内嵌清单生成离线解析计划（版本/来源来自 pack.yaml 的 defaults，
/// 可被 overrides 覆盖：键为 `<item>.<field>`，如 `java.version=17`）。
pub fn resolve_local(
    manifest: &PackManifest,
    fingerprint: &OsFingerprint,
    overrides: &std::collections::HashMap<String, String>,
) -> ResolveResponse {
    let override_for = |key: &str, field: &str| -> Option<String> {
        overrides
            .get(&format!("{key}.{field}"))
            .map(|value| value.trim().to_string())
            .filter(|value| !value.is_empty())
    };
    let items = manifest
        .items
        .iter()
        .map(|item| {
            let get = |field: &str| -> String {
                override_for(&item.key, field).unwrap_or_else(|| yaml_str(item.defaults.get(field)))
            };
            ResolvedItem {
                key: item.key.clone(),
                version: get("version"),
                method: match get("method").as_str() {
                    "tarball" => "tarball",
                    "bundled" => "bundled",
                    "npm_global" => "npm_global",
                    _ => "apt",
                }
                .to_string(),
                source: get("source"),
                package: (!get("package").is_empty()).then(|| get("package")),
                vendor: None,
                alternatives: Vec::new(),
                notes: Some("离线内置计划（无中台解析结果）".into()),
            }
        })
        .collect();

    let install_path = format!("packs/{}/{}", manifest.code, manifest.script.install);
    let sha256 = script_content(&install_path)
        .map(|content| hex::encode(Sha256::digest(content.as_bytes())))
        .unwrap_or_default();

    ResolveResponse {
        trace_id: format!("local-{}", uuid::Uuid::now_v7()),
        os: OsMatch {
            family: fingerprint.family.clone(),
            version: fingerprint.version.clone(),
            arch: fingerprint.arch.clone(),
            matched: "local-offline".into(),
            from_version: None,
        },
        pack: PackInfo {
            code: manifest.code.clone(),
            name: manifest.name.clone(),
            description: (!manifest.description.is_empty()).then_some(manifest.description.clone()),
        },
        items,
        script: ResolvedScript {
            repo: "local".into(),
            script_ref: "local".into(),
            path: install_path,
            sha256,
        },
        cached: false,
    }
}
