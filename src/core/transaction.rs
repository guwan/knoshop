//! 安装事务：执行前状态快照、执行后系统状态核实、失败/断线回滚脚本。
//!
//! 目标：不只看脚本退出码，而是检查实际系统状态；任何异常都能按回滚日志恢复到执行前状态。

use crate::contracts::{ResolveResponse, ResolvedItem};
use serde::{Deserialize, Serialize};

const CAPABILITY_LIB: &str = include_str!("../../scripts/lib/capabilities.sh");

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreStateItem {
    pub key: String,
    pub binary: String,
    pub method: String,
    pub expected_version: String,
    pub before_path: String,
    pub before_version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreState {
    pub job_id: String,
    pub server_id: String,
    pub pack_code: String,
    pub items: Vec<PreStateItem>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationItem {
    pub key: String,
    pub binary: String,
    pub path: String,
    pub installed: bool,
    pub version: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VerificationReport {
    pub ok: bool,
    pub items: Vec<VerificationItem>,
    #[serde(default)]
    pub reason: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RollbackRecord {
    pub kind: String,
    pub target: String,
    pub backup: String,
}

/// 将安装计划项映射到需要核实的系统可执行文件；bundled 项不需要独立核实。
pub fn binary_for_item(item: &ResolvedItem) -> Option<&'static str> {
    if item.method == "bundled" {
        return None;
    }
    match item.key.as_str() {
        "nginx" => Some("nginx"),
        "node" => Some("node"),
        "npm" => Some("npm"),
        "pnpm" => Some("pnpm"),
        "java" => Some("java"),
        "git" => Some("git"),
        "postgresql" => Some("psql"),
        "mysql" => Some("mysql"),
        "mariadb" => Some("mariadb"),
        "redis" => Some("redis-server"),
        "docker" => Some("docker"),
        "python" => Some("python3"),
        "pm2" => Some("pm2"),
        "caddy" => Some("caddy"),
        "minio" => Some("minio"),
        "node-exporter" => Some("node_exporter"),
        _ => None,
    }
}

pub fn build_pre_state(job_id: &str, server_id: &str, plan: &ResolveResponse) -> PreState {
    let items = plan
        .items
        .iter()
        .filter_map(|item| {
            let binary = binary_for_item(item)?;
            let (before_path, before_version) = probe_local_binary(binary);
            Some(PreStateItem {
                key: item.key.clone(),
                binary: binary.to_string(),
                method: item.method.clone(),
                expected_version: item.version.clone(),
                before_path,
                before_version,
            })
        })
        .collect();
    PreState {
        job_id: job_id.to_string(),
        server_id: server_id.to_string(),
        pack_code: plan.pack.code.clone(),
        items,
    }
}

fn resolve_binary(binary: &str) -> Option<std::path::PathBuf> {
    let paths = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(binary);
        if candidate.is_file() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if std::fs::metadata(&candidate)
                    .map(|m| m.permissions().mode() & 0o111 != 0)
                    .unwrap_or(false)
                {
                    return Some(candidate);
                }
            }
            #[cfg(not(unix))]
            {
                return Some(candidate);
            }
        }
    }
    None
}

fn probe_local_binary(binary: &str) -> (String, String) {
    let path = resolve_binary(binary)
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    if path.is_empty() {
        return (String::new(), String::new());
    }
    let version = std::process::Command::new(&path)
        .arg("--version")
        .output()
        .ok()
        .map(|out| {
            let text = String::from_utf8_lossy(&out.stdout);
            let text = if text.trim().is_empty() {
                String::from_utf8_lossy(&out.stderr).into_owned()
            } else {
                text.into_owned()
            };
            text.lines()
                .next()
                .unwrap_or("")
                .chars()
                .take(200)
                .collect::<String>()
        })
        .unwrap_or_default();
    (path, version)
}

/// 生成实际系统状态核实脚本：不依赖安装脚本退出码，逐一探测二进制是否存在及版本。
pub fn build_verification_script(plan: &ResolveResponse) -> String {
    let checks: Vec<serde_json::Value> = plan
        .items
        .iter()
        .filter_map(|item| {
            binary_for_item(item).map(|binary| {
                serde_json::json!({ "key": item.key, "binary": binary, "expectedVersion": item.version })
            })
        })
        .collect();
    let checks_json = serde_json::to_string(&checks).unwrap_or_else(|_| "[]".to_string());
    format!(
        r#"#!/usr/bin/env bash
set -u
# 与安装脚本使用一致的可执行文件搜索路径：npm 全局前缀 /usr/local、版本化 Node 的 bin 目录。
export PATH="/usr/local/bin:/usr/local/sbin:$PATH"
for _node_bin in /usr/local/node-*/bin; do
  [ -d "$_node_bin" ] && PATH="$PATH:$_node_bin"
done
CHECKS='{checks_json}'
python3 - "$CHECKS" <<'PY'
import json, shutil, subprocess, sys
checks = json.loads(sys.argv[1])
items = []
for c in checks:
    binary = c["binary"]
    path = shutil.which(binary) or ""
    version = ""
    if path:
        try:
            out = subprocess.check_output([path, "--version"], stderr=subprocess.STDOUT, text=True, timeout=5)
            version = out.strip().splitlines()[0][:200] if out.strip() else ""
        except Exception:
            version = ""
    items.append({{
        "key": c["key"], "binary": binary, "path": path,
        "installed": bool(path), "version": version,
    }})
missing = [i["binary"] for i in items if not i["installed"]]
print("::knoshop:result:" + json.dumps({{
    "ok": not missing,
    "items": items,
    "reason": ("missing binaries: " + ", ".join(missing)) if missing else "",
}}, ensure_ascii=False))
PY
"#
    )
}

pub fn parse_verification_result(json: &str) -> Option<VerificationReport> {
    serde_json::from_str::<VerificationReport>(json).ok()
}

pub fn parse_rollback_records(json: Option<&str>) -> Vec<RollbackRecord> {
    json.and_then(|raw| serde_json::from_str::<Vec<RollbackRecord>>(raw).ok())
        .unwrap_or_default()
}

/// 生成独立于安装脚本的回滚脚本（可用于本地/远端，覆盖 SSH 断线后核实失败的场景）。
/// 按逆序回放回滚日志，文件备份优先恢复，新增包与 npm 全局包按能力卸载。
pub fn build_rollback_script(records: &[RollbackRecord]) -> String {
    let mut script = format!("#!/usr/bin/env bash\nset -Eeuo pipefail\n{CAPABILITY_LIB}\n");
    script.push_str("ksh_cap_detect_pkg || true\n");
    script.push_str("rollback_one() {\n");
    script.push_str("  _r_kind=\"$1\"; _r_target=\"$2\"; _r_backup=\"$3\"\n");
    script.push_str("  case \"$_r_kind\" in\n");
    script.push_str("    file)\n");
    script.push_str("      if [ -n \"$_r_backup\" ] && [ -e \"$_r_backup\" ]; then\n");
    script.push_str("        mkdir -p \"$(dirname \"$_r_target\")\"\n");
    script.push_str("        cp -a \"$_r_backup\" \"$_r_target\"\n");
    script.push_str("      elif [ -n \"$_r_target\" ]; then\n");
    script.push_str("        rm -rf -- \"$_r_target\"\n");
    script.push_str("      fi\n");
    script.push_str("      ;;\n");
    script.push_str("    package)\n");
    script.push_str("      [ -z \"$_r_target\" ] || ksh_cap_pkg_remove \"$_r_target\" || true\n");
    script.push_str("      ;;\n");
    script.push_str("    npm_global)\n");
    script.push_str("      if command -v npm >/dev/null 2>&1 && [ -n \"$_r_target\" ]; then\n");
    script.push_str("        npm uninstall -g --prefix /usr/local \"$_r_target\" || true\n");
    script.push_str("      fi\n");
    script.push_str("      ;;\n");
    script.push_str("  esac\n");
    script
        .push_str("  printf '::knoshop:log:warn:rollback %s %s\\n' \"$_r_kind\" \"$_r_target\"\n");
    script.push_str("}\n");
    for record in records.iter().rev() {
        script.push_str(&format!(
            "rollback_one {} {} {}\n",
            sh_quote(&record.kind),
            sh_quote(&record.target),
            sh_quote(&record.backup)
        ));
    }
    script
}

fn sh_quote(value: &str) -> String {
    if value.is_empty() {
        return "''".to_string();
    }
    if value
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '/' || c == '.')
    {
        return value.to_string();
    }
    format!("'{}'", value.replace('\'', "'\"'\"'"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_plan() -> ResolveResponse {
        serde_json::from_str(
            r#"{
              "traceId": "t1",
              "os": {"family":"ubuntu","version":"24.04","arch":"x86_64","matched":"exact"},
              "pack": {"code":"standard","name":"Standard"},
              "items": [
                {"key":"nginx","version":"latest","method":"apt","source":"","package":"nginx","alternatives":[]},
                {"key":"node","version":"26.15.0","method":"tarball","source":"https://nodejs.org/dist","alternatives":[]},
                {"key":"npm","version":"","method":"bundled","source":"","alternatives":[]}
              ],
              "script": {"repo":"local","ref":"","path":"packs/standard/install.sh","sha256":""}
            }"#,
        )
        .unwrap()
    }

    #[test]
    fn builds_pre_state_and_verification_for_actionable_items() {
        let plan = sample_plan();
        let pre = build_pre_state("job1", "local", &plan);
        assert_eq!(pre.items.len(), 2);
        assert_eq!(pre.items[0].binary, "nginx");
        let script = build_verification_script(&plan);
        assert!(script.contains("\"binary\":\"nginx\""));
        assert!(script.contains("::knoshop:result:"));
        assert!(!script.contains("\"binary\": \"npm\""));
        assert!(script.contains("/usr/local/bin:/usr/local/sbin"));
        assert!(script.contains("/usr/local/node-*/bin"));
    }

    #[test]
    fn parses_verification_and_generates_reverse_rollback() {
        let report = parse_verification_result(
            r#"{"ok":false,"items":[{"key":"nginx","binary":"nginx","path":"","installed":false,"version":""}],"reason":"missing binaries: nginx"}"#,
        )
        .unwrap();
        assert!(!report.ok);
        assert!(report.reason.contains("nginx"));

        let records = vec![
            RollbackRecord {
                kind: "package".into(),
                target: "nginx".into(),
                backup: String::new(),
            },
            RollbackRecord {
                kind: "file".into(),
                target: "/usr/local/bin/node".into(),
                backup: "/var/lib/knoshop/packs/standard/backup/node".into(),
            },
        ];
        let script = build_rollback_script(&records);
        assert!(
            script.find("rollback_one file").unwrap()
                < script.find("rollback_one package").unwrap()
        );
        assert!(script.contains("ksh_cap_pkg_remove"));
    }
}
