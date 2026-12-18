//! 离线内置服务包：无中台（catalog 不可达）时的本地解析与脚本来源。
//!
//! 清单与脚本均 `include_str!` 编译进二进制（同 deploy.rs 的 app.sh），
//! knoshop 单独安装即可完成服务包解析与安装，不依赖在线中台。
//! 用户自定义包（复制/编辑）解析 YAML 后复用内置 standard 安装脚本。

use crate::contracts::{
    OsFingerprint, OsMatch, PackInfo, ResolveResponse, ResolvedItem, ResolvedScript,
};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

const PACK_MANIFESTS: &[(&str, &str)] = &[
    (
        "standard",
        include_str!("../../scripts/packs/standard/pack.yaml"),
    ),
    ("nginx", include_str!("../../scripts/packs/nginx/pack.yaml")),
    ("node", include_str!("../../scripts/packs/node/pack.yaml")),
    ("pnpm", include_str!("../../scripts/packs/pnpm/pack.yaml")),
    ("java", include_str!("../../scripts/packs/java/pack.yaml")),
    ("git", include_str!("../../scripts/packs/git/pack.yaml")),
    (
        "postgresql",
        include_str!("../../scripts/packs/postgresql/pack.yaml"),
    ),
    ("mysql", include_str!("../../scripts/packs/mysql/pack.yaml")),
    (
        "mariadb",
        include_str!("../../scripts/packs/mariadb/pack.yaml"),
    ),
    ("redis", include_str!("../../scripts/packs/redis/pack.yaml")),
    (
        "docker",
        include_str!("../../scripts/packs/docker/pack.yaml"),
    ),
    (
        "python",
        include_str!("../../scripts/packs/python/pack.yaml"),
    ),
    ("pm2", include_str!("../../scripts/packs/pm2/pack.yaml")),
    (
        "security",
        include_str!("../../scripts/packs/security/pack.yaml"),
    ),
    (
        "toolbox",
        include_str!("../../scripts/packs/toolbox/pack.yaml"),
    ),
    ("minio", include_str!("../../scripts/packs/minio/pack.yaml")),
    ("caddy", include_str!("../../scripts/packs/caddy/pack.yaml")),
    (
        "node-exporter",
        include_str!("../../scripts/packs/node-exporter/pack.yaml"),
    ),
];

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
        .map(|(code, raw)| {
            let manifest: PackManifest = serde_yaml::from_str(raw).unwrap_or_else(|error| {
                tracing::error!(pack = code, error = %error, "embedded pack manifest invalid");
                panic!("embedded pack manifest invalid: {code}");
            });
            manifest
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

/// 内置包清单原文（供前端“复制服务包”使用）。
pub fn builtin_yaml(code: &str) -> Option<&'static str> {
    PACK_MANIFESTS
        .iter()
        .find(|(known, _)| *known == code)
        .map(|(_, raw)| *raw)
}

/// 内置 standard 安装脚本路径：自定义包统一复用该脚本（按 plan 中的 method 分发）。
pub fn standard_install_path() -> &'static str {
    "packs/standard/install.sh"
}

/// 解析用户自定义包 YAML（结构解析；唯一性校验由调用方完成）。
pub fn parse_manifest(yaml: &str) -> Result<PackManifest, crate::error::AppError> {
    serde_yaml::from_str::<PackManifest>(yaml)
        .map_err(|error| crate::error::AppError::validation(format!("pack yaml invalid: {error}")))
}

fn yaml_str(value: Option<&serde_yaml::Value>) -> String {
    match value {
        Some(serde_yaml::Value::String(text)) => text.clone(),
        Some(serde_yaml::Value::Number(number)) => number.to_string(),
        Some(serde_yaml::Value::Bool(flag)) => flag.to_string(),
        _ => String::new(),
    }
}

/// 由内嵌清单生成离线解析计划（版本/来源来自 defaults，
/// 可被 overrides 覆盖：键为 `<item>.<field>`，如 `java.version=17`）。
pub fn resolve_local(
    manifest: &PackManifest,
    fingerprint: &OsFingerprint,
    overrides: &std::collections::HashMap<String, String>,
) -> ResolveResponse {
    let declared = format!("packs/{}/{}", manifest.code, manifest.script.install);
    // 各包清单统一复用内置 standard 安装器；仅在包目录自带脚本时才用专属脚本
    let script_path = if script_content(&declared).is_some() {
        declared
    } else {
        standard_install_path().to_string()
    };
    resolve_manifest(manifest, fingerprint, overrides, &script_path)
}

/// 用户自定义包：解析 YAML 并复用内置 standard 安装脚本。
pub fn resolve_custom(
    yaml: &str,
    fingerprint: &OsFingerprint,
    overrides: &std::collections::HashMap<String, String>,
) -> Result<ResolveResponse, crate::error::AppError> {
    let manifest = parse_manifest(yaml)?;
    Ok(resolve_manifest(
        &manifest,
        fingerprint,
        overrides,
        standard_install_path(),
    ))
}

fn resolve_manifest(
    manifest: &PackManifest,
    fingerprint: &OsFingerprint,
    overrides: &std::collections::HashMap<String, String>,
    script_path: &str,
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
                    "binary" => "binary",
                    _ => "apt",
                }
                .to_string(),
                source: get("source"),
                package: (!get("package").is_empty()).then(|| get("package")),
                vendor: None,
                alternatives: Vec::new(),
                notes: Some("离线计划".into()),
            }
        })
        .collect();

    let sha256 = script_content(script_path)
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
            path: script_path.to_string(),
            sha256,
        },
        cached: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_manifests_parse_and_cover_single_packs() {
        let codes: Vec<String> = manifests().into_iter().map(|m| m.code).collect();
        for expected in [
            "standard",
            "nginx",
            "node",
            "pnpm",
            "java",
            "git",
            "postgresql",
            "mysql",
            "mariadb",
            "redis",
            "docker",
            "python",
            "pm2",
            "security",
            "toolbox",
            "minio",
            "caddy",
            "node-exporter",
        ] {
            assert!(
                codes.iter().any(|c| c == expected),
                "missing pack: {expected}"
            );
        }
        // 单组件包计划只含自己的条目；解析复用 standard 安装脚本
        let nginx = find("nginx").unwrap();
        assert_eq!(nginx.items.len(), 1);
        let resp = resolve_local(
            &nginx,
            &OsFingerprint {
                family: "ubuntu".into(),
                version: "24.04".into(),
                arch: "x86_64".into(),
            },
            &Default::default(),
        );
        assert_eq!(resp.items.len(), 1);
        assert_eq!(resp.items[0].method, "apt");
        assert_eq!(resp.script.path, "packs/standard/install.sh");
    }
}
