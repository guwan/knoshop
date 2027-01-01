//! REST 路由实现（手册 §8.2 knoshop 端点）。

use crate::config::AppConfig;
use crate::contracts::{
    BackupInfo, ComponentAction, ComponentActionRequest, ComponentConfigV2, ComponentConfigView,
    ComponentUpdateCheck, ConfigHistoryInfo, CreateDeployAppRequest, CreateJobRequest,
    CreateServerRequest, CreateSslCertRequest, CurrentUser, CustomPackInfo, DeployActionRequest,
    DeployAppInfo, DeployAppStatus, GitCredentialView, InstalledComponentVersion, JobInfo,
    LogEvent, ManagedComponent, OsFingerprint, PackDetail, PackSummary, ProxyCheckRequest,
    ProxyStatus, ProxyToggleRequest, RepoProbeProgress, RepoProbeRequest, RepoProbeResult,
    SaveComponentConfigRequest, SaveComponentConfigV2Request, SaveCustomPackRequest,
    SaveGitCredentialRequest, ServerInfo, ServerOverview, SetupStatus, SslCertInfo,
    SslCertPatchRequest, SystemInfo, TestServerResult,
};
use crate::core::components;
use crate::core::deploy;
use crate::core::fetcher;
use crate::core::job::local_fingerprint;
use crate::core::proxy;
use crate::core::ssh;
use crate::core::ssl;
use crate::error::{AppError, AppResult};
use crate::http::{get_cookie, session_cookie};
use crate::security::{
    constant_time_equal, hash_password, new_token, token_hash, validate_password, verify_password,
};
use crate::state::AppState;
use crate::store::DeployAppRow;
use axum::extract::{ConnectInfo, Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use futures::stream::Stream;
use serde::Deserialize;
use std::collections::HashMap;
use std::convert::Infallible;
use std::net::SocketAddr;
use tokio_stream::StreamExt;

pub(crate) fn require_user(user: &Option<CurrentUser>) -> AppResult<CurrentUser> {
    user.clone()
        .ok_or_else(|| AppError::unauthorized("authentication required"))
}

/// 未显式指定认证方式时按凭据形态推断，避免默认把密码当成私钥。
fn infer_auth_type(kind: &str, secret: &str) -> String {
    if kind == "local" {
        return "none".into();
    }
    if secret.is_empty() {
        return "privateKey".into();
    }
    let key_like = secret.contains("-----BEGIN")
        || secret.starts_with("PuTTY-User-Key-File-")
        || secret.starts_with('/')
        || secret.starts_with('~');
    if key_like { "privateKey" } else { "password" }.into()
}

/// 校验服务器认证方式与凭据内容是否匹配，避免把密码存成私钥导致连接时 PEM 解析失败。
fn validate_server_auth(auth_type: &str, secret: &str) -> AppResult<()> {
    let key_like = secret.contains("-----BEGIN")
        || secret.starts_with("PuTTY-User-Key-File-")
        || secret.starts_with('/')
        || secret.starts_with('~')
        || secret.contains('\\');
    match auth_type {
        "password" if secret.is_empty() => {
            Err(AppError::validation("密码认证需要填写密码"))
        }
        "privateKey" if !secret.is_empty() && !key_like => Err(AppError::validation(
            "认证方式为「私钥」，但填写内容不是私钥或私钥路径；请切换为「密码」认证，或粘贴完整 PEM/OpenSSH 私钥",
        )),
        _ => Ok(()),
    }
}

/// 全局镜像默认为空时回退 official（兼容旧 config.yaml 无 mirrors 段）。
fn mirror_or_official(value: &str) -> &str {
    if value.is_empty() {
        "official"
    } else {
        value
    }
}

/// 校验并归一化镜像取值；空值回退 official。kind: "gradle"|"javaRepo"|"npmRegistry"。
fn normalize_mirror(kind: &str, raw: &str) -> AppResult<String> {
    let value = raw.trim();
    if value.is_empty() {
        return Ok("official".to_string());
    }
    let allowed: &[&str] = match kind {
        "npmRegistry" => &["official", "npmmirror", "tencent"],
        // gradle 与 javaRepo 共用同一组
        _ => &["official", "tencent", "aliyun"],
    };
    if !allowed.contains(&value) {
        return Err(AppError::validation(format!(
            "{kind} mirror must be one of: {}",
            allowed.join(", ")
        )));
    }
    Ok(value.to_string())
}

fn create_session(
    state: &AppState,
    user_id: &str,
    ip: &str,
    ua: &str,
) -> AppResult<(String, String)> {
    let config = state.config();
    let session_token = new_token();
    let csrf = new_token();
    let expires_at =
        chrono::Utc::now() + chrono::Duration::hours(config.security.session_ttl_hours as i64);
    state.store.insert_session(
        &uuid::Uuid::now_v7().to_string(),
        user_id,
        &token_hash(&session_token),
        &expires_at.to_rfc3339(),
        ip,
        ua,
    )?;
    Ok((session_token, csrf))
}

fn cookies_response(
    state: &AppState,
    headers: &HeaderMap,
    session_token: &str,
    csrf: &str,
    body: impl serde::Serialize,
) -> Response {
    let config = state.config();
    let max_age = (config.security.session_ttl_hours * 3600) as i64;
    let secure = crate::http::is_secure_request(headers, &config);
    let mut response = Json(body).into_response();
    let headers = response.headers_mut();
    headers.append(
        axum::http::header::SET_COOKIE,
        session_cookie("knoshop_session", session_token, max_age, true, secure)
            .parse()
            .unwrap(),
    );
    headers.append(
        axum::http::header::SET_COOKIE,
        session_cookie("knoshop_csrf", csrf, max_age, false, secure)
            .parse()
            .unwrap(),
    );
    response
}

// ---------- setup ----------

pub async fn setup_status(State(state): State<AppState>) -> Json<SetupStatus> {
    Json(SetupStatus {
        initialized: state.store.user_count().unwrap_or(0) > 0,
    })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InitBody {
    pub username: String,
    pub password: String,
    pub token: Option<String>,
}

pub async fn setup_init(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    Json(body): Json<InitBody>,
) -> AppResult<Response> {
    if state.store.user_count()? > 0 {
        return Err(AppError::forbidden("already initialized"));
    }
    if body.username.len() < 3 || body.username.len() > 64 {
        return Err(AppError::validation("username must be 3..=64 chars"));
    }
    validate_password(&body.password)?;
    let config = state.config();
    let token_file = config.storage.data_dir.join("first-run.token");
    if token_file.exists() {
        let expected = std::fs::read_to_string(&token_file)?.trim().to_string();
        let provided = body.token.clone().unwrap_or_default();
        if !constant_time_equal(&provided, &expected) {
            return Err(AppError::forbidden("invalid one-time initialization token"));
        }
    }

    let id = uuid::Uuid::now_v7().to_string();
    let created_at = crate::store::now_iso();
    let hash = hash_password(&body.password)?;
    state
        .store
        .insert_user(&id, &body.username, &hash, &created_at)?;
    if token_file.exists() {
        let _ = std::fs::remove_file(&token_file);
    }
    let (session_token, csrf) =
        create_session(&state, &id, &addr.ip().to_string(), &user_agent(&headers))?;
    state
        .store
        .audit(&body.username, "setup-init", "user", None)?;
    Ok(cookies_response(
        &state,
        &headers,
        &session_token,
        &csrf,
        &CurrentUser {
            id,
            username: body.username,
            role: "admin".into(),
            created_at,
        },
    ))
}

fn user_agent(headers: &HeaderMap) -> String {
    headers
        .get(axum::http::header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string()
}

// ---------- auth ----------

#[derive(Deserialize)]
pub struct LoginBody {
    pub username: String,
    pub password: String,
}

/// 远程明文登录放行判定：满足任一即放行。
/// - 内置 TLS 通道（main.rs TLS accept 循环逐请求插入 SecureTransport）
/// - 本机回环地址
/// - 前置反代透传 X-Forwarded-Proto: https
/// - 设置页显式允许 allowRemoteWithoutTls（内网明文场景的自我承诺）
fn plaintext_login_allowed(
    secure_transport: bool,
    remote_is_loopback: bool,
    forwarded_https: bool,
    allow_remote_without_tls: bool,
) -> bool {
    secure_transport || remote_is_loopback || forwarded_https || allow_remote_without_tls
}

#[cfg(test)]
mod tests {
    use super::{plaintext_login_allowed, validate_server_auth};

    #[test]
    fn server_auth_type_rejects_mismatched_secret() {
        // 密码误存为私钥会在连接时报 PEM 解析错误，应在保存前拦截
        assert!(validate_server_auth("privateKey", "P@ssw0rd").is_err());
        assert!(validate_server_auth("password", "P@ssw0rd").is_ok());
        assert!(validate_server_auth("password", "").is_err());
        assert!(validate_server_auth(
            "privateKey",
            "-----BEGIN OPENSSH PRIVATE KEY-----\nabc\n-----END OPENSSH PRIVATE KEY-----"
        )
        .is_ok());
        assert!(validate_server_auth("privateKey", "/root/.ssh/id_ed25519").is_ok());
        assert!(validate_server_auth("none", "").is_ok());
    }

    #[test]
    fn plaintext_login_gate() {
        // 默认：远程明文一律拒绝
        assert!(!plaintext_login_allowed(false, false, false, false));
        // 四种放行条件逐一成立
        assert!(plaintext_login_allowed(true, false, false, false));
        assert!(plaintext_login_allowed(false, true, false, false));
        assert!(plaintext_login_allowed(false, false, true, false));
        assert!(plaintext_login_allowed(false, false, false, true));
        // 内网 127.0.0.1 即便设置拒绝也放行
        assert!(plaintext_login_allowed(false, true, false, false));
    }
}

pub async fn login(
    State(state): State<AppState>,
    ConnectInfo(addr): ConnectInfo<SocketAddr>,
    secure: Option<axum::Extension<crate::http::SecureTransport>>,
    headers: HeaderMap,
    Json(body): Json<LoginBody>,
) -> AppResult<Response> {
    let forwarded_https = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(|v| v.trim().eq_ignore_ascii_case("https"))
        .unwrap_or(false);
    if !plaintext_login_allowed(
        secure.is_some(),
        addr.ip().is_loopback(),
        forwarded_https,
        state
            .config
            .read()
            .unwrap()
            .security
            .allow_remote_without_tls,
    ) {
        return Err(AppError::forbidden(
            "远程明文登录已被禁止：请为 knoshop 配置 server.tlsCert/tlsKey 启用内置 HTTPS，或前置 HTTPS 反代；确认风险可控时可设置 security.allowRemoteWithoutTls=true",
        ));
    }
    if !state.login_limiter.check(&addr.ip().to_string()) {
        return Err(AppError::new(
            StatusCode::TOO_MANY_REQUESTS,
            crate::error::CODE_RATE_LIMITED,
            "too many login attempts",
        ));
    }
    let row = state.store.get_user_by_username(&body.username)?;
    let ok = row
        .as_ref()
        .map(|row| verify_password(&row.password_hash, &body.password))
        .unwrap_or(false);
    if !ok {
        return Err(
            AppError::unauthorized("invalid username or password").with_detail(
                "remaining",
                state.login_limiter.remaining(&addr.ip().to_string()),
            ),
        );
    }
    let row = row.unwrap();
    let (session_token, csrf) = create_session(
        &state,
        &row.id,
        &addr.ip().to_string(),
        &user_agent(&headers),
    )?;
    state.store.audit(
        &row.username,
        "login",
        "auth",
        Some(&format!("\"ip\":\"{}\"", addr.ip())),
    )?;
    Ok(cookies_response(
        &state,
        &headers,
        &session_token,
        &csrf,
        &CurrentUser {
            id: row.id,
            username: row.username,
            role: row.role,
            created_at: row.created_at,
        },
    ))
}

pub async fn logout(State(state): State<AppState>, headers: HeaderMap) -> AppResult<Response> {
    if let Some(token) = get_cookie(&headers, "knoshop_session") {
        state.store.delete_session(&token_hash(&token))?;
    }
    let mut response = Json(serde_json::json!({ "ok": true })).into_response();
    let config = state.config();
    let secure = crate::http::is_secure_request(&headers, &config);
    let headers_map = response.headers_mut();
    headers_map.append(
        axum::http::header::SET_COOKIE,
        session_cookie("knoshop_session", "", 0, true, secure)
            .parse()
            .unwrap(),
    );
    headers_map.append(
        axum::http::header::SET_COOKIE,
        session_cookie("knoshop_csrf", "", 0, false, secure)
            .parse()
            .unwrap(),
    );
    Ok(response)
}

pub async fn me(Extension(user): Extension<Option<CurrentUser>>) -> AppResult<Json<CurrentUser>> {
    Ok(Json(require_user(&user)?))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChangePasswordBody {
    pub current_password: String,
    pub new_password: String,
}

pub async fn change_password(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<ChangePasswordBody>,
) -> AppResult<Json<serde_json::Value>> {
    let user = require_user(&user)?;
    validate_password(&body.new_password)?;
    let row = state
        .store
        .get_user_by_username(&user.username)?
        .ok_or_else(|| AppError::not_found("user not found"))?;
    if !verify_password(&row.password_hash, &body.current_password) {
        return Err(AppError::unauthorized("current password is incorrect"));
    }
    let hash = hash_password(&body.new_password)?;
    state.store.update_password(&user.id, &hash)?;
    state.store.delete_sessions_for_user(&user.id)?;
    state
        .store
        .audit(&user.username, "change-password", "auth", None)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

// ---------- servers ----------

pub async fn list_servers(State(state): State<AppState>) -> AppResult<Json<Vec<ServerInfo>>> {
    Ok(Json(state.store.list_servers()?))
}

pub async fn create_server(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<CreateServerRequest>,
) -> AppResult<Json<ServerInfo>> {
    let actor = require_user(&user)?;
    if body.name.is_empty() {
        return Err(AppError::validation("name is required"));
    }
    let kind = match body.kind.as_str() {
        "local" | "ssh" => body.kind.clone(),
        _ => return Err(AppError::validation("kind must be local or ssh")),
    };
    let id = uuid::Uuid::now_v7().to_string();
    let secret = body
        .secret
        .as_deref()
        .map(crate::core::ssh::sanitize_secret)
        .unwrap_or_default();
    let auth_type = body
        .auth_type
        .clone()
        .unwrap_or_else(|| infer_auth_type(&kind, &secret));
    validate_server_auth(&auth_type, &secret)?;
    let secret_enc = if secret.is_empty() {
        None
    } else {
        Some(state.secret_box.encrypt(&secret)?)
    };
    let tags = serde_json::to_string(&body.tags.clone().unwrap_or_default())?;
    state.store.insert_server(
        &id,
        &body.name,
        &kind,
        body.host.clone().unwrap_or_default().as_str(),
        body.port.unwrap_or(if kind == "local" { 0 } else { 22 }),
        body.username.clone().unwrap_or_default().as_str(),
        &auth_type,
        secret_enc.as_deref(),
        body.sudo_mode
            .clone()
            .unwrap_or_else(|| "nopasswd".into())
            .as_str(),
        body.host_key_fp.as_deref(),
        &tags,
        &crate::store::now_iso(),
    )?;
    state.store.audit(
        &actor.username,
        "create-server",
        &id,
        Some(&serde_json::json!({"name": body.name}).to_string()),
    )?;
    let servers = state.store.list_servers()?;
    servers
        .into_iter()
        .find(|server| server.id == id)
        .map(Json)
        .ok_or_else(|| AppError::internal("server vanished"))
}

pub async fn update_server(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(id): Path<String>,
    Json(body): Json<CreateServerRequest>,
) -> AppResult<Json<ServerInfo>> {
    let actor = require_user(&user)?;
    let existing = state
        .store
        .get_server(&id)?
        .ok_or_else(|| AppError::not_found("server not found"))?;
    if existing.id == "local" {
        return Err(AppError::bad_request(
            "built-in local server cannot be modified",
        ));
    }
    let auth_type = body.auth_type.clone().unwrap_or(existing.auth_type.clone());
    let secret_enc = match &body.secret {
        Some(raw) if !raw.is_empty() => {
            let secret = crate::core::ssh::sanitize_secret(raw);
            validate_server_auth(&auth_type, &secret)?;
            Some(state.secret_box.encrypt(&secret)?)
        }
        _ => existing.secret_enc.clone(),
    };
    let tags = match &body.tags {
        Some(tags) => serde_json::to_string(tags)?,
        None => existing.tags.clone(),
    };
    state.store.update_server(
        &id,
        body.name.as_str(),
        body.host.clone().unwrap_or(existing.host.clone()).as_str(),
        body.port.unwrap_or(existing.port),
        body.username
            .clone()
            .unwrap_or(existing.username.clone())
            .as_str(),
        auth_type.as_str(),
        secret_enc.as_deref(),
        body.sudo_mode
            .clone()
            .unwrap_or(existing.sudo_mode.clone())
            .as_str(),
        body.host_key_fp
            .clone()
            .or(existing.host_key_fp.clone())
            .as_deref(),
        &tags,
    )?;
    state
        .store
        .audit(&actor.username, "update-server", &id, None)?;
    let servers = state.store.list_servers()?;
    servers
        .into_iter()
        .find(|server| server.id == id)
        .map(Json)
        .ok_or_else(|| AppError::internal("server vanished"))
}

pub async fn delete_server(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let actor = require_user(&user)?;
    let existing = state
        .store
        .get_server(&id)?
        .ok_or_else(|| AppError::not_found("server not found"))?;
    if existing.kind == "local" {
        return Err(AppError::bad_request("local server cannot be deleted"));
    }
    state.store.delete_server(&id)?;
    state
        .store
        .audit(&actor.username, "delete-server", &id, None)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn test_server(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<TestServerResult>> {
    let row = state
        .store
        .get_server(&id)?
        .ok_or_else(|| AppError::not_found("server not found"))?;
    let result = if row.kind == "local" {
        TestServerResult {
            ok: true,
            latency_ms: 0,
            fingerprint: Some(local_fingerprint()),
            host_key_fp: None,
            sudo_available: false,
            error: None,
        }
    } else {
        ssh::test_connection(&row, &state.secret_box).await
    };
    let fingerprint_json = result
        .fingerprint
        .as_ref()
        .map(|fp| serde_json::to_string(fp).unwrap_or_default());
    state.store.update_server_check(
        &id,
        if result.ok { "online" } else { "offline" },
        &crate::store::now_iso(),
        result.host_key_fp.as_deref(),
        fingerprint_json.as_deref(),
    )?;
    Ok(Json(result))
}

#[derive(Debug, Deserialize)]
pub struct TestServerDraftRequest {
    #[serde(default)]
    pub id: Option<String>,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<i64>,
    #[serde(default)]
    pub username: Option<String>,
    #[serde(default, alias = "authType")]
    pub auth_type: Option<String>,
    #[serde(default)]
    pub secret: Option<String>,
    #[serde(default, alias = "sudoMode")]
    pub sudo_mode: Option<String>,
    #[serde(default, alias = "hostKeyFp")]
    pub host_key_fp: Option<String>,
}

/// 用表单当前值直接测试 SSH 连接，不落库；编辑已有服务器时 secret 留空回退已保存凭据。
pub async fn test_server_draft(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<TestServerDraftRequest>,
) -> AppResult<Json<TestServerResult>> {
    require_user(&user)?;
    let host = body.host.clone().unwrap_or_default();
    if host.is_empty() {
        return Err(AppError::validation("请先填写主机地址"));
    }
    let secret = body
        .secret
        .as_deref()
        .map(crate::core::ssh::sanitize_secret)
        .unwrap_or_default();
    let existing = body
        .id
        .as_deref()
        .map(|id| state.store.get_server(id))
        .transpose()?
        .flatten();
    let auth_type = match body.auth_type.as_deref() {
        Some("password" | "privateKey" | "none") => body.auth_type.clone().unwrap(),
        _ => infer_auth_type("ssh", &secret),
    };
    if !secret.is_empty() {
        validate_server_auth(&auth_type, &secret)?;
    }
    let secret_enc = if !secret.is_empty() {
        Some(state.secret_box.encrypt(&secret)?)
    } else {
        existing.and_then(|row| row.secret_enc)
    };
    let row = crate::store::ServerRow {
        id: body.id.clone().unwrap_or_else(|| "draft".into()),
        name: "draft".into(),
        kind: "ssh".into(),
        host,
        port: body.port.unwrap_or(22),
        username: body.username.clone().unwrap_or_default(),
        auth_type,
        secret_enc,
        sudo_mode: body.sudo_mode.clone().unwrap_or_else(|| "nopasswd".into()),
        host_key_fp: body.host_key_fp.clone(),
        status: "unknown".into(),
        last_checked_at: None,
        tags: "[]".into(),
        fingerprint: None,
        created_at: crate::store::now_iso(),
    };
    Ok(Json(ssh::test_connection(&row, &state.secret_box).await))
}

/// 目标机 Agent 健康状态（版本/协议/doctor 结果），与修复作业共用同一 doctor 输出。
pub async fn get_agent_status(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(id): Path<String>,
) -> AppResult<Json<crate::core::agent::AgentStatusInfo>> {
    require_user(&user)?;
    let row = state
        .store
        .get_server(&id)?
        .ok_or_else(|| AppError::not_found("server not found"))?;
    Ok(Json(
        crate::core::agent::agent_status(&row, &state.secret_box).await?,
    ))
}

#[derive(Debug, Deserialize)]
pub struct RepairAgentRequest {
    #[serde(default)]
    pub force: bool,
}

/// 创建 Agent 修复/升级作业，统一通过作业日志 SSE 输出 install/progress/error 事件。
pub async fn repair_agent(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(id): Path<String>,
    body: Option<Json<RepairAgentRequest>>,
) -> AppResult<Json<JobInfo>> {
    let actor = require_user(&user)?;
    let force = body.map(|Json(request)| request.force).unwrap_or(false);
    state.store.audit(
        &actor.username,
        "repair-agent",
        &id,
        Some(&serde_json::json!({ "force": force }).to_string()),
    )?;
    Ok(Json(state.create_agent_job(&actor.id, &id, force).await?))
}

// ---------- packs ----------

fn fingerprint_for(state: &AppState, server_id: &str) -> AppResult<OsFingerprint> {
    if server_id == "local" {
        return Ok(local_fingerprint());
    }
    let row = state
        .store
        .get_server(server_id)?
        .ok_or_else(|| AppError::not_found("server not found"))?;
    row.fingerprint
        .as_deref()
        .and_then(|raw| serde_json::from_str::<OsFingerprint>(raw).ok())
        .ok_or_else(|| AppError::validation("server has not been tested yet"))
}

pub async fn list_packs(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<Vec<PackSummary>>> {
    let server_id = query
        .get("serverId")
        .cloned()
        .unwrap_or_else(|| "local".into());
    let fingerprint = fingerprint_for(&state, &server_id)?;
    let config = state.config();
    let packs = state.resolver.list_packs(&config).await;
    let custom_map: HashMap<String, String> = state
        .store
        .list_custom_packs()?
        .into_iter()
        .map(|row| (row.code, row.id))
        .collect();
    let mut result = Vec::with_capacity(packs.len());
    for pack in packs {
        let custom_id = custom_map.get(&pack.code).cloned();
        match state
            .resolver
            .resolve(&config, &fingerprint, &pack.code, &HashMap::new())
            .await
        {
            Ok(resolved) => result.push(PackSummary {
                code: pack.code,
                name: pack.name,
                description: pack.description.or(resolved.pack.description),
                items: resolved.items,
                unresolved: None,
                custom: custom_id.is_some(),
                custom_id,
            }),
            Err(_) => result.push(PackSummary {
                code: pack.code,
                name: pack.name,
                description: pack.description,
                items: Vec::new(),
                unresolved: Some(true),
                custom: custom_id.is_some(),
                custom_id,
            }),
        }
    }
    Ok(Json(result))
}

// ---------- custom packs（复制/编辑服务包；内置包只读） ----------

fn custom_pack_info(row: &crate::store::CustomPackRow) -> CustomPackInfo {
    let (name, description) = crate::core::local_packs::parse_manifest(&row.yaml)
        .map(|manifest| (manifest.name, manifest.description))
        .unwrap_or_else(|_| (row.code.clone(), String::new()));
    CustomPackInfo {
        id: row.id.clone(),
        code: row.code.clone(),
        name,
        description: (!description.is_empty()).then_some(description),
        yaml: row.yaml.clone(),
        created_at: row.created_at.clone(),
        updated_at: row.updated_at.clone(),
    }
}

pub async fn list_custom_packs(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
) -> AppResult<Json<Vec<CustomPackInfo>>> {
    require_user(&user)?;
    Ok(Json(
        state
            .store
            .list_custom_packs()?
            .iter()
            .map(custom_pack_info)
            .collect(),
    ))
}

pub async fn save_custom_pack(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<SaveCustomPackRequest>,
) -> AppResult<Json<CustomPackInfo>> {
    let actor = require_user(&user)?;
    let code = body.code.trim().to_lowercase();
    if !code
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        || code.is_empty()
    {
        return Err(AppError::validation(
            "code 只允许小写字母/数字/连字符/下划线",
        ));
    }
    let manifest = crate::core::local_packs::parse_manifest(&body.yaml)?;
    if manifest.code != code {
        return Err(AppError::validation("yaml 中的 code 与表单 code 不一致"));
    }
    if crate::core::local_packs::find(&code).is_some() {
        return Err(AppError::validation(
            "与内置服务包 code 冲突，内置包不可覆盖",
        ));
    }
    let existing = state.store.get_custom_pack_by_code(&code)?;
    let now = crate::store::now_iso();
    let action;
    let row = match existing {
        Some(mut row) => {
            row.yaml = body.yaml.clone();
            row.updated_at = now.clone();
            state.store.update_custom_pack(&row)?;
            action = "update-custom-pack";
            row
        }
        None => {
            let row = crate::store::CustomPackRow {
                id: uuid::Uuid::now_v7().to_string(),
                code: code.clone(),
                yaml: body.yaml.clone(),
                created_at: now.clone(),
                updated_at: now.clone(),
            };
            state.store.insert_custom_pack(&row)?;
            action = "create-custom-pack";
            row
        }
    };
    state
        .store
        .audit(&actor.username, action, &row.id, Some(&code))?;
    Ok(Json(custom_pack_info(&row)))
}

pub async fn delete_custom_pack(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let actor = require_user(&user)?;
    let existing = state
        .store
        .get_custom_pack(&id)?
        .ok_or_else(|| AppError::not_found("custom pack not found"))?;
    state.store.delete_custom_pack(&id)?;
    state.store.audit(
        &actor.username,
        "delete-custom-pack",
        &id,
        Some(&existing.code),
    )?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// 包清单 YAML：内置包导出原文（供复制），自定义包返回存储内容。
pub async fn pack_yaml(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(code): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    require_user(&user)?;
    if let Some(custom) = state.store.get_custom_pack_by_code(&code)? {
        return Ok(Json(serde_json::json!({ "yaml": custom.yaml })));
    }
    if let Some(raw) = crate::core::local_packs::builtin_yaml(&code) {
        return Ok(Json(serde_json::json!({ "yaml": raw })));
    }
    Err(AppError::not_found("pack not found"))
}

/// 版本候选列表（node/java），供安装弹窗可搜索选择 + 手动编辑。
pub async fn pack_versions(
    Extension(user): Extension<Option<CurrentUser>>,
    Path(item): Path<String>,
) -> AppResult<Json<Vec<String>>> {
    require_user(&user)?;
    Ok(Json(crate::core::fetcher::version_candidates(&item).await?))
}

pub async fn pack_detail(
    State(state): State<AppState>,
    Path(code): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<PackDetail>> {
    let server_id = query
        .get("serverId")
        .cloned()
        .unwrap_or_else(|| "local".into());
    let fingerprint = fingerprint_for(&state, &server_id)?;
    let config = state.config();
    let resolved = state
        .resolver
        .resolve(&config, &fingerprint, &code, &HashMap::new())
        .await?;
    Ok(Json(PackDetail {
        code: resolved.pack.code,
        name: resolved.pack.name,
        description: resolved.pack.description,
        items: resolved.items,
        script: resolved.script,
        os: resolved.os,
    }))
}

// ---------- jobs ----------

pub async fn list_jobs(State(state): State<AppState>) -> AppResult<Json<Vec<JobInfo>>> {
    Ok(Json(state.store.list_jobs(100)?))
}

pub async fn get_job(
    State(state): State<AppState>,
    Path(id): Path<String>,
) -> AppResult<Json<JobInfo>> {
    state
        .store
        .get_job(&id)?
        .map(Json)
        .ok_or_else(|| AppError::not_found("job not found"))
}

pub async fn job_logs(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<Vec<LogEvent>>> {
    let after: i64 = query.get("after").and_then(|v| v.parse().ok()).unwrap_or(0);
    Ok(Json(state.store.logs_after(&id, after, 500)?))
}

pub async fn create_job(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<CreateJobRequest>,
) -> AppResult<Json<JobInfo>> {
    let actor = require_user(&user)?;
    Ok(Json(state.create_job(&actor.id, &body).await?))
}

pub async fn cancel_job(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(id): Path<String>,
) -> AppResult<Json<JobInfo>> {
    require_user(&user)?;
    Ok(Json(state.cancel_job(&id).await?))
}

// ---------- deploy apps（应用部署：backend=Java / frontend=Node） ----------

fn check_deploy_server(state: &AppState, server_id: &str) -> AppResult<()> {
    if server_id == "local" {
        return Ok(());
    }
    state
        .store
        .get_server(server_id)?
        .ok_or_else(|| AppError::not_found("server not found"))?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn deploy_row_from_body(
    id: &str,
    body: &CreateDeployAppRequest,
    created_at: &str,
    updated_at: &str,
    mirrors: &crate::config::MirrorsConfig,
) -> AppResult<DeployAppRow> {
    deploy::validate_app_name(&body.name)?;
    let project_type = match body.project_type.as_str() {
        "backend" | "kotlin" | "go" | "python" | "frontend" | "node-service" => {
            body.project_type.clone()
        }
        _ => {
            return Err(AppError::validation(
                "projectType must be backend, kotlin, go, python, node-service or frontend",
            ))
        }
    };
    if body.git_repo.trim().is_empty() {
        return Err(AppError::validation("gitRepo is required"));
    }
    let server_side = project_type != "frontend";
    let or_default = |value: &Option<String>, fallback: &str| -> String {
        value
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(fallback)
            .to_string()
    };
    Ok(DeployAppRow {
        id: id.to_string(),
        name: body.name.clone(),
        project_type,
        server_id: body.server_id.clone(),
        git_repo: body.git_repo.trim().trim_end_matches('/').to_string(),
        git_branch: or_default(&body.git_branch, "main"),
        code_path: or_default(&body.code_path, "/data/codes"),
        app_home: body
            .app_home
            .as_deref()
            .map(str::trim)
            .filter(|v| !v.is_empty())
            .unwrap_or(&format!("/app/{}", body.name))
            .to_string(),
        log_path: if server_side {
            or_default(&body.log_path, &format!("/var/backend/logs/{}", body.name))
        } else {
            String::new()
        },
        java_home: if server_side {
            or_default(&body.java_home, "")
        } else {
            String::new()
        },
        spring_profile: if server_side {
            or_default(&body.spring_profile, "prod")
        } else {
            String::new()
        },
        // 留空 = 脚本不追加 -Xms/-Xmx，由 JVM 默认值决定
        jvm_xms: if server_side {
            or_default(&body.jvm_xms, "")
        } else {
            String::new()
        },
        jvm_xmx: if server_side {
            or_default(&body.jvm_xmx, "")
        } else {
            String::new()
        },
        jvm_extra_opts: if server_side {
            or_default(
                &body.jvm_extra_opts,
                "-XX:+UseG1GC -XX:+HeapDumpOnOutOfMemoryError",
            )
        } else {
            String::new()
        },
        app_config_file: if server_side {
            or_default(&body.app_config_file, "")
        } else {
            String::new()
        },
        // 指定 JDK 特性版本（如 21/26）：目标机缺失时自动安装 Temurin 并以 JAVA_HOME 引用
        jdk_version: if server_side {
            or_default(&body.jdk_version, "")
        } else {
            String::new()
        },
        // 镜像未显式指定时回退到全局默认（设置页可配置）
        gradle_mirror: if server_side {
            or_default(&body.gradle_mirror, mirror_or_official(&mirrors.gradle))
        } else {
            String::new()
        },
        java_repo_mirror: if server_side {
            or_default(
                &body.java_repo_mirror,
                mirror_or_official(&mirrors.java_repo),
            )
        } else {
            String::new()
        },
        node_home: if server_side {
            String::new()
        } else {
            or_default(&body.node_home, "")
        },
        pkg_manager: if server_side {
            String::new()
        } else {
            or_default(&body.pkg_manager, "pnpm")
        },
        dist_dir: if server_side {
            String::new()
        } else {
            or_default(&body.dist_dir, "dist")
        },
        // 指定 Node 版本：目标机缺失时自动安装并以 PATH 引用
        node_version: if server_side {
            String::new()
        } else {
            or_default(&body.node_version, "")
        },
        pkg_version: if server_side {
            String::new()
        } else {
            or_default(&body.pkg_version, "")
        },
        npm_registry_mirror: if server_side {
            String::new()
        } else {
            or_default(
                &body.npm_registry_mirror,
                mirror_or_official(&mirrors.npm_registry),
            )
        },
        // nginx 配置（"配置 Nginx" 动作使用）
        domain: or_default(&body.domain, ""),
        app_port: if server_side {
            body.app_port.unwrap_or(0)
        } else {
            0
        },
        created_at: created_at.to_string(),
        updated_at: updated_at.to_string(),
    })
}

pub async fn list_deploy_apps(
    State(state): State<AppState>,
) -> AppResult<Json<Vec<DeployAppInfo>>> {
    Ok(Json(state.store.list_deploy_apps()?))
}

pub async fn create_deploy_app(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<CreateDeployAppRequest>,
) -> AppResult<Json<DeployAppInfo>> {
    let actor = require_user(&user)?;
    if state.store.get_deploy_app_by_name(&body.name)?.is_some() {
        return Err(AppError::validation("deploy app name already exists"));
    }
    check_deploy_server(&state, &body.server_id)?;
    let now = crate::store::now_iso();
    let row = deploy_row_from_body(
        &uuid::Uuid::now_v7().to_string(),
        &body,
        &now,
        &now,
        &state.config().mirrors,
    )?;
    state.store.insert_deploy_app(&row)?;
    state.store.audit(
        &actor.username,
        "create-deploy-app",
        &row.id,
        Some(&serde_json::json!({"name": row.name, "projectType": row.project_type}).to_string()),
    )?;
    Ok(Json(
        state
            .store
            .list_deploy_apps()?
            .into_iter()
            .find(|app| app.id == row.id)
            .ok_or_else(|| AppError::internal("deploy app vanished"))?,
    ))
}

pub async fn update_deploy_app(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(id): Path<String>,
    Json(body): Json<CreateDeployAppRequest>,
) -> AppResult<Json<DeployAppInfo>> {
    let actor = require_user(&user)?;
    let existing = state
        .store
        .get_deploy_app(&id)?
        .ok_or_else(|| AppError::not_found("deploy app not found"))?;
    let same_name = state.store.get_deploy_app_by_name(&body.name)?;
    if same_name.is_some_and(|row| row.id != id) {
        return Err(AppError::validation("deploy app name already exists"));
    }
    check_deploy_server(&state, &body.server_id)?;
    let row = deploy_row_from_body(
        &id,
        &body,
        &existing.created_at,
        &crate::store::now_iso(),
        &state.config().mirrors,
    )?;
    state.store.update_deploy_app(&row)?;
    state
        .store
        .audit(&actor.username, "update-deploy-app", &id, None)?;
    Ok(Json(
        state
            .store
            .list_deploy_apps()?
            .into_iter()
            .find(|app| app.id == id)
            .ok_or_else(|| AppError::internal("deploy app vanished"))?,
    ))
}

pub async fn delete_deploy_app(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let actor = require_user(&user)?;
    let existing = state
        .store
        .get_deploy_app(&id)?
        .ok_or_else(|| AppError::not_found("deploy app not found"))?;
    state.store.delete_deploy_app(&id)?;
    state.store.audit(
        &actor.username,
        "delete-deploy-app",
        &id,
        Some(&serde_json::json!({"name": existing.name}).to_string()),
    )?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn deploy_app_action(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(id): Path<String>,
    Json(body): Json<DeployActionRequest>,
) -> AppResult<Json<JobInfo>> {
    let actor = require_user(&user)?;
    let app = state
        .store
        .get_deploy_app(&id)?
        .ok_or_else(|| AppError::not_found("deploy app not found"))?;
    Ok(Json(
        state
            .create_deploy_job(&actor.id, &app, body.action.trim())
            .await?,
    ))
}

pub async fn deploy_app_status(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(id): Path<String>,
) -> AppResult<Json<DeployAppStatus>> {
    require_user(&user)?;
    let app = state
        .store
        .get_deploy_app(&id)?
        .ok_or_else(|| AppError::not_found("deploy app not found"))?;
    Ok(Json(state.deploy_app_status(&app).await?))
}

/// tail 应用日志：远程经 SSH tail，本地直接读文件末尾。
pub async fn deploy_app_logs(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<serde_json::Value>> {
    let actor = require_user(&user)?;
    let app = state
        .store
        .get_deploy_app(&id)?
        .ok_or_else(|| AppError::not_found("deploy app not found"))?;
    let lines: usize = query
        .get("lines")
        .and_then(|v| v.parse().ok())
        .unwrap_or(200)
        .clamp(1, 2000);
    let log_file = format!("{}/{}.log", app.log_path.trim_end_matches('/'), app.name);
    let server = deploy::server_row_for(&state.store, &app.server_id)?;
    let content = if server.kind == "local" {
        match tokio::fs::read(&log_file).await {
            Ok(bytes) => {
                let text = String::from_utf8_lossy(&bytes);
                let collected: Vec<&str> = text.lines().collect();
                let start = collected.len().saturating_sub(lines);
                collected[start..].join("\n")
            }
            Err(_) => String::new(),
        }
    } else {
        let command = format!("tail -n {lines} -- {}", deploy::sh_quote(&log_file));
        let (stdout, stderr, code) =
            ssh::exec_command(&server, &state.secret_box, &command).await?;
        if code != 0 {
            return Err(AppError::internal(format!(
                "读取日志失败（{log_file}）：{}",
                stderr.trim()
            )));
        }
        stdout
    };
    state
        .store
        .audit(&actor.username, "deploy-app-logs", &app.id, Some(&log_file))?;
    Ok(Json(
        serde_json::json!({ "logFile": log_file, "content": content }),
    ))
}

// ---------- repo probe ----------

pub async fn probe_repo(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<RepoProbeRequest>,
) -> AppResult<Json<RepoProbeResult>> {
    let actor = require_user(&user)?;
    let result = crate::core::repo_probe::probe_repository(&state, &body).await?;
    state.store.audit(
        &actor.username,
        "probe-repo",
        &result.git_repo,
        Some(
            &serde_json::json!({
                "projectType": result.project_type,
                "source": result.source,
            })
            .to_string(),
        ),
    )?;
    Ok(Json(result))
}

pub async fn probe_existing_deployment(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<crate::core::deploy_probe::ProbeExistingRequest>,
) -> AppResult<Json<crate::core::deploy_probe::ExistingDeployment>> {
    let actor = require_user(&user)?;
    let result = crate::core::deploy_probe::probe_existing_deployment(&state, &body).await?;
    state.store.audit(
        &actor.username,
        "probe-existing-deployment",
        &body.git_repo,
        Some(
            &serde_json::json!({
                "serverId": body.server_id,
                "codePath": result.code_path,
                "nginxSite": result.nginx_site,
            })
            .to_string(),
        ),
    )?;
    Ok(Json(result))
}

/// 一键自动配置：SSE 实时进度 + 最终结果/错误。
pub async fn probe_repo_stream(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<RepoProbeRequest>,
) -> AppResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    let actor = require_user(&user)?;
    let (tx, rx) = tokio::sync::mpsc::channel::<Event>(32);
    let report_tx = tx.clone();
    tokio::spawn(async move {
        let on_progress = |stage: &str, label: &str, percent: u8| {
            let payload = serde_json::to_string(&RepoProbeProgress {
                stage: stage.to_string(),
                label: label.to_string(),
                percent,
            })
            .unwrap_or_default();
            let _ = report_tx.try_send(Event::default().event("progress").data(payload));
        };
        match crate::core::repo_probe::probe_repository_with_progress(&state, &body, &on_progress)
            .await
        {
            Ok(result) => {
                if let Err(error) = state.store.audit(
                    &actor.username,
                    "probe-repo",
                    &result.git_repo,
                    Some(
                        &serde_json::json!({
                            "projectType": result.project_type,
                            "source": result.source,
                        })
                        .to_string(),
                    ),
                ) {
                    tracing::warn!(error = %error, "probe-repo audit failed");
                }
                let payload = serde_json::to_string(&result).unwrap_or_default();
                let _ = report_tx
                    .send(Event::default().event("result").data(payload))
                    .await;
            }
            Err(error) => {
                let message = crate::core::repo_probe::redact(&error.to_string());
                let payload = serde_json::json!({ "message": message }).to_string();
                let _ = report_tx
                    .send(Event::default().event("error").data(payload))
                    .await;
            }
        }
    });
    let stream = tokio_stream::wrappers::ReceiverStream::new(rx).map(Ok);
    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

// ---------- git credentials ----------

fn normalize_git_host(raw: &str) -> AppResult<String> {
    let host = raw.trim().to_ascii_lowercase();
    if host.is_empty()
        || host.len() > 253
        || !host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '-')
    {
        return Err(AppError::validation("Git host 格式不合法"));
    }
    Ok(host)
}

fn git_provider_for(host: &str) -> &'static str {
    if host.contains("gitee") {
        "gitee"
    } else if host.contains("gitlab") {
        "gitlab"
    } else {
        "github"
    }
}

pub async fn list_git_credentials(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
) -> AppResult<Json<Vec<GitCredentialView>>> {
    require_user(&user)?;
    let rows = state.store.list_git_credentials()?;
    let views = rows
        .into_iter()
        .map(|row| GitCredentialView {
            host: row.host,
            provider: row.provider,
            username: row.username,
            has_token: !row.token_enc.is_empty(),
            updated_at: row.updated_at,
        })
        .collect();
    Ok(Json(views))
}

pub async fn save_git_credential(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<SaveGitCredentialRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let actor = require_user(&user)?;
    let host = normalize_git_host(&body.host)?;
    if body.username.len() > 128 {
        return Err(AppError::validation("用户名过长"));
    }
    if body.token.len() > 4096 {
        return Err(AppError::validation("token 过长"));
    }
    let existing = state.store.get_git_credential(&host)?;
    let token_enc = if body.token.trim().is_empty() {
        match existing {
            Some(row) => row.token_enc,
            None => return Err(AppError::validation("token 不能为空")),
        }
    } else {
        state.secret_box.encrypt(body.token.trim())?
    };
    let provider = if body.provider.trim().is_empty() {
        git_provider_for(&host).to_string()
    } else {
        body.provider.trim().to_ascii_lowercase()
    };
    state
        .store
        .upsert_git_credential(&host, &provider, body.username.trim(), &token_enc)?;
    state.store.audit(
        &actor.username,
        "save-git-credential",
        &host,
        Some(&serde_json::json!({"provider": provider, "username": body.username}).to_string()),
    )?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

pub async fn delete_git_credential(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(host): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let actor = require_user(&user)?;
    let host = normalize_git_host(&host)?;
    let removed = state.store.delete_git_credential(&host)?;
    state
        .store
        .audit(&actor.username, "delete-git-credential", &host, None)?;
    Ok(Json(serde_json::json!({ "ok": true, "removed": removed })))
}

// ---------- system & settings ----------

#[derive(Debug, Clone, Deserialize)]
pub struct BackupRequest {
    #[serde(default)]
    pub path: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RestoreRequest {
    pub path: String,
    #[serde(default)]
    pub confirm: bool,
}

/// 创建 SQLite 一致性在线备份（默认写入 dataDir/backups）。
pub async fn create_backup(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<BackupRequest>,
) -> AppResult<Json<BackupInfo>> {
    let actor = require_user(&user)?;
    let target = match body
        .path
        .as_deref()
        .map(str::trim)
        .filter(|v| !v.is_empty())
    {
        Some(path) => std::path::PathBuf::from(path),
        None => state.store.data_dir.join(format!(
            "backups/knoshop-api-{}.db",
            chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
        )),
    };
    if !target.to_string_lossy().ends_with(".db") {
        return Err(AppError::validation("backup path must end with .db"));
    }
    let info = state.store.backup_to(&target)?;
    state
        .store
        .audit(&actor.username, "backup-db", &info.path, None)?;
    Ok(Json(info))
}

/// 从校验通过的 SQLite 备份恢复；需 confirm=true，并自动留存恢复前快照。
pub async fn restore_backup(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<RestoreRequest>,
) -> AppResult<Json<BackupInfo>> {
    let actor = require_user(&user)?;
    if !body.confirm {
        return Err(AppError::validation("restore requires confirm=true"));
    }
    let source = std::path::PathBuf::from(body.path.trim());
    if !source.is_file() {
        return Err(AppError::not_found("backup file not found"));
    }
    let info = state.store.restore_from(&source)?;
    state
        .store
        .audit(&actor.username, "restore-db", &info.path, None)?;
    Ok(Json(info))
}

pub async fn system_info(State(state): State<AppState>) -> Json<SystemInfo> {
    let config = state.config();
    let fp = local_fingerprint();
    Json(SystemInfo {
        family: fp.family,
        version: fp.version,
        arch: fp.arch,
        hostname: std::env::var("HOSTNAME").unwrap_or_else(|_| "localhost".into()),
        knoshop_version: env!("CARGO_PKG_VERSION").to_string(),
        port: config.server.port,
        uptime_seconds: state.started_at.elapsed().as_secs(),
    })
}

pub async fn get_settings(State(state): State<AppState>) -> Json<serde_json::Value> {
    let config = state.config();
    Json(serde_json::json!({
        "server": config.server,
        "catalog": {
            "baseUrl": config.catalog.base_url,
            "timeoutMs": config.catalog.timeout_ms,
            "cacheTtlSeconds": config.catalog.cache_ttl_seconds,
            "offlineFallback": config.catalog.offline_fallback
        },
        "scripts": config.scripts,
        "security": config.security,
        "notify": {
            "webhookUrl": config.notify.webhook_url,
            "webhookKind": config.notify.webhook_kind,
            "jobEvents": config.notify.job_events,
            "alertEvents": config.notify.alert_events,
            "email": {
                "smtpHost": config.notify.email.smtp_host,
                "smtpPort": config.notify.email.smtp_port,
                "smtpUser": config.notify.email.smtp_user,
                "smtpPasswordConfigured": !config.notify.email.smtp_password.is_empty(),
                "smtpSecurity": config.notify.email.smtp_security,
                "from": config.notify.email.from,
                "to": config.notify.email.to
            },
            "dingtalk": {
                "webhookUrl": config.notify.dingtalk.webhook_url,
                "secretConfigured": !config.notify.dingtalk.secret.is_empty()
            },
            "sms": {
                "provider": config.notify.sms.provider,
                "webhookUrl": config.notify.sms.webhook_url,
                "accountSid": config.notify.sms.account_sid,
                "authTokenConfigured": !config.notify.sms.auth_token.is_empty(),
                "apiKeyConfigured": !config.notify.sms.api_key.is_empty(),
                "from": config.notify.sms.from,
                "to": config.notify.sms.to
            }
        },
        "monitor": config.monitor,
        "mirrors": {
            "gradle": config.mirrors.gradle,
            "javaRepo": config.mirrors.java_repo,
            "npmRegistry": config.mirrors.npm_registry
        }
    }))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct PatchSettingsBody {
    pub port: Option<u16>,
    pub catalog_base_url: Option<String>,
    pub cache_ttl_seconds: Option<u64>,
    pub session_ttl_hours: Option<u64>,
    pub allow_remote_without_tls: Option<bool>,
    pub notify_webhook_url: Option<String>,
    pub notify_webhook_kind: Option<String>,
    pub notify_job_events: Option<bool>,
    pub notify_alert_events: Option<bool>,
    pub notify_email_smtp_host: Option<String>,
    pub notify_email_smtp_port: Option<u16>,
    pub notify_email_smtp_user: Option<String>,
    pub notify_email_smtp_password: Option<String>,
    pub notify_email_smtp_password_clear: Option<bool>,
    pub notify_email_smtp_security: Option<String>,
    pub notify_email_from: Option<String>,
    pub notify_email_to: Option<String>,
    pub notify_dingtalk_webhook_url: Option<String>,
    pub notify_dingtalk_secret: Option<String>,
    pub notify_dingtalk_secret_clear: Option<bool>,
    pub notify_sms_provider: Option<String>,
    pub notify_sms_webhook_url: Option<String>,
    pub notify_sms_account_sid: Option<String>,
    pub notify_sms_auth_token: Option<String>,
    pub notify_sms_api_key: Option<String>,
    pub notify_sms_secrets_clear: Option<bool>,
    pub notify_sms_from: Option<String>,
    pub notify_sms_to: Option<String>,
    pub monitor_enabled: Option<bool>,
    pub monitor_interval_seconds: Option<u64>,
    pub monitor_server_down: Option<bool>,
    pub monitor_ssl_expiry_days: Option<i64>,
    pub monitor_cpu_percent: Option<u64>,
    pub monitor_mem_percent: Option<u64>,
    pub monitor_disk_percent: Option<u64>,
    pub monitor_cooldown_seconds: Option<u64>,
    pub scripts_base_url: Option<String>,
    pub scripts_ref: Option<String>,
    pub gradle_mirror: Option<String>,
    pub java_repo_mirror: Option<String>,
    pub npm_registry_mirror: Option<String>,
}

/// 密钥字段：留空表示保留原值，显式 *_clear=true 才清空，避免 GET/PATCH 往返泄露密钥。
fn update_secret(value: Option<String>, clear: bool, current: &mut String) {
    if clear {
        current.clear();
    } else if let Some(value) = value {
        let value = value.trim();
        if !value.is_empty() {
            *current = value.to_string();
        }
    }
}

fn validate_range(value: u64, min: u64, max: u64, name: &str) -> AppResult<()> {
    if value < min || value > max {
        return Err(AppError::validation(format!(
            "{name} 必须在 {min}..={max} 之间"
        )));
    }
    Ok(())
}

pub async fn patch_settings(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<PatchSettingsBody>,
) -> AppResult<Json<serde_json::Value>> {
    let actor = require_user(&user)?;
    let mut config = AppConfig::clone(&*state.config.read().unwrap());
    let mut restart_required = false;
    if let Some(port) = body.port {
        config.server.port = port;
        restart_required = true;
    }
    if let Some(url) = &body.catalog_base_url {
        config.catalog.base_url = url.clone();
    }
    if let Some(ttl) = body.cache_ttl_seconds {
        config.catalog.cache_ttl_seconds = ttl;
    }
    if let Some(hours) = body.session_ttl_hours {
        config.security.session_ttl_hours = hours;
    }
    if let Some(allow) = body.allow_remote_without_tls {
        config.security.allow_remote_without_tls = allow;
    }
    if let Some(url) = &body.notify_webhook_url {
        config.notify.webhook_url = url.trim().to_string();
    }
    if let Some(kind) = &body.notify_webhook_kind {
        let kind = kind.trim().to_string();
        if !matches!(
            kind.as_str(),
            "" | "raw"
                | "wecom"
                | "dingtalk"
                | "feishu"
                | "slack"
                | "discord"
                | "telegram"
                | "ntfy"
                | "pushover"
        ) {
            return Err(AppError::validation(
                "webhookKind 必须是 raw、wecom、dingtalk、feishu、slack、discord、telegram、ntfy 或 pushover",
            ));
        }
        config.notify.webhook_kind = if kind.is_empty() { "raw".into() } else { kind };
    }
    if let Some(enabled) = body.notify_job_events {
        config.notify.job_events = enabled;
    }
    if let Some(enabled) = body.notify_alert_events {
        config.notify.alert_events = enabled;
    }

    // 邮件（SMTP）
    if let Some(host) = &body.notify_email_smtp_host {
        config.notify.email.smtp_host = host.trim().to_string();
    }
    if let Some(port) = body.notify_email_smtp_port {
        validate_range(port as u64, 1, 65535, "smtpPort")?;
        config.notify.email.smtp_port = port;
    }
    if let Some(user) = &body.notify_email_smtp_user {
        config.notify.email.smtp_user = user.trim().to_string();
    }
    update_secret(
        body.notify_email_smtp_password,
        body.notify_email_smtp_password_clear.unwrap_or(false),
        &mut config.notify.email.smtp_password,
    );
    if let Some(security) = &body.notify_email_smtp_security {
        let security = security.trim().to_ascii_lowercase();
        if !matches!(security.as_str(), "" | "none" | "starttls" | "tls") {
            return Err(AppError::validation(
                "smtpSecurity 必须是 none、starttls 或 tls",
            ));
        }
        config.notify.email.smtp_security = if security.is_empty() {
            "starttls".into()
        } else {
            security
        };
    }
    if let Some(from) = &body.notify_email_from {
        config.notify.email.from = from.trim().to_string();
    }
    if let Some(to) = &body.notify_email_to {
        config.notify.email.to = to.trim().to_string();
    }

    // 钉钉机器人
    if let Some(url) = &body.notify_dingtalk_webhook_url {
        config.notify.dingtalk.webhook_url = url.trim().to_string();
    }
    update_secret(
        body.notify_dingtalk_secret,
        body.notify_dingtalk_secret_clear.unwrap_or(false),
        &mut config.notify.dingtalk.secret,
    );

    // 短信（Twilio / 自定义网关）
    if let Some(provider) = &body.notify_sms_provider {
        let provider = provider.trim().to_ascii_lowercase();
        if !matches!(provider.as_str(), "" | "twilio" | "webhook") {
            return Err(AppError::validation("smsProvider 必须是 twilio 或 webhook"));
        }
        config.notify.sms.provider = if provider.is_empty() {
            "webhook".into()
        } else {
            provider
        };
    }
    if let Some(url) = &body.notify_sms_webhook_url {
        config.notify.sms.webhook_url = url.trim().to_string();
    }
    if let Some(sid) = &body.notify_sms_account_sid {
        config.notify.sms.account_sid = sid.trim().to_string();
    }
    let clear_sms = body.notify_sms_secrets_clear.unwrap_or(false);
    update_secret(
        body.notify_sms_auth_token,
        clear_sms,
        &mut config.notify.sms.auth_token,
    );
    update_secret(
        body.notify_sms_api_key,
        clear_sms,
        &mut config.notify.sms.api_key,
    );
    if let Some(from) = &body.notify_sms_from {
        config.notify.sms.from = from.trim().to_string();
    }
    if let Some(to) = &body.notify_sms_to {
        config.notify.sms.to = to.trim().to_string();
    }

    // 监控规则
    if let Some(enabled) = body.monitor_enabled {
        config.monitor.enabled = enabled;
    }
    if let Some(seconds) = body.monitor_interval_seconds {
        validate_range(seconds, 30, 86_400, "monitorIntervalSeconds")?;
        config.monitor.interval_seconds = seconds;
    }
    if let Some(enabled) = body.monitor_server_down {
        config.monitor.server_down = enabled;
    }
    if let Some(days) = body.monitor_ssl_expiry_days {
        if !(1..=3650).contains(&days) {
            return Err(AppError::validation("sslExpiryDays 必须在 1..=3650 之间"));
        }
        config.monitor.ssl_expiry_days = days;
    }
    if let Some(value) = body.monitor_cpu_percent {
        validate_range(value, 1, 100, "cpuPercent")?;
        config.monitor.cpu_percent = value;
    }
    if let Some(value) = body.monitor_mem_percent {
        validate_range(value, 1, 100, "memPercent")?;
        config.monitor.mem_percent = value;
    }
    if let Some(value) = body.monitor_disk_percent {
        validate_range(value, 1, 100, "diskPercent")?;
        config.monitor.disk_percent = value;
    }
    if let Some(value) = body.monitor_cooldown_seconds {
        validate_range(value, 0, 86_400, "cooldownSeconds")?;
        config.monitor.cooldown_seconds = value;
    }

    if let Some(url) = &body.scripts_base_url {
        let url = url.trim().trim_end_matches('/').to_string();
        if !url.is_empty() && reqwest::Url::parse(&url).is_err() {
            return Err(AppError::validation("scriptsBaseUrl 不是合法 URL"));
        }
        config.scripts.base_url = url;
    }
    if let Some(script_ref) = &body.scripts_ref {
        let script_ref = script_ref.trim().to_string();
        if script_ref.len() > 64
            || !script_ref
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_' | '/'))
        {
            return Err(AppError::validation("scriptsRef 格式不合法"));
        }
        config.scripts.script_ref = script_ref;
    }
    // 全局部署镜像默认值：新部署应用未显式指定时回退到这里
    if let Some(value) = &body.gradle_mirror {
        config.mirrors.gradle = normalize_mirror("gradle", value)?;
    }
    if let Some(value) = &body.java_repo_mirror {
        config.mirrors.java_repo = normalize_mirror("javaRepo", value)?;
    }
    if let Some(value) = &body.npm_registry_mirror {
        config.mirrors.npm_registry = normalize_mirror("npmRegistry", value)?;
    }
    state.resolver.clear();
    crate::config::persist(&config)?;
    *state.config.write().unwrap() = std::sync::Arc::new(config);
    state
        .store
        .audit(&actor.username, "update-settings", "settings", None)?;
    Ok(Json(
        serde_json::json!({ "ok": true, "restartRequired": restart_required }),
    ))
}

#[derive(Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ApplyMirrorsBody {
    pub gradle_mirror: Option<String>,
    pub java_repo_mirror: Option<String>,
    pub npm_registry_mirror: Option<String>,
}

/// 一键切换：把指定镜像值批量应用到全部部署应用；未提供的字段保持不变。
pub async fn apply_mirrors_all(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<ApplyMirrorsBody>,
) -> AppResult<Json<serde_json::Value>> {
    let actor = require_user(&user)?;
    let gradle = body
        .gradle_mirror
        .as_deref()
        .filter(|v| !v.trim().is_empty())
        .map(|v| normalize_mirror("gradle", v))
        .transpose()?;
    let java_repo = body
        .java_repo_mirror
        .as_deref()
        .filter(|v| !v.trim().is_empty())
        .map(|v| normalize_mirror("javaRepo", v))
        .transpose()?;
    let npm_registry = body
        .npm_registry_mirror
        .as_deref()
        .filter(|v| !v.trim().is_empty())
        .map(|v| normalize_mirror("npmRegistry", v))
        .transpose()?;
    if gradle.is_none() && java_repo.is_none() && npm_registry.is_none() {
        return Err(AppError::validation(
            "至少提供 gradleMirror / javaRepoMirror / npmRegistryMirror 之一",
        ));
    }
    let updated = state.store.update_all_deploy_app_mirrors(
        gradle.as_deref(),
        java_repo.as_deref(),
        npm_registry.as_deref(),
    )?;
    state.store.audit(
        &actor.username,
        "apply-mirrors-all",
        "deploy-apps",
        Some(
            &serde_json::json!({
                "gradleMirror": gradle,
                "javaRepoMirror": java_repo,
                "npmRegistryMirror": npm_registry,
                "updated": updated
            })
            .to_string(),
        ),
    )?;
    Ok(Json(serde_json::json!({ "ok": true, "updated": updated })))
}

// ---------- 统一管理组件（运行时 / 系统服务 / Shell / 系统概况） ----------

pub(crate) fn query_server_id(query: &HashMap<String, String>) -> String {
    query
        .get("serverId")
        .cloned()
        .filter(|id| !id.is_empty())
        .unwrap_or_else(|| "local".into())
}

pub async fn list_components(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<Vec<ManagedComponent>>> {
    let server_id = query_server_id(&query);
    components::check_server(&state.store, &server_id)?;
    Ok(Json(state.list_components(&server_id)?))
}

pub async fn get_component(
    State(state): State<AppState>,
    Path(key): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<ManagedComponent>> {
    let server_id = query_server_id(&query);
    components::check_server(&state.store, &server_id)?;
    state
        .list_components(&server_id)?
        .into_iter()
        .find(|component| component.key == key)
        .map(Json)
        .ok_or_else(|| AppError::not_found("component not found"))
}

/// 版本候选复用服务包版本源（node / jdk→java）；其他组件由用户手填。
pub async fn component_versions(
    Extension(user): Extension<Option<CurrentUser>>,
    Path(item): Path<String>,
) -> AppResult<Json<Vec<String>>> {
    require_user(&user)?;
    let upstream = match item.as_str() {
        "node" => "node",
        "jdk" => "java",
        _ => return Ok(Json(Vec::new())),
    };
    Ok(Json(fetcher::version_candidates(upstream).await?))
}

/// 读取本机已安装版本注册表（node/jdk 多版本管理）。
pub async fn installed_component_versions(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(key): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<Vec<InstalledComponentVersion>>> {
    let _actor = require_user(&user)?;
    if !matches!(key.as_str(), "node" | "jdk") {
        return Err(AppError::validation("该组件不支持多版本管理"));
    }
    let server_id = query_server_id(&query);
    components::check_server(&state.store, &server_id)?;
    let items = state
        .store
        .list_component_versions(&server_id, &key)?
        .into_iter()
        .map(|row| InstalledComponentVersion {
            version: row.version,
            install_path: row.install_path,
            source: row.source,
            is_active: row.is_active,
            is_default: row.is_default,
            installed_at: row.installed_at,
        })
        .collect();
    Ok(Json(items))
}

/// 检查组件更新：node/jdk 对比官方发行版最新版本，其余组件返回升级方式提示。
pub async fn check_component_update(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(key): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<ComponentUpdateCheck>> {
    require_user(&user)?;
    let server_id = query_server_id(&query);
    components::check_server(&state.store, &server_id)?;
    Ok(Json(state.check_component_update(&server_id, &key).await?))
}

pub async fn component_action(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(key): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    Json(body): Json<ComponentActionRequest>,
) -> AppResult<Json<JobInfo>> {
    let actor = require_user(&user)?;
    let server_id = query_server_id(&query);
    Ok(Json(
        state
            .create_component_job(&actor.id, &server_id, &key, body.action, &body.params)
            .await?,
    ))
}

/// 保存组件配置（schema 白名单），Shell 组件同时刷新探测状态。
pub async fn save_component_config(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(key): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    Json(body): Json<SaveComponentConfigRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let actor = require_user(&user)?;
    let server_id = query_server_id(&query);
    components::check_server(&state.store, &server_id)?;
    let config = components::validate_config(&key, &body.config)?;
    let raw = serde_json::to_string(&config)?;
    state.store.put_component_config(
        &server_id,
        &key,
        &raw,
        &crate::store::now_iso(),
        &actor.username,
    )?;
    if key == "shell" {
        if let Some(shell) = config.get("shell") {
            let state_json = serde_json::to_string(&serde_json::json!({
                "installed": true, "version": shell, "path": "", "running": true,
                "detail": "已保存的解释器配置，点击探测验证可用性"
            }))?;
            state.store.put_component_state(
                &server_id,
                "shell",
                &state_json,
                &crate::store::now_iso(),
            )?;
        }
    }
    state
        .store
        .audit(&actor.username, "update-component-config", &key, Some(&raw))?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// 组件 schema/config 来源解析：中台目录（按服务器 OS 下发）优先，
/// 中台不可达或未匹配时回退执行体内置默认（离线行为）。
async fn component_schema_source(
    state: &AppState,
    server_id: &str,
    key: &str,
) -> AppResult<(
    crate::contracts::ComponentSchemaV2,
    Option<crate::contracts::ComponentConfigV2>,
    &'static str,
)> {
    let fingerprint = fingerprint_for(state, server_id)?;
    let config = state.config();
    if let Some(catalog) = state
        .resolver
        .component_config(&config, &fingerprint, key)
        .await
    {
        return Ok((catalog.schema, Some(catalog.config), "catalog"));
    }
    Ok((components::schema_v2_for(key), None, "builtin"))
}

/// 组件契约 v2：读取 schema + 配置文档 + 最近探测状态。
pub async fn component_config_view(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(key): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<ComponentConfigView>> {
    let _actor = require_user(&user)?;
    let server_id = query_server_id(&query);
    components::check_server(&state.store, &server_id)?;
    if !components::is_valid_component(&key) {
        return Err(AppError::not_found("component not found"));
    }
    let component_state = state.store.list_component_states(&server_id)?.remove(&key);
    let (schema, catalog_default, source) =
        component_schema_source(&state, &server_id, &key).await?;
    let saved = state.store.get_component_config_v2(&server_id, &key)?;
    // 本地保存过的配置优先；从未保存时使用目录默认值，再回退 schema 默认（由前端补齐）。
    let config = if saved.schema_version == 0 {
        catalog_default.unwrap_or(saved)
    } else {
        saved
    };
    Ok(Json(ComponentConfigView {
        key,
        schema,
        config,
        state: component_state,
        source: Some(source.to_string()),
    }))
}

/// 组件契约 v2：仅保存配置文档（后端 schema 校验），不触发目标机写文件。
pub async fn save_component_config_v2(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(key): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    Json(body): Json<SaveComponentConfigV2Request>,
) -> AppResult<Json<serde_json::Value>> {
    let actor = require_user(&user)?;
    let server_id = query_server_id(&query);
    components::check_server(&state.store, &server_id)?;
    if !components::is_valid_component(&key) {
        return Err(AppError::not_found("component not found"));
    }
    let (schema, _, _) = component_schema_source(&state, &server_id, &key).await?;
    components::validate_config_v2_with(&schema, &body.config)?;
    state
        .store
        .put_component_config_v2(&server_id, &key, &body.config, &actor.username)?;
    let raw = serde_json::to_string(&body.config)?;
    state.store.audit(
        &actor.username,
        "update-component-config-v2",
        &key,
        Some(&raw),
    )?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// 组件契约 v2：渲染预览，走作业管线但不落盘。
pub async fn render_component_config(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(key): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<JobInfo>> {
    let actor = require_user(&user)?;
    let server_id = query_server_id(&query);
    components::check_server(&state.store, &server_id)?;
    if !components::is_valid_component(&key) {
        return Err(AppError::not_found("component not found"));
    }
    let config = state.store.get_component_config_v2(&server_id, &key)?;
    let (schema, _, _) = component_schema_source(&state, &server_id, &key).await?;
    components::validate_config_v2_with(&schema, &config)?;
    Ok(Json(
        state
            .create_component_job(
                &actor.id,
                &server_id,
                &key,
                ComponentAction::Render,
                &HashMap::new(),
            )
            .await?,
    ))
}

/// 组件契约 v2：配置历史列表（默认最近 50 条，最多 200 条）。
pub async fn component_config_history(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(key): Path<String>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<Vec<ConfigHistoryInfo>>> {
    let _actor = require_user(&user)?;
    let server_id = query_server_id(&query);
    components::check_server(&state.store, &server_id)?;
    if !components::is_valid_component(&key) {
        return Err(AppError::not_found("component not found"));
    }
    let limit = query
        .get("limit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(50)
        .clamp(1, 200);
    let items = state
        .store
        .list_config_history(&server_id, &key, limit)?
        .into_iter()
        .map(|row| {
            let mut config = serde_json::from_str::<ComponentConfigV2>(&row.config_json)
                .unwrap_or_else(|_| ComponentConfigV2::default());
            if config.schema_version == 0 {
                config.schema_version = 2;
            }
            ConfigHistoryInfo {
                id: row.id,
                server_id: row.server_id,
                component_key: row.component_key,
                config,
                created_by: row.created_by,
                created_at: row.created_at,
            }
        })
        .collect();
    Ok(Json(items))
}

/// 组件契约 v2：回滚到指定历史版本，走同一作业管线。
pub async fn rollback_component_config(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path((key, id)): Path<(String, String)>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<JobInfo>> {
    let actor = require_user(&user)?;
    let server_id = query_server_id(&query);
    components::check_server(&state.store, &server_id)?;
    if !components::is_valid_component(&key) {
        return Err(AppError::not_found("component not found"));
    }
    state
        .store
        .get_config_history(&id)?
        .filter(|row| row.server_id == server_id && row.component_key == key)
        .ok_or_else(|| AppError::not_found("config history not found"))?;
    let mut params = HashMap::new();
    params.insert("historyId".to_string(), id);
    Ok(Json(
        state
            .create_component_job(
                &actor.id,
                &server_id,
                &key,
                ComponentAction::Rollback,
                &params,
            )
            .await?,
    ))
}

pub async fn server_overview(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<ServerOverview>> {
    let server_id = query_server_id(&query);
    components::check_server(&state.store, &server_id)?;
    Ok(Json(state.server_overview(&server_id)?))
}

/// 资源趋势采样（dashboard 曲线）：最近 points 个点，按时间正序。
pub async fn overview_history(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<Vec<serde_json::Value>>> {
    require_user(&user)?;
    let server_id = query_server_id(&query);
    components::check_server(&state.store, &server_id)?;
    let points: usize = query
        .get("points")
        .and_then(|v| v.parse().ok())
        .unwrap_or(60)
        .clamp(10, 1440);
    Ok(Json(state.overview_history(&server_id, points)?))
}

/// 触发系统概况探测作业；完成后前端重新拉取 /api/overview 即可。
pub async fn overview_probe(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<JobInfo>> {
    let actor = require_user(&user)?;
    let server_id = query_server_id(&query);
    Ok(Json(
        state
            .create_component_job(
                &actor.id,
                &server_id,
                "system",
                ComponentAction::Probe,
                &HashMap::new(),
            )
            .await?,
    ))
}

// ---------- SSL 证书（Let's Encrypt / ZeroSSL） ----------

pub async fn list_ssl_certs(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<Vec<SslCertInfo>>> {
    require_user(&user)?;
    let server_id = query
        .get("serverId")
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty());
    Ok(Json(ssl::list_certs(&state, server_id.as_deref())?))
}

pub async fn create_ssl_cert(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<CreateSslCertRequest>,
) -> AppResult<Json<JobInfo>> {
    let actor = require_user(&user)?;
    Ok(Json(ssl::create_cert(state, &actor.id, &body).await?))
}

/// 证书动作作业：renew | detect | nginx-config（body 可携带 appPort）。
pub async fn ssl_cert_action(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path((id, action)): Path<(String, String)>,
    Json(body): Json<serde_json::Value>,
) -> AppResult<Json<JobInfo>> {
    let actor = require_user(&user)?;
    let app_port = body.get("appPort").and_then(|v| v.as_i64());
    Ok(Json(
        ssl::cert_action(state, &actor.id, &id, &action, app_port).await?,
    ))
}

pub async fn patch_ssl_cert(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(id): Path<String>,
    Json(body): Json<SslCertPatchRequest>,
) -> AppResult<Json<serde_json::Value>> {
    let actor = require_user(&user)?;
    ssl::patch_cert(
        &state,
        &actor.username,
        &id,
        body.auto_renew.unwrap_or(true),
    )?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

/// 仅删除证书记录；服务器上的证书文件与 acme.sh 续期任务保留，可重新添加接管。
pub async fn delete_ssl_cert(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Path(id): Path<String>,
) -> AppResult<Json<serde_json::Value>> {
    let actor = require_user(&user)?;
    ssl::delete_cert(&state, &actor.username, &id)?;
    Ok(Json(serde_json::json!({ "ok": true })))
}

// ---------- 网络代理（v2rayN 开关，仅本机） ----------

/// 当前代理状态（脚本 json 子命令采集，仅本机）。
pub async fn proxy_status(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
) -> AppResult<Json<ProxyStatus>> {
    require_user(&user)?;
    Ok(Json(proxy::status(&state).await?))
}

/// 开启/关闭代理（作业管线执行 proxy.sh，返回作业供日志流订阅）。
pub async fn proxy_toggle(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<ProxyToggleRequest>,
) -> AppResult<Json<JobInfo>> {
    let actor = require_user(&user)?;
    Ok(Json(proxy::toggle(state, &actor.id, &body).await?))
}

/// 代理连通性检查：显式经代理请求 generate_204。
pub async fn proxy_check(
    State(_state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<ProxyCheckRequest>,
) -> AppResult<Json<serde_json::Value>> {
    require_user(&user)?;
    Ok(Json(proxy::check(body.host.trim(), body.port).await?))
}

// ---------- 通知与监控 ----------

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotifyTestBody {
    pub channel: String,
}

/// 手动发送一条测试通知，失败时返回具体原因（后台派发仅记日志）。
pub async fn notify_test(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
    Json(body): Json<NotifyTestBody>,
) -> AppResult<Json<serde_json::Value>> {
    let actor = require_user(&user)?;
    let result = crate::core::notify::test_channel(state.config(), &body.channel).await?;
    state.store.audit(
        &actor.username,
        "test-notify",
        "settings",
        Some(&body.channel),
    )?;
    Ok(Json(result))
}

/// 监控面板：规则、当前告警与最近历史。
pub async fn monitor_status(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<serde_json::Value>> {
    let limit = query
        .get("limit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(50)
        .min(200);
    Ok(Json(crate::core::monitor::status_payload(&state, limit)?))
}

/// 立即执行一次完整检查（服务器/SSL/资源），用于验证阈值与通知配置。
pub async fn monitor_check(
    State(state): State<AppState>,
    Extension(user): Extension<Option<CurrentUser>>,
) -> AppResult<Json<crate::core::monitor::MonitorSummary>> {
    let actor = require_user(&user)?;
    let summary = crate::core::monitor::run_checks(&state).await?;
    state
        .store
        .audit(&actor.username, "monitor-check", "monitor", None)?;
    Ok(Json(summary))
}

pub async fn monitor_alerts(State(state): State<AppState>) -> AppResult<Json<serde_json::Value>> {
    Ok(Json(
        serde_json::json!({ "alerts": state.store.list_alerts()? }),
    ))
}

pub async fn monitor_history(
    State(state): State<AppState>,
    Query(query): Query<HashMap<String, String>>,
) -> AppResult<Json<serde_json::Value>> {
    let limit = query
        .get("limit")
        .and_then(|value| value.parse::<usize>().ok())
        .unwrap_or(50)
        .min(200);
    Ok(Json(serde_json::json!({
        "history": state.store.list_alert_history(limit)?
    })))
}
