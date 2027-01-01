//! 控制端 Agent 分发与执行：版本探测、SFTP 下发、sha256 校验、原子升级。
//!
//! 同步探测与异步作业统一通过 `AgentEvent` 输出；目标机只需一个静态二进制，
//! 不再需要 Python heredoc 或厚 shell 脚本。

use crate::agent::protocol::{AgentEvent, AgentVersionInfo, AGENT_VERSION, PROTOCOL_VERSION};
use crate::core::runner::{handle_line, RunSink};
use crate::core::ssh;
use crate::error::{AppError, AppResult};
use crate::security::SecretBox;
use crate::store::ServerRow;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::Notify;

pub const AGENT_BIN_NAME: &str = "knoshop-agent";
pub const REMOTE_AGENT_PATH: &str = "/usr/local/bin/knoshop-agent";
pub const AGENT_REPAIR_PACK: &str = "__agent_repair";

pub fn sha256_hex(data: &[u8]) -> String {
    let mut hasher = Sha256::new();
    hasher.update(data);
    hex::encode(hasher.finalize())
}

/// 解析本地 agent 二进制路径：环境变量 → 可执行文件同目录/安装目录 → 工作目录。
/// systemd 下 WorkingDirectory 可能是 /var/lib/knoshop，而 agent 安装在
/// /opt/knoshop/dist/agent，因此必须以 current_exe 所在目录为基准查找。
pub fn local_agent_binary(arch: Option<&str>) -> Option<PathBuf> {
    if let Ok(path) = std::env::var("KNOSHOP_AGENT_BIN") {
        let path = PathBuf::from(path);
        if path.is_file() {
            return Some(path);
        }
    }
    let bin_name = format!("{AGENT_BIN_NAME}{}", std::env::consts::EXE_SUFFIX);
    let mut roots: Vec<PathBuf> = Vec::new();
    if let Ok(exe) = std::env::current_exe() {
        if let Some(dir) = exe.parent() {
            roots.push(dir.join("dist/agent"));
            roots.push(dir.to_path_buf());
            if let Some(parent) = dir.parent() {
                roots.push(parent.join("dist/agent"));
            }
        }
    }
    roots.push(Path::new("/opt/knoshop/dist/agent").to_path_buf());
    roots.push(Path::new("dist/agent").to_path_buf());
    roots.push(Path::new("agent").to_path_buf());

    let arch = arch.unwrap_or(std::env::consts::ARCH);
    for root in roots {
        for suffix in ["musl", "gnu", ""] {
            let name = if suffix.is_empty() {
                bin_name.clone()
            } else {
                format!(
                    "{AGENT_BIN_NAME}-{arch}-unknown-linux-{suffix}{}",
                    std::env::consts::EXE_SUFFIX
                )
            };
            let candidate = root.join(name);
            if candidate.is_file() {
                return Some(candidate);
            }
        }
    }
    None
}

fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// 查询目标机 agent 版本（同步命令，统一 JSON 输出）。
pub async fn remote_agent_version(
    server: &ServerRow,
    secret_box: &SecretBox,
) -> Option<AgentVersionInfo> {
    let (stdout, _, code) = ssh::exec_command(
        server,
        secret_box,
        "knoshop-agent version --json 2>/dev/null || /usr/local/bin/knoshop-agent version --json 2>/dev/null || true",
    )
    .await
    .ok()?;
    if code != 0 {
        return None;
    }
    stdout
        .lines()
        .rev()
        .find(|line| line.trim_start().starts_with('{'))
        .and_then(|line| serde_json::from_str::<AgentVersionInfo>(line).ok())
}

/// 从统一事件流或纯 JSON 输出中提取最后一个结构化结果。
pub fn parse_agent_result(stdout: &str) -> Option<Value> {
    for line in stdout.lines().rev() {
        let line = line.trim();
        if let Some(event) = AgentEvent::parse_line(line) {
            if let AgentEvent::Result { data } = event {
                return Some(data);
            }
        } else if line.starts_with('{') {
            if let Ok(value) = serde_json::from_str::<Value>(line) {
                return Some(value);
            }
        }
    }
    None
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentStatusInfo {
    #[serde(rename = "serverId")]
    pub server_id: String,
    #[serde(rename = "expectedVersion")]
    pub expected_version: String,
    #[serde(rename = "expectedProtocol")]
    pub expected_protocol: u32,
    pub status: String,
    pub version: Option<String>,
    pub protocol: Option<u32>,
    pub arch: Option<String>,
    pub path: Option<String>,
    #[serde(rename = "nginxVersion")]
    pub nginx_version: Option<String>,
    #[serde(rename = "nginxAvailableDir")]
    pub nginx_available_dir: Option<String>,
    pub detail: Option<String>,
}

impl AgentStatusInfo {
    fn base(server: &ServerRow) -> Self {
        Self {
            server_id: server.id.clone(),
            expected_version: AGENT_VERSION.to_string(),
            expected_protocol: PROTOCOL_VERSION,
            status: "missing".into(),
            version: None,
            protocol: None,
            arch: None,
            path: None,
            nginx_version: None,
            nginx_available_dir: None,
            detail: None,
        }
    }
}

/// 探测目标机 agent 健康状态：版本、协议、路径与 doctor 结果。
/// 同步诊断与修复作业共用同一套 doctor 事件输出。
pub async fn agent_status(
    server: &ServerRow,
    secret_box: &SecretBox,
) -> AppResult<AgentStatusInfo> {
    let mut info = AgentStatusInfo::base(server);
    let (stdout, stderr, code) = if server.kind == "local" {
        let binary = local_agent_binary(None).ok_or_else(|| {
            AppError::internal(
                "knoshop-agent binary not found locally; build with scripts/build-agent.sh",
            )
        })?;
        let output = tokio::process::Command::new(binary)
            .arg("doctor")
            .stdin(std::process::Stdio::null())
            .output()
            .await
            .map_err(|e| AppError::internal(format!("run local agent doctor failed: {e}")))?;
        (
            String::from_utf8_lossy(&output.stdout).to_string(),
            String::from_utf8_lossy(&output.stderr).to_string(),
            output.status.code().unwrap_or(1) as i64,
        )
    } else {
        ssh::exec_command(
            server,
            secret_box,
            "knoshop-agent doctor 2>&1 || /usr/local/bin/knoshop-agent doctor 2>&1 || true",
        )
        .await?
    };
    let result = parse_agent_result(&stdout);
    let version_info = result
        .as_ref()
        .and_then(|v| serde_json::from_value::<AgentVersionInfo>(v.clone()).ok());
    info.version = result
        .as_ref()
        .and_then(|v| v.get("version").and_then(Value::as_str))
        .map(str::to_string)
        .or_else(|| version_info.as_ref().map(|v| v.version.clone()));
    info.protocol = result
        .as_ref()
        .and_then(|v| v.get("protocol").and_then(Value::as_u64))
        .map(|v| v as u32)
        .or_else(|| version_info.as_ref().map(|v| v.protocol));
    info.arch = result
        .as_ref()
        .and_then(|v| v.get("arch").and_then(Value::as_str))
        .map(str::to_string)
        .or_else(|| version_info.as_ref().map(|v| v.arch.clone()));
    info.nginx_version = result
        .as_ref()
        .and_then(|v| v.get("nginxVersion").and_then(Value::as_str))
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    info.nginx_available_dir = result
        .as_ref()
        .and_then(|v| v.get("nginxAvailableDir").and_then(Value::as_str))
        .map(str::to_string);

    if result.is_some() && code == 0 {
        if info.version.as_deref() == Some(AGENT_VERSION) && info.protocol == Some(PROTOCOL_VERSION)
        {
            info.status = "healthy".into();
            info.detail = Some("agent 版本与协议一致，doctor 通过".into());
        } else {
            info.status = "outdated".into();
            info.detail = Some(format!(
                "目标机 agent {} (协议 {:?}) 与控制端 {} (协议 {}) 不一致",
                info.version.as_deref().unwrap_or("unknown"),
                info.protocol,
                AGENT_VERSION,
                PROTOCOL_VERSION
            ));
        }
    } else if result.is_some() {
        info.status = "unhealthy".into();
        info.detail = Some(format!("agent doctor 退出码 {code}: {}", stderr.trim()));
    } else {
        info.status = "missing".into();
        info.detail = Some("未找到可执行的 knoshop-agent；请点击「修复 Agent」下发".into());
    }
    if server.kind == "ssh" && info.path.is_none() && info.status == "healthy" {
        if let Ok((out, _, _)) = ssh::exec_command(
            server,
            secret_box,
            "command -v knoshop-agent || echo /usr/local/bin/knoshop-agent",
        )
        .await
        {
            info.path = out.lines().next().map(|s| s.trim().to_string());
        }
    }
    Ok(info)
}

pub struct RemoteAgent {
    pub path: String,
}

/// 确保目标机已安装匹配版本的 agent；首次连接下发、版本不一致自动升级。
pub async fn ensure_agent(
    server: &ServerRow,
    secret_box: &SecretBox,
    sink: &dyn RunSink,
    job_id: &str,
) -> AppResult<RemoteAgent> {
    ensure_agent_with_options(server, secret_box, sink, job_id, false).await
}

/// `force=true` 时忽略本地版本缓存比较，仍按 sha256 判断是否真的需要替换。
pub async fn ensure_agent_with_options(
    server: &ServerRow,
    secret_box: &SecretBox,
    sink: &dyn RunSink,
    job_id: &str,
    force: bool,
) -> AppResult<RemoteAgent> {
    let existing = remote_agent_version(server, secret_box).await;
    if !force {
        if let Some(info) = &existing {
            if info.version == AGENT_VERSION && info.protocol == PROTOCOL_VERSION {
                sink.install(
                    job_id,
                    AGENT_BIN_NAME,
                    "distribution",
                    Some(info.version.as_str()),
                    "up-to-date",
                    Some("目标机 agent 版本一致"),
                );
                let path = ssh::exec_command(
                    server,
                    secret_box,
                    "command -v knoshop-agent || echo /usr/local/bin/knoshop-agent",
                )
                .await
                .map(|(out, _, _)| {
                    out.lines()
                        .next()
                        .unwrap_or(REMOTE_AGENT_PATH)
                        .trim()
                        .to_string()
                })
                .unwrap_or_else(|_| REMOTE_AGENT_PATH.to_string());
                return Ok(RemoteAgent { path });
            }
        }
    }

    let arch = existing.as_ref().map(|i| i.arch.as_str());
    let local_path = local_agent_binary(arch).ok_or_else(|| {
        AppError::internal(format!(
            "knoshop-agent binary not found; build it with scripts/build-agent.sh or set KNOSHOP_AGENT_BIN"
        ))
    })?;
    let bytes = tokio::fs::read(&local_path)
        .await
        .map_err(|e| AppError::internal(format!("read local agent failed: {e}")))?;
    let checksum = sha256_hex(&bytes);
    sink.install(
        job_id,
        AGENT_BIN_NAME,
        "sftp",
        Some(AGENT_VERSION),
        "uploading",
        Some(&format!("sha256={checksum}")),
    );

    let staged = format!(
        "/tmp/knoshop-agent-{}-{}",
        checksum[..12].to_string(),
        std::process::id()
    );
    ssh::upload_file(server, secret_box, &staged, &bytes).await?;
    let verify = format!("sha256sum {}", sh_quote(&staged));
    let (out, _, code) = ssh::exec_command(server, secret_box, &verify).await?;
    if code != 0 || !out.starts_with(&checksum) {
        return Err(AppError::internal("agent upload checksum mismatch"));
    }

    // 优先安装到 /usr/local/bin；无提权条件时回退 ~/.local/bin，保证非 root 也能自动升级。
    // 升级前备份旧二进制，替换后立即执行 version --json 冒烟校验；失败自动恢复备份。
    let install_cmd =
        build_agent_install_script(&staged, &checksum, AGENT_VERSION, std::process::id());
    let (out, err, code) = ssh::exec_command(server, secret_box, &install_cmd).await?;
    let _ = ssh::exec_command(server, secret_box, &format!("rm -f {}", sh_quote(&staged))).await;
    if code != 0 || out.contains("AGENT_SMOKE_FAILED=1") {
        if out.contains("AGENT_SMOKE_FAILED=1") {
            sink.install(
                job_id,
                AGENT_BIN_NAME,
                "sftp",
                Some(AGENT_VERSION),
                "rollback",
                Some("冒烟校验失败，已恢复升级前二进制"),
            );
        }
        return Err(AppError::internal(format!(
            "install knoshop-agent failed: {}",
            err.trim()
        )));
    }
    let path = out
        .lines()
        .find_map(|line| line.strip_prefix("AGENT_PATH="))
        .unwrap_or(REMOTE_AGENT_PATH)
        .trim()
        .to_string();
    sink.install(
        job_id,
        AGENT_BIN_NAME,
        "sftp",
        Some(AGENT_VERSION),
        if existing.is_some() {
            "upgraded"
        } else {
            "installed"
        },
        Some(&path),
    );
    Ok(RemoteAgent { path })
}

/// 原子安装脚本：先备份旧二进制，sha256 一致时跳过替换，替换后立即做 version 冒烟校验，
/// 失败恢复备份并返回 AGENT_SMOKE_FAILED=1，避免坏二进制导致后续所有作业不可用。
pub fn build_agent_install_script(staged: &str, checksum: &str, version: &str, pid: u32) -> String {
    format!(
        "set -e\n\
         if [ \"$(id -u)\" -eq 0 ] || sudo -n true 2>/dev/null; then \
           target={bin}; root_install=1; \
         else \
           target=\"$HOME/.local/bin/knoshop-agent\"; root_install=0; \
         fi\n\
         backup=\"$target.bak.{pid}\"\n\
         had_backup=0\n\
         if [ -x \"$target\" ]; then cp -p \"$target\" \"$backup\" && had_backup=1; fi\n\
         if [ \"$root_install\" -eq 1 ]; then \
           if [ ! -x \"$target\" ] || [ \"$(sha256sum \"$target\" | cut -d' ' -f1)\" != {checksum} ]; then \
             install -m 0755 {staged} \"$target.tmp\" && mv -f \"$target.tmp\" \"$target\"; \
           fi; \
         else \
           mkdir -p \"$(dirname \"$target\")\"; \
           if [ ! -x \"$target\" ] || [ \"$(sha256sum \"$target\" | cut -d' ' -f1)\" != {checksum} ]; then \
             cp {staged} \"$target.tmp\" && chmod 0755 \"$target.tmp\" && mv -f \"$target.tmp\" \"$target\"; \
           fi; \
         fi\n\
         if ! \"$target\" version --json 2>/dev/null | grep -q '\"version\":\"{version}\"'; then \
           if [ \"$had_backup\" -eq 1 ]; then mv -f \"$backup\" \"$target\"; else rm -f \"$target\"; fi; \
           printf 'AGENT_SMOKE_FAILED=1\\n'; exit 1; \
         fi\n\
         if [ \"$had_backup\" -eq 1 ]; then rm -f \"$backup\"; fi\n\
         printf 'AGENT_PATH=%s\\n' \"$target\"",
        bin = sh_quote(REMOTE_AGENT_PATH),
        staged = sh_quote(staged),
        checksum = sh_quote(checksum),
        version = version,
    )
}

fn env_exports(extra_env: &HashMap<String, String>) -> String {
    let mut out = String::new();
    for (key, value) in extra_env {
        out.push_str(&format!("export {}={}\n", key, sh_quote(value)));
    }
    out
}

/// 执行远程 agent 子命令；plan_json 上传到作业临时目录，统一事件经 handle_line 投递。
pub async fn run_agent_remote(
    server: &ServerRow,
    secret_box: &SecretBox,
    args: &[String],
    plan_json: Option<&str>,
    extra_env: &HashMap<String, String>,
    sink: Arc<dyn RunSink>,
    job_id: &str,
    cancel: Arc<Notify>,
) -> AppResult<i64> {
    let agent = ensure_agent(server, secret_box, sink.as_ref(), job_id).await?;
    let remote_dir = format!("/tmp/knoshop-{job_id}");
    ssh::upload_file(server, secret_box, &format!("{remote_dir}/.keep"), b"").await?;
    let mut command = format!("cd {}\n{}", sh_quote(&remote_dir), env_exports(extra_env));
    if let Some(plan) = plan_json {
        let plan_path = format!("{remote_dir}/plan.json");
        ssh::upload_file(server, secret_box, &plan_path, plan.as_bytes()).await?;
        command.push_str(&format!(
            "export KSHOP_PLAN_FILE={}\n",
            sh_quote(&plan_path)
        ));
    }
    let args_str = args
        .iter()
        .map(|a| sh_quote(a))
        .collect::<Vec<_>>()
        .join(" ");
    let sudo = if server.sudo_mode == "password" {
        "sudo -S -H"
    } else {
        "sudo -n -H"
    };
    command.push_str(&format!(
        "if [ \"$(id -u)\" -eq 0 ]; then exec {} {}; else exec {} {} {}; fi",
        sh_quote(&agent.path),
        args_str,
        sudo,
        sh_quote(&agent.path),
        args_str
    ));

    let secret = ssh::load_secret(server, secret_box)?;
    let (handle, _fp) = ssh::connect(server, secret.as_deref()).await?;
    let mut channel = handle
        .channel_open_session()
        .await
        .map_err(|e| AppError::internal(format!("channel open failed: {e}")))?;
    channel
        .exec(false, command)
        .await
        .map_err(|e| AppError::internal(format!("exec agent failed: {e}")))?;

    let mut code = 1i64;
    loop {
        let message = tokio::select! {
            _ = cancel.notified() => {
                let _ = handle.disconnect(russh::Disconnect::ByApplication, "cancelled", "english");
                return Ok(-1);
            }
            message = channel.wait() => message,
        };
        match message {
            Some(russh::ChannelMsg::Data { ref data }) => {
                for line in String::from_utf8_lossy(data).lines() {
                    handle_line(job_id, line, "stdout", sink.as_ref());
                }
            }
            Some(russh::ChannelMsg::ExtendedData { ref data, .. }) => {
                for line in String::from_utf8_lossy(data).lines() {
                    handle_line(job_id, line, "stderr", sink.as_ref());
                }
            }
            Some(russh::ChannelMsg::ExitStatus { exit_status }) => code = exit_status as i64,
            Some(russh::ChannelMsg::Close) | None => break,
            _ => {}
        }
    }
    let _ = handle
        .disconnect(russh::Disconnect::ByApplication, "done", "english")
        .await;
    Ok(code)
}

/// 本地执行 agent 子命令（控制端管理本机时使用同一套协议）。
pub async fn run_agent_local(
    args: &[String],
    plan_path: Option<&str>,
    extra_env: &HashMap<String, String>,
    sink: Arc<dyn RunSink>,
    job_id: &str,
    cancel: Arc<Notify>,
) -> AppResult<i64> {
    let binary = local_agent_binary(None)
        .ok_or_else(|| AppError::internal("knoshop-agent binary not found locally"))?;
    let mut command = tokio::process::Command::new(binary);
    command.args(args);
    if let Some(plan) = plan_path {
        command.env("KSHOP_PLAN_FILE", plan);
    }
    for (key, value) in extra_env {
        command.env(key, value);
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|e| AppError::internal(format!("spawn knoshop-agent failed: {e}")))?;
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");
    let out_sink = sink.clone();
    let out_job = job_id.to_string();
    let out_task = tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            handle_line(&out_job, &line, "stdout", out_sink.as_ref());
        }
    });
    let err_sink = sink.clone();
    let err_job = job_id.to_string();
    let err_task = tokio::spawn(async move {
        use tokio::io::{AsyncBufReadExt, BufReader};
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            handle_line(&err_job, &line, "stderr", err_sink.as_ref());
        }
    });
    let code = tokio::select! {
        _ = cancel.notified() => {
            let _ = child.kill().await;
            let _ = out_task.await;
            let _ = err_task.await;
            return Ok(-1);
        }
        status = child.wait() => match status {
            Ok(status) => status.code().unwrap_or(1) as i64,
            Err(e) => return Err(AppError::internal(format!("wait agent failed: {e}"))),
        }
    };
    let _ = out_task.await;
    let _ = err_task.await;
    Ok(code)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sha256_matches_known_vector() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }

    #[test]
    fn version_constants_aligned() {
        assert_eq!(PROTOCOL_VERSION, 2);
        assert!(!AGENT_VERSION.is_empty());
    }

    #[test]
    fn parses_agent_result_from_event_stream() {
        let output = format!(
            "{}\n{}\n",
            AgentEvent::info("doctor started").to_line(),
            AgentEvent::Result {
                data: serde_json::json!({"version": AGENT_VERSION, "protocol": PROTOCOL_VERSION}),
            }
            .to_line()
        );
        let value = parse_agent_result(&output).expect("result event");
        assert_eq!(value["version"], AGENT_VERSION);
        assert_eq!(value["protocol"], PROTOCOL_VERSION);
        assert_eq!(
            parse_agent_result("{\"version\":\"0.0.0\"}\n").unwrap()["version"],
            "0.0.0"
        );
        assert!(parse_agent_result("no result here").is_none());
    }

    #[test]
    fn install_script_backs_up_and_rolls_back_on_smoke_failure() {
        let script = build_agent_install_script("/tmp/staged", "deadbeef", AGENT_VERSION, 4242);
        assert!(script.contains("cp -p \"$target\" \"$backup\""));
        assert!(script.contains("sha256sum \"$target\""));
        assert!(script.contains("version --json"));
        assert!(script.contains("mv -f \"$backup\" \"$target\""));
        assert!(script.contains("AGENT_SMOKE_FAILED=1"));
    }
}
