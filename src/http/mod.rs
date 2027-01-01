//! 路由、认证/CSRF 中间件与静态资源托管（SPA fallback）。

pub mod routes;
pub mod sse;
pub mod terminal;

use crate::contracts::CurrentUser;
use crate::error::{ApiErrorBody, AppError};
use crate::security::{constant_time_equal, token_hash};
use crate::state::AppState;
use axum::extract::Request;
use axum::http::{header, HeaderMap, StatusCode};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, patch, post};
use axum::{Json, Router};
use std::path::PathBuf;

pub fn get_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get(header::COOKIE)?.to_str().ok()?;
    for pair in raw.split(';') {
        let pair = pair.trim();
        if let Some(rest) = pair.strip_prefix(&format!("{name}=")) {
            return Some(rest.to_string());
        }
    }
    None
}

pub fn session_cookie(
    name: &str,
    value: &str,
    max_age: i64,
    http_only: bool,
    secure: bool,
) -> String {
    let mut cookie = format!("{name}={value}; Path=/; Max-Age={max_age}; SameSite=Strict");
    if http_only {
        cookie.push_str("; HttpOnly");
    }
    if secure {
        cookie.push_str("; Secure");
    }
    cookie
}

/// 会话 Cookie 是否加 Secure：按实际对外协议判断。
/// - 反向代理透传 `X-Forwarded-Proto: https` → Secure
/// - `server.publicUrl` 配置为 https:// → Secure
/// - 明文 HTTP 访问（如内网 http://ip:8899）→ 不加 Secure，
///   否则浏览器拒绝保存 Cookie，登录永远无法保持（手册 §11）
pub fn is_secure_request(headers: &HeaderMap, config: &crate::config::AppConfig) -> bool {
    let forwarded_https = headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(|v| v.trim().eq_ignore_ascii_case("https"))
        .unwrap_or(false);
    forwarded_https || config.server.public_url.starts_with("https://")
}

/// 当前连接是否为内置 TLS 通道：由 main.rs 的 TLS accept 循环逐请求插入，
/// 登录接口用它判定“远程明文登录”是否放行。
#[derive(Clone, Copy, Debug)]
pub struct SecureTransport;

pub fn unauthorized_response(message: &str) -> Response {
    let body = ApiErrorBody {
        code: crate::error::CODE_UNAUTHORIZED.to_string(),
        message: message.to_string(),
        details: Default::default(),
        trace_id: uuid::Uuid::now_v7().to_string(),
    };
    (StatusCode::UNAUTHORIZED, Json(body)).into_response()
}

pub async fn auth_middleware(
    axum::extract::State(state): axum::extract::State<AppState>,
    req: Request,
    next: Next,
) -> Response {
    let path = req.uri().path().to_string();
    let mutating = matches!(
        req.method(),
        &axum::http::Method::POST
            | &axum::http::Method::PUT
            | &axum::http::Method::PATCH
            | &axum::http::Method::DELETE
    );
    let setup_public = path.starts_with("/api/setup/") || path == "/api/auth/login";

    let user = get_cookie(req.headers(), "knoshop_session").and_then(|token| {
        state
            .store
            .find_session_user(&token_hash(&token))
            .ok()
            .flatten()
            .map(|row| CurrentUser {
                id: row.id,
                username: row.username,
                role: row.role,
                created_at: row.created_at,
            })
    });

    if path.starts_with("/api/") && user.is_none() && !setup_public {
        return unauthorized_response("authentication required");
    }

    if path.starts_with("/api/") && mutating && !setup_public {
        let from_cookie = get_cookie(req.headers(), "knoshop_csrf");
        let from_header = req
            .headers()
            .get("x-csrf-token")
            .and_then(|v| v.to_str().ok());
        let ok = match (from_cookie, from_header) {
            (Some(cookie), Some(value)) => constant_time_equal(&cookie, value),
            _ => false,
        };
        if !ok {
            return AppError::forbidden("csrf token mismatch").into_response();
        }
    }

    let mut req = req;
    req.extensions_mut().insert(user);
    next.run(req).await
}

fn content_type(path: &str) -> &'static str {
    match path.rsplit('.').next() {
        Some("html") => "text/html; charset=utf-8",
        Some("js") | Some("mjs") => "text/javascript; charset=utf-8",
        Some("css") => "text/css; charset=utf-8",
        Some("json") => "application/json; charset=utf-8",
        Some("svg") => "image/svg+xml",
        Some("png") => "image/png",
        Some("ico") => "image/x-icon",
        Some("woff2") => "font/woff2",
        Some("woff") => "font/woff",
        Some("txt") => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

async fn serve_static(assets_dir: PathBuf, request_path: &str) -> Response {
    let relative = request_path.trim_start_matches('/');
    let traversal = relative.contains("..");
    let candidate = assets_dir.join(relative.replace('\\', "/"));
    let file = if !traversal && candidate.is_file() {
        candidate
    } else {
        assets_dir.join("index.html")
    };
    match std::fs::read(&file) {
        Ok(bytes) => (
            [(header::CONTENT_TYPE, content_type(&file.to_string_lossy()))],
            bytes,
        )
            .into_response(),
        Err(_) => (
            StatusCode::NOT_FOUND,
            "<!doctype html><meta charset=\"utf-8\"><title>knoshop</title><h1>knoshop</h1><p>Web assets are not built. Run the knoshop-web build first.</p>".to_string(),
        )
            .into_response(),
    }
}

pub fn build_router(state: AppState) -> Router {
    let assets_dir = std::env::var("KSHOP_ASSETS_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| PathBuf::from("assets/web"));

    Router::new()
        // setup
        .route("/api/setup/status", get(routes::setup_status))
        .route("/api/setup/init", post(routes::setup_init))
        // auth
        .route("/api/auth/login", post(routes::login))
        .route("/api/auth/logout", post(routes::logout))
        .route("/api/auth/me", get(routes::me))
        .route("/api/auth/password", post(routes::change_password))
        // servers
        .route(
            "/api/servers",
            get(routes::list_servers).post(routes::create_server),
        )
        .route(
            "/api/servers/{id}",
            axum::routing::patch(routes::update_server).delete(routes::delete_server),
        )
        .route("/api/servers/{id}/test", post(routes::test_server))
        .route(
            "/api/servers/{id}/agent/status",
            get(routes::get_agent_status),
        )
        .route("/api/servers/{id}/agent/repair", post(routes::repair_agent))
        .route("/api/servers/test-draft", post(routes::test_server_draft))
        // packs
        .route("/api/packs", get(routes::list_packs))
        .route("/api/packs/{code}", get(routes::pack_detail))
        .route("/api/packs/{code}/yaml", get(routes::pack_yaml))
        .route("/api/packs/versions/{item}", get(routes::pack_versions))
        .route("/api/packs/custom", post(routes::save_custom_pack))
        .route("/api/packs/custom/list", get(routes::list_custom_packs))
        .route(
            "/api/packs/custom/{id}",
            axum::routing::delete(routes::delete_custom_pack),
        )
        // jobs
        .route("/api/jobs", get(routes::list_jobs).post(routes::create_job))
        .route("/api/jobs/{id}", get(routes::get_job))
        .route("/api/jobs/{id}/logs", get(routes::job_logs))
        .route("/api/jobs/{id}/stream", get(sse::job_stream))
        .route("/api/jobs/{id}/cancel", post(routes::cancel_job))
        .route("/api/system/backup", post(routes::create_backup))
        .route("/api/system/restore", post(routes::restore_backup))
        // deploy apps
        .route(
            "/api/deploy/apps",
            get(routes::list_deploy_apps).post(routes::create_deploy_app),
        )
        .route(
            "/api/deploy/apps/{id}",
            axum::routing::patch(routes::update_deploy_app).delete(routes::delete_deploy_app),
        )
        .route(
            "/api/deploy/apps/{id}/actions",
            post(routes::deploy_app_action),
        )
        .route(
            "/api/deploy/apps/{id}/status",
            get(routes::deploy_app_status),
        )
        .route("/api/deploy/apps/{id}/logs", get(routes::deploy_app_logs))
        .route("/api/repo/probe", post(routes::probe_repo))
        .route("/api/repo/probe/stream", post(routes::probe_repo_stream))
        .route(
            "/api/deploy/probe-existing",
            post(routes::probe_existing_deployment),
        )
        // git credentials (private repo access)
        .route(
            "/api/git/credentials",
            get(routes::list_git_credentials).post(routes::save_git_credential),
        )
        .route(
            "/api/git/credentials/{host}",
            axum::routing::delete(routes::delete_git_credential),
        )
        // managed components (runtimes / system services / shell / overview)
        .route("/api/components", get(routes::list_components))
        .route(
            "/api/components/{key}",
            get(routes::get_component).patch(routes::save_component_config),
        )
        .route(
            "/api/components/{key}/versions",
            get(routes::component_versions),
        )
        .route(
            "/api/components/{key}/installed-versions",
            get(routes::installed_component_versions),
        )
        .route(
            "/api/components/{key}/check-update",
            get(routes::check_component_update),
        )
        .route(
            "/api/components/{key}/actions",
            post(routes::component_action),
        )
        .route(
            "/api/components/{key}/config",
            get(routes::component_config_view).post(routes::save_component_config_v2),
        )
        .route(
            "/api/components/{key}/render",
            post(routes::render_component_config),
        )
        .route(
            "/api/components/{key}/history",
            get(routes::component_config_history),
        )
        .route(
            "/api/components/{key}/history/{id}/rollback",
            post(routes::rollback_component_config),
        )
        .route("/api/overview", get(routes::server_overview))
        .route("/api/overview/history", get(routes::overview_history))
        .route("/api/overview/probe", post(routes::overview_probe))
        // ssl certificates (letsencrypt / zerossl)
        .route(
            "/api/ssl/certs",
            get(routes::list_ssl_certs).post(routes::create_ssl_cert),
        )
        .route(
            "/api/ssl/certs/{id}",
            patch(routes::patch_ssl_cert).delete(routes::delete_ssl_cert),
        )
        .route(
            "/api/ssl/certs/{id}/{action}",
            post(routes::ssl_cert_action),
        )
        // network proxy (v2rayN toggle, local machine)
        .route("/api/proxy/status", get(routes::proxy_status))
        .route("/api/proxy/toggle", post(routes::proxy_toggle))
        .route("/api/proxy/check", post(routes::proxy_check))
        .route("/api/terminal", get(terminal::terminal_ws))
        // system & settings
        .route("/api/system/info", get(routes::system_info))
        .route(
            "/api/settings",
            get(routes::get_settings).patch(routes::patch_settings),
        )
        .route(
            "/api/settings/mirrors/apply-all",
            post(routes::apply_mirrors_all),
        )
        .route("/api/settings/notify/test", post(routes::notify_test))
        // 监控告警
        .route("/api/monitor/status", get(routes::monitor_status))
        .route("/api/monitor/check", post(routes::monitor_check))
        .route("/api/monitor/alerts", get(routes::monitor_alerts))
        .route("/api/monitor/history", get(routes::monitor_history))
        .fallback(move |req: Request| {
            let assets_dir = assets_dir.clone();
            async move { serve_static(assets_dir, req.uri().path()).await }
        })
        .layer(axum::middleware::from_fn_with_state(
            state.clone(),
            auth_middleware,
        ))
        .with_state(state)
}
