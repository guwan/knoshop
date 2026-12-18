//! 仓库探测：解析 Git URL，优先平台 API 获取元信息与文件，失败回退浅克隆，
//! 推断项目类型/名称/默认分支/JDK/Node 版本/端口，供「一键自动配置」回填。

use crate::contracts::{RepoProbeRequest, RepoProbeResult};
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

#[derive(Debug, Clone)]
struct RepoUrl {
    host: String,
    provider: String,
    owner: String,
    repo: String,
    clone_url: String,
}

/// 解析 https/ssh 形式的 Git 仓库地址为标准化结构。
fn parse_repo_url(raw: &str) -> AppResult<RepoUrl> {
    let value = raw.trim().trim_end_matches('/');
    if value.is_empty() || value.len() > 512 {
        return Err(AppError::validation(
            "Git 仓库地址不能为空且不能超过 512 字符",
        ));
    }
    // 去掉 .git 后缀
    let value = value.strip_suffix(".git").unwrap_or(value);

    // https://host/owner/repo
    if let Some(rest) = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
    {
        let mut parts = rest.split('/');
        let host = parts.next().unwrap_or("").to_ascii_lowercase();
        let owner = parts.next().unwrap_or("").to_string();
        let repo = parts.next().unwrap_or("").to_string();
        if host.is_empty() || owner.is_empty() || repo.is_empty() {
            return Err(AppError::validation(
                "Git 仓库地址格式不合法，应为 https://host/owner/repo",
            ));
        }
        return Ok(build_repo_url(host, owner, repo, value));
    }
    // git@host:owner/repo
    if let Some(rest) = value.strip_prefix("git@") {
        if let Some((host, path)) = rest.split_once(':') {
            let mut parts = path.split('/');
            let owner = parts.next().unwrap_or("").to_string();
            let repo = parts.next().unwrap_or("").to_string();
            if owner.is_empty() || repo.is_empty() {
                return Err(AppError::validation("Git 仓库地址格式不合法"));
            }
            return Ok(build_repo_url(
                host.to_ascii_lowercase(),
                owner,
                repo,
                value,
            ));
        }
    }
    Err(AppError::validation(
        "仅支持 https:// 或 git@ 形式的 Git 仓库地址",
    ))
}

fn build_repo_url(host: String, owner: String, repo: String, value: &str) -> RepoUrl {
    let provider = if host.contains("gitee") {
        "gitee"
    } else if host.contains("gitlab") {
        "gitlab"
    } else {
        "github"
    }
    .to_string();
    RepoUrl {
        host,
        provider,
        owner,
        repo,
        clone_url: value.to_string(),
    }
}

fn token_for(state: &AppState, host: &str) -> AppResult<Option<String>> {
    let row = match state.store.get_git_credential(host)? {
        Some(row) => row,
        None => return Ok(None),
    };
    state.secret_box.decrypt(&row.token_enc).map(Some)
}

/// 平台 API 返回的最小仓库元信息。
#[derive(Default)]
struct ApiMeta {
    name: String,
    description: String,
    default_branch: String,
    files: Vec<String>,
    /// path -> base64 内容（仅读取推断所需的小文件）
    contents: std::collections::HashMap<String, String>,
}

fn decode_base64(value: &str) -> Option<String> {
    use base64::Engine;
    let cleaned: String = value.chars().filter(|c| !c.is_whitespace()).collect();
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(cleaned)
        .ok()?;
    String::from_utf8(bytes).ok()
}

async fn api_get_json(
    client: &reqwest::Client,
    url: &str,
    token: Option<&str>,
    provider: &str,
) -> AppResult<Option<serde_json::Value>> {
    let mut req = client
        .get(url)
        .header("User-Agent", "knoshop-repo-probe")
        .header("Accept", "application/json")
        .timeout(Duration::from_secs(10));
    if let Some(token) = token {
        if provider == "gitee" {
            req = req.query(&[("access_token", token)]);
        } else {
            req = req.bearer_auth(token);
        }
    }
    let resp = req
        .send()
        .await
        .map_err(|e| AppError::internal(format!("平台 API 请求失败: {e}")))?;
    if !resp.status().is_success() {
        return Ok(None);
    }
    let json = resp.json::<serde_json::Value>().await.ok();
    Ok(json)
}

/// 尝试通过平台 API 获取仓库信息。返回 None 表示不可用（需回退浅克隆）。
async fn fetch_via_api(state: &AppState, url: &RepoUrl) -> AppResult<Option<ApiMeta>> {
    let client = reqwest::Client::new();
    let token = token_for(state, &url.host)?;
    let token_ref = token.as_deref();

    let (repo_api, contents_api) = match url.provider.as_str() {
        "github" => (
            format!("https://api.github.com/repos/{}/{}", url.owner, url.repo),
            format!(
                "https://api.github.com/repos/{}/{}/contents",
                url.owner, url.repo
            ),
        ),
        "gitee" => (
            format!("https://gitee.com/api/v5/repos/{}/{}", url.owner, url.repo),
            format!(
                "https://gitee.com/api/v5/repos/{}/{}/contents",
                url.owner, url.repo
            ),
        ),
        _ => return Ok(None),
    };

    let repo_json = match api_get_json(&client, &repo_api, token_ref, &url.provider).await? {
        Some(v) => v,
        None => return Ok(None),
    };
    let mut meta = ApiMeta {
        name: repo_json
            .get("name")
            .and_then(|v| v.as_str())
            .unwrap_or(&url.repo)
            .to_string(),
        description: repo_json
            .get("description")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string(),
        default_branch: repo_json
            .get("default_branch")
            .and_then(|v| v.as_str())
            .unwrap_or("main")
            .to_string(),
        ..Default::default()
    };

    // 根目录文件列表
    if let Some(contents) = api_get_json(&client, &contents_api, token_ref, &url.provider).await? {
        if let Some(arr) = contents.as_array() {
            for item in arr {
                if let Some(name) = item.get("name").and_then(|v| v.as_str()) {
                    meta.files.push(name.to_string());
                }
            }
        }
    }

    // 读取推断所需的小文件（仅当存在）
    let wanted = [
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "package.json",
        "go.mod",
        "requirements.txt",
        "pyproject.toml",
        "application.yml",
        "application.yaml",
        "application.properties",
        ".env.example",
    ];
    for name in wanted {
        if !meta.files.iter().any(|f| f.eq_ignore_ascii_case(name)) {
            continue;
        }
        let file_url = if url.provider == "gitee" {
            format!("{}/{}?ref={}", contents_api, name, meta.default_branch)
        } else {
            format!(
                "{}{}/contents/{}",
                "https://api.github.com/repos",
                format!("{}/{}", url.owner, url.repo),
                name
            )
        };
        if let Some(json) = api_get_json(&client, &file_url, token_ref, &url.provider).await? {
            if let Some(content) = json
                .get("content")
                .and_then(|v| v.as_str())
                .and_then(decode_base64)
            {
                meta.contents.insert(name.to_string(), content);
            }
        }
    }

    Ok(Some(meta))
}

/// 浅克隆回退：把仓库克隆到临时目录并读取少量文本文件。
fn fetch_via_clone(state: &AppState, url: &RepoUrl, branch: &str) -> AppResult<ApiMeta> {
    let token = token_for(state, &url.host)?;

    let data_dir = &state.config().storage.data_dir;
    let dir = data_dir.join(format!("repo-probe-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir)?;

    // 用 token 构造带鉴权的克隆地址（仅内存使用，不写入日志/落库）
    let clone_target = if let Some(token) = &token {
        inject_token(&url.clone_url, token)
    } else {
        url.clone_url.clone()
    };

    let output = Command::new("git")
        .args(["clone", "--depth", "1"])
        .arg("--branch")
        .arg(branch)
        .arg(&clone_target)
        .arg(&dir)
        .output();

    let mut meta = ApiMeta {
        name: url.repo.clone(),
        default_branch: branch.to_string(),
        ..Default::default()
    };

    match output {
        Ok(out) if out.status.success() => {
            collect_files_from_dir(&dir, &mut meta);
        }
        Ok(out) => {
            let _ = std::fs::remove_dir_all(&dir);
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(AppError::internal(format!(
                "浅克隆失败：{}",
                stderr.lines().next().unwrap_or("未知错误")
            )));
        }
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(AppError::internal(format!(
                "无法执行 git（浅克隆回退需要执行机安装 git）: {e}"
            )));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    Ok(meta)
}

fn inject_token(url: &str, token: &str) -> String {
    if let Some(rest) = url.strip_prefix("https://") {
        format!("https://oauth2:{}@{}", token, rest)
    } else {
        url.to_string()
    }
}

fn collect_files_from_dir(dir: &PathBuf, meta: &mut ApiMeta) {
    let wanted = [
        "pom.xml",
        "build.gradle",
        "build.gradle.kts",
        "package.json",
        "go.mod",
        "requirements.txt",
        "pyproject.toml",
        "application.yml",
        "application.yaml",
        "application.properties",
        ".env.example",
    ];
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            meta.files.push(name.clone());
            if wanted.iter().any(|w| w.eq_ignore_ascii_case(&name)) {
                if let Ok(content) = std::fs::read_to_string(entry.path()) {
                    meta.contents.insert(name, content);
                }
            }
        }
    }
}

/// 根据文件证据推断项目类型与版本、端口。
fn infer(meta: &ApiMeta) -> (String, String, String, i64, Vec<String>) {
    let mut evidence = Vec::new();
    let has = |name: &str| meta.files.iter().any(|f| f.eq_ignore_ascii_case(name));
    let content = |name: &str| -> &str {
        meta.contents
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };

    let mut project_type = "backend";
    if has("pom.xml") || has("build.gradle") || has("build.gradle.kts") {
        project_type = if has("build.gradle.kts") {
            "kotlin"
        } else {
            "backend"
        };
        evidence.push("发现 Java/Kotlin 构建文件".to_string());
    } else if has("go.mod") {
        project_type = "go";
        evidence.push("发现 go.mod".to_string());
    } else if has("requirements.txt") || has("pyproject.toml") {
        project_type = "python";
        evidence.push("发现 Python 依赖文件".to_string());
    } else if has("package.json") {
        let pkg = content("package.json");
        // Node 常驻服务判定：含 start 脚本且含服务端框架依赖，或明确是 Playwright/Puppeteer 渲染服务
        let server_hint = pkg.contains("\"start\"")
            && (pkg.contains("express")
                || pkg.contains("koa")
                || pkg.contains("nest")
                || pkg.contains("fastify")
                || pkg.contains("playwright")
                || pkg.contains("puppeteer"));
        project_type = if server_hint {
            "node-service"
        } else {
            "frontend"
        };
        evidence.push(format!(
            "发现 package.json，判定为{}",
            if server_hint {
                "Node 服务"
            } else {
                "Node 前端"
            }
        ));
    }

    // JDK 版本推断
    let mut jdk_version = String::new();
    let pom = content("pom.xml");
    let gradle = if has("build.gradle.kts") {
        content("build.gradle.kts")
    } else {
        content("build.gradle")
    };
    for source in [&pom, &gradle] {
        for marker in [
            "<java.version>",
            "<maven.compiler.source>",
            "jvmToolchain(",
            "sourceCompatibility",
        ] {
            if let Some(pos) = source.find(marker) {
                let tail = &source[pos + marker.len()..];
                let digits: String = tail
                    .chars()
                    .skip_while(|c| !c.is_ascii_digit())
                    .take_while(|c| c.is_ascii_digit() || *c == '.')
                    .collect();
                if !digits.is_empty() {
                    jdk_version = digits.trim_end_matches('.').to_string();
                    evidence.push(format!("从构建文件推断 JDK {jdk_version}"));
                    break;
                }
            }
        }
        if !jdk_version.is_empty() {
            break;
        }
    }

    // Node 版本推断
    let mut node_version = String::new();
    let pkg = content("package.json");
    if let Some(pos) = pkg.find("\"node\"") {
        let tail = &pkg[pos..];
        let digits: String = tail
            .chars()
            .skip_while(|c| !c.is_ascii_digit())
            .take_while(|c| c.is_ascii_digit() || *c == '.')
            .collect();
        if !digits.is_empty() {
            node_version = digits.trim_end_matches('.').to_string();
            evidence.push(format!("从 engines 推断 Node {node_version}"));
        }
    }

    // 端口推断
    let mut app_port = 0i64;
    for name in [
        "application.yml",
        "application.yaml",
        "application.properties",
        ".env.example",
    ] {
        let text = content(name);
        for marker in ["port:", "port=", "PORT=", "server.port="] {
            if let Some(pos) = text.find(marker) {
                let tail = &text[pos + marker.len()..];
                let digits: String = tail
                    .chars()
                    .skip_while(|c| !c.is_ascii_digit())
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(port) = digits.parse::<i64>() {
                    if (1..=65535).contains(&port) {
                        app_port = port;
                        evidence.push(format!("从 {name} 推断端口 {port}"));
                        break;
                    }
                }
            }
        }
        if app_port > 0 {
            break;
        }
    }

    (
        project_type.to_string(),
        jdk_version,
        node_version,
        app_port,
        evidence,
    )
}

/// 探测入口：API 优先，失败回退浅克隆。
pub async fn probe_repository(
    state: &AppState,
    body: &RepoProbeRequest,
) -> AppResult<RepoProbeResult> {
    let url = parse_repo_url(&body.git_repo)?;
    let branch = if body.branch.trim().is_empty() {
        "main".to_string()
    } else {
        body.branch.trim().to_string()
    };

    let credential_required = token_for(state, &url.host)?.is_some();
    let (meta, source, note) = match fetch_via_api(state, &url).await? {
        Some(meta) => (meta, "platform-api".to_string(), String::new()),
        None => {
            let meta = fetch_via_clone(state, &url, &branch).map_err(|e| {
                if token_for(state, &url.host).ok().flatten().is_none() {
                    AppError::internal(format!(
                        "{e}；若为私有仓库，请先在「系统 → Git 配置」添加 {} 的访问令牌",
                        url.host
                    ))
                } else {
                    e
                }
            })?;
            (
                meta,
                "shallow-clone".to_string(),
                "平台 API 不可用，已通过浅克隆推断，版本/端口可能不完整".to_string(),
            )
        }
    };

    let (project_type, jdk_version, node_version, app_port, evidence) = infer(&meta);

    Ok(RepoProbeResult {
        git_repo: url.clone_url,
        host: url.host,
        provider: url.provider,
        name: meta.name,
        description: meta.description,
        default_branch: meta.default_branch,
        project_type,
        jdk_version,
        node_version,
        app_port,
        evidence,
        source,
        note,
        credential_required,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_repo_urls() {
        let url = parse_repo_url("https://gitee.com/wu6789/ink-gauge-server.git").unwrap();
        assert_eq!(url.host, "gitee.com");
        assert_eq!(url.provider, "gitee");
        assert_eq!(url.owner, "wu6789");
        assert_eq!(url.repo, "ink-gauge-server");

        let url = parse_repo_url("git@github.com:wu6789/ink-gauge-render.git").unwrap();
        assert_eq!(url.host, "github.com");
        assert_eq!(url.provider, "github");
        assert_eq!(url.repo, "ink-gauge-render");
    }

    #[test]
    fn rejects_invalid_urls() {
        assert!(parse_repo_url("").is_err());
        assert!(parse_repo_url("ftp://example.com/a/b").is_err());
        assert!(parse_repo_url("https://github.com/onlyowner").is_err());
    }

    #[test]
    fn injects_token_only_into_https() {
        assert_eq!(
            inject_token("https://gitee.com/a/b", "t"),
            "https://oauth2:t@gitee.com/a/b"
        );
        assert_eq!(inject_token("git@gitee.com:a/b", "t"), "git@gitee.com:a/b");
    }

    #[test]
    fn infers_project_type_and_versions() {
        let meta = ApiMeta {
            name: "ink-gauge-server".into(),
            files: vec!["pom.xml".into(), "application.yml".into()],
            contents: std::collections::HashMap::from([
                ("pom.xml".into(), "<java.version>27</java.version>".into()),
                ("application.yml".into(), "server:\n  port: 8080\n".into()),
            ]),
            ..Default::default()
        };
        let (pt, jdk, _node, port, _) = infer(&meta);
        assert_eq!(pt, "backend");
        assert_eq!(jdk, "27");
        assert_eq!(port, 8080);
    }

    #[test]
    fn infers_node_service_from_playwright() {
        let meta = ApiMeta {
            files: vec!["package.json".into()],
            contents: std::collections::HashMap::from([(
                "package.json".into(),
                r#"{"scripts":{"start":"node server.js"},"dependencies":{"playwright":"^1.0"}}"#
                    .into(),
            )]),
            ..Default::default()
        };
        let (pt, _jdk, _node, _port, _) = infer(&meta);
        assert_eq!(pt, "node-service");
    }
}
