//! SSH 远程执行（免 Agent）：host key 指纹校验、SFTP 上传、sudo 执行、日志回传。

use crate::contracts::{OsFingerprint, TestServerResult};
use crate::core::runner::{handle_line, normalize_shell, RunEnv, RunSink};
use crate::error::{AppError, AppResult, CODE_HOST_KEY_CHANGED, CODE_TARGET_UNREACHABLE};
use crate::security::SecretBox;
use crate::store::ServerRow;
use russh::client::{self, Handle};
use russh::keys::{HashAlg, PrivateKeyWithHashAlg};
use std::path::Path;
use std::sync::{Arc, Mutex};

pub type SshHandle = Handle<ClientHandler>;

pub struct ClientHandler {
    pub expected_fp: Option<String>,
    pub actual_fp: Mutex<Option<String>>,
}

impl client::Handler for ClientHandler {
    type Error = russh::Error;

    async fn check_server_key(
        &mut self,
        server_public_key: &russh::keys::PublicKeyOrCertificate,
    ) -> Result<bool, Self::Error> {
        let fingerprint = server_public_key
            .public_key()
            .fingerprint(HashAlg::Sha256)
            .to_string();
        *self.actual_fp.lock().unwrap() = Some(fingerprint.clone());
        match &self.expected_fp {
            None => Ok(true),
            Some(expected) => {
                let expected = expected.trim_start_matches("SHA256:");
                let actual = fingerprint.trim_start_matches("SHA256:");
                Ok(expected.eq_ignore_ascii_case(actual))
            }
        }
    }
}

pub(crate) fn load_secret(row: &ServerRow, secret_box: &SecretBox) -> AppResult<Option<String>> {
    match &row.secret_enc {
        Some(enc) => Some(secret_box.decrypt(enc)).transpose(),
        None => Ok(None),
    }
}

pub(crate) async fn connect(
    row: &ServerRow,
    secret: Option<&str>,
) -> AppResult<(SshHandle, Option<String>)> {
    let addr = format!("{}:{}", row.host, row.port);
    let handler = ClientHandler {
        expected_fp: row.host_key_fp.clone(),
        actual_fp: Mutex::new(None),
    };
    let config = Arc::new(client::Config {
        inactivity_timeout: Some(std::time::Duration::from_secs(600)),
        keepalive_interval: Some(std::time::Duration::from_secs(30)),
        ..client::Config::default()
    });

    let mut handle = russh::client::connect(config, addr.as_str(), handler)
        .await
        .map_err(|error| {
            let fp_locked = {
                // 从错误中拿不到指纹；指纹校验失败会以 HostKeyVerification 错误出现
                match &error {
                    russh::Error::UnknownKey => true,
                    _ => false,
                }
            };
            if fp_locked {
                AppError::new(
                    axum::http::StatusCode::FORBIDDEN,
                    CODE_HOST_KEY_CHANGED,
                    "remote host key fingerprint changed or unknown",
                )
                .with_detail("host", row.host.clone())
            } else {
                AppError::new(
                    axum::http::StatusCode::BAD_GATEWAY,
                    CODE_TARGET_UNREACHABLE,
                    format!("ssh connection failed: {error}"),
                )
                .with_detail("host", row.host.clone())
            }
        })?;

    let auth_result = match row.auth_type.as_str() {
        "password" => {
            let password = secret.unwrap_or_default();
            handle
                .authenticate_password(&row.username, password)
                .await?
        }
        "privateKey" => {
            let key = parse_private_key(secret)?;
            handle
                .authenticate_publickey(
                    &row.username,
                    PrivateKeyWithHashAlg::new(Arc::new(key), None),
                )
                .await?
        }
        _ => russh::client::AuthResult::Success,
    };
    if !matches!(auth_result, russh::client::AuthResult::Success) {
        return Err(AppError::unauthorized("ssh authentication rejected"));
    }
    Ok((handle, None))
}

fn parse_private_key(secret: Option<&str>) -> AppResult<russh::keys::PrivateKey> {
    let secret = secret.ok_or_else(|| AppError::validation("private key is empty"))?;
    if secret.contains('\n') || secret.contains("\\n") {
        let normalized = secret.replace("\\n", "\n");
        russh::keys::PrivateKey::from_openssh(&normalized)
            .map_err(|e| AppError::validation(format!("invalid private key: {e}")))
    } else {
        let path = Path::new(secret);
        if path.exists() {
            russh::keys::load_secret_key(path, None)
                .map_err(|e| AppError::validation(format!("failed to load private key: {e}")))
        } else {
            russh::keys::PrivateKey::from_openssh(secret)
                .map_err(|e| AppError::validation(format!("invalid private key: {e}")))
        }
    }
}

async fn exec_once(handle: &mut SshHandle, command: &str) -> AppResult<(String, String, i64)> {
    let mut channel = handle
        .channel_open_session()
        .await
        .map_err(|e| AppError::internal(format!("channel open failed: {e}")))?;
    channel
        .exec(false, command)
        .await
        .map_err(|e| AppError::internal(format!("exec failed: {e}")))?;

    let mut stdout = String::new();
    let mut stderr = String::new();
    let mut code: i64 = 0;
    while let Some(message) = channel.wait().await {
        match message {
            russh::ChannelMsg::Data { ref data } => stdout.push_str(&String::from_utf8_lossy(data)),
            russh::ChannelMsg::ExtendedData { ref data, .. } => {
                stderr.push_str(&String::from_utf8_lossy(data))
            }
            russh::ChannelMsg::ExitStatus { exit_status } => code = exit_status as i64,
            russh::ChannelMsg::Close => break,
            _ => {}
        }
    }
    Ok((stdout, stderr, code))
}

pub async fn test_connection(row: &ServerRow, secret_box: &SecretBox) -> TestServerResult {
    let started = std::time::Instant::now();
    let secret = match load_secret(row, secret_box) {
        Ok(secret) => secret,
        Err(error) => {
            return TestServerResult {
                ok: false,
                latency_ms: started.elapsed().as_millis() as i64,
                fingerprint: None,
                host_key_fp: None,
                sudo_available: false,
                error: Some(error.to_string()),
            }
        }
    };
    match connect(row, secret.as_deref()).await {
        Ok((mut handle, fp)) => {
            let result = exec_once(
                &mut handle,
                ". /etc/os-release; printf '%s|%s' \"$ID\" \"$VERSION_ID\"; printf '|'; uname -m; printf '|'; if command -v sudo >/dev/null 2>&1; then echo yes; else echo no; fi",
            )
            .await;
            let _ = handle
                .disconnect(russh::Disconnect::ByApplication, "done", "english")
                .await;
            match result {
                Ok((stdout, _stderr, _)) => {
                    let parts: Vec<&str> = stdout.trim().split('|').collect();
                    let arch = parts.get(2).copied().unwrap_or("x86_64");
                    TestServerResult {
                        ok: true,
                        latency_ms: started.elapsed().as_millis() as i64,
                        fingerprint: Some(OsFingerprint {
                            family: parts.first().copied().unwrap_or("unknown").to_string(),
                            version: parts.get(1).copied().unwrap_or("unknown").to_string(),
                            arch: normalize(arch).to_string(),
                        }),
                        host_key_fp: fp,
                        sudo_available: parts.get(3).copied() == Some("yes"),
                        error: None,
                    }
                }
                Err(error) => TestServerResult {
                    ok: false,
                    latency_ms: started.elapsed().as_millis() as i64,
                    fingerprint: None,
                    host_key_fp: fp,
                    sudo_available: false,
                    error: Some(error.to_string()),
                },
            }
        }
        Err(error) => TestServerResult {
            ok: false,
            latency_ms: started.elapsed().as_millis() as i64,
            fingerprint: None,
            host_key_fp: None,
            sudo_available: false,
            error: Some(error.to_string()),
        },
    }
}

fn normalize(arch: &str) -> &'static str {
    if arch == "aarch64" {
        "arm64"
    } else {
        "x86_64"
    }
}

/// 远程资源探测：上传组件脚本到临时目录，运行 system/probe 后清理，返回 ::knoshop:result: JSON。
pub async fn probe_overview(
    row: &ServerRow,
    secret_box: &SecretBox,
    script_content: &str,
) -> AppResult<String> {
    let secret = load_secret(row, secret_box)?;
    let (mut handle, _fp) = connect(row, secret.as_deref()).await?;
    let remote_dir = format!("/tmp/knoshop-probe-{}", uuid::Uuid::now_v7());
    let upload = async {
        let channel = handle.channel_open_session().await?;
        let sftp = russh_sftp::client::SftpSession::new(channel.into_stream()).await?;
        sftp.create_dir(&remote_dir).await.ok();
        write_remote(
            &sftp,
            &format!("{remote_dir}/component.sh"),
            script_content.as_bytes(),
        )
        .await?;
        Ok::<(), crate::error::AppError>(())
    }
    .await;
    let result = match upload {
        Ok(()) => {
            let command = format!(
                "KSHOP_COMPONENT_KEY=system KSHOP_COMPONENT_ACTION=probe KSHOP_PARAM_SHELL=bash sh {remote_dir}/component.sh; rc=$?; rm -rf {remote_dir}; exit $rc"
            );
            exec_once(&mut handle, &command).await
        }
        Err(error) => Err(error),
    };
    let _ = handle
        .disconnect(russh::Disconnect::ByApplication, "done", "english")
        .await;
    let (stdout, _stderr, code) = result?;
    if code != 0 {
        return Err(crate::error::AppError::internal(format!(
            "remote probe exited {code}"
        )));
    }
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("::knoshop:result:"))
        .map(str::to_string)
        .ok_or_else(|| crate::error::AppError::internal("remote probe returned no result"))
}

/// 远程执行：上传脚本 + plan + run.sh，运行并按行回传。
/// `use_sudo`：服务包安装需要 sudo；应用部署等免提权脚本传 false。
pub async fn run_remote(
    row: &ServerRow,
    secret_box: &SecretBox,
    script_content: &str,
    plan_json: &str,
    env: &RunEnv,
    sink: Arc<dyn RunSink>,
    job_id: &str,
    cancel: Arc<tokio::sync::Notify>,
    use_sudo: bool,
) -> AppResult<i64> {
    run_remote_script(
        row,
        secret_box,
        "install.sh",
        script_content,
        plan_json,
        env,
        sink,
        job_id,
        cancel,
        use_sudo,
    )
    .await
}

/// 上传并执行指定名称的远端脚本（install.sh / verify.sh / rollback.sh）。
pub async fn run_remote_script(
    row: &ServerRow,
    secret_box: &SecretBox,
    script_name: &str,
    script_content: &str,
    plan_json: &str,
    env: &RunEnv,
    sink: Arc<dyn RunSink>,
    job_id: &str,
    cancel: Arc<tokio::sync::Notify>,
    use_sudo: bool,
) -> AppResult<i64> {
    let secret = load_secret(row, secret_box)?;
    let (handle, _fp) = connect(row, secret.as_deref()).await?;
    let remote_dir = format!("/tmp/knoshop-{}", env.job_id);

    let upload = async {
        let channel = handle.channel_open_session().await?;
        let sftp = russh_sftp::client::SftpSession::new(channel.into_stream()).await?;
        sftp.create_dir(&remote_dir).await.ok();
        write_remote(
            &sftp,
            &format!("{remote_dir}/{script_name}"),
            script_content.as_bytes(),
        )
        .await?;
        write_remote(
            &sftp,
            &format!("{remote_dir}/plan.json"),
            plan_json.as_bytes(),
        )
        .await?;
        let run_script = build_run_script(row, env, use_sudo, script_name);
        write_remote(
            &sftp,
            &format!("{remote_dir}/run.sh"),
            run_script.as_bytes(),
        )
        .await?;
        sftp.close().await.ok();
        Ok::<(), AppError>(())
    };
    upload.await.map_err(|e: AppError| {
        let _ = handle.disconnect(russh::Disconnect::ByApplication, "upload failed", "english");
        e
    })?;

    let command = format!("bash {remote_dir}/run.sh");
    let mut channel = match handle.channel_open_session().await {
        Ok(channel) => channel,
        Err(error) => {
            let _ = handle.disconnect(russh::Disconnect::ByApplication, "failed", "english");
            return Err(AppError::internal(format!("channel open failed: {error}")));
        }
    };
    if let Err(error) = channel.exec(false, command).await {
        let _ = handle.disconnect(russh::Disconnect::ByApplication, "failed", "english");
        return Err(AppError::internal(format!("exec failed: {error}")));
    }

    let mut code: i64 = 1;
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

async fn write_remote(
    sftp: &russh_sftp::client::SftpSession,
    path: &str,
    data: &[u8],
) -> AppResult<()> {
    use tokio::io::AsyncWriteExt;
    let mut file = sftp
        .create(path)
        .await
        .map_err(|e| AppError::internal(format!("sftp create {path} failed: {e}")))?;
    file.write_all(data)
        .await
        .map_err(|e| AppError::internal(format!("sftp write {path} failed: {e}")))?;
    file.flush()
        .await
        .map_err(|e| AppError::internal(format!("sftp flush {path} failed: {e}")))?;
    Ok(())
}

fn build_run_script(row: &ServerRow, env: &RunEnv, use_sudo: bool, script_name: &str) -> String {
    let (shell, fallback) = normalize_shell(&env.shell);
    let sudo = if use_sudo {
        if row.sudo_mode == "password" {
            format!("exec sudo -S {shell} ./{script_name}")
        } else {
            format!("exec sudo -n {shell} ./{script_name}")
        }
    } else {
        format!("exec {shell} ./{script_name}")
    };
    let mut extra = String::new();
    for (key, value) in &env.extra_env {
        extra.push_str(&format!("export {}={}\n", key, sh_quote(value)));
    }
    let warning = if fallback {
        "echo 'fish 与 POSIX 作业脚本不兼容，已回退到 sh 执行' >&2\n"
    } else {
        ""
    };
    format!(
        "#!/usr/bin/env bash\nset -Eeuo pipefail\ncd {}\n{warning}export KSHOP_JOB_ID={}\nexport KSHOP_PACK_CODE={}\nexport KSHOP_PLAN_FILE=./plan.json\nexport KSHOP_OS_FAMILY={}\nexport KSHOP_OS_VERSION={}\nexport KSHOP_ARCH={}\nexport KSHOP_DRY_RUN={}\nexport KSHOP_FORCE={}\n{}{}\n",
        sh_quote(&format!("/tmp/knoshop-{}", env.job_id)),
        sh_quote(&env.job_id),
        sh_quote(&env.pack_code),
        sh_quote(&env.fingerprint.family),
        sh_quote(&env.fingerprint.version),
        sh_quote(&env.fingerprint.arch),
        if env.dry_run { "1" } else { "0" },
        if env.force { "1" } else { "0" },
        extra,
        sudo
    )
}

fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// 打开交互式 shell 通道（PTY + shell）；返回 (handle, channel)，两者需同时存活。
pub async fn open_shell_channel(
    row: &ServerRow,
    secret_box: &SecretBox,
    cols: u32,
    rows: u32,
) -> AppResult<(SshHandle, russh::Channel<client::Msg>)> {
    let secret = load_secret(row, secret_box)?;
    let (handle, _fp) = connect(row, secret.as_deref()).await?;
    let channel = handle
        .channel_open_session()
        .await
        .map_err(|e| AppError::internal(format!("channel open failed: {e}")))?;
    channel
        .request_pty(false, "xterm-256color", cols, rows, 0, 0, &[])
        .await
        .map_err(|e| AppError::internal(format!("pty request failed: {e}")))?;
    channel
        .request_shell(false)
        .await
        .map_err(|e| AppError::internal(format!("shell request failed: {e}")))?;
    Ok((handle, channel))
}

/// 单次远程命令（用于部署状态查询等轻量探针），返回 (stdout, stderr, exit_code)。
pub async fn exec_command(
    row: &ServerRow,
    secret_box: &SecretBox,
    command: &str,
) -> AppResult<(String, String, i64)> {
    let secret = load_secret(row, secret_box)?;
    let (mut handle, _fp) = connect(row, secret.as_deref()).await?;
    let result = exec_once(&mut handle, command).await;
    let _ = handle
        .disconnect(russh::Disconnect::ByApplication, "done", "english")
        .await;
    result
}
