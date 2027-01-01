//! nginx 站点纯逻辑：解析、扫描、导入、渲染、配置生效与回滚。
//!
//! 全部用 Rust 实现，替代 manage.sh 中的 Python heredoc；结果 JSON 与旧版
//! 组件契约保持字段兼容（camelCase），并输出统一 AgentEvent。

use crate::agent::protocol::{AgentError, AgentResult, Emitter};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone)]
pub struct NginxPaths {
    pub available: PathBuf,
    pub enabled: PathBuf,
    pub confd: PathBuf,
    pub binary: String,
    pub state_dir: PathBuf,
}

impl NginxPaths {
    pub fn from_env() -> Self {
        let available = std::env::var("KSHOP_NGINX_AVAILABLE_DIR")
            .ok()
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                if Path::new("/etc/nginx/sites-available").is_dir() {
                    PathBuf::from("/etc/nginx/sites-available")
                } else {
                    PathBuf::from("/etc/nginx/conf.d")
                }
            });
        let enabled = std::env::var("KSHOP_NGINX_ENABLED_DIR")
            .ok()
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .unwrap_or_else(|| {
                if available == Path::new("/etc/nginx/conf.d") {
                    available.clone()
                } else {
                    PathBuf::from("/etc/nginx/sites-enabled")
                }
            });
        Self {
            available,
            enabled,
            confd: PathBuf::from(
                std::env::var("KSHOP_NGINX_CONF_D_DIR")
                    .unwrap_or_else(|_| "/etc/nginx/conf.d".to_string()),
            ),
            binary: std::env::var("KSHOP_NGINX_BIN").unwrap_or_else(|_| "nginx".to_string()),
            state_dir: PathBuf::from(
                std::env::var("KSHOP_STATE_DIR").unwrap_or_else(|_| "/var/lib/knoshop".to_string()),
            ),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NginxLocation {
    pub path: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub proxy_pass: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub try_files: Option<String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NginxSite {
    pub name: String,
    pub domain: String,
    #[serde(default)]
    pub listen: Vec<u16>,
    #[serde(default = "default_static_mode")]
    pub mode: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub root: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub upstreams: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub locations: Vec<NginxLocation>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ssl: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub headers: BTreeMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub client_max_body_size: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub ssl_only: bool,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ssl_cert_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub extra: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub import_source: Option<String>,
    // 仅扫描结果使用
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub config_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checksum: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub importable: Option<bool>,
}

fn default_true() -> bool {
    true
}
fn default_static_mode() -> String {
    "static".to_string()
}
fn is_false(value: &bool) -> bool {
    !*value
}

#[derive(Debug, Clone)]
pub struct ParsedServer {
    pub domain: String,
    pub listen: Vec<u16>,
    pub root: Option<String>,
    pub index: Option<String>,
    pub proxy_pass: Option<String>,
    pub locations: Vec<NginxLocation>,
    pub ssl: bool,
    pub client_max_body_size: Option<String>,
    pub headers: BTreeMap<String, String>,
}

// ---------- 解析器 ----------

/// 从 '{' 下标出发做花括号配对，返回匹配 '}' 的下标。
pub fn match_brace(text: &str, open_idx: usize) -> usize {
    let mut depth = 0usize;
    for (i, ch) in text[open_idx..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return open_idx + i;
                }
            }
            _ => {}
        }
    }
    text.len().saturating_sub(1)
}

fn strip_comment(line: &str) -> &str {
    match line.find('#') {
        Some(idx) => &line[..idx],
        None => line,
    }
}

/// 提取纯净的 `key value;` 指令（跳过含花括号的行与注释）。
pub fn parse_directives(body: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for line in body.lines() {
        let clean = strip_comment(line).trim();
        if clean.is_empty() || clean.contains('{') || clean.contains('}') {
            continue;
        }
        let Some((key, value)) = clean.split_once(|c: char| c.is_whitespace()) else {
            continue;
        };
        let value = value.trim().trim_end_matches(';').trim();
        if !value.is_empty() {
            out.push((key.to_ascii_lowercase(), value.to_string()));
        }
    }
    out
}

fn first_directive(directives: &[(String, String)], key: &str) -> Option<String> {
    directives
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.clone())
}

fn parse_listen(values: &[(String, String)]) -> Vec<u16> {
    let mut ports = HashSet::new();
    for (key, value) in values {
        if key != "listen" {
            continue;
        }
        for token in value.split_whitespace() {
            let digits = token
                .trim_start_matches('[')
                .split(']')
                .next()
                .unwrap_or(token)
                .split(':')
                .last()
                .unwrap_or(token);
            if let Ok(port) = digits.parse::<u16>() {
                if (1..=65535).contains(&port) {
                    ports.insert(port);
                }
            }
        }
    }
    let mut list: Vec<u16> = ports.into_iter().collect();
    list.sort_unstable();
    list
}

/// 扫描文本中位于行首的块（server / location），做花括号配对而非正则截断。
fn find_blocks(text: &str, keyword: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        let trimmed = strip_comment(line).trim();
        let is_keyword = trimmed == keyword
            || trimmed
                .strip_prefix(keyword)
                .is_some_and(|rest| rest.starts_with(char::is_whitespace) || rest.starts_with('{'));
        if is_keyword {
            if let Some(brace_rel) = line.find('{') {
                let header = strip_comment(&line[..brace_rel]).trim().to_string();
                if keyword != "server" || header == "server" {
                    let open = offset + brace_rel;
                    let close = match_brace(text, open);
                    let body = text[open + 1..close].to_string();
                    out.push((header, body));
                }
            }
        }
        offset += line.len();
    }
    out
}

fn parse_locations(server_body: &str) -> Vec<NginxLocation> {
    let mut locations = Vec::new();
    for (header, body) in find_blocks(server_body, "location") {
        let path = header
            .strip_prefix("location ")
            .unwrap_or("/")
            .trim()
            .trim_end_matches('{')
            .trim()
            .to_string();
        let directives = parse_directives(&body);
        let proxy_pass = first_directive(&directives, "proxy_pass");
        let mut loc = NginxLocation {
            path,
            kind: "static".to_string(),
            proxy_pass: None,
            root: first_directive(&directives, "root"),
            alias: first_directive(&directives, "alias"),
            index: first_directive(&directives, "index"),
            try_files: first_directive(&directives, "try_files"),
            headers: BTreeMap::new(),
            extra: None,
        };
        if let Some(proxy) = proxy_pass {
            loc.kind = "proxy".to_string();
            loc.proxy_pass = Some(proxy);
        }
        for (key, value) in &directives {
            if key == "add_header" {
                let mut parts = value.splitn(2, char::is_whitespace);
                if let Some(name) = parts.next() {
                    let val = parts
                        .next()
                        .unwrap_or("")
                        .trim()
                        .trim_start_matches('"')
                        .trim_end_matches('"')
                        .trim_end_matches("always")
                        .trim()
                        .trim_matches('"');
                    loc.headers.insert(name.to_string(), val.to_string());
                }
            }
        }
        locations.push(loc);
    }
    locations
}

pub fn parse_server_blocks(text: &str) -> Vec<ParsedServer> {
    let mut out = Vec::new();
    for (_, body) in find_blocks(text, "server") {
        let directives = parse_directives(&body);
        let locations = parse_locations(&body);
        let proxy_pass = first_directive(&directives, "proxy_pass");
        let root = first_directive(&directives, "root");
        let mut headers = BTreeMap::new();
        for (key, value) in &directives {
            if key == "add_header" {
                let mut parts = value.splitn(2, char::is_whitespace);
                if let Some(name) = parts.next() {
                    let val = parts
                        .next()
                        .unwrap_or("")
                        .trim()
                        .trim_start_matches('"')
                        .trim_end_matches('"')
                        .trim_end_matches("always")
                        .trim()
                        .trim_matches('"');
                    headers.insert(name.to_string(), val.to_string());
                }
            }
        }
        let proxy_locs: Vec<&NginxLocation> =
            locations.iter().filter(|l| l.kind == "proxy").collect();
        let upstreams = if let Some(proxy) = &proxy_pass {
            vec![proxy.clone()]
        } else {
            proxy_locs
                .iter()
                .filter_map(|l| l.proxy_pass.clone())
                .collect()
        };
        let listen = parse_listen(&directives);
        out.push(ParsedServer {
            domain: first_directive(&directives, "server_name").unwrap_or_default(),
            listen: if listen.is_empty() {
                vec![if body.contains("ssl_certificate") {
                    443
                } else {
                    80
                }]
            } else {
                listen
            },
            root,
            index: first_directive(&directives, "index"),
            proxy_pass,
            locations,
            ssl: body.contains("ssl_certificate"),
            client_max_body_size: first_directive(&directives, "client_max_body_size"),
            headers,
        });
        let _ = upstreams;
    }
    out
}

fn site_from_parsed(first: &ParsedServer) -> (String, Vec<String>) {
    let has_root = first.root.is_some();
    let has_proxy_loc = first.locations.iter().any(|l| l.kind == "proxy");
    let mode = if has_root && has_proxy_loc {
        "mixed"
    } else if first.proxy_pass.is_some() || has_proxy_loc {
        "proxy"
    } else {
        "static"
    };
    let mut upstreams = Vec::new();
    if let Some(proxy) = &first.proxy_pass {
        upstreams.push(proxy.clone());
    }
    for loc in &first.locations {
        if loc.kind == "proxy" {
            if let Some(proxy) = &loc.proxy_pass {
                upstreams.push(proxy.clone());
            }
        }
    }
    (mode.to_string(), upstreams)
}

// ---------- 配置渲染 ----------

fn esc(value: &str) -> String {
    value.replace('\\', "\\\\").replace('"', "\\\"")
}

fn render_location(loc: &NginxLocation, out: &mut Vec<String>) {
    out.push(format!("    location {} {{", loc.path));
    if loc.kind == "proxy" {
        if let Some(proxy) = &loc.proxy_pass {
            out.push(format!("        proxy_pass {proxy};"));
        }
        out.push("        proxy_set_header Host $host;".to_string());
        out.push("        proxy_set_header X-Real-IP $remote_addr;".to_string());
        out.push(
            "        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;".to_string(),
        );
        out.push("        proxy_set_header X-Forwarded-Proto $scheme;".to_string());
    } else {
        if let Some(root) = &loc.root {
            out.push(format!("        root {root};"));
        }
        if let Some(alias) = &loc.alias {
            out.push(format!("        alias {alias};"));
        }
        if let Some(index) = &loc.index {
            out.push(format!("        index {index};"));
        }
        if let Some(try_files) = &loc.try_files {
            out.push(format!("        try_files {try_files};"));
        }
    }
    for (header, value) in &loc.headers {
        out.push(format!(
            "        add_header {header} \"{}\" always;",
            esc(value)
        ));
    }
    if let Some(extra) = &loc.extra {
        for line in extra.lines() {
            out.push(format!("        {line}"));
        }
    }
    out.push("    }".to_string());
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RenderResult {
    pub config_text: String,
    pub sites: Vec<Value>,
    pub site_texts: BTreeMap<String, String>,
}

pub fn render(plan: &Value, available: &Path) -> RenderResult {
    let cfg = plan.get("config").unwrap_or(&Value::Null);
    let sites = cfg.get("sites").and_then(Value::as_array);
    let now = now_iso();
    let mut blocks: Vec<String> = Vec::new();
    let mut meta: Vec<Value> = Vec::new();
    let mut site_texts = BTreeMap::new();

    for site_value in sites.into_iter().flatten() {
        let Ok(site) = serde_json::from_value::<NginxSite>(site_value.clone()) else {
            continue;
        };
        if site.name.is_empty() || site.domain.is_empty() {
            continue;
        }
        let mut upstream_block = String::new();
        let mut proxy_pass = String::new();
        if site.mode == "proxy" {
            let upstreams: Vec<String> = site
                .upstreams
                .iter()
                .map(|u| u.trim().to_string())
                .filter(|u| !u.is_empty())
                .collect();
            if upstreams.len() > 1 {
                let group = format!(
                    "knoshop_{}",
                    site.name
                        .to_lowercase()
                        .chars()
                        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                        .collect::<String>()
                );
                let mut servers = String::new();
                for upstream in &upstreams {
                    let addr = upstream.strip_prefix("http://").unwrap_or(upstream);
                    servers.push_str(&format!("    server {addr};\n"));
                }
                upstream_block = format!("upstream {group} {{\n{servers}}}\n\n");
                proxy_pass = format!("http://{group}");
            } else if let Some(first) = upstreams.first() {
                proxy_pass = first.clone();
            }
        }
        let mut lines = vec![
            format!(
                "# managed by knoshop: component=nginx site={} generated_at={}",
                site.name, now
            ),
            "server {".to_string(),
        ];
        let listen = if site.listen.is_empty() {
            vec![80, 443]
        } else {
            site.listen.clone()
        };
        for port in &listen {
            lines.push(format!("    listen {port};"));
        }
        lines.push(format!("    server_name {};", site.domain));
        lines.push(format!(
            "    client_max_body_size {};",
            site.client_max_body_size.as_deref().unwrap_or("10m")
        ));
        for (header, value) in &site.headers {
            lines.push(format!(
                "    add_header {header} \"{}\" always;",
                esc(value)
            ));
        }
        if let Some(_cert) = &site.ssl_cert_id {
            let cert_dir = format!("/etc/nginx/ssl/{}", site.domain);
            lines.push(format!("    ssl_certificate {cert_dir}/fullchain.pem;"));
            lines.push(format!("    ssl_certificate_key {cert_dir}/privkey.pem;"));
        }
        if !site.locations.is_empty() {
            if let Some(root) = &site.root {
                lines.push(format!("    root {root};"));
            }
            if let Some(index) = &site.index {
                lines.push(format!("    index {index};"));
            }
            for loc in &site.locations {
                render_location(loc, &mut lines);
            }
        } else if site.mode == "proxy" && !proxy_pass.is_empty() {
            lines.push("    location / {".to_string());
            lines.push(format!("        proxy_pass {proxy_pass};"));
            lines.push("        proxy_set_header Host $host;".to_string());
            lines.push("        proxy_set_header X-Real-IP $remote_addr;".to_string());
            lines.push(
                "        proxy_set_header X-Forwarded-For $proxy_add_x_forwarded_for;".to_string(),
            );
            lines.push("        proxy_set_header X-Forwarded-Proto $scheme;".to_string());
            lines.push("    }".to_string());
        } else {
            lines.push(format!(
                "    root {};",
                site.root.as_deref().unwrap_or("/var/www/html")
            ));
            lines.push(format!(
                "    index {};",
                site.index.as_deref().unwrap_or("index.html")
            ));
            lines.push("    location / {\n        try_files $uri $uri/ =404;\n    }".to_string());
        }
        if let Some(extra) = &site.extra {
            for line in extra.lines() {
                lines.push(format!("    {line}"));
            }
        }
        lines.push("}".to_string());
        let block = format!("{upstream_block}{}\n", lines.join("\n"));
        if site.ssl_cert_id.is_some() && site.ssl_only && listen.contains(&443) {
            blocks.push(format!(
                "server {{\n    listen 80;\n    server_name {};\n    return 301 https://$host$request_uri;\n}}",
                site.domain
            ));
        }
        blocks.push(block.clone());
        site_texts.insert(site.name.clone(), block);
        meta.push(json!({
            "name": site.name,
            "domain": site.domain,
            "enabled": site.enabled,
            "configPath": available.join(format!("knoshop-{}", site.name)).to_string_lossy(),
            "sslCertId": site.ssl_cert_id,
        }));
    }
    RenderResult {
        config_text: blocks.join("\n"),
        sites: meta,
        site_texts,
    }
}

// ---------- 扫描与导入 ----------

fn binary_exists(binary: &str) -> bool {
    let path = Path::new(binary);
    if path.is_absolute() {
        path.exists()
    } else {
        std::env::var("PATH")
            .unwrap_or_default()
            .split(':')
            .any(|dir| Path::new(dir).join(binary).exists())
    }
}

fn is_included(path: &Path, base: &str, enabled: &Path, confd: &Path) -> bool {
    if path.starts_with(confd) || path == confd {
        return true;
    }
    enabled.join(base).exists()
}

pub fn sha256_bytes(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

pub fn sha256_file(path: &Path) -> String {
    fs::read(path)
        .map(|data| sha256_bytes(&data))
        .unwrap_or_default()
}

pub fn site_name_from_file(base: &str) -> String {
    let name = base.strip_prefix("knoshop-").unwrap_or(base);
    name.strip_suffix(".conf").unwrap_or(name).to_string()
}

pub fn scan(paths: &NginxPaths) -> AgentResult<Value> {
    let mut entries = Vec::new();
    let mut texts = Vec::new();
    let mut seen = HashSet::new();
    let mut dirs: Vec<(&Path, ())> = vec![(&paths.available, ())];
    if paths.confd != paths.available {
        dirs.push((&paths.confd, ()));
    }
    for (dir, _) in dirs {
        let Ok(read_dir) = fs::read_dir(dir) else {
            continue;
        };
        let mut files: Vec<PathBuf> = read_dir
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|p| p.is_file())
            .collect();
        files.sort();
        for path in files {
            let base = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            if base.starts_with('.')
                || base.ends_with(".bak")
                || base.ends_with(".old")
                || !seen.insert(base.clone())
            {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let managed = base.starts_with("knoshop-");
            let name = site_name_from_file(&base);
            let parsed = parse_server_blocks(&text);
            let first = parsed.first();
            let (mode, upstreams) = first
                .map(site_from_parsed)
                .unwrap_or_else(|| ("static".to_string(), Vec::new()));
            entries.push(json!({
                "name": name,
                "file": base,
                "domain": first.map(|s| s.domain.as_str()).unwrap_or(""),
                "enabled": is_included(&path, &base, &paths.enabled, &paths.confd),
                "configPath": path.to_string_lossy(),
                "checksum": sha256_bytes(text.as_bytes()),
                "origin": if managed { "managed" } else { "external" },
                "mode": mode,
                "listen": first.map(|s| s.listen.clone()).unwrap_or_else(|| vec![80]),
                "root": first.and_then(|s| s.root.clone()).unwrap_or_default(),
                "index": first.and_then(|s| s.index.clone()).unwrap_or_default(),
                "upstreams": upstreams,
                "locations": first.map(|s| s.locations.clone()).unwrap_or_default(),
                "ssl": first.map(|s| s.ssl).unwrap_or(false),
                "importable": !managed,
            }));
            texts.push(text);
        }
    }
    Ok(json!({
        "installed": binary_exists(&paths.binary),
        "sites": entries,
        "configText": texts.join("\n"),
    }))
}

pub fn find_import_file(base: &str, paths: &NginxPaths) -> AgentResult<PathBuf> {
    if base.is_empty() || base.contains('/') || base.contains('\\') || base == "." || base == ".." {
        return Err(AgentError::new("invalid_param", "非法站点文件名"));
    }
    for dir in [&paths.available, &paths.enabled, &paths.confd] {
        let candidate = dir.join(base);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    Err(AgentError::new(
        "not_found",
        format!("站点文件不存在：{base}"),
    ))
}

pub fn import_site(path: &Path) -> AgentResult<Value> {
    let base = path
        .file_name()
        .ok_or_else(|| AgentError::new("invalid_param", "缺少文件名"))?
        .to_string_lossy()
        .to_string();
    let text = fs::read_to_string(path)
        .map_err(|e| AgentError::new("io_error", format!("读取 {}: {e}", path.display())))?;
    let parsed = parse_server_blocks(&text);
    let first = parsed.first();
    let root = first.and_then(|s| s.root.clone());
    let mut proxy = first.and_then(|s| s.proxy_pass.clone());
    let locations = first
        .map(|s| {
            s.locations
                .iter()
                .map(|loc| {
                    let mut value = serde_json::to_value(loc).unwrap_or(Value::Null);
                    if proxy.is_none() {
                        if let Some(p) = &loc.proxy_pass {
                            proxy = Some(p.clone());
                        }
                    }
                    if let Some(map) = value.as_object_mut() {
                        map.remove("headers");
                        map.remove("extra");
                    }
                    value
                })
                .collect::<Vec<Value>>()
        })
        .unwrap_or_default();
    let has_proxy_loc = locations.iter().any(|l| {
        l.get("type")
            .and_then(Value::as_str)
            .map(|t| t == "proxy")
            .unwrap_or(false)
    });
    let mode = if root.is_some() && has_proxy_loc {
        "mixed"
    } else if proxy.is_some() {
        "proxy"
    } else {
        "static"
    };
    let site = json!({
        "name": site_name_from_file(&base),
        "domain": first.map(|s| s.domain.as_str()).unwrap_or(""),
        "listen": first.map(|s| s.listen.clone()).unwrap_or_else(|| vec![80]),
        "mode": mode,
        "root": root.unwrap_or_else(|| "/var/www/html".to_string()),
        "index": first.and_then(|s| s.index.clone()).unwrap_or_else(|| "index.html".to_string()),
        "upstreams": proxy.map(|p| vec![p]).unwrap_or_default(),
        "locations": locations,
        "clientMaxBodySize": first.and_then(|s| s.client_max_body_size.clone())
            .unwrap_or_else(|| "10m".to_string()),
        "sslOnly": text.contains("return 301 https://"),
        "enabled": true,
        "importSource": path.to_string_lossy(),
    });
    Ok(json!({
        "installed": true,
        "sites": [site],
        "importSource": path.to_string_lossy(),
        "configText": text,
    }))
}

// ---------- 配置生效与回滚 ----------

struct Change {
    path: PathBuf,
    backup: Option<PathBuf>,
    link: Option<PathBuf>,
    enabled: bool,
}

#[cfg(unix)]
fn create_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    std::os::unix::fs::symlink(target, link)
}

#[cfg(not(unix))]
fn create_symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    // 仅 Windows 本机单测使用：Linux 目标机始终走 unix 分支建立真实软链。
    fs::copy(target, link).map(|_| ())
}

fn restore_changes(changes: &[Change]) {
    for change in changes.iter().rev() {
        if let Some(backup) = &change.backup {
            if backup.exists() {
                let _ = fs::copy(backup, &change.path);
            } else {
                let _ = fs::remove_file(&change.path);
            }
        } else {
            let _ = fs::remove_file(&change.path);
        }
        if let Some(link) = &change.link {
            if change.enabled && change.path.exists() {
                let _ = create_symlink(&change.path, link).or_else(|_| {
                    let _ = fs::remove_file(link);
                    create_symlink(&change.path, link)
                });
            } else {
                let _ = fs::remove_file(link);
            }
        }
    }
}

pub fn backup_timestamp() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64;
    // 纯 Rust 时间格式化：YYYYMMDDTHHMMSSZ
    let days = secs / 86400;
    let rem = secs % 86400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let mut year = 1970i64 + days / 365;
    let mut doy = days % 365;
    loop {
        let leap = (year % 4 == 0 && year % 100 != 0) || year % 400 == 0;
        let len = if leap { 366 } else { 365 };
        if doy < len {
            break;
        }
        doy -= len;
        year += 1;
    }
    let month_days: [i64; 12] = [31, 28, 31, 30, 31, 30, 31, 31, 30, 31, 30, 31];
    let mut month = 1;
    for (idx, len) in month_days.iter().enumerate() {
        let mut d = *len;
        if idx == 1 && ((year % 4 == 0 && year % 100 != 0) || year % 400 == 0) {
            d += 1;
        }
        if doy < d {
            break;
        }
        doy -= d;
        month += 1;
    }
    format!(
        "{year:04}{month:02}{:02}T{hour:02}{min:02}{sec:02}Z",
        doy + 1
    )
}

pub fn nginx_check(binary: &str, reload: bool) -> Result<(), String> {
    let test = Command::new(binary)
        .arg("-t")
        .output()
        .map_err(|e| format!("执行 {binary} -t 失败: {e}"))?;
    if !test.status.success() {
        return Err(format!(
            "nginx -t 校验失败: {}",
            String::from_utf8_lossy(&test.stderr).trim()
        ));
    }
    if reload {
        let res = Command::new(binary)
            .args(["-s", "reload"])
            .output()
            .map_err(|e| format!("执行 {binary} -s reload 失败: {e}"))?;
        if !res.status.success() {
            return Err(format!(
                "nginx reload 失败: {}",
                String::from_utf8_lossy(&res.stderr).trim()
            ));
        }
    }
    Ok(())
}

pub fn nginx_version(binary: &str) -> String {
    Command::new(binary)
        .arg("-v")
        .output()
        .ok()
        .map(|out| {
            let text = String::from_utf8_lossy(&out.stderr);
            text.lines()
                .next()
                .unwrap_or("")
                .split("nginx/")
                .nth(1)
                .unwrap_or("")
                .split_whitespace()
                .next()
                .unwrap_or("")
                .to_string()
        })
        .unwrap_or_default()
}

pub fn configure<W: std::io::Write>(
    plan: &Value,
    paths: &NginxPaths,
    emitter: &mut Emitter<W>,
) -> AgentResult<Value> {
    let rendered = render(plan, &paths.available);
    let backup_root = paths
        .state_dir
        .join("components/nginx/backups")
        .join(backup_timestamp());
    fs::create_dir_all(&backup_root)?;

    // 冲突检测：托管文件被手工修改时拒绝覆盖（exit 3）
    let prev_files = plan
        .get("prevFiles")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    for item in &prev_files {
        let path = PathBuf::from(item.get("path").and_then(Value::as_str).unwrap_or(""));
        let checksum = item.get("checksum").and_then(Value::as_str).unwrap_or("");
        if path.exists() && !checksum.is_empty() && sha256_file(&path) != checksum {
            return Err(AgentError::new(
                "conflict",
                format!(
                    "托管文件已被手工修改（{}），拒绝覆盖；请先 diff 确认。",
                    path.display()
                ),
            ));
        }
    }

    let mut changes: Vec<Change> = Vec::new();
    let mut files_json = Vec::new();
    let total = rendered.sites.len().max(1);
    emitter.step_begin("nginx-apply", "写入 nginx 站点配置")?;

    for (idx, site_meta) in rendered.sites.iter().enumerate() {
        let name = site_meta.get("name").and_then(Value::as_str).unwrap_or("");
        let target = PathBuf::from(
            site_meta
                .get("configPath")
                .and_then(Value::as_str)
                .unwrap_or(""),
        );
        let enabled = site_meta
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        if name.is_empty() || target.as_os_str().is_empty() {
            continue;
        }
        let Some(text) = rendered.site_texts.get(name) else {
            continue;
        };
        let backup = backup_root.join(format!("knoshop-{name}"));
        let had_file = target.exists();
        if had_file {
            fs::copy(&target, &backup)?;
        }
        let link = paths.enabled.join(format!("knoshop-{name}"));
        let had_link = link.exists() || link.symlink_metadata().is_ok();
        let link_target = fs::read_link(&link).ok();
        changes.push(Change {
            path: target.clone(),
            backup: if had_file { Some(backup.clone()) } else { None },
            link: Some(link.clone()),
            enabled: had_link,
        });
        emitter.rollback(format!("file|{}|{}", target.display(), backup.display()))?;

        fs::create_dir_all(target.parent().unwrap_or(Path::new("/")))?;
        let tmp = target.with_extension(format!("tmp.{name}"));
        fs::write(&tmp, text)?;
        fs::rename(&tmp, &target)?;
        fs::create_dir_all(&paths.enabled)?;
        if enabled {
            let _ = fs::remove_file(&link);
            create_symlink(&target, &link)?;
        } else {
            let _ = fs::remove_file(&link);
        }
        let _ = link_target;
        files_json.push(json!({
            "path": target.to_string_lossy(),
            "checksum": sha256_file(&target),
            "backupPath": if had_file { backup.to_string_lossy().into_owned() } else { String::new() },
            "linkPath": link.to_string_lossy(),
            "enabled": enabled,
        }));
        emitter.configure(
            "nginx",
            "site",
            &target.to_string_lossy(),
            "applied",
            None,
            Some(name.to_string()),
        )?;
        emitter.progress(
            (((idx + 1) * 100) / total) as u8,
            format!("已写入站点 {name}"),
            Some((idx + 1) as u64),
            Some(total as u64),
        )?;
    }

    // 删除已从配置中移除的托管站点
    let target_strings: HashSet<String> = files_json
        .iter()
        .filter_map(|f| f.get("path").and_then(Value::as_str).map(str::to_string))
        .collect();
    for item in &prev_files {
        let path = PathBuf::from(item.get("path").and_then(Value::as_str).unwrap_or(""));
        let Some(name) = path
            .file_name()
            .and_then(|n| n.to_str())
            .and_then(|n| n.strip_prefix("knoshop-"))
        else {
            continue;
        };
        let path_str = path.to_string_lossy().to_string();
        if target_strings.contains(&path_str) || !path.exists() {
            continue;
        }
        let backup = backup_root.join(format!("knoshop-{name}"));
        let link = paths.enabled.join(format!("knoshop-{name}"));
        let had_link = link.exists() || link.symlink_metadata().is_ok();
        fs::copy(&path, &backup)?;
        changes.push(Change {
            path: path.clone(),
            backup: Some(backup.clone()),
            link: Some(link.clone()),
            enabled: had_link,
        });
        emitter.rollback(format!("file|{}|{}", path.display(), backup.display()))?;
        fs::remove_file(&path)?;
        let _ = fs::remove_file(&link);
    }

    // 接管导入源：备份后移除，避免同一 server_name 重复定义
    let import_sources = cfg_import_sources(plan);
    for source in import_sources {
        let base = Path::new(&source)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        if base.is_empty()
            || !base
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
            || base.starts_with("knoshop-")
        {
            continue;
        }
        let Some(found) = [&paths.available, &paths.enabled, &paths.confd]
            .into_iter()
            .find_map(|dir| dir.join(base).is_file().then(|| dir.join(base)))
        else {
            continue;
        };
        if target_strings.contains(&found.to_string_lossy().to_string()) {
            continue;
        }
        let backup = backup_root.join(format!("import-{base}"));
        fs::copy(&found, &backup)?;
        changes.push(Change {
            path: found.clone(),
            backup: Some(backup.clone()),
            link: None,
            enabled: false,
        });
        emitter.rollback(format!("file|{}|{}", found.display(), backup.display()))?;
        fs::remove_file(&found)?;
        emitter.configure(
            "nginx",
            "import-takeover",
            &found.to_string_lossy(),
            "removed",
            None,
            Some(backup.to_string_lossy().to_string()),
        )?;
        files_json.push(json!({
            "path": found.to_string_lossy(),
            "checksum": "",
            "backupPath": backup.to_string_lossy(),
            "linkPath": "",
            "enabled": false,
        }));
    }

    if let Err(error) = nginx_check(&paths.binary, true) {
        restore_changes(&changes);
        emitter.warn(format!("{error}，已回滚"))?;
        emitter.step_end("nginx-apply", "failed")?;
        return Err(AgentError::new("nginx_check_failed", error));
    }
    emitter.step_end("nginx-apply", "ok")?;
    Ok(json!({
        "installed": true,
        "version": nginx_version(&paths.binary),
        "path": paths.binary,
        "running": true,
        "detail": "nginx 站点配置已应用",
        "sites": rendered.sites,
        "files": files_json,
    }))
}

fn cfg_import_sources(plan: &Value) -> Vec<String> {
    plan.get("config")
        .and_then(|c| c.get("importSources"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

pub fn rollback<W: std::io::Write>(
    plan: &Value,
    paths: &NginxPaths,
    emitter: &mut Emitter<W>,
) -> AgentResult<Value> {
    let backups = plan
        .get("backupFiles")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let mut changes = Vec::new();
    for item in &backups {
        let path = PathBuf::from(item.get("path").and_then(Value::as_str).unwrap_or(""));
        let backup = PathBuf::from(item.get("backupPath").and_then(Value::as_str).unwrap_or(""));
        let link = item
            .get("linkPath")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(PathBuf::from);
        let enabled = item
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if path.as_os_str().is_empty() {
            continue;
        }
        emitter.rollback(format!("file|{}|{}", path.display(), backup.display()))?;
        changes.push(Change {
            path,
            backup: if backup.is_file() { Some(backup) } else { None },
            link,
            enabled,
        });
    }
    restore_changes(&changes);
    nginx_check(&paths.binary, true)
        .map_err(|error| AgentError::new("nginx_rollback_failed", error))?;
    emitter.configure(
        "nginx",
        "rollback",
        &paths.available.to_string_lossy(),
        "restored",
        None,
        None,
    )?;
    Ok(json!({
        "installed": true,
        "version": nginx_version(&paths.binary),
        "path": paths.binary,
        "running": true,
        "detail": "nginx 站点配置已回滚",
        "files": backups,
    }))
}

pub fn site_action<W: std::io::Write>(
    action: &str,
    site: &str,
    paths: &NginxPaths,
    emitter: &mut Emitter<W>,
) -> AgentResult<Value> {
    if site.is_empty()
        || !site
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
    {
        return Err(AgentError::new("invalid_param", "非法站点名称"));
    }
    let target = paths.available.join(format!("knoshop-{site}"));
    let link = paths.enabled.join(format!("knoshop-{site}"));
    match action {
        "enable-site" => {
            if !target.is_file() {
                return Err(AgentError::new("not_found", format!("站点不存在：{site}")));
            }
            fs::create_dir_all(&paths.enabled)?;
            let _ = fs::remove_file(&link);
            create_symlink(&target, &link)?;
            nginx_check(&paths.binary, true)
                .map_err(|e| AgentError::new("nginx_check_failed", e))?;
        }
        "disable-site" => {
            let _ = fs::remove_file(&link);
            nginx_check(&paths.binary, false)
                .map_err(|e| AgentError::new("nginx_check_failed", e))?;
        }
        "delete-site" => {
            if !target.is_file() {
                return Err(AgentError::new("not_found", format!("站点不存在：{site}")));
            }
            let first_line = fs::read_to_string(&target)?
                .lines()
                .next()
                .unwrap_or("")
                .to_string();
            if !first_line.contains("managed by knoshop") {
                return Err(AgentError::new("forbidden", "仅可删除 knoshop 托管站点"));
            }
            let backup_root = paths
                .state_dir
                .join("components/nginx/backups")
                .join(backup_timestamp());
            fs::create_dir_all(&backup_root)?;
            let backup = backup_root.join(format!("knoshop-{site}"));
            fs::copy(&target, &backup)?;
            emitter.rollback(format!("file|{}|{}", target.display(), backup.display()))?;
            fs::remove_file(&target)?;
            let _ = fs::remove_file(&link);
            nginx_check(&paths.binary, false)
                .map_err(|e| AgentError::new("nginx_check_failed", e))?;
        }
        _ => {
            return Err(AgentError::new(
                "invalid_action",
                format!("未知站点动作：{action}"),
            ))
        }
    }
    let mut result = scan(paths)?;
    if let Some(map) = result.as_object_mut() {
        map.insert("detail".into(), json!("nginx 站点状态已刷新"));
        map.insert("path".into(), json!(paths.binary));
        map.insert("version".into(), json!(nginx_version(&paths.binary)));
    }
    Ok(result)
}

pub fn probe<W: std::io::Write>(
    paths: &NginxPaths,
    emitter: &mut Emitter<W>,
) -> AgentResult<Value> {
    emitter.step_begin("nginx-probe", "探测 nginx 站点")?;
    let mut result = scan(paths)?;
    let installed = result
        .get("installed")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let sites = result
        .get("sites")
        .and_then(Value::as_array)
        .map(|a| a.len())
        .unwrap_or(0);
    emitter.progress(
        100,
        "nginx 站点扫描完成",
        Some(sites as u64),
        Some(sites as u64),
    )?;
    emitter.step_end("nginx-probe", if installed { "ok" } else { "skip" })?;
    if let Some(map) = result.as_object_mut() {
        map.insert("version".into(), json!(nginx_version(&paths.binary)));
        map.insert("path".into(), json!(paths.binary));
        map.insert("running".into(), json!(installed));
        map.insert("detail".into(), json!("nginx 站点状态已刷新"));
    }
    Ok(result)
}

fn now_iso() -> String {
    // 供渲染头注释使用；目标机无 chrono 依赖，用 Unix 秒即可满足标记需求。
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    format!("epoch-{secs}")
}

pub fn load_plan(path: &str) -> AgentResult<Value> {
    let text = fs::read_to_string(path)
        .map_err(|e| AgentError::new("io_error", format!("读取计划文件 {path} 失败: {e}")))?;
    serde_json::from_str(&text)
        .map_err(|e| AgentError::new("json_error", format!("解析计划文件 {path} 失败: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIXED: &str = r#"
server {
    listen 8000;
    gzip on;
    root /app/poffer-backend-web;
    location / {
        try_files $uri $uri/index.html /index.html;
    }
    location /api {
        proxy_pass http://127.0.0.1:8030;
        proxy_set_header Host $http_host;
    }
}
"#;

    #[test]
    fn parses_mixed_server_and_locations() {
        let parsed = parse_server_blocks(MIXED);
        assert_eq!(parsed.len(), 1);
        let server = &parsed[0];
        assert_eq!(server.listen, vec![8000]);
        assert_eq!(server.root.as_deref(), Some("/app/poffer-backend-web"));
        assert_eq!(server.locations.len(), 2);
        assert_eq!(
            server.locations[0].try_files.as_deref(),
            Some("$uri $uri/index.html /index.html")
        );
        assert_eq!(
            server.locations[1].proxy_pass.as_deref(),
            Some("http://127.0.0.1:8030")
        );
        let (mode, upstreams) = site_from_parsed(server);
        assert_eq!(mode, "mixed");
        assert!(upstreams.contains(&"http://127.0.0.1:8030".to_string()));
    }

    #[test]
    fn imports_mixed_site_to_v2_draft() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("knoshop-agent-import-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("poffer.conf");
        fs::write(&path, MIXED).unwrap();
        let value = import_site(&path).unwrap();
        let site = &value["sites"][0];
        assert_eq!(site["name"], "poffer");
        assert_eq!(site["mode"], "mixed");
        assert_eq!(site["listen"][0], 8000);
        assert_eq!(site["locations"].as_array().unwrap().len(), 2);
        assert_eq!(site["importSource"], path.to_string_lossy().as_ref());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn renders_mixed_and_proxy_sites() {
        let plan = json!({
            "config": {
                "sites": [
                    {
                        "name": "web",
                        "domain": "example.com",
                        "mode": "mixed",
                        "listen": [8000],
                        "root": "/app/web",
                        "index": "index.html",
                        "locations": [
                            {"path": "/", "type": "static", "tryFiles": "$uri $uri/index.html /index.html"},
                            {"path": "/api", "type": "proxy", "proxyPass": "http://127.0.0.1:8030"}
                        ]
                    },
                    {
                        "name": "upstreams",
                        "domain": "api.example.com",
                        "mode": "proxy",
                        "listen": [80],
                        "upstreams": ["http://127.0.0.1:8081", "http://127.0.0.1:8082"]
                    }
                ]
            }
        });
        let result = render(&plan, Path::new("/etc/nginx/sites-available"));
        let web = result.site_texts.get("web").unwrap();
        assert!(web.contains("root /app/web;"));
        assert!(web.contains("try_files $uri $uri/index.html /index.html;"));
        assert!(web.contains("proxy_pass http://127.0.0.1:8030;"));
        let lb = result.site_texts.get("upstreams").unwrap();
        assert!(lb.contains("upstream knoshop_upstreams {"));
        assert!(lb.contains("proxy_pass http://knoshop_upstreams;"));
    }

    #[test]
    fn scans_available_and_confd_without_duplicates() {
        let mut base = std::env::temp_dir();
        base.push(format!("knoshop-agent-scan-{}", std::process::id()));
        let available = base.join("sites-available");
        let enabled = base.join("sites-enabled");
        let confd = base.join("conf.d");
        fs::create_dir_all(&available).unwrap();
        fs::create_dir_all(&enabled).unwrap();
        fs::create_dir_all(&confd).unwrap();
        fs::write(available.join("knoshop-web"), MIXED).unwrap();
        fs::write(confd.join("external.conf"), MIXED).unwrap();
        let paths = NginxPaths {
            available: available.clone(),
            enabled,
            confd: confd.clone(),
            binary: "nginx".to_string(),
            state_dir: base.join("state"),
        };
        let result = scan(&paths).unwrap();
        let sites = result["sites"].as_array().unwrap();
        assert_eq!(sites.len(), 2);
        assert_eq!(sites[0]["origin"], "managed");
        assert_eq!(sites[0]["importable"], false);
        assert_eq!(sites[1]["origin"], "external");
        assert_eq!(sites[1]["importable"], true);
        assert_eq!(sites[1]["mode"], "mixed");
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn configures_and_rolls_back_without_python() {
        let mut base = std::env::temp_dir();
        base.push(format!("knoshop-agent-configure-{}", std::process::id()));
        let available = base.join("sites-available");
        let enabled = base.join("sites-enabled");
        fs::create_dir_all(&available).unwrap();
        fs::create_dir_all(&enabled).unwrap();
        #[cfg(unix)]
        let fake_nginx = {
            let path = base.join("nginx");
            fs::write(&path, "#!/bin/sh\nexit 0\n").unwrap();
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            path
        };
        #[cfg(windows)]
        let fake_nginx = {
            let path = base.join("nginx.bat");
            fs::write(&path, "@echo off\r\nexit /b 0\r\n").unwrap();
            path
        };
        let paths = NginxPaths {
            available: available.clone(),
            enabled: enabled.clone(),
            confd: base.join("conf.d"),
            binary: fake_nginx.to_string_lossy().to_string(),
            state_dir: base.join("state"),
        };
        let plan = json!({
            "config": {
                "sites": [{
                    "name": "demo",
                    "domain": "localhost",
                    "mode": "mixed",
                    "listen": [8100],
                    "root": "/app/demo",
                    "locations": [
                        {"path": "/", "type": "static", "tryFiles": "$uri /index.html"},
                        {"path": "/api", "type": "proxy", "proxyPass": "http://127.0.0.1:9000"}
                    ]
                }]
            }
        });
        let mut buf = Vec::new();
        let mut emitter = Emitter::new(&mut buf);
        let result = configure(&plan, &paths, &mut emitter).unwrap();
        assert_eq!(result["files"].as_array().unwrap().len(), 1);
        assert!(available.join("knoshop-demo").is_file());
        assert!(enabled.join("knoshop-demo").exists());
        let output = String::from_utf8(buf).unwrap();
        assert!(output.contains("\"kind\":\"progress\""));
        assert!(output.contains("\"kind\":\"configure\""));
        assert!(output.contains("\"kind\":\"rollback\""));

        let mut buf2 = Vec::new();
        let mut emitter2 = Emitter::new(&mut buf2);
        let rollback_plan = json!({"backupFiles": result["files"]});
        let rolled = rollback(&rollback_plan, &paths, &mut emitter2).unwrap();
        assert_eq!(rolled["detail"], "nginx 站点配置已回滚");
        assert!(!available.join("knoshop-demo").exists());
        let _ = fs::remove_dir_all(&base);
    }
}
