//! 应用部署相关纯逻辑：已有部署探测、Gradle 发行包预取/校验、依赖与构建判断。
//!
//! 全部用 Rust 实现，替代 deploy_probe.rs 的 Python heredoc 与 app.sh 中的
//! Python zip/md5 片段；统一输出 AgentEvent 与结构化 JSON。

use crate::agent::nginx::{parse_server_blocks, site_name_from_file};
use crate::agent::protocol::{AgentError, AgentResult, Emitter};
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

fn normalize_repo(value: &str) -> String {
    let value = value.trim().trim_end_matches('/');
    let value = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))
        .unwrap_or(value);
    let value = match value.split_once('@') {
        Some((_, rest)) if !rest.contains('/') || value.find('@') < value.find('/') => rest,
        _ => value,
    };
    value
        .strip_suffix(".git")
        .unwrap_or(value)
        .trim_end_matches('/')
        .to_ascii_lowercase()
}

fn git_config_urls(path: &Path) -> Vec<String> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    text.lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("url")?.trim_start();
            let rest = rest.strip_prefix('=')?.trim();
            Some(normalize_repo(rest))
        })
        .collect()
}

/// 与旧版 PROBE_PY 等价：扫描常见代码目录 + nginx 站点，按匹配度返回接管线索。
pub fn probe_existing(repo: &str) -> AgentResult<Value> {
    let target = normalize_repo(repo);
    let name = target.rsplit('/').next().unwrap_or("");
    let mut code_path = String::new();
    let mut name_match_path = String::new();

    for root in ["/app", "/srv", "/opt", "/var/www", "/data", "/www", "/home"] {
        let base = Path::new(root);
        if !base.is_dir() {
            continue;
        }
        for depth in 1..=3 {
            let Ok(entries) = fs::read_dir(base) else {
                continue;
            };
            let mut candidates: Vec<PathBuf> = entries
                .filter_map(|e| e.ok().map(|e| e.path()))
                .filter(|p| p.is_dir())
                .collect();
            for _ in 1..depth {
                let mut next = Vec::new();
                for dir in candidates {
                    if let Ok(sub) = fs::read_dir(&dir) {
                        next.extend(
                            sub.filter_map(|e| e.ok().map(|e| e.path()))
                                .filter(|p| p.is_dir()),
                        );
                    }
                }
                candidates = next;
            }
            for path in candidates {
                let cfg = path.join(".git/config");
                if !cfg.is_file() {
                    continue;
                }
                let urls = git_config_urls(&cfg);
                if code_path.is_empty() && urls.contains(&target) {
                    code_path = path.to_string_lossy().to_string();
                }
                if name_match_path.is_empty()
                    && path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.eq_ignore_ascii_case(name))
                        .unwrap_or(false)
                {
                    name_match_path = path.to_string_lossy().to_string();
                }
            }
        }
    }
    if code_path.is_empty() {
        code_path = name_match_path;
    }

    #[derive(Clone)]
    struct SiteScore {
        path: String,
        file: String,
        root: String,
        domain: String,
        listen: Vec<u16>,
        app_port: Option<u16>,
        score: i32,
    }
    let mut sites: Vec<SiteScore> = Vec::new();
    for dir in [
        "/etc/nginx/sites-available",
        "/etc/nginx/conf.d",
        "/etc/nginx/sites-enabled",
    ] {
        let base = Path::new(dir);
        let Ok(entries) = fs::read_dir(base) else {
            continue;
        };
        let mut files: Vec<PathBuf> = entries
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_file() && !p.is_symlink())
            .collect();
        files.sort();
        for path in files {
            let file = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .to_string();
            if file.starts_with('.') || file.ends_with(".bak") || file.ends_with(".old") {
                continue;
            }
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let Some(server) = parse_server_blocks(&text).into_iter().next() else {
                continue;
            };
            let mut score = 0;
            let file_lower = file.to_ascii_lowercase();
            let text_lower = text.to_ascii_lowercase();
            if let Some(root) = &server.root {
                if !code_path.is_empty()
                    && (root == &code_path
                        || root.starts_with(&format!("{}/", code_path.trim_end_matches('/'))))
                {
                    score += 10;
                }
            }
            if !name.is_empty() && (file_lower.contains(name) || text_lower.contains(name)) {
                score += 5;
            }
            if !code_path.is_empty() {
                if let Some(basename) = Path::new(&code_path).file_name().and_then(|n| n.to_str()) {
                    if text_lower.contains(&basename.to_ascii_lowercase()) {
                        score += 5;
                    }
                }
            }
            if site_name_from_file(&file).starts_with("knoshop-") {
                score += 2;
            }
            if score == 0 {
                continue;
            }
            let mut proxy_ports = Vec::new();
            let mut api_port = None;
            for loc in &server.locations {
                if loc.kind != "proxy" {
                    continue;
                }
                if let Some(proxy) = &loc.proxy_pass {
                    if let Some(port) = port_from_proxy(proxy) {
                        proxy_ports.push(port);
                        if loc.path.starts_with("/api") {
                            api_port = Some(port);
                        }
                    }
                }
            }
            sites.push(SiteScore {
                path: path.to_string_lossy().to_string(),
                file,
                root: server.root.clone().unwrap_or_default(),
                domain: server.domain.clone(),
                listen: server.listen.clone(),
                app_port: api_port.or_else(|| proxy_ports.first().copied()),
                score,
            });
        }
    }
    sites.sort_by(|a, b| b.score.cmp(&a.score));
    let best = sites.first();
    let app_home = best
        .and_then(|s| {
            if s.root.is_empty() {
                None
            } else {
                Some(s.root.clone())
            }
        })
        .or_else(|| {
            if !code_path.is_empty() && Path::new(&code_path).join("index.html").is_file() {
                Some(code_path.clone())
            } else {
                None
            }
        });
    Ok(json!({
        "codePath": if code_path.is_empty() { Value::Null } else { json!(code_path) },
        "appHome": app_home,
        "nginxSite": best.map(|s| json!(s.file)).unwrap_or(Value::Null),
        "nginxConfigPath": best.map(|s| json!(s.path)).unwrap_or(Value::Null),
        "domain": best.filter(|s| !s.domain.is_empty()).map(|s| json!(s.domain)).unwrap_or(Value::Null),
        "listen": best.map(|s| json!(s.listen)).unwrap_or_else(|| json!([])),
        "appPort": best.and_then(|s| s.app_port),
        "root": best.filter(|s| !s.root.is_empty()).map(|s| json!(s.root)).unwrap_or(Value::Null),
    }))
}

fn port_from_proxy(proxy: &str) -> Option<u16> {
    let after_host = proxy.split("://").nth(1).unwrap_or(proxy);
    let host_port = after_host.split('/').next().unwrap_or(after_host);
    host_port
        .rsplit_once(':')
        .and_then(|(_, port)| port.parse().ok())
}

/// 校验 zip 结构：EOCD 签名 + 中央目录范围 + 各条目本地头签名，
/// 足以识别反爬 HTML 挑战页与截断下载（无需外部 python zipfile）。
pub fn zip_valid(path: &Path) -> bool {
    let Ok(data) = fs::read(path) else {
        return false;
    };
    if data.len() < 22 {
        return false;
    }
    let eocd_pos = (data.len().saturating_sub(65557)..data.len().saturating_sub(21))
        .rev()
        .find(|&i| data[i..i + 4] == *b"PK\x05\x06");
    let Some(eocd) = eocd_pos else {
        return false;
    };
    let read_u16 = |off: usize| u16::from_le_bytes([data[off], data[off + 1]]);
    let read_u32 = |off: usize| {
        u32::from_le_bytes([data[off], data[off + 1], data[off + 2], data[off + 3]]) as usize
    };
    let entries = read_u16(eocd + 10) as usize;
    let cd_size = read_u32(eocd + 12);
    let cd_offset = read_u32(eocd + 16);
    if cd_offset + cd_size > eocd || entries == 0 {
        return false;
    }
    let mut cursor = cd_offset;
    for _ in 0..entries {
        if cursor + 46 > eocd || data[cursor..cursor + 4] != *b"PK\x01\x02" {
            return false;
        }
        let name_len = read_u16(cursor + 28) as usize;
        let extra_len = read_u16(cursor + 30) as usize;
        let comment_len = read_u16(cursor + 32) as usize;
        let local_offset = read_u32(cursor + 42);
        if local_offset + 30 > cd_offset || data[local_offset..local_offset + 4] != *b"PK\x03\x04" {
            return false;
        }
        cursor += 46 + name_len + extra_len + comment_len;
    }
    true
}

/// Gradle PathAssembler 缓存目录名：MD5(url) 大整数转 base36。
pub fn gradle_cache_hash(url: &str) -> String {
    let digest = md5::compute(url.as_bytes());
    let mut n = u128::from_be_bytes(digest.0);
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut out = String::new();
    while n > 0 {
        out.insert(0, DIGITS[(n % 36) as usize] as char);
        n /= 36;
    }
    if out.is_empty() {
        "0".to_string()
    } else {
        out
    }
}

fn gradle_home() -> PathBuf {
    if let Ok(home) = std::env::var("GRADLE_USER_HOME") {
        if !home.is_empty() {
            return PathBuf::from(home);
        }
    }
    PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/root".to_string())).join(".gradle")
}

pub fn gradle_clean_corrupt_cache<W: Write>(emitter: &mut Emitter<W>) -> AgentResult<Vec<String>> {
    let root = gradle_home().join("wrapper/dists");
    if !root.is_dir() {
        return Ok(Vec::new());
    }
    let mut cleaned = Vec::new();
    let dists: Vec<PathBuf> = fs::read_dir(&root)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_dir())
        .collect();
    for dist in dists {
        let hashes: Vec<PathBuf> = fs::read_dir(&dist)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|e| e.ok().map(|e| e.path()))
            .filter(|p| p.is_dir())
            .collect();
        for hash_dir in hashes {
            let Ok(entries) = fs::read_dir(&hash_dir) else {
                continue;
            };
            for entry in entries.filter_map(|e| e.ok()) {
                let path = entry.path();
                if path.extension().and_then(|e| e.to_str()) != Some("zip") {
                    continue;
                }
                let size = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                if size >= 1_048_576 && zip_valid(&path) {
                    continue;
                }
                let _ = fs::remove_file(&path);
                let _ = fs::remove_file(path.with_extension("part"));
                let _ = fs::remove_file(path.with_extension("lck"));
                let msg = format!(
                    "清理损坏的 Gradle 发行包缓存: {} ({} bytes)",
                    path.display(),
                    size
                );
                emitter.warn(&msg)?;
                cleaned.push(path.to_string_lossy().to_string());
            }
        }
    }
    Ok(cleaned)
}

pub fn gradle_prepare<W: Write>(code_dir: &Path, emitter: &mut Emitter<W>) -> AgentResult<Value> {
    let props = code_dir.join("gradle/wrapper/gradle-wrapper.properties");
    if !props.is_file() {
        return Ok(json!({"ok": true, "skipped": true, "reason": "no gradle-wrapper.properties"}));
    }
    let text = fs::read_to_string(&props)?;
    let Some(url) = text
        .lines()
        .rev()
        .find_map(|line| line.trim().strip_prefix("distributionUrl="))
        .map(|v| v.trim().replace("\\:", ":"))
        .filter(|v| !v.is_empty())
    else {
        return Ok(json!({"ok": true, "skipped": true, "reason": "empty distributionUrl"}));
    };
    let zip_name = url.rsplit('/').next().unwrap_or("gradle.zip");
    let dist_name = zip_name.strip_suffix(".zip").unwrap_or(zip_name);
    let target = gradle_home()
        .join("wrapper/dists")
        .join(dist_name)
        .join(gradle_cache_hash(&url))
        .join(zip_name);
    if target.is_file()
        && fs::metadata(&target).map(|m| m.len()).unwrap_or(0) >= 1_048_576
        && zip_valid(&target)
    {
        return Ok(json!({"ok": true, "prefetched": false, "target": target.to_string_lossy()}));
    }
    emitter.step_begin("gradle-prefetch", "预取 Gradle 发行包")?;
    emitter.install(
        "gradle",
        "wrapper",
        Some(dist_name.to_string()),
        "downloading",
        Some(url.clone()),
    )?;
    let tmp = target.with_extension(format!("part.{}", std::process::id()));
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let result = Command::new("curl")
        .args(["-fsSL", "--retry", "3", "--max-time", "600", &url, "-o"])
        .arg(&tmp)
        .output();
    let ok = result.map(|o| o.status.success()).unwrap_or(false) && zip_valid(&tmp);
    if ok {
        let _ = fs::remove_file(&target);
        let _ = fs::remove_file(target.with_extension("part"));
        let _ = fs::remove_file(target.with_extension("lck"));
        fs::rename(&tmp, &target)?;
        emitter.install(
            "gradle",
            "wrapper",
            Some(dist_name.to_string()),
            "done",
            Some(target.to_string_lossy().to_string()),
        )?;
        emitter.step_end("gradle-prefetch", "ok")?;
        Ok(json!({"ok": true, "prefetched": true, "target": target.to_string_lossy()}))
    } else {
        let _ = fs::remove_file(&tmp);
        emitter.warn("预取失败，交由 Gradle Wrapper 自行下载")?;
        emitter.step_end("gradle-prefetch", "skip")?;
        Ok(json!({"ok": false, "prefetched": false, "reason": "download or zip validation failed"}))
    }
}

/// 依赖安装与构建判断：输出结构化管理器、安装参数与构建命令，供 app.sh 或控制端消费。
pub fn build_prepare(code_dir: &Path, project_type: &str) -> AgentResult<Value> {
    let root = code_dir.to_string_lossy().to_string();
    let (manager, install_cmd, install_args, build_cmd) = match project_type {
        "frontend" | "node-service" => {
            let has_pnpm = code_dir.join("pnpm-lock.yaml").is_file();
            let has_yarn = code_dir.join("yarn.lock").is_file();
            if has_pnpm {
                (
                    "pnpm",
                    "pnpm",
                    vec![
                        "install".to_string(),
                        "--dangerously-allow-all-builds".to_string(),
                    ],
                    "pnpm build",
                )
            } else if has_yarn {
                ("yarn", "yarn", vec!["install".to_string()], "yarn build")
            } else {
                (
                    "npm",
                    "npm",
                    vec![
                        "install".to_string(),
                        "--allow-scripts=pnpm,@pnpm/exe".to_string(),
                    ],
                    "npm run build",
                )
            }
        }
        "backend" | "kotlin" => {
            if code_dir.join("gradlew").is_file() {
                (
                    "gradle-wrapper",
                    "./gradlew",
                    vec![
                        "clean".to_string(),
                        "build".to_string(),
                        "--no-daemon".to_string(),
                        "-x".to_string(),
                        "test".to_string(),
                    ],
                    "./gradlew clean build --no-daemon -x test",
                )
            } else if code_dir.join("mvnw").is_file() {
                (
                    "maven-wrapper",
                    "./mvnw",
                    vec![
                        "clean".to_string(),
                        "package".to_string(),
                        "-DskipTests".to_string(),
                    ],
                    "./mvnw clean package -DskipTests",
                )
            } else if code_dir.join("pom.xml").is_file() {
                (
                    "maven",
                    "mvn",
                    vec![
                        "clean".to_string(),
                        "package".to_string(),
                        "-DskipTests".to_string(),
                    ],
                    "mvn clean package -DskipTests",
                )
            } else {
                return Err(AgentError::new(
                    "build_unsupported",
                    "未找到 Gradle/Maven 构建入口",
                ));
            }
        }
        "go" => (
            "go",
            "go",
            vec!["mod".to_string(), "download".to_string()],
            "go build ./...",
        ),
        "python" => (
            "pip",
            "python3",
            vec![
                "-m".to_string(),
                "pip".to_string(),
                "install".to_string(),
                "-r".to_string(),
                "requirements.txt".to_string(),
            ],
            "",
        ),
        other => {
            return Err(AgentError::new(
                "invalid_param",
                format!("未知项目类型：{other}"),
            ))
        }
    };
    Ok(json!({
        "codePath": root,
        "projectType": project_type,
        "manager": manager,
        "installCmd": install_cmd,
        "installArgs": install_args,
        "buildCmd": build_cmd,
        "needsInstall": code_dir.join("package.json").is_file()
            || code_dir.join("gradlew").is_file()
            || code_dir.join("pom.xml").is_file()
            || code_dir.join("requirements.txt").is_file(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_repo_urls() {
        assert_eq!(
            normalize_repo("https://gitee.com/wu6789/poffer-backend.git"),
            "gitee.com/wu6789/poffer-backend"
        );
        assert_eq!(
            normalize_repo("git@github.com:org/repo.git/"),
            "github.com:org/repo"
        );
    }

    #[test]
    fn gradle_hash_matches_path_assembler_examples() {
        // 与 Gradle PathAssembler / 旧版 app.sh 的 MD5→base36 算法完全一致
        assert_eq!(gradle_cache_hash(""), "ck2u8j60r58fu0sgyxrigm3cu");
        assert!(!gradle_cache_hash(
            "https://services.gradle.org/distributions/gradle-8.14.3-bin.zip"
        )
        .is_empty());
    }

    #[test]
    fn rejects_html_challenge_and_accepts_zip_eocd() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("knoshop-agent-zip-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let html = dir.join("fake.zip");
        fs::write(&html, "<html>EO_Bot_Ssid</html>").unwrap();
        assert!(!zip_valid(&html));

        // 构造一个最小合法 zip（1 个空文件条目）
        let mut zip = Vec::new();
        zip.extend_from_slice(b"PK\x03\x04"); // local header
        zip.extend_from_slice(&[
            20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ]);
        zip.extend_from_slice(b"a.txt");
        let cd_offset = zip.len();
        zip.extend_from_slice(b"PK\x01\x02");
        zip.extend_from_slice(&[
            20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        ]);
        zip.extend_from_slice(&[5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        zip.extend_from_slice(b"a.txt");
        let cd_size = zip.len() - cd_offset;
        zip.extend_from_slice(b"PK\x05\x06");
        zip.extend_from_slice(&[0, 0, 0, 0, 1, 0, 1, 0]);
        zip.extend_from_slice(&(cd_size as u32).to_le_bytes());
        zip.extend_from_slice(&(cd_offset as u32).to_le_bytes());
        zip.extend_from_slice(&[0, 0]);
        let real = dir.join("real.zip");
        fs::write(&real, &zip).unwrap();
        assert!(zip_valid(&real));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn prepares_build_plan() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("knoshop-agent-build-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("package.json"), "{}").unwrap();
        fs::write(dir.join("pnpm-lock.yaml"), "").unwrap();
        let plan = build_prepare(&dir, "frontend").unwrap();
        assert_eq!(plan["manager"], "pnpm");
        assert!(plan["installArgs"][1]
            .as_str()
            .unwrap()
            .contains("dangerously-allow-all-builds"));
        let _ = fs::remove_dir_all(&dir);
    }
}
