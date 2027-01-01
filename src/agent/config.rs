//! 通用配置与 journald 策略适配器（纯 Rust，替代 manage.sh 剩余 Python heredoc）。

use crate::agent::nginx::{backup_timestamp, load_plan, sha256_file};
use crate::agent::protocol::{AgentError, AgentResult, Emitter};
use serde_json::{json, Value};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

fn atomic_write(path: &Path, text: &str) -> AgentResult<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension(format!("tmp.{}", std::process::id()));
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

fn prev_checksum() -> String {
    std::env::var("KSHOP_PREV_CHECKSUM").unwrap_or_default()
}

fn check_conflict(target: &Path) -> AgentResult<()> {
    let prev = prev_checksum();
    if !prev.is_empty() && target.is_file() && sha256_file(target) != prev {
        return Err(AgentError::new(
            "conflict",
            format!(
                "配置文件已被手工修改（checksum 不匹配：{}），拒绝覆盖；请先 diff 确认。",
                target.display()
            ),
        ));
    }
    Ok(())
}

pub fn render<W: Write>(plan: &Value, key: &str, emitter: &mut Emitter<W>) -> AgentResult<Value> {
    let cfg = plan.get("config").unwrap_or(&Value::Null);
    let text = if key == "journald" {
        render_journald(cfg)
    } else {
        serde_json::to_string_pretty(cfg)?
    };
    emitter.step_begin("config-render", "渲染配置预览")?;
    emitter.info(format!("generated config:\n{text}"))?;
    emitter.step_end("config-render", "ok")?;
    Ok(json!({
        "installed": true,
        "version": "",
        "path": "",
        "running": false,
        "detail": "渲染预览（未落盘）",
        "configText": text,
    }))
}

pub fn configure<W: Write>(
    plan: &Value,
    key: &str,
    emitter: &mut Emitter<W>,
) -> AgentResult<Value> {
    let text = if key == "journald" {
        render_journald(plan.get("config").unwrap_or(&Value::Null))
    } else {
        format!(
            "{}\n",
            serde_json::to_string_pretty(plan.get("config").unwrap_or(&Value::Null))?
        )
    };
    let (target, backup_dir, backup_name) = if key == "journald" {
        (
            PathBuf::from("/etc/systemd/journald.conf.d/knoshop.conf"),
            PathBuf::from("/var/lib/knoshop/components/journald/backups"),
            "journald-knoshop.conf".to_string(),
        )
    } else {
        (
            PathBuf::from(format!(
                "/var/lib/knoshop/components/{key}/config.generated"
            )),
            PathBuf::from(format!("/var/lib/knoshop/components/{key}/backups")),
            "config.generated".to_string(),
        )
    };
    check_conflict(&target)?;
    let backup_root = backup_dir.join(backup_timestamp());
    let backup = backup_root.join(backup_name);
    let had_file = target.is_file();
    if had_file {
        fs::create_dir_all(&backup_root)?;
        fs::copy(&target, &backup)?;
    }
    emitter.step_begin("config-apply", "应用配置")?;
    emitter.rollback(format!("file|{}|{}", target.display(), backup.display()))?;
    atomic_write(&target, &text)?;

    if key == "journald" {
        if Command::new("systemd-analyze")
            .args(["cat-config", "systemd/journald.conf"])
            .output()
            .map(|o| !o.status.success())
            .unwrap_or(false)
        {
            let _ = rollback_file(&target, &backup);
            emitter.step_end("config-apply", "failed")?;
            return Err(AgentError::new(
                "config_invalid",
                "journald 配置语法检查未通过，已回滚",
            ));
        }
        let active = Command::new("systemctl")
            .args(["is-active", "systemd-journald"])
            .output()
            .map(|o| o.status.success())
            .unwrap_or(false);
        if active
            && Command::new("systemctl")
                .args(["restart", "systemd-journald"])
                .output()
                .map(|o| !o.status.success())
                .unwrap_or(false)
        {
            let _ = rollback_file(&target, &backup);
            emitter.step_end("config-apply", "failed")?;
            return Err(AgentError::new(
                "restart_failed",
                "systemd-journald 重启失败，已回滚配置",
            ));
        }
    }
    emitter.step_end("config-apply", "ok")?;
    emitter.configure(
        key,
        "configure",
        &target.to_string_lossy(),
        "applied",
        None,
        None,
    )?;
    let checksum = sha256_file(&target);
    let backup_str = if had_file {
        backup.to_string_lossy().to_string()
    } else {
        String::new()
    };
    Ok(json!({
        "installed": true,
        "detail": if key == "journald" { "journald 配置已应用" } else { "配置已应用（通用适配器）" },
        "appliedConfigPath": target.to_string_lossy(),
        "checksum": checksum,
        "backedUpTo": backup_str,
        "configText": text,
        "files": [{"path": target.to_string_lossy(), "checksum": checksum, "backupPath": backup_str}],
    }))
}

fn rollback_file(target: &Path, source: &Path) -> AgentResult<()> {
    if source.is_file() {
        atomic_write(target, &fs::read_to_string(source)?)
    } else {
        let _ = fs::remove_file(target);
        Ok(())
    }
}

pub fn rollback<W: Write>(plan: &Value, key: &str, emitter: &mut Emitter<W>) -> AgentResult<Value> {
    let source = PathBuf::from(plan.get("backupPath").and_then(Value::as_str).unwrap_or(""));
    if source.as_os_str().is_empty() || !source.is_file() {
        return Err(AgentError::new(
            "missing_backup",
            format!("备份文件不存在或未提供：{}", source.display()),
        ));
    }
    let target = if key == "journald" {
        PathBuf::from("/etc/systemd/journald.conf.d/knoshop.conf")
    } else {
        PathBuf::from(format!(
            "/var/lib/knoshop/components/{key}/config.generated"
        ))
    };
    emitter.step_begin("config-rollback", "回滚配置")?;
    emitter.rollback(format!("file|{}|{}", target.display(), source.display()))?;
    rollback_file(&target, &source)?;
    if key == "journald" {
        let _ = Command::new("systemctl")
            .args(["restart", "systemd-journald"])
            .output();
    }
    emitter.step_end("config-rollback", "ok")?;
    emitter.configure(
        key,
        "rollback",
        &target.to_string_lossy(),
        "restored",
        None,
        None,
    )?;
    let checksum = sha256_file(&target);
    let text = fs::read_to_string(&target).unwrap_or_default();
    Ok(json!({
        "installed": true,
        "detail": if key == "journald" { "journald 配置已回滚" } else { "配置已回滚" },
        "appliedConfigPath": target.to_string_lossy(),
        "checksum": checksum,
        "backedUpTo": source.to_string_lossy(),
        "configText": text,
        "files": [{"path": target.to_string_lossy(), "checksum": checksum, "backupPath": source.to_string_lossy()}],
    }))
}

fn render_journald(cfg: &Value) -> String {
    let mut lines = vec![
        "# managed by knoshop: component=journald".to_string(),
        "[Journal]".to_string(),
    ];
    if let Some(storage) = cfg.get("storage").and_then(Value::as_str) {
        if !storage.is_empty() {
            lines.push(format!("Storage={storage}"));
        }
    }
    if let Some(compress) = cfg.get("compress").and_then(Value::as_bool) {
        lines.push(format!("Compress={}", if compress { "yes" } else { "no" }));
    }
    if let Some(syslog) = cfg.get("forwardToSyslog").and_then(Value::as_bool) {
        lines.push(format!(
            "ForwardToSyslog={}",
            if syslog { "yes" } else { "no" }
        ));
    }
    if let Some(max_use) = cfg.get("maxUse").and_then(Value::as_str) {
        if !max_use.is_empty() {
            lines.push(format!("SystemMaxUse={max_use}"));
        }
    }
    let days = cfg
        .get("keepDays")
        .and_then(|v| {
            v.as_i64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .unwrap_or(0);
    if days > 0 {
        lines.push(format!("MaxRetentionSec={days}day"));
    }
    lines.join("\n")
}

pub fn run<W: Write>(
    action: &str,
    key: &str,
    plan_path: &str,
    emitter: &mut Emitter<W>,
) -> AgentResult<Value> {
    let plan = load_plan(plan_path)?;
    match action {
        "render" => render(&plan, key, emitter),
        "configure" => configure(&plan, key, emitter),
        "rollback" => rollback(&plan, key, emitter),
        _ => Err(AgentError::new(
            "invalid_action",
            format!("未知配置动作：{action}"),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_journald_policy() {
        let plan = json!({"config": {"storage": "persistent", "compress": true, "forwardToSyslog": false, "maxUse": "500M", "keepDays": 30}});
        let mut buf = Vec::new();
        let mut emitter = Emitter::new(&mut buf);
        let result = render(&plan, "journald", &mut emitter).unwrap();
        let text = result["configText"].as_str().unwrap();
        assert!(text.contains("Storage=persistent"));
        assert!(text.contains("Compress=yes"));
        assert!(text.contains("ForwardToSyslog=no"));
        assert!(text.contains("SystemMaxUse=500M"));
        assert!(text.contains("MaxRetentionSec=30day"));
        assert_eq!(crate::agent::nginx::sha256_bytes(b"abc").len(), 64);
    }

    #[test]
    fn generic_config_render_is_pretty_json() {
        let plan = json!({"config": {"b": 2, "a": 1}});
        let mut buf = Vec::new();
        let mut emitter = Emitter::new(&mut buf);
        let result = render(&plan, "mycomponent", &mut emitter).unwrap();
        let text = result["configText"].as_str().unwrap();
        assert!(text.contains("\"a\": 1"));
        assert!(text.contains("\"b\": 2"));
    }
}
