//! 服务包计划查询、安装核实与 JSON 工具（纯 Rust，替代 install/verify/proxy/ssl 中的 Python）。

use crate::protocol::{AgentError, AgentResult};
use serde_json::{json, Value};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub fn load_plan_value(plan_path: &str) -> AgentResult<Value> {
    let text = fs::read_to_string(plan_path)
        .map_err(|e| AgentError::new("io_error", format!("读取计划文件 {plan_path} 失败: {e}")))?;
    serde_json::from_str(&text)
        .map_err(|e| AgentError::new("json_error", format!("解析计划文件 {plan_path} 失败: {e}")))
}

pub fn plan_items(plan_path: &str) -> AgentResult<Vec<Value>> {
    let plan = load_plan_value(plan_path)?;
    Ok(plan
        .get("items")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default())
}

/// 读取计划中指定条目的字段；列表以逗号连接，标量转字符串，缺失返回空串。
pub fn plan_get(plan_path: &str, key: &str, field: &str) -> AgentResult<String> {
    let items = plan_items(plan_path)?;
    let item = items.iter().find(|i| {
        i.get("key")
            .and_then(Value::as_str)
            .map(|k| k == key)
            .unwrap_or(false)
    });
    let Some(value) = item.and_then(|i| i.get(field)) else {
        return Ok(String::new());
    };
    match value {
        Value::Null => Ok(String::new()),
        Value::Array(arr) => Ok(arr
            .iter()
            .map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            })
            .collect::<Vec<_>>()
            .join(",")),
        Value::String(s) => Ok(s.clone()),
        other => Ok(other.to_string()),
    }
}

pub fn plan_keys(plan_path: &str) -> AgentResult<Vec<String>> {
    Ok(plan_items(plan_path)?
        .iter()
        .filter_map(|item| {
            item.get("key")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
        })
        .collect())
}

fn resolve_binary(binary: &str) -> Option<PathBuf> {
    let path = Path::new(binary);
    if path.is_absolute() {
        return path.is_file().then(|| path.to_path_buf());
    }
    let mut dirs: Vec<PathBuf> = std::env::var("PATH")
        .unwrap_or_default()
        .split(':')
        .map(PathBuf::from)
        .collect();
    dirs.push(PathBuf::from("/usr/local/bin"));
    dirs.push(PathBuf::from("/usr/local/sbin"));
    if let Ok(parents) = fs::read_dir("/usr/local") {
        for entry in parents.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with("node-") && entry.path().join("bin").is_dir() {
                dirs.push(entry.path().join("bin"));
            }
        }
    }
    dirs.into_iter()
        .map(|d| d.join(binary))
        .find(|candidate| candidate.is_file())
}

/// 与旧版 transaction.rs 的 Python 核实脚本等价，输出统一 Result 事件。
pub fn plan_verify(checks_json: &str) -> AgentResult<Value> {
    let checks: Vec<Value> = serde_json::from_str(checks_json)
        .map_err(|e| AgentError::new("json_error", format!("解析核实清单失败: {e}")))?;
    let mut items = Vec::new();
    let mut missing = Vec::new();
    for check in checks {
        let key = check.get("key").and_then(Value::as_str).unwrap_or("");
        let binary = check.get("binary").and_then(Value::as_str).unwrap_or("");
        let path = resolve_binary(binary);
        let version = path.as_ref().and_then(|p| {
            // nginx 仅支持 -v（输出到 stderr），其余工具统一 --version
            let arg = if binary == "nginx" { "-v" } else { "--version" };
            Command::new(p).arg(arg).output().ok().map(|out| {
                let text = if out.stdout.is_empty() {
                    String::from_utf8_lossy(&out.stderr).into_owned()
                } else {
                    String::from_utf8_lossy(&out.stdout).into_owned()
                };
                text.lines()
                    .next()
                    .unwrap_or("")
                    .chars()
                    .take(200)
                    .collect::<String>()
            })
        });
        let installed = path.is_some();
        if !installed {
            missing.push(binary.to_string());
        }
        items.push(json!({
            "key": key,
            "binary": binary,
            "path": path.map(|p| p.to_string_lossy().to_string()).unwrap_or_default(),
            "installed": installed,
            "version": version.unwrap_or_default(),
        }));
    }
    Ok(json!({
        "ok": missing.is_empty(),
        "items": items,
        "reason": if missing.is_empty() { String::new() } else { format!("missing binaries: {}", missing.join(", ")) },
    }))
}

pub fn json_string(text: &str) -> AgentResult<String> {
    serde_json::to_string(text).map_err(AgentError::from)
}

pub fn error_result(message: &str) -> AgentResult<String> {
    Ok(format!(
        "{{\"installed\":false,\"detail\":{}}}",
        json_string(message)?
    ))
}

pub fn cert_result(
    expires_at: &str,
    issuer: &str,
    subject: &str,
    cert_path: &str,
) -> AgentResult<String> {
    Ok(format!(
        "{{\"installed\":true,\"expiresAt\":{},\"issuer\":{},\"subject\":{},\"certPath\":{}}}",
        json_string(expires_at)?,
        json_string(issuer)?,
        json_string(subject)?,
        json_string(cert_path)?
    ))
}

/// 将 openssl x509 的 `Dec 30 12:00:00 2026 GMT` 转为 ISO-8601 UTC。
pub fn cert_expiry(raw: &str) -> String {
    let raw = raw.trim();
    let parts: Vec<&str> = raw.split_whitespace().collect();
    if parts.len() < 5 {
        return raw.to_string();
    }
    let month = match parts[0] {
        "Jan" => 1u32,
        "Feb" => 2,
        "Mar" => 3,
        "Apr" => 4,
        "May" => 5,
        "Jun" => 6,
        "Jul" => 7,
        "Aug" => 8,
        "Sep" => 9,
        "Oct" => 10,
        "Nov" => 11,
        "Dec" => 12,
        _ => return raw.to_string(),
    };
    let Ok(day) = parts[1].parse::<u32>() else {
        return raw.to_string();
    };
    let time: Vec<&str> = parts[2].split(':').collect();
    if time.len() != 3 {
        return raw.to_string();
    }
    let Ok(year) = parts[3].parse::<i64>() else {
        return raw.to_string();
    };
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return raw.to_string();
    }
    format!(
        "{year:04}-{month:02}-{day:02}T{}:{}:{}+00:00",
        time[0], time[1], time[2]
    )
}

fn atomic_write_json(path: &Path, value: &Value) -> AgentResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let text = format!("{}\n", serde_json::to_string_pretty(value)?);
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn read_json_object(path: &Path) -> Value {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .filter(|v| v.is_object())
        .unwrap_or_else(|| json!({}))
}

pub fn docker_proxy_set(path: &Path, http_url: &str, no_proxy: &str) -> AgentResult<()> {
    let mut data = read_json_object(path);
    let proxies = data
        .as_object_mut()
        .ok_or_else(|| AgentError::new("json_error", "docker config is not an object"))?
        .entry("proxies")
        .or_insert_with(|| json!({}));
    proxies["default"] = json!({
        "httpProxy": http_url,
        "httpsProxy": http_url,
        "noProxy": no_proxy,
    });
    atomic_write_json(path, &data)
}

pub fn docker_proxy_off(path: &Path) -> AgentResult<()> {
    if !path.is_file() {
        return Ok(());
    }
    let mut data = read_json_object(path);
    if let Some(proxies) = data.get_mut("proxies").and_then(Value::as_object_mut) {
        proxies.remove("default");
        if proxies.is_empty() {
            data.as_object_mut().map(|map| map.remove("proxies"));
        }
        atomic_write_json(path, &data)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_plan_fields_and_keys() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("knoshop-agent-plan-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("plan.json");
        fs::write(
            &path,
            r#"{"items":[{"key":"nginx","version":"1.28","extra":["a","b"]},{"key":"node","version":"22"}]}"#,
        )
        .unwrap();
        let p = path.to_string_lossy().to_string();
        assert_eq!(plan_get(&p, "nginx", "version").unwrap(), "1.28");
        assert_eq!(plan_get(&p, "nginx", "extra").unwrap(), "a,b");
        assert_eq!(plan_get(&p, "missing", "version").unwrap(), "");
        assert_eq!(plan_keys(&p).unwrap(), vec!["nginx", "node"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formats_cert_expiry_and_error_json() {
        assert_eq!(
            cert_expiry("Dec 30 12:00:00 2026 GMT"),
            "2026-12-30T12:00:00+00:00"
        );
        assert_eq!(cert_expiry("bad date"), "bad date");
        assert_eq!(
            error_result("a \"quoted\" error").unwrap(),
            "{\"installed\":false,\"detail\":\"a \\\"quoted\\\" error\"}"
        );
        assert!(cert_result(
            "2026-12-30T12:00:00+00:00",
            "Let's Encrypt",
            "CN=example.com",
            "/tmp/a.pem"
        )
        .unwrap()
        .contains("\"issuer\":\"Let's Encrypt\""));
    }

    #[test]
    fn edits_docker_proxy_config() {
        let mut dir = std::env::temp_dir();
        dir.push(format!("knoshop-agent-docker-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.json");
        docker_proxy_set(&path, "http://127.0.0.1:7890", "localhost,127.0.0.1").unwrap();
        let data = read_json_object(&path);
        assert_eq!(
            data["proxies"]["default"]["httpProxy"],
            "http://127.0.0.1:7890"
        );
        docker_proxy_off(&path).unwrap();
        let data = read_json_object(&path);
        assert!(data.get("proxies").is_none());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn verifies_checks_list() {
        let report =
            plan_verify(r#"[{"key":"missing","binary":"knoshop-nonexistent-binary-xyz"}]"#)
                .unwrap();
        assert_eq!(report["ok"], false);
        assert!(report["reason"]
            .as_str()
            .unwrap()
            .contains("missing binaries"));
    }
}
