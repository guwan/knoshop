//! 仓库探测：解析 Git URL，优先平台 API 获取元信息与文件，失败回退浅克隆，
//! 推断项目类型/名称/默认分支/JDK/Node 版本/端口，供「一键自动配置」回填。

use crate::contracts::{RepoProbeRequest, RepoProbeResult};
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

/// 探测浅克隆与作业临时目录保留期：30 天。
pub const CACHE_TTL: Duration = Duration::from_secs(30 * 24 * 3600);

/// 进度上报回调：(stage, label, percent)。同步调用，供 SSE 与同步入口共用。
type ProgressFn<'a> = &'a (dyn Fn(&str, &str, u8) + Sync);

/// 探测所需读取的根目录小文件（API 与浅克隆共用）。
const PROBE_FILES: &[&str] = &[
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
    ".nvmrc",
    ".node-version",
    ".java-version",
    ".sdkmanrc",
    "Dockerfile",
    "pnpm-lock.yaml",
    "yarn.lock",
    "package-lock.json",
    "vite.config.ts",
    "vite.config.js",
    "vite.config.mts",
    "vite.config.mjs",
];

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

/// 某个 Git host 的访问凭据（token 仅内存流转，禁止写入日志/错误/审计）。
#[derive(Debug, Clone)]
struct GitAuth {
    username: String,
    token: String,
}

fn auth_for(state: &AppState, host: &str) -> AppResult<Option<GitAuth>> {
    let row = match state.store.get_git_credential(host)? {
        Some(row) => row,
        None => return Ok(None),
    };
    let token = state.secret_box.decrypt(&row.token_enc)?;
    Ok(Some(GitAuth {
        username: row.username,
        token,
    }))
}

/// 脱敏错误信息：抹掉 URL 查询串中的 access_token 值与 scheme://user:pass@ 凭据段。
pub(crate) fn redact(message: &str) -> String {
    redact_userinfo(&redact_query_token(message))
}

fn redact_query_token(message: &str) -> String {
    const MARK: &str = "access_token=";
    let mut out = String::with_capacity(message.len());
    let mut rest = message;
    while let Some(pos) = rest.find(MARK) {
        out.push_str(&rest[..pos + MARK.len()]);
        let after = &rest[pos + MARK.len()..];
        let end = after
            .find(|c: char| c == '&' || c == '"' || c == '\'' || c == ')' || c.is_whitespace())
            .unwrap_or(after.len());
        if end > 0 {
            out.push_str("***");
        }
        rest = &after[end..];
    }
    out.push_str(rest);
    out
}

fn redact_userinfo(message: &str) -> String {
    let mut out = message.to_string();
    let mut scan = 0usize;
    while let Some(rel) = out[scan..].find("://") {
        let start = scan + rel + 3;
        let tail = &out[start..];
        let end_rel = match tail.find(['@', '/', '?', '#']) {
            // 凭据段以 '@' 结束才需要脱敏；先遇到路径/查询/锚点说明没有内嵌凭据
            Some(p) if tail.as_bytes()[p] == b'@' => p,
            _ => break,
        };
        if end_rel > 0 {
            out.replace_range(start..start + end_rel, "***");
            scan = start + 3;
        } else {
            break;
        }
    }
    out
}

/// 展开 std::error::Error 的 cause 链，便于暴露 DNS/超时/连接拒绝等根因。
fn error_chain_of(err: &dyn std::error::Error) -> String {
    let mut parts = vec![err.to_string()];
    let mut cur = err.source();
    while let Some(c) = cur {
        parts.push(c.to_string());
        cur = c.source();
    }
    parts.join(" <- ")
}

/// 解析代理环境变量值为 (主机, 端口)。socks 默认 1080，http/https 默认 80。
fn parse_proxy_endpoint(raw: &str) -> Option<(String, u16)> {
    let trimmed = raw.trim();
    let (scheme, rest) = match trimmed.split_once("://") {
        Some((s, r)) => (s.to_ascii_lowercase(), r),
        None => ("http".to_string(), trimmed),
    };
    // 去掉路径，再去掉 userinfo（user:pass@）
    let seg = rest.split(['/', '?', '#']).next().unwrap_or("");
    let hostport = seg.rsplit_once('@').map(|(_, hp)| hp).unwrap_or(seg);
    let (host, port): (String, Option<u16>) = if let Some(bracket_end) = hostport.find(']') {
        // IPv6 带方括号：[::1]:1080 / [::1]
        let h = hostport[..=bracket_end]
            .trim_matches(['[', ']'])
            .to_string();
        let p = hostport[bracket_end + 1..]
            .strip_prefix(':')
            .and_then(|p| p.parse::<u16>().ok());
        (h, p)
    } else if hostport.matches(':').count() == 1 {
        let (h, p) = hostport.split_once(':')?;
        // 端口字段存在但非法（含空）视为整个地址非法，便于诊断暴露 git 全局代理的坏值
        if p.is_empty() {
            return None;
        }
        (h.to_string(), Some(p.parse::<u16>().ok()?))
    } else {
        // 裸 IPv6（多冒号无端口）等：整体视为主机
        (hostport.to_string(), None)
    };
    if host.is_empty() {
        return None;
    }
    let port = port.unwrap_or(if scheme.starts_with("socks") {
        1080
    } else {
        80
    });
    Some((host, port))
}

/// 读取 knoshop 进程的代理环境变量（git 子进程与 reqwest 都会遵循）。
fn proxy_env_url() -> Option<(String, (String, u16))> {
    for key in [
        "HTTPS_PROXY",
        "https_proxy",
        "ALL_PROXY",
        "all_proxy",
        "HTTP_PROXY",
        "http_proxy",
    ] {
        if let Ok(value) = std::env::var(key) {
            let value = value.trim().to_string();
            if !value.is_empty() {
                if let Some(endpoint) = parse_proxy_endpoint(&value) {
                    return Some((value, endpoint));
                }
            }
        }
    }
    None
}

async fn tcp_probe(host: &str, port: u16) -> Result<(), String> {
    match tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::TcpStream::connect((host, port)),
    )
    .await
    {
        Err(_) => Err("超时（5s）".to_string()),
        Ok(Err(e)) => Err(redact(&e.to_string())),
        Ok(Ok(_)) => Ok(()),
    }
}

/// 解析出的代理端点：(主机, 端口)。
type ProxyEndpoint = (String, u16);
/// git 全局代理配置：(配置键, 原始值, 解析出的端点)。端点 None 表示地址非法。
type GitProxyInfo = (String, String, Option<ProxyEndpoint>);

/// 读取 git 全局代理配置：(key, 原始值, 解析出的端点)。端点 None 表示地址非法。
fn git_global_proxy() -> Option<GitProxyInfo> {
    for key in ["http.proxy", "https.proxy"] {
        let out = std::process::Command::new("git")
            .args(["config", "--global", "--get", key])
            .output();
        let Ok(out) = out else { continue };
        if !out.status.success() {
            continue;
        }
        let value = String::from_utf8_lossy(&out.stdout).trim().to_string();
        if value.is_empty() {
            continue;
        }
        return Some((key.to_string(), value.clone(), parse_proxy_endpoint(&value)));
    }
    None
}

/// 读取 ~/.proxy_state/env.sh（proxy.sh 管理）的开启状态与当前代理地址。
fn proxy_env_sh_state() -> Option<(bool, String)> {
    let home = std::env::var("HOME").ok()?;
    let content =
        std::fs::read_to_string(std::path::Path::new(&home).join(".proxy_state/env.sh")).ok()?;
    if content.contains("代理已开启") {
        let url = content
            .lines()
            .find_map(|l| l.strip_prefix("export http_proxy='"))
            .map(|v| v.trim_end_matches('\'').to_string())
            .unwrap_or_default();
        Some((true, url))
    } else if content.contains("代理已关闭") {
        Some((false, String::new()))
    } else {
        None
    }
}

/// 根据探测结果给出结论（纯函数，便于测试）。
/// 自诊断输入：各探测项的结果（None = 该项不存在/未检测到）。
struct DiagInput<'a> {
    /// 进程代理环境变量：原始值 + 解析出的端点
    process_proxy: Option<&'a (String, ProxyEndpoint)>,
    process_proxy_ok: Option<bool>,
    /// git 全局配置代理：Ok(原始值 + 端点) / Err(原始值，URL 解析失败)
    git_proxy: Option<Result<(&'a String, ProxyEndpoint), &'a String>>,
    git_proxy_ok: Option<bool>,
    direct_ok: bool,
    /// ~/.proxy_state/env.sh 显示系统代理已开启（面板 proxy.sh 管理）
    env_sh_on: bool,
}

fn diagnose_conclusion(input: &DiagInput<'_>) -> String {
    // git 全局配置的代理优先：探测的 git 子进程直接读取它
    if let Some(git) = &input.git_proxy {
        return match git {
            Err(raw) => format!(
                "结论：git 全局代理配置非法是主因——git 子进程读取了 ~/.gitconfig 的 \
                 http.proxy/https.proxy，其值 {raw} 无法解析为合法代理 URL，导致 git 报 \
                 「URL rejected: Port number was not a decimal number」。\
                 修复：git config --global --unset http.proxy https.proxy（或改为合法地址）"
            ),
            Ok((raw, (phost, pport))) => match input.git_proxy_ok {
                Some(false) => format!(
                    "结论：git 全局代理 {phost}:{pport} 不可达是主因——探测用的 git 子进程\
                     读取了 ~/.gitconfig 的 http.proxy。修复：git config --global --unset \
                     http.proxy https.proxy，或修正为可用代理（如面板「网络代理」配置的地址）。当前值：{raw}"
                ),
                _ => format!(
                    "结论：git 全局代理 {phost}:{pport} 端口连通，失败可能为瞬时故障或代理\
                     不支持 HTTPS CONNECT；若仍失败请确认代理可用。当前值：{raw}"
                ),
            },
        };
    }
    if let Some((raw, (phost, pport))) = input.process_proxy {
        return match input.process_proxy_ok {
            Some(false) => format!(
                "结论：代理 {phost}:{pport} 不可达是主因——git 与平台 API 都按环境变量走了它。\
                 修复：恢复或更正该代理，或从 knoshop 运行环境中移除 *_proxy 变量后重启 knoshop（变量来源见 /etc/environment、systemd Environment=、~/.bashrc）"
            ),
            Some(true) if input.direct_ok => format!(
                "结论：网络与代理均连通，失败可能为瞬时故障或 TLS 拦截，请重试；\
                 若仍失败请确认「系统 → Git 配置」中的令牌有效。当前代理：{raw}"
            ),
            Some(true) => format!(
                "结论：仅代理可出网、直连 {phost} 被阻但仍失败——检查代理是否支持 HTTPS \
                 CONNECT 或目标域名是否被代理分流规则排除。当前代理：{raw}"
            ),
            None => format!(
                "结论：代理连通性未知（探测超时），请手动验证 {phost}:{pport}。当前代理：{raw}"
            ),
        };
    }
    if input.direct_ok {
        return "结论：直连正常，失败可能为瞬时故障或 TLS 拦截，请重试；\
             若仍失败请确认「系统 → Git 配置」中的令牌有效"
            .to_string();
    }
    if input.env_sh_on {
        return "结论：执行机直连 443 被拒，且系统代理已开启（~/.proxy_state/env.sh）但 \
             knoshop 进程未加载代理变量——重启 knoshop 后其出站请求才会走代理；\
             若代理本身不可用，先用面板「网络代理 → 测试连通性」验证并修复"
            .to_string();
    }
    "结论：执行机无法直连目标 443 端口（无外网出口或防火墙拦截）。\
         修复：开通出站 443，或在 knoshop 运行环境中配置可用代理（HTTPS_PROXY）后重启"
        .to_string()
}

/// 探测失败时的网络自诊断：DNS → 代理环境变量 → 代理连通 → 直连 443，
/// 生成带结论的多行报告写进报错信息。
async fn diagnose_network(host: &str) -> String {
    let mut lines: Vec<String> = vec!["—— 网络自诊断 ——".to_string()];

    let resolved: Vec<std::net::IpAddr> = match tokio::net::lookup_host((host, 443u16)).await {
        Ok(addrs) => {
            let mut v: Vec<std::net::IpAddr> = addrs.map(|a| a.ip()).collect();
            v.sort();
            v.dedup();
            if v.is_empty() {
                return format!(
                    "{}DNS 解析 {host} 返回空；结论：DNS 异常，请检查 /etc/resolv.conf 与 hosts",
                    lines.join("\n")
                );
            }
            let shown: Vec<String> = v.iter().take(3).map(|ip| ip.to_string()).collect();
            lines.push(format!(
                "DNS 解析 {host} → {}{}（正常）",
                shown.join(", "),
                if v.len() > 3 { " 等" } else { "" }
            ));
            v
        }
        Err(e) => {
            lines.push(format!("DNS 解析 {host} 失败：{}", redact(&e.to_string())));
            lines.push(
                "结论：DNS 异常，请检查执行机 /etc/resolv.conf、hosts 与 DNS 服务器".to_string(),
            );
            return lines.join("\n");
        }
    };

    let proxy = proxy_env_url();
    let proxy_reachable = match &proxy {
        Some((raw, (phost, pport))) => {
            lines.push(format!(
                "检测到代理环境变量：{raw}（git 与平台 API 都会遵循它）"
            ));
            let ok = tcp_probe(phost, *pport).await;
            match &ok {
                Ok(()) => lines.push(format!("代理 {phost}:{pport} 端口连通")),
                Err(e) => lines.push(format!("代理 {phost}:{pport} 连接失败：{e}")),
            }
            Some(ok.is_ok())
        }
        None => {
            lines.push("未检测到代理环境变量（请求将直连）".to_string());
            None
        }
    };

    // git 全局配置代理：探测的 git 子进程会直接读取它，非法/不可达都会让克隆失败
    let git_proxy = git_global_proxy();
    let git_proxy_ok = match &git_proxy {
        Some((_, raw, Some((ghost, gport)))) => {
            lines.push(format!(
                "检测到 git 全局代理：{raw}（git 子进程读取 ~/.gitconfig 的 http.proxy/https.proxy）"
            ));
            let ok = tcp_probe(ghost, *gport).await;
            match &ok {
                Ok(()) => lines.push(format!("git 代理 {ghost}:{gport} 端口连通")),
                Err(e) => lines.push(format!("git 代理 {ghost}:{gport} 连接失败：{e}")),
            }
            Some(ok.is_ok())
        }
        Some((key, raw, None)) => {
            lines.push(format!(
                "检测到 git 全局代理但地址非法：{key}={raw}（无法解析为主机:端口，git 会报 URL rejected）"
            ));
            None
        }
        None => {
            lines.push("git 全局配置未设置代理".to_string());
            None
        }
    };

    let direct_ok = match tcp_probe(host, 443).await {
        Ok(()) => {
            let first = resolved
                .first()
                .map(|ip| ip.to_string())
                .unwrap_or_default();
            lines.push(format!("直连 {host}:443 成功（{first}）"));
            true
        }
        Err(e) => {
            lines.push(format!("直连 {host}:443 失败：{e}"));
            false
        }
    };

    let env_sh_on = proxy_env_sh_state().map(|(on, _)| on).unwrap_or(false);
    if env_sh_on {
        lines.push(
            "系统代理已开启（~/.proxy_state/env.sh），但 knoshop 进程未加载代理变量——重启 knoshop 后生效"
                .to_string(),
        );
    }

    lines.push(diagnose_conclusion(&DiagInput {
        process_proxy: proxy.as_ref(),
        process_proxy_ok: proxy_reachable,
        git_proxy: git_proxy.as_ref().map(|(_, raw, endpoint)| match endpoint {
            Some(ep) => Ok((raw, ep.clone())),
            None => Err(raw),
        }),
        git_proxy_ok,
        direct_ok,
        env_sh_on,
    }));
    lines.join("\n")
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
    let resp = req.send().await.map_err(|e| {
        AppError::internal(format!(
            "平台 API 请求失败: {}",
            redact(&error_chain_of(&e))
        ))
    })?;
    if !resp.status().is_success() {
        return Ok(None);
    }
    let json = resp.json::<serde_json::Value>().await.ok();
    Ok(json)
}

/// 尝试通过平台 API 获取仓库信息。返回 None 表示不可用（需回退浅克隆）。
async fn fetch_via_api(
    state: &AppState,
    url: &RepoUrl,
    on_progress: ProgressFn<'_>,
) -> AppResult<Option<ApiMeta>> {
    on_progress("api", "正在请求平台 API 获取仓库信息…", 25);
    let client = reqwest::Client::new();
    let auth = auth_for(state, &url.host)?;
    let token_ref = auth.as_ref().map(|a| a.token.as_str());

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
    let candidates: Vec<&str> = PROBE_FILES
        .iter()
        .copied()
        .filter(|name| meta.files.iter().any(|f| f.eq_ignore_ascii_case(name)))
        .collect();
    for (index, name) in candidates.iter().enumerate() {
        on_progress(
            "api",
            &format!("正在读取关键配置文件 ({}/{})…", index + 1, candidates.len()),
            30 + (20 * (index + 1) / candidates.len().max(1)) as u8,
        );
        let file_url = if url.provider == "gitee" {
            format!("{}/{}?ref={}", contents_api, name, meta.default_branch)
        } else {
            format!(
                "https://api.github.com/repos/{}/{}/contents/{}",
                url.owner, url.repo, name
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

/// 浅克隆回退：把仓库克隆到临时目录并读取少量文本文件（异步执行，90s 超时，禁止交互提示）。
async fn fetch_via_clone(
    state: &AppState,
    url: &RepoUrl,
    branch: &str,
    on_progress: ProgressFn<'_>,
) -> AppResult<ApiMeta> {
    on_progress(
        "clone",
        &format!("平台 API 不可用，正在浅克隆 {} 分支…", branch),
        55,
    );
    let auth = auth_for(state, &url.host)?;

    let data_dir = &state.config().storage.data_dir;
    let id = uuid::Uuid::now_v7();
    let dir = data_dir.join(format!("repo-probe-{id}"));
    // 伴生时间戳文件：即使克隆中途被杀/超时留下残目录，也能准确按创建时间清理。
    let stamp = data_dir.join(format!("repo-probe-{id}.created"));
    std::fs::create_dir_all(&dir)?;
    let _ = std::fs::write(&stamp, "");

    // 用凭据构造带鉴权的克隆地址（仅内存使用，不写入日志/落库）
    let clone_target = match &auth {
        Some(a) => inject_token(&url.clone_url, a),
        None => url.clone_url.clone(),
    };

    let output = tokio::time::timeout(
        Duration::from_secs(90),
        tokio::process::Command::new("git")
            .args(["clone", "--depth", "1"])
            .arg("--branch")
            .arg(branch)
            .arg(&clone_target)
            .arg(&dir)
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ASKPASS", "")
            .kill_on_drop(true)
            .output(),
    )
    .await;

    let mut meta = ApiMeta {
        name: url.repo.clone(),
        default_branch: branch.to_string(),
        ..Default::default()
    };

    match output {
        Ok(Ok(out)) if out.status.success() => {
            collect_files_from_dir(&dir, &mut meta);
        }
        Ok(Ok(out)) => {
            let _ = std::fs::remove_dir_all(&dir);
            let _ = std::fs::remove_file(&stamp);
            let stderr = redact(&String::from_utf8_lossy(&out.stderr));
            return Err(AppError::internal(format!(
                "浅克隆失败：{}",
                clone_error_summary(&stderr)
            )));
        }
        Ok(Err(e)) => {
            let _ = std::fs::remove_dir_all(&dir);
            let _ = std::fs::remove_file(&stamp);
            return Err(AppError::internal(format!(
                "无法执行 git（浅克隆回退需要执行机安装 git）: {e}"
            )));
        }
        Err(_) => {
            let _ = std::fs::remove_dir_all(&dir);
            let _ = std::fs::remove_file(&stamp);
            return Err(AppError::internal(
                "浅克隆超时（90s），请检查执行机到 Git 托管平台的网络连通性",
            ));
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    let _ = std::fs::remove_file(&stamp);
    Ok(meta)
}

/// 百分号编码 userinfo 段（RFC3986 unreserved 之外的字符全部编码），
/// 防止用户名/令牌中的保留字符破坏认证 URL（如引发 curl "URL rejected"）。
fn url_encode_userinfo(value: &str) -> String {
    value
        .bytes()
        .map(|b| match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                (b as char).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

fn inject_token(url: &str, auth: &GitAuth) -> String {
    if let Some(rest) = url.strip_prefix("https://") {
        // Gitee 官方形式为 user:token@；GitHub 习惯 oauth2:token@。未填用户名时回退 oauth2。
        let user = if auth.username.is_empty() {
            "oauth2"
        } else {
            auth.username.as_str()
        };
        format!(
            "https://{}:{}@{}",
            url_encode_userinfo(user),
            url_encode_userinfo(&auth.token),
            rest
        )
    } else {
        url.to_string()
    }
}

/// 从 git clone 的 stderr 挑出最有诊断价值的行：git 会先输出进度行
/// （"Cloning into ..."），真正的失败原因在 fatal:/error: 行。
fn clone_error_summary(stderr: &str) -> String {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect();
    if let Some(fatal) = lines.iter().rev().find(|l| {
        let lower = l.to_ascii_lowercase();
        lower.contains("fatal:") || lower.contains("error:")
    }) {
        (*fatal).to_string()
    } else {
        lines.last().copied().unwrap_or("未知错误").to_string()
    }
}

fn collect_files_from_dir(dir: &PathBuf, meta: &mut ApiMeta) {
    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            meta.files.push(name.clone());
            if PROBE_FILES.iter().any(|w| w.eq_ignore_ascii_case(&name)) {
                if let Ok(content) = std::fs::read_to_string(entry.path()) {
                    meta.contents.insert(name, content);
                }
            }
        }
    }
}

#[derive(Debug, Default)]
struct ProbeInference {
    project_type: String,
    jdk_version: String,
    node_version: String,
    pkg_manager: String,
    pkg_version: String,
    dist_dir: String,
    spring_profile: String,
    app_port: i64,
    evidence: Vec<String>,
}

/// 从 semver / 版本范围里取第一个版本号（如 `>=20.19.0`, `^22`, `v18.20.4`, `21-alpine`）。
fn first_version(text: &str) -> String {
    let digits: String = text
        .chars()
        .skip_while(|c| !c.is_ascii_digit())
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let cleaned = digits.trim_end_matches('.');
    if cleaned.is_empty() || cleaned == "0" {
        String::new()
    } else {
        cleaned.to_string()
    }
}

/// 按标记在当前位置之后查找第一个可用版本号（跳过 `${...}` 之类的占位符）。
fn version_after_marker(text: &str, marker: &str) -> Option<String> {
    if marker.is_empty() {
        let version = first_version(text);
        return if version.is_empty() {
            None
        } else {
            Some(version)
        };
    }
    let mut from = 0;
    while let Some(rel) = text[from..].find(marker) {
        let start = from + rel + marker.len();
        let tail = &text[start..];
        // 占位符（如 <java.version>${java.version}</java.version>）继续向后找
        if let Some(end) = tail.find('<') {
            if tail[..end].contains("${") {
                from = start;
                continue;
            }
        }
        let version = first_version(tail);
        if !version.is_empty() {
            return Some(version);
        }
        from = start.max(from + 1);
    }
    None
}

/// 根据文件证据推断项目类型、运行时版本、包管理器、构建目录与端口。
fn infer(meta: &ApiMeta) -> ProbeInference {
    let mut out = ProbeInference::default();
    let evidence = &mut out.evidence;
    let has = |name: &str| meta.files.iter().any(|f| f.eq_ignore_ascii_case(name));
    let content = |name: &str| -> &str {
        meta.contents
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .unwrap_or("")
    };
    let content_of = |names: &[&str]| -> &str {
        names
            .iter()
            .map(|n| content(n))
            .find(|s| !s.is_empty())
            .unwrap_or("")
    };

    let pkg = content("package.json");
    let pom = content("pom.xml");
    let gradle = content_of(&["build.gradle.kts", "build.gradle"]);
    let dockerfile = content("Dockerfile");

    // 项目类型
    if has("pom.xml") || has("build.gradle") || has("build.gradle.kts") {
        out.project_type = if has("build.gradle.kts") {
            "kotlin"
        } else {
            "backend"
        }
        .to_string();
        evidence.push("发现 Java/Kotlin 构建文件".to_string());
    } else if has("go.mod") {
        out.project_type = "go".to_string();
        evidence.push("发现 go.mod".to_string());
    } else if has("requirements.txt") || has("pyproject.toml") {
        out.project_type = "python".to_string();
        evidence.push("发现 Python 依赖文件".to_string());
    } else if has("package.json") {
        // Node 常驻服务判定：含 start 脚本且含服务端框架依赖，或明确是 Playwright/Puppeteer 渲染服务
        let server_hint = pkg.contains("\"start\"")
            && (pkg.contains("express")
                || pkg.contains("koa")
                || pkg.contains("nest")
                || pkg.contains("fastify")
                || pkg.contains("playwright")
                || pkg.contains("puppeteer"));
        out.project_type = if server_hint {
            "node-service"
        } else {
            "frontend"
        }
        .to_string();
        evidence.push(format!(
            "发现 package.json，判定为{}",
            if server_hint {
                "Node 服务"
            } else {
                "Node 前端"
            }
        ));
    } else {
        out.project_type = "backend".to_string();
    }

    // JDK 版本：构建文件优先，其次 Dockerfile / .java-version / .sdkmanrc
    for (source, label) in [
        (&pom, "pom.xml"),
        (&gradle, "构建脚本"),
        (&dockerfile, "Dockerfile"),
    ] {
        for marker in [
            "<java.version>",
            "<maven.compiler.release>",
            "<maven.compiler.source>",
            "<maven.compiler.target>",
            "<jdk.version>",
            "jvmToolchain(",
            "JavaVersion.VERSION_",
            "sourceCompatibility",
            "targetCompatibility",
            "JavaLanguageVersion.of(",
            "FROM eclipse-temurin:",
            "FROM openjdk:",
            "FROM amazoncorretto:",
        ] {
            if let Some(version) = version_after_marker(source, marker) {
                out.jdk_version = version;
                break;
            }
        }
        if !out.jdk_version.is_empty() {
            evidence.push(format!("从 {label} 推断 JDK {}", out.jdk_version));
            break;
        }
    }
    if out.jdk_version.is_empty() {
        for (name, marker) in [(".java-version", ""), (".sdkmanrc", "java=")] {
            if let Some(version) = version_after_marker(content(name), marker) {
                evidence.push(format!("从 {name} 推断 JDK {version}"));
                out.jdk_version = version;
                break;
            }
        }
    }

    // Node 版本：优先解析 package.json 的 JSON 字段，再回退到版本文件 / Dockerfile
    if !pkg.is_empty() {
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(pkg) {
            for key in ["engines", "volta"] {
                if let Some(version) = value
                    .get(key)
                    .and_then(|v| v.get("node"))
                    .and_then(|v| v.as_str())
                    .and_then(first_version_opt)
                {
                    out.node_version = version;
                    evidence.push(format!(
                        "从 package.json {} 推断 Node {}",
                        key, out.node_version
                    ));
                    break;
                }
            }
        }
    }
    if out.node_version.is_empty() {
        for (source, label) in [
            (content(".nvmrc"), ".nvmrc"),
            (content(".node-version"), ".node-version"),
            (&dockerfile, "Dockerfile"),
        ] {
            let version = if label == "Dockerfile" {
                ["FROM node:", "ARG NODE_VERSION="]
                    .iter()
                    .find_map(|m| version_after_marker(source, m))
                    .unwrap_or_default()
            } else {
                first_version(source)
            };
            if !version.is_empty() {
                evidence.push(format!("从 {label} 推断 Node {version}"));
                out.node_version = version;
                break;
            }
        }
    }

    // 包管理器与版本：packageManager 字段优先，其次锁文件
    let mut pkg_version = String::new();
    if let Ok(value) = serde_json::from_str::<serde_json::Value>(pkg) {
        if let Some(manager) = value.get("packageManager").and_then(|v| v.as_str()) {
            if let Some((name, ver)) = manager.split_once('@') {
                if matches!(name, "pnpm" | "yarn" | "npm") {
                    out.pkg_manager = name.to_string();
                    pkg_version = first_version(ver);
                }
            }
        }
    }
    if out.pkg_manager.is_empty() {
        for (file, manager) in [
            ("pnpm-lock.yaml", "pnpm"),
            ("yarn.lock", "yarn"),
            ("package-lock.json", "npm"),
        ] {
            if has(file) {
                out.pkg_manager = manager.to_string();
                evidence.push(format!("从 {} 推断包管理器 {manager}", file));
                break;
            }
        }
    }
    out.pkg_version = pkg_version;
    if !out.pkg_version.is_empty() {
        evidence.push(format!(
            "从 packageManager 推断 {} {}",
            out.pkg_manager, out.pkg_version
        ));
    }

    // 前端构建输出目录：vite.config.* 的 outDir，或 package.json 的构建参数
    for name in [
        "vite.config.ts",
        "vite.config.mts",
        "vite.config.js",
        "vite.config.mjs",
    ] {
        let config = content(name);
        if let Some(rel) = config.find("outDir") {
            let tail = &config[rel + 6..];
            if let Some(quote) = tail.find(['\'', '"']) {
                let rest = &tail[quote + 1..];
                if let Some(end) = rest.find(['\'', '"']) {
                    let dir = rest[..end].trim().to_string();
                    if !dir.is_empty() && !dir.contains('$') {
                        out.dist_dir = dir;
                        evidence.push(format!("从 {name} 推断构建目录 {}", out.dist_dir));
                        break;
                    }
                }
            }
        }
    }
    if out.dist_dir.is_empty() && pkg.contains("\"next\"") {
        out.dist_dir = ".next".to_string();
        evidence.push("从 Next.js 推断构建目录 .next".to_string());
    } else if out.dist_dir.is_empty() && pkg.contains("\"nuxt\"") {
        out.dist_dir = ".output/public".to_string();
        evidence.push("从 Nuxt 推断构建目录 .output/public".to_string());
    }

    // 端口与 Spring profile
    for name in [
        "application.yml",
        "application.yaml",
        "application.properties",
        ".env.example",
    ] {
        let text = content(name);
        for marker in ["port:", "port=", "PORT=", "server.port="] {
            if let Some(pos) = text.find(marker) {
                let digits: String = text[pos + marker.len()..]
                    .chars()
                    .skip_while(|c| !c.is_ascii_digit())
                    .take_while(|c| c.is_ascii_digit())
                    .collect();
                if let Ok(port) = digits.parse::<i64>() {
                    if (1..=65535).contains(&port) {
                        out.app_port = port;
                        evidence.push(format!("从 {name} 推断端口 {port}"));
                        break;
                    }
                }
            }
        }
        if out.app_port > 0 {
            break;
        }
    }
    for name in [
        "application.yml",
        "application.yaml",
        "application.properties",
    ] {
        let profile = spring_profile_from(content(name));
        if !profile.is_empty() {
            out.spring_profile = profile;
            evidence.push(format!(
                "从 {name} 推断 Spring profile {}",
                out.spring_profile
            ));
            break;
        }
    }

    out
}

fn spring_profile_from(text: &str) -> String {
    let mut in_spring = false;
    let mut in_profiles = false;
    for line in text.lines() {
        let indent = line.len() - line.trim_start().len();
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        for marker in ["spring.profiles.active:", "spring.profiles.active="] {
            if let Some(rest) = trimmed.strip_prefix(marker) {
                let val = rest
                    .split(',')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .trim_matches(['\'', '"']);
                if !val.is_empty() && !val.contains('$') {
                    return val.to_string();
                }
            }
        }
        if indent == 0 {
            in_spring = trimmed.starts_with("spring:");
            in_profiles = false;
        } else if in_spring && trimmed.starts_with("profiles:") {
            in_profiles = true;
        } else if in_profiles {
            if let Some(rest) = trimmed.strip_prefix("active:") {
                let val = rest.trim().trim_matches(['\'', '"']);
                if !val.is_empty() && !val.contains('$') {
                    return val.to_string();
                }
            }
        }
    }
    String::new()
}

fn first_version_opt(text: &str) -> Option<String> {
    let version = first_version(text);
    if version.is_empty() {
        None
    } else {
        Some(version)
    }
}

/// 探测入口（同步 HTTP）：API 优先，失败回退浅克隆。
pub async fn probe_repository(
    state: &AppState,
    body: &RepoProbeRequest,
) -> AppResult<RepoProbeResult> {
    probe_repository_with_progress(state, body, &|_, _, _| {}).await
}

/// 带进度上报的探测入口（SSE 流式端点使用）。
pub async fn probe_repository_with_progress(
    state: &AppState,
    body: &RepoProbeRequest,
    on_progress: ProgressFn<'_>,
) -> AppResult<RepoProbeResult> {
    on_progress("parse", "正在解析 Git 仓库地址…", 10);
    let url = parse_repo_url(&body.git_repo)?;
    let branch = if body.branch.trim().is_empty() {
        "main".to_string()
    } else {
        body.branch.trim().to_string()
    };

    let credential_required = auth_for(state, &url.host)?.is_some();
    let (meta, source, note) = match fetch_via_api(state, &url, on_progress).await {
        Ok(Some(meta)) => (meta, "platform-api".to_string(), String::new()),
        // Ok(None) = API 明确不可用；Err(_) = API 请求本身失败。两者都回退浅克隆，
        // 避免平台 API 网络故障（DNS/代理/超时）导致探测直接失败。
        api_result => {
            let clone_result = fetch_via_clone(state, &url, &branch, on_progress).await;
            match clone_result {
                Ok(meta) => {
                    let note = if api_result.is_err() {
                        "平台 API 请求失败，已通过浅克隆推断，版本/端口可能不完整".to_string()
                    } else {
                        "平台 API 不可用，已通过浅克隆推断，版本/端口可能不完整".to_string()
                    };
                    (meta, "shallow-clone".to_string(), note)
                }
                Err(clone_err) => {
                    let hint = if auth_for(state, &url.host).ok().flatten().is_none() {
                        format!(
                            "；若为私有仓库，请先在「系统 → Git 配置」添加 {} 的访问令牌",
                            url.host
                        )
                    } else {
                        String::new()
                    };
                    // 失败自诊断：DNS / 代理 / 直连分级探测，给出具体结论
                    on_progress("diagnose", "拉取失败，正在诊断网络连通性…", 75);
                    let diagnosis = diagnose_network(&url.host).await;
                    let detail = match api_result {
                        Ok(_) => format!(
                            "浅克隆失败：{}{}\n{}",
                            redact(&clone_err.to_string()),
                            hint,
                            diagnosis
                        ),
                        Err(api_err) => format!(
                            "平台 API 与浅克隆均失败。\nAPI：{}\n浅克隆：{}{}\n{}",
                            redact(&api_err.to_string()),
                            redact(&clone_err.to_string()),
                            hint,
                            diagnosis
                        ),
                    };
                    return Err(AppError::internal(detail));
                }
            }
        }
    };

    on_progress("infer", "正在分析项目结构与版本…", 88);
    let inferred = infer(&meta);
    on_progress("done", "识别完成", 100);

    Ok(RepoProbeResult {
        git_repo: url.clone_url,
        host: url.host,
        provider: url.provider,
        name: meta.name,
        description: meta.description,
        default_branch: meta.default_branch,
        project_type: inferred.project_type,
        jdk_version: inferred.jdk_version,
        node_version: inferred.node_version,
        pkg_manager: inferred.pkg_manager,
        pkg_version: inferred.pkg_version,
        dist_dir: inferred.dist_dir,
        spring_profile: inferred.spring_profile,
        app_port: inferred.app_port,
        evidence: inferred.evidence,
        source,
        note,
        credential_required,
    })
}

fn dir_is_stale(dir: &Path, now: SystemTime, max_age: Duration) -> bool {
    let modified = dir
        .metadata()
        .and_then(|meta| meta.modified())
        .unwrap_or(now);
    now.duration_since(modified)
        .map(|age| age > max_age)
        .unwrap_or(false)
}

/// 清理过时临时缓存：
/// - `repo-probe-*`：一键自动配置的 Git 浅克隆工作目录（含伴生 `.created` 时间戳）
/// - `jobs/*`：作业脚本与计划临时目录
/// 返回删除的目录数。
pub fn cleanup_stale_cache(data_dir: &Path, now: SystemTime, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(data_dir) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().into_owned();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_dir() {
            continue;
        }
        if name.starts_with("repo-probe-") {
            let stamp = data_dir.join(format!("{name}.created"));
            let stale = if let Ok(meta) = std::fs::metadata(&stamp) {
                meta.modified()
                    .ok()
                    .and_then(|t| now.duration_since(t).ok())
                    .map(|age| age > max_age)
                    .unwrap_or(false)
            } else {
                dir_is_stale(&path, now, max_age)
            };
            if stale {
                if std::fs::remove_dir_all(&path).is_ok() {
                    removed += 1;
                    let _ = std::fs::remove_file(&stamp);
                }
            }
        } else if name == "jobs" {
            let Ok(job_entries) = std::fs::read_dir(&path) else {
                continue;
            };
            for job in job_entries.flatten() {
                let job_path = job.path();
                if !job.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    continue;
                }
                if dir_is_stale(&job_path, now, max_age)
                    && std::fs::remove_dir_all(&job_path).is_ok()
                {
                    removed += 1;
                }
            }
        }
    }
    removed
}

/// 启动时以及每 6 小时清理一次超过 30 天的临时缓存。
pub async fn cache_cleanup_loop(data_dir: PathBuf) {
    loop {
        let dir = data_dir.clone();
        let removed = tokio::task::spawn_blocking(move || {
            cleanup_stale_cache(&dir, SystemTime::now(), CACHE_TTL)
        })
        .await
        .unwrap_or(0);
        if removed > 0 {
            tracing::info!(removed, "stale repo-probe / job cache cleaned");
        }
        tokio::time::sleep(Duration::from_secs(6 * 3600)).await;
    }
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
        let auth = GitAuth {
            username: "wu6789".into(),
            token: "t".into(),
        };
        assert_eq!(
            inject_token("https://gitee.com/a/b", &auth),
            "https://wu6789:t@gitee.com/a/b"
        );
        assert_eq!(
            inject_token("git@gitee.com:a/b", &auth),
            "git@gitee.com:a/b"
        );
        let empty_user = GitAuth {
            username: String::new(),
            token: "t".into(),
        };
        assert_eq!(
            inject_token("https://github.com/a/b", &empty_user),
            "https://oauth2:t@github.com/a/b"
        );
    }

    #[test]
    fn inject_token_encodes_userinfo() {
        // 用户名/令牌中的保留字符必须百分号编码，否则认证 URL 会被 curl 拒绝
        let auth = GitAuth {
            username: "user@corp".into(),
            token: "tok:en#1".into(),
        };
        assert_eq!(
            inject_token("https://gitee.com/a/b", &auth),
            "https://user%40corp:tok%3Aen%231@gitee.com/a/b"
        );
    }

    #[test]
    fn parses_malformed_proxy_as_none() {
        // git 全局代理含非法端口时端点解析失败 → 诊断标记为非法地址
        assert_eq!(parse_proxy_endpoint("http://host:notaport"), None);
        assert_eq!(parse_proxy_endpoint("http://http://1.2.3.4:10808"), None);
    }

    #[test]
    fn redacts_query_access_token() {
        assert_eq!(
            redact(
                "平台 API 请求失败: error sending request for url (https://gitee.com/api/v5/repos/a/b?access_token=secret123)"
            ),
            "平台 API 请求失败: error sending request for url (https://gitee.com/api/v5/repos/a/b?access_token=***)"
        );
        assert_eq!(
            redact("url?access_token=abc&per_page=1"),
            "url?access_token=***&per_page=1"
        );
        assert_eq!(redact("url?access_token=abc\"x"), "url?access_token=***\"x");
    }

    #[test]
    fn redacts_embedded_userinfo() {
        assert_eq!(
            redact("fatal: unable to access 'https://oauth2:secret@gitee.com/a/b/'"),
            "fatal: unable to access 'https://***@gitee.com/a/b/'"
        );
        // 无凭据段的 URL 不变
        assert_eq!(
            redact("https://gitee.com/a/b?access_token=x"),
            "https://gitee.com/a/b?access_token=***"
        );
    }

    #[test]
    fn error_chain_joins_causes() {
        let inner = std::io::Error::new(std::io::ErrorKind::Other, "dns failure");
        let outer =
            std::io::Error::new(std::io::ErrorKind::Other, format!("request error: {inner}"));
        let chain = error_chain_of(&outer);
        assert!(chain.contains("request error"));
        assert!(chain.contains(" <- ") || chain.contains("dns failure"));
    }

    #[test]
    fn clone_error_summary_prefers_fatal_line() {
        let stderr = "Cloning into '/var/lib/knoshop/repo-probe-01'...\n\
                      fatal: unable to access 'https://***@gitee.com/a/b/': \n\
                      Connection refused (os error 111)\n";
        let summary = clone_error_summary(stderr);
        assert!(summary.contains("fatal:"), "应选中 fatal 行: {summary}");
    }

    #[test]
    fn clone_error_summary_falls_back_to_last_line() {
        let stderr = "Cloning into '/tmp/x'...\nprogress 50%\n";
        assert_eq!(clone_error_summary(stderr), "progress 50%");
        assert_eq!(clone_error_summary(""), "未知错误");
    }

    #[test]
    fn parses_proxy_endpoints() {
        assert_eq!(
            parse_proxy_endpoint("http://192.16.17.122:10808"),
            Some(("192.16.17.122".into(), 10808))
        );
        assert_eq!(
            parse_proxy_endpoint("socks5://10.0.0.5"),
            Some(("10.0.0.5".into(), 1080))
        );
        assert_eq!(
            parse_proxy_endpoint("http://user:pass@1.2.3.4:8888/"),
            Some(("1.2.3.4".into(), 8888))
        );
        assert_eq!(
            parse_proxy_endpoint("http://[::1]:8899"),
            Some(("::1".into(), 8899))
        );
        assert_eq!(parse_proxy_endpoint(""), None);
        assert_eq!(parse_proxy_endpoint("http://"), None);
    }

    #[test]
    fn diagnose_conclusion_picks_proxy_as_cause() {
        let proxy = (
            "http://192.16.17.122:10808".to_string(),
            ("192.16.17.122".to_string(), 10808),
        );
        fn make_input<'a>(
            proxy: &'a (String, (String, u16)),
            git_proxy: Option<Result<(&'a String, (String, u16)), &'a String>>,
            git_ok: Option<bool>,
            direct: bool,
            env_on: bool,
        ) -> DiagInput<'a> {
            DiagInput {
                process_proxy: Some(proxy),
                process_proxy_ok: Some(false),
                git_proxy,
                git_proxy_ok: git_ok,
                direct_ok: direct,
                env_sh_on: env_on,
            }
        }
        let text = diagnose_conclusion(&make_input(&proxy, None, None, false, false));
        assert!(text.contains("192.16.17.122:10808 不可达是主因"), "{text}");

        // git 全局代理非法：优先于进程代理环境变量
        let bad_git = "http://host:notaport".to_string();
        let text =
            diagnose_conclusion(&make_input(&proxy, Some(Err(&bad_git)), None, false, false));
        assert!(text.contains("git 全局代理配置非法"), "{text}");
        assert!(text.contains("--unset"), "{text}");

        // git 全局代理不可达
        let git_ep = (
            "http://192.16.17.122:10808".to_string(),
            ("192.16.17.122".to_string(), 10808),
        );
        let text = diagnose_conclusion(&make_input(
            &proxy,
            Some(Ok((&git_ep.0, git_ep.1.clone()))),
            Some(false),
            false,
            false,
        ));
        assert!(
            text.contains("git 全局代理 192.16.17.122:10808 不可达"),
            "{text}"
        );

        // 无 git/进程代理，直连失败，系统代理已开启 → 提示重启
        let input2 = DiagInput {
            process_proxy: None,
            process_proxy_ok: None,
            git_proxy: None,
            git_proxy_ok: None,
            direct_ok: false,
            env_sh_on: true,
        };
        let text = diagnose_conclusion(&input2);
        assert!(text.contains("重启 knoshop"), "{text}");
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
        let inferred = infer(&meta);
        assert_eq!(inferred.project_type, "backend");
        assert_eq!(inferred.jdk_version, "27");
        assert_eq!(inferred.app_port, 8080);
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
        let inferred = infer(&meta);
        assert_eq!(inferred.project_type, "node-service");
    }

    #[test]
    fn cleanup_removes_only_expired_cache_dirs() {
        let base =
            std::env::temp_dir().join(format!("knoshop-cache-test-{}", uuid::Uuid::now_v7()));
        std::fs::create_dir_all(base.join("repo-probe-old")).unwrap();
        std::fs::create_dir_all(base.join("repo-probe-fresh")).unwrap();
        std::fs::create_dir_all(base.join("jobs/old-job")).unwrap();
        std::fs::create_dir_all(base.join("jobs/fresh-job")).unwrap();
        std::fs::write(base.join("knoshop.db"), b"data").unwrap();
        let now = SystemTime::now();

        // 过期探测缓存：伴生时间戳超过 30 天
        let old_stamp = base.join("repo-probe-old.created");
        std::fs::write(&old_stamp, "").unwrap();
        std::fs::File::options()
            .write(true)
            .open(&old_stamp)
            .unwrap()
            .set_modified(now - CACHE_TTL - Duration::from_secs(3600))
            .unwrap();
        // 新鲜探测缓存：时间戳刚写入
        std::fs::write(base.join("repo-probe-fresh.created"), "").unwrap();
        // 过期作业目录：直接按目录 mtime 判断（测试中用未来 now 模拟过期）
        let removed = cleanup_stale_cache(
            &base,
            now + CACHE_TTL + Duration::from_secs(3600),
            CACHE_TTL,
        );
        assert_eq!(removed, 4);
        assert!(!base.join("repo-probe-old").exists());
        assert!(!old_stamp.exists());
        assert!(!base.join("repo-probe-fresh").exists());
        assert!(!base.join("jobs/old-job").exists());
        assert!(base.join("knoshop.db").exists());

        // 按当前时间再跑一次：新建的目录全部保留
        std::fs::create_dir_all(base.join("repo-probe-keep")).unwrap();
        std::fs::create_dir_all(base.join("jobs/keep-job")).unwrap();
        assert_eq!(cleanup_stale_cache(&base, SystemTime::now(), CACHE_TTL), 0);
        assert!(base.join("repo-probe-keep").exists());
        assert!(base.join("jobs/keep-job").exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn infers_frontend_node_version_and_package_manager() {
        let meta = ApiMeta {
            files: vec!["package.json".into(), "pnpm-lock.yaml".into(), "vite.config.ts".into()],
            contents: std::collections::HashMap::from([
                (
                    "package.json".into(),
                    r#"{"name":"poffer-backend-web","packageManager":"pnpm@9.15.0","engines":{"node":">=20.19.0"},"scripts":{"dev":"vite"}}"#
                        .into(),
                ),
                ("vite.config.ts".into(), "export default defineConfig({ build: { outDir: 'web-dist' } })".into()),
            ]),
            ..Default::default()
        };
        let inferred = infer(&meta);
        assert_eq!(inferred.project_type, "frontend");
        assert_eq!(inferred.node_version, "20.19.0");
        assert_eq!(inferred.pkg_manager, "pnpm");
        assert_eq!(inferred.pkg_version, "9.15.0");
        assert_eq!(inferred.dist_dir, "web-dist");
    }

    #[test]
    fn infers_node_version_from_nvmrc_when_engines_missing() {
        let meta = ApiMeta {
            files: vec!["package.json".into(), ".nvmrc".into()],
            contents: std::collections::HashMap::from([
                (
                    "package.json".into(),
                    r#"{"name":"web","scripts":{"build":"vite build"}}"#.into(),
                ),
                (".nvmrc".into(), "v22.14.0\n".into()),
            ]),
            ..Default::default()
        };
        let inferred = infer(&meta);
        assert_eq!(inferred.project_type, "frontend");
        assert_eq!(inferred.node_version, "22.14.0");
    }

    #[test]
    fn infers_jdk_from_gradle_toolchain_and_spring_profile() {
        let meta = ApiMeta {
            files: vec!["build.gradle.kts".into(), "application.yml".into()],
            contents: std::collections::HashMap::from([
                (
                    "build.gradle.kts".into(),
                    "kotlin { jvmToolchain(21) }".into(),
                ),
                (
                    "application.yml".into(),
                    "spring:\n  profiles:\n    active: prod\nserver:\n  port: 8081\n".into(),
                ),
            ]),
            ..Default::default()
        };
        let inferred = infer(&meta);
        assert_eq!(inferred.project_type, "kotlin");
        assert_eq!(inferred.jdk_version, "21");
        assert_eq!(inferred.app_port, 8081);
        assert_eq!(inferred.spring_profile, "prod");
    }
}
