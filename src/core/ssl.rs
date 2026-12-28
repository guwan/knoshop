//! SSL 证书管理：Let's Encrypt / ZeroSSL 签发、检测、续期与 nginx 配置。
//! 复用组件作业管线（job/SSE/单机锁），脚本内嵌随二进制分发。

use crate::contracts::{
    CreateSslCertRequest, JobEvent, JobInfo, JobStatus, SslCertInfo, StateEvent,
};
use crate::core::deploy::server_row_for;
use crate::core::fetcher;
use crate::core::job::{local_fingerprint, CtxSink};
use crate::core::runner::RunEnv;
use crate::core::{runner, ssh};
use crate::error::{AppError, AppResult};
use crate::state::{AppState, Ctx};
use crate::store::now_iso;
use std::collections::HashMap;
use std::sync::Arc;

pub const SSL_SCRIPT: &str = include_str!("../../scripts/ssl/cert.sh");
const SSL_PACK_PREFIX: &str = "ssl:";

/// 域名格式白名单：字母数字与点/横线，须有 TLD，防止写入 nginx conf 与 run.sh 的怪值。
fn valid_domain(domain: &str) -> bool {
    !domain.is_empty()
        && domain.len() <= 253
        && domain
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-'))
        && domain.contains('.')
        && !domain.starts_with(['.', '-'])
        && !domain.ends_with(['.', '-'])
        && !domain.contains("..")
}

fn valid_email(email: &str) -> bool {
    email.is_empty()
        || (email.contains('@')
            && email.len() <= 254
            && email
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '@' | '.' | '-' | '_' | '+')))
}

/// EAB 凭据为 base64url 字符集。
fn valid_eab(value: &str) -> bool {
    value.is_empty()
        || (value.len() <= 512
            && value
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '=')))
}

fn validate_request(req: &CreateSslCertRequest) -> AppResult<()> {
    if !valid_domain(req.domain.trim()) {
        return Err(AppError::validation("domain 格式不合法"));
    }
    if !valid_email(req.email.trim()) {
        return Err(AppError::validation("email 格式不合法"));
    }
    if !matches!(req.ca.as_str(), "letsencrypt" | "zerossl") {
        return Err(AppError::validation("ca 必须是 letsencrypt 或 zerossl"));
    }
    if req.ca == "zerossl" && (req.eab_kid.trim().is_empty() || req.eab_hmac_key.trim().is_empty())
    {
        return Err(AppError::validation("ZeroSSL 需要提供 EAB kid 与 hmac key"));
    }
    if !valid_eab(&req.eab_kid) || !valid_eab(&req.eab_hmac_key) {
        return Err(AppError::validation("EAB 凭据格式不合法"));
    }
    if !(0..=65535).contains(&req.app_port) {
        return Err(AppError::validation("appPort 必须是 0..65535"));
    }
    Ok(())
}

fn cert_info(row: &crate::store::SslCertRow) -> SslCertInfo {
    SslCertInfo {
        id: row.id.clone(),
        server_id: row.server_id.clone(),
        domain: row.domain.clone(),
        ca: row.ca.clone(),
        email: row.email.clone(),
        app_port: row.app_port,
        auto_renew: row.auto_renew,
        cert_path: (!row.cert_path.is_empty()).then_some(row.cert_path.clone()),
        expires_at: (!row.expires_at.is_empty()).then_some(row.expires_at.clone()),
        issuer: (!row.issuer.is_empty()).then_some(row.issuer.clone()),
        last_checked_at: (!row.last_checked_at.is_empty()).then_some(row.last_checked_at.clone()),
        last_job_id: (!row.last_job_id.is_empty()).then_some(row.last_job_id.clone()),
        created_at: row.created_at.clone(),
    }
}

pub fn list_certs(ctx: &Ctx, server_id: Option<&str>) -> AppResult<Vec<SslCertInfo>> {
    Ok(ctx
        .store
        .list_ssl_certs(server_id)?
        .iter()
        .map(cert_info)
        .collect())
}

/// 创建 SSL 证书记录并下发签发作业。
pub async fn create_cert(
    ctx: Arc<Ctx>,
    actor_user_id: &str,
    req: &CreateSslCertRequest,
) -> AppResult<JobInfo> {
    let domain = req.domain.trim().to_lowercase();
    let mut req = req.clone();
    req.domain = domain;
    validate_request(&req)?;
    server_row_for(ctx.store.as_ref(), &req.server_id)?;

    // 同机同域唯一
    let existing = ctx.store.list_ssl_certs(Some(&req.server_id))?;
    if existing.iter().any(|row| row.domain == req.domain) {
        return Err(AppError::validation(format!(
            "证书 {} 已存在于该服务器",
            req.domain
        )));
    }

    let id = uuid::Uuid::now_v7().to_string();
    let now = now_iso();
    ctx.store.insert_ssl_cert(&crate::store::SslCertRow {
        id: id.clone(),
        server_id: req.server_id.clone(),
        domain: req.domain.clone(),
        ca: req.ca.clone(),
        email: req.email.trim().to_string(),
        eab_kid: req.eab_kid.trim().to_string(),
        eab_hmac_key: req.eab_hmac_key.trim().to_string(),
        app_port: req.app_port,
        auto_renew: req.auto_renew,
        cert_path: String::new(),
        expires_at: String::new(),
        issuer: String::new(),
        last_checked_at: String::new(),
        last_job_id: String::new(),
        created_at: now.clone(),
        updated_at: now,
    })?;
    ctx.store.audit(
        actor_user_id,
        "create-ssl-cert",
        &id,
        Some(&serde_json::json!({ "domain": req.domain, "ca": req.ca }).to_string()),
    )?;
    create_ssl_job(&ctx, actor_user_id, &id, "issue").await
}

/// 对已有证书下发动作作业（issue|renew|detect|nginx-config）。
pub async fn cert_action(
    ctx: Arc<Ctx>,
    actor_user_id: &str,
    cert_id: &str,
    action: &str,
    app_port: Option<i64>,
) -> AppResult<JobInfo> {
    let row = ctx
        .store
        .get_ssl_cert(cert_id)?
        .ok_or_else(|| AppError::not_found("ssl cert not found"))?;
    if !matches!(action, "issue" | "renew" | "detect" | "nginx-config") {
        return Err(AppError::validation("不支持的证书动作"));
    }
    if action == "nginx-config" {
        if let Some(port) = app_port {
            if !(0..=65535).contains(&port) {
                return Err(AppError::validation("appPort 必须是 0..65535"));
            }
            ctx.store.update_ssl_cert_app_port(cert_id, port)?;
        }
    }
    ctx.store.audit(
        actor_user_id,
        &format!("ssl-cert-{action}"),
        cert_id,
        Some(&format!("domain={}", row.domain)),
    )?;
    create_ssl_job(&ctx, actor_user_id, cert_id, action).await
}

pub fn patch_cert(
    ctx: &Ctx,
    actor_username: &str,
    cert_id: &str,
    auto_renew: bool,
) -> AppResult<()> {
    ctx.store
        .get_ssl_cert(cert_id)?
        .ok_or_else(|| AppError::not_found("ssl cert not found"))?;
    ctx.store.set_ssl_cert_auto_renew(cert_id, auto_renew)?;
    ctx.store.audit(
        actor_username,
        "update-ssl-cert",
        cert_id,
        Some(&format!("autoRenew={auto_renew}")),
    )?;
    Ok(())
}

pub fn delete_cert(
    ctx: &Ctx,
    actor_username: &str,
    cert_id: &str,
) -> AppResult<crate::store::SslCertRow> {
    let row = ctx
        .store
        .get_ssl_cert(cert_id)?
        .ok_or_else(|| AppError::not_found("ssl cert not found"))?;
    ctx.store.delete_ssl_cert(cert_id)?;
    ctx.store.audit(
        actor_username,
        "delete-ssl-cert",
        cert_id,
        Some(&format!("domain={}", row.domain)),
    )?;
    Ok(row)
}

/// SSL 证书作业入口：与组件作业同管线（单机锁 + 全局并发 + SSE）。
pub async fn create_ssl_job(
    ctx: &Arc<Ctx>,
    actor_user_id: &str,
    cert_id: &str,
    action: &str,
) -> AppResult<JobInfo> {
    let row = ctx
        .store
        .get_ssl_cert(cert_id)?
        .ok_or_else(|| AppError::not_found("ssl cert not found"))?;
    let server_id = row.server_id.clone();

    // 单机作业互斥（与组件/部署作业共用 per_server 槽位）
    if let Some(active) = ctx.per_server.lock().unwrap().get(&server_id) {
        let status = ctx
            .store
            .get_job(active)
            .ok()
            .flatten()
            .map(|job| job.status);
        if matches!(status, Some(JobStatus::Queued) | Some(JobStatus::Running)) {
            return Err(AppError::new(
                axum::http::StatusCode::CONFLICT,
                "KSH-5201",
                "another job is already running on this server",
            )
            .with_detail("jobId", active.clone()));
        }
    }
    if ctx.global_slots.available_permits() == 0 {
        return Err(AppError::new(
            axum::http::StatusCode::TOO_MANY_REQUESTS,
            "KSH-5202",
            "global job concurrency limit reached",
        ));
    }

    let job_id = uuid::Uuid::now_v7().to_string();
    let pack_code = format!("{SSL_PACK_PREFIX}{action}");
    let params_json = serde_json::json!({
        "certId": cert_id,
        "action": action,
        "domain": row.domain,
        "ca": row.ca,
        "email": row.email,
        "appPort": row.app_port,
        "serverId": server_id,
    })
    .to_string();
    ctx.store.insert_job(
        &job_id,
        &server_id,
        &pack_code,
        &params_json,
        actor_user_id,
        &now_iso(),
        None,
    )?;
    ctx.store
        .update_ssl_cert_state(cert_id, None, None, None, &job_id)?;
    ctx.per_server
        .lock()
        .unwrap()
        .insert(server_id.clone(), job_id.clone());
    let cancel = Arc::new(tokio::sync::Notify::new());
    ctx.cancels
        .lock()
        .unwrap()
        .insert(job_id.clone(), cancel.clone());

    let ctx_clone = ctx.clone();
    let job_id_clone = job_id.clone();
    let server_id_owned = server_id.clone();
    let cert_id_owned = cert_id.to_string();
    let action_owned = action.to_string();
    let params_owned = params_json.clone();
    tokio::spawn(async move {
        execute_ssl_job(
            ctx_clone,
            &job_id_clone,
            &server_id_owned,
            &cert_id_owned,
            &action_owned,
            &params_owned,
            cancel,
        )
        .await;
    });
    ctx.store
        .get_job(&job_id)?
        .ok_or_else(|| AppError::internal("job vanished right after insert"))
}

fn fail_ssl_job(ctx: &Ctx, job_id: &str, server_id: &str, message: &str) {
    let _ = ctx.store.set_job_status(
        job_id,
        "failed",
        None,
        Some(&now_iso()),
        None,
        Some(message),
    );
    ctx.per_server.lock().unwrap().remove(server_id);
    ctx.emit(
        job_id,
        JobEvent::State(StateEvent {
            status: JobStatus::Failed,
            step: None,
            label: None,
        }),
    );
    ctx.notify_job_finished(
        job_id,
        "failed",
        &format!("{SSL_PACK_PREFIX}ssl"),
        Some(message),
    );
}

#[allow(clippy::too_many_arguments)]
async fn execute_ssl_job(
    self_ctx: Arc<Ctx>,
    job_id: &str,
    server_id: &str,
    cert_id: &str,
    action: &str,
    params_json: &str,
    cancel: Arc<tokio::sync::Notify>,
) {
    let ctx = self_ctx;
    let config = ctx.config();
    let dir = fetcher::scratch_dir(&config.storage.data_dir, job_id);
    let _ = ctx
        .store
        .set_job_status(job_id, "running", Some(&now_iso()), None, None, None);
    ctx.emit(
        job_id,
        JobEvent::State(StateEvent {
            status: JobStatus::Running,
            step: None,
            label: None,
        }),
    );
    let _permit = match ctx.global_slots.clone().acquire_owned().await {
        Ok(permit) => permit,
        Err(_) => {
            fail_ssl_job(&ctx, job_id, server_id, "global slots closed");
            return;
        }
    };
    if let Err(error) = std::fs::create_dir_all(&dir)
        .and_then(|_| std::fs::write(dir.join("cert.sh"), SSL_SCRIPT))
        .and_then(|_| std::fs::write(dir.join("plan.json"), params_json))
    {
        fail_ssl_job(&ctx, job_id, server_id, &error.to_string());
        return;
    }

    let params: serde_json::Value = serde_json::from_str(params_json).unwrap_or_default();
    let row = match ctx.store.get_ssl_cert(cert_id) {
        Ok(Some(row)) => row,
        _ => {
            fail_ssl_job(&ctx, job_id, server_id, "ssl cert record vanished");
            return;
        }
    };
    let mut extra_env = HashMap::from([
        ("KSHOP_SSL_ACTION".to_string(), action.to_string()),
        (
            "KSHOP_SSL_DOMAIN".to_string(),
            params
                .get("domain")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
        ),
        (
            "KSHOP_SSL_CA".to_string(),
            params
                .get("ca")
                .and_then(|v| v.as_str())
                .unwrap_or("letsencrypt")
                .to_string(),
        ),
        (
            "KSHOP_SSL_EMAIL".to_string(),
            params
                .get("email")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string(),
        ),
        (
            "KSHOP_SSL_APP_PORT".to_string(),
            params
                .get("appPort")
                .and_then(|v| v.as_i64())
                .unwrap_or(0)
                .to_string(),
        ),
    ]);
    // ZeroSSL EAB 凭据随证书记录存储，签发/续期时传给脚本
    if matches!(action, "issue" | "renew")
        && params.get("ca").and_then(|v| v.as_str()) == Some("zerossl")
    {
        extra_env.insert("KSHOP_SSL_EAB_KID".to_string(), row.eab_kid.clone());
        extra_env.insert("KSHOP_SSL_EAB_HMAC".to_string(), row.eab_hmac_key.clone());
    }

    let fingerprint = if server_id == "local" {
        local_fingerprint()
    } else {
        ctx.stored_fingerprint(server_id)
            .unwrap_or_else(local_fingerprint)
    };
    let env = RunEnv {
        job_id: job_id.to_string(),
        pack_code: format!("{SSL_PACK_PREFIX}{action}"),
        fingerprint,
        plan_path: dir.join("plan.json").to_string_lossy().to_string(),
        dry_run: false,
        force: false,
        shell: "bash".to_string(),
        extra_env,
    };
    let sink: Arc<dyn runner::RunSink> = Arc::new(CtxSink(ctx.clone()));
    let result = match server_row_for(ctx.store.as_ref(), server_id) {
        Ok(server) if server.kind == "local" => {
            runner::run_local(&dir.join("cert.sh"), &env, job_id, sink, cancel).await
        }
        Ok(server) => {
            ssh::run_remote(
                &server,
                &ctx.secret_box,
                SSL_SCRIPT,
                params_json,
                &env,
                sink,
                job_id,
                cancel,
                true,
            )
            .await
        }
        Err(error) => Err(error),
    };
    ctx.per_server.lock().unwrap().remove(server_id);
    if ctx.is_cancelled(job_id) {
        let _ = std::fs::remove_dir_all(&dir);
        ctx.cleanup_job(job_id);
        return;
    }

    match result {
        Ok(0) => {
            // 成功：从 ::knoshop:result 回写证书状态
            if let Some(result_json) = ctx.store.get_job_result(job_id).ok().flatten() {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(&result_json) {
                    let _ = ctx.store.update_ssl_cert_state(
                        cert_id,
                        value
                            .get("certPath")
                            .and_then(|v| v.as_str())
                            .filter(|v| !v.is_empty()),
                        value
                            .get("expiresAt")
                            .and_then(|v| v.as_str())
                            .filter(|v| !v.is_empty()),
                        value
                            .get("issuer")
                            .and_then(|v| v.as_str())
                            .filter(|v| !v.is_empty()),
                        job_id,
                    );
                }
            }
            let _ = ctx.store.set_job_status(
                job_id,
                "succeeded",
                None,
                Some(&now_iso()),
                Some(0),
                None,
            );
            ctx.notify_job_finished(
                job_id,
                "succeeded",
                &format!("{SSL_PACK_PREFIX}{action}"),
                None,
            );
            ctx.emit(
                job_id,
                JobEvent::State(StateEvent {
                    status: JobStatus::Succeeded,
                    step: None,
                    label: None,
                }),
            );
        }
        Ok(code) => {
            let message = format!("ssl script exited with code {code}");
            let _ = ctx.store.set_job_status(
                job_id,
                "failed",
                None,
                Some(&now_iso()),
                Some(code),
                Some(&message),
            );
            ctx.notify_job_finished(
                job_id,
                "failed",
                &format!("{SSL_PACK_PREFIX}{action}"),
                Some(&message),
            );
            ctx.emit(
                job_id,
                JobEvent::State(StateEvent {
                    status: JobStatus::Failed,
                    step: None,
                    label: None,
                }),
            );
        }
        Err(error) => {
            let message = error.to_string();
            let _ = ctx.store.set_job_status(
                job_id,
                "failed",
                None,
                Some(&now_iso()),
                None,
                Some(&message),
            );
            ctx.notify_job_finished(
                job_id,
                "failed",
                &format!("{SSL_PACK_PREFIX}{action}"),
                Some(&message),
            );
            ctx.emit(
                job_id,
                JobEvent::State(StateEvent {
                    status: JobStatus::Failed,
                    step: None,
                    label: None,
                }),
            );
        }
    }
    let _ = std::fs::remove_dir_all(&dir);
    ctx.cleanup_job(job_id);
}

/// 到期检测 + 自动续期循环：每 6 小时跑一轮，距到期 ≤30 天且开启自动续期的证书下发续期作业。
pub async fn auto_renew_loop(ctx: AppState) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(6 * 3600)).await;
        let rows = match ctx.store.list_ssl_certs(None) {
            Ok(rows) => rows,
            Err(error) => {
                tracing::warn!(error = %error, "ssl auto renew: list certs failed");
                continue;
            }
        };
        for row in rows {
            if !row.auto_renew || row.expires_at.is_empty() {
                continue;
            }
            let remaining_days = chrono::DateTime::parse_from_rfc3339(&row.expires_at)
                .ok()
                .map(|expires| expires.signed_duration_since(chrono::Utc::now()).num_days());
            let Some(days) = remaining_days else {
                // 到期时间非 RFC3339（openssl 原文），仅记录日志等待下次检测刷新
                tracing::info!(domain = %row.domain, expires = %row.expires_at, "ssl expires_at not rfc3339 yet");
                continue;
            };
            if days > 30 {
                continue;
            }
            tracing::info!(domain = %row.domain, days, "ssl cert due for renewal");
            let ctx_for_job = ctx.clone();
            // 续期前先尝试刷新到期时间（detect 失败不影响续期尝试）
            let outcome = create_ssl_job(&ctx_for_job, "system", &row.id, "renew").await;
            if let Err(error) = outcome {
                tracing::warn!(domain = %row.domain, error = %error, "ssl auto renew job create failed");
            }
        }
    }
}
