//! 系统代理管理：收编用户 proxy.sh（v2rayN HTTP/SOCKS 混合端口开关）。
//! 状态经脚本 `json` 子命令采集（本机 bash 执行）；开启/关闭走作业管线
//! （单机锁 + 全局并发 + SSE 日志）；连通性检查用 reqwest 走代理探测 204。

use crate::contracts::{JobEvent, JobInfo, JobStatus, ProxyStatus, ProxyToggleRequest, StateEvent};
use crate::core::job::{local_fingerprint, CtxSink};
use crate::core::runner::RunEnv;
use crate::core::{fetcher, runner};
use crate::error::{AppError, AppResult};
use crate::state::{AppState, Ctx};
use crate::store::now_iso;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

pub const PROXY_SCRIPT: &str = include_str!("../../scripts/proxy/proxy.sh");
const PROXY_PACK_PREFIX: &str = "proxy:";

/// 校验代理主机格式（与脚本内规则一致）。
fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && host.len() <= 253
        && host
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// 校验直连域名：允许前导点（.aliyuncs.com），其余同主机规则。
fn valid_bypass_domain(domain: &str) -> bool {
    let d = domain.strip_prefix('.').unwrap_or(domain);
    valid_host(d)
}

/// 归一化直连域名列表：去空白/空项/重复（保持顺序），返回清洗后的 Vec。
fn normalize_bypass(raw: &[String]) -> Vec<String> {
    let mut seen = std::collections::HashSet::new();
    raw.iter()
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .filter(|s| seen.insert(s.clone()))
        .collect()
}

/// 运行脚本 `json` 子命令采集状态（仅本机；需要 bash）。
pub async fn status(ctx: &AppState) -> AppResult<ProxyStatus> {
    let dir = ctx
        .config()
        .storage
        .data_dir
        .join(format!("proxy-status-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir)?;
    let script = dir.join("proxy.sh");
    let outcome = tokio::time::timeout(Duration::from_secs(20), async {
        std::fs::write(&script, PROXY_SCRIPT)?;
        tokio::process::Command::new("bash")
            .arg(&script)
            .arg("json")
            .env("LC_ALL", "C.UTF-8")
            .output()
            .await
            .map_err(|e| AppError::internal(format!("无法执行 bash（需要 bash 环境）: {e}")))
    })
    .await;
    let _ = std::fs::remove_dir_all(&dir);
    let output = match outcome {
        Ok(Ok(out)) => out,
        Ok(Err(e)) => return Err(e),
        Err(_) => return Err(AppError::internal("代理状态采集超时（20s）")),
    };
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(AppError::internal(format!(
            "代理状态采集失败：{}",
            stderr.lines().next().unwrap_or("未知错误")
        )));
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let line = stdout
        .lines()
        .rev()
        .find(|l| l.trim_start().starts_with('{'))
        .ok_or_else(|| AppError::internal("代理状态输出缺少 JSON 行"))?;
    serde_json::from_str(line)
        .map_err(|e| AppError::internal(format!("代理状态 JSON 解析失败: {e}")))
}

/// 代理开关作业入口（仅本机；远端服务器暂不支持）。
pub async fn toggle(
    ctx: Arc<Ctx>,
    actor_user_id: &str,
    req: &ProxyToggleRequest,
) -> AppResult<JobInfo> {
    let action = req.action.trim().to_ascii_lowercase();
    if !matches!(action.as_str(), "on" | "off") {
        return Err(AppError::validation("action 必须是 on 或 off"));
    }
    let mut host = req.host.trim().to_string();
    let mut port = req.port;
    let bypass = normalize_bypass(&req.bypass);
    if action == "on" {
        if host.is_empty() || !valid_host(&host) {
            return Err(AppError::validation(
                "代理服务器地址格式不合法（字母数字与 . - _）",
            ));
        }
        if !(1..=65535).contains(&port) {
            return Err(AppError::validation("端口必须是 1..65535"));
        }
        for domain in &bypass {
            if !valid_bypass_domain(domain) {
                return Err(AppError::validation(format!(
                    "直连域名格式不合法：{domain}"
                )));
            }
        }
    } else {
        // off 时脚本自行读取记住的地址，host/port/bypass 可留空
        host = String::new();
        port = 0;
    }
    if req.server_id != "local" {
        return Err(AppError::validation("代理管理当前仅支持本机（local）"));
    }
    let server_id = req.server_id.clone();

    // 单机作业互斥（与组件/部署/SSL 作业共用 per_server 槽位）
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
    let pack_code = format!("{PROXY_PACK_PREFIX}{action}");
    let params_json = serde_json::json!({
        "action": action,
        "host": host,
        "port": port,
        "bypass": bypass,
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
    ctx.store.audit(
        actor_user_id,
        "proxy-toggle",
        &format!("{action} {host}:{port}"),
        Some(&params_json),
    )?;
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
    let params_owned = params_json.clone();
    tokio::spawn(async move {
        execute_proxy_job(
            ctx_clone,
            &job_id_clone,
            &server_id_owned,
            &params_owned,
            cancel,
        )
        .await;
    });
    ctx.store
        .get_job(&job_id)?
        .ok_or_else(|| AppError::internal("job vanished right after insert"))
}

fn fail_proxy_job(ctx: &Ctx, job_id: &str, server_id: &str, message: &str) {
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
    ctx.notify_job_finished(job_id, "failed", "proxy", Some(message));
}

async fn execute_proxy_job(
    self_ctx: Arc<Ctx>,
    job_id: &str,
    server_id: &str,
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
            fail_proxy_job(&ctx, job_id, server_id, "global slots closed");
            return;
        }
    };
    if let Err(error) = std::fs::create_dir_all(&dir)
        .and_then(|_| std::fs::write(dir.join("proxy.sh"), PROXY_SCRIPT))
        .and_then(|_| std::fs::write(dir.join("plan.json"), params_json))
    {
        fail_proxy_job(&ctx, job_id, server_id, &error.to_string());
        return;
    }

    let params: serde_json::Value = serde_json::from_str(params_json).unwrap_or_default();
    let action = params
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("off")
        .to_string();
    let host = params
        .get("host")
        .and_then(|v| v.as_str())
        .unwrap_or_default()
        .to_string();
    let port = params.get("port").and_then(|v| v.as_u64()).unwrap_or(0);
    let bypass: Vec<String> = params
        .get("bypass")
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default();
    let mut extra_env = HashMap::from([("KSHOP_PROXY_ACTION".to_string(), action.clone())]);
    if !host.is_empty() {
        extra_env.insert("KSHOP_PROXY_HOST".to_string(), host);
    }
    if port > 0 {
        extra_env.insert("KSHOP_PROXY_PORT".to_string(), port.to_string());
    }
    if action == "on" {
        // 显式下发（含清空），脚本据此覆盖记住的直连域名列表
        extra_env.insert("KSHOP_PROXY_BYPASS".to_string(), bypass.join(","));
    }

    let fingerprint = local_fingerprint();
    let env = RunEnv {
        job_id: job_id.to_string(),
        pack_code: format!("{PROXY_PACK_PREFIX}{action}"),
        fingerprint,
        plan_path: dir.join("plan.json").to_string_lossy().to_string(),
        dry_run: false,
        force: false,
        shell: "bash".to_string(),
        extra_env,
    };
    let sink: Arc<dyn runner::RunSink> = Arc::new(CtxSink(ctx.clone()));
    let result = runner::run_local(&dir.join("proxy.sh"), &env, job_id, sink, cancel).await;
    ctx.per_server.lock().unwrap().remove(server_id);
    if ctx.is_cancelled(job_id) {
        let _ = std::fs::remove_dir_all(&dir);
        ctx.cleanup_job(job_id);
        return;
    }

    match result {
        Ok(0) => {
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
                &format!("{PROXY_PACK_PREFIX}{action}"),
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
            let message = format!("proxy script exited with code {code}");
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
                &format!("{PROXY_PACK_PREFIX}{action}"),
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
                &format!("{PROXY_PACK_PREFIX}{action}"),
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

/// 代理连通性检查：显式经代理请求 generate_204（不读环境变量代理）。
pub async fn check(host: &str, port: u16) -> AppResult<serde_json::Value> {
    if !valid_host(host) {
        return Err(AppError::validation("代理服务器地址格式不合法"));
    }
    if !(1..=65535).contains(&port) {
        return Err(AppError::validation("端口必须是 1..65535"));
    }
    let proxy_url = format!("http://{host}:{port}");
    let proxy = reqwest::Proxy::all(&proxy_url)
        .map_err(|e| AppError::validation(format!("代理地址不合法 {proxy_url}: {e}")))?;
    // 显式配置代理后 reqwest 会忽略环境变量代理，检查结果不受面板自身环境影响
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(12))
        .connect_timeout(Duration::from_secs(8))
        .proxy(proxy)
        .build()
        .map_err(|e| AppError::internal(format!("http client build failed: {e}")))?;
    let outcome = tokio::time::timeout(
        Duration::from_secs(15),
        client.get("https://www.gstatic.com/generate_204").send(),
    )
    .await;
    match outcome {
        Err(_) => Ok(serde_json::json!({
            "ok": false, "proxyUrl": proxy_url, "code": null,
            "error": "检查超时（15s）"
        })),
        Ok(Ok(resp)) => {
            let code = resp.status().as_u16();
            Ok(serde_json::json!({
                "ok": code == 204, "proxyUrl": proxy_url, "code": code,
                "error": if code == 204 { serde_json::Value::Null } else { serde_json::Value::String(format!("HTTP {code}")) }
            }))
        }
        Ok(Err(e)) => Ok(serde_json::json!({
            "ok": false, "proxyUrl": proxy_url, "code": null,
            "error": e.to_string()
        })),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_host() {
        assert!(valid_host("192.16.17.122"));
        assert!(valid_host("proxy.corp.local"));
        assert!(!valid_host(""));
        assert!(!valid_host("http://x"));
        assert!(!valid_host("a b"));
    }

    #[test]
    fn validates_and_normalizes_bypass() {
        assert!(valid_bypass_domain("gitee.com"));
        assert!(valid_bypass_domain(".aliyuncs.com"));
        assert!(!valid_bypass_domain("http://gitee.com"));
        assert!(!valid_bypass_domain("a b"));
        let got = normalize_bypass(&[
            " gitee.com ".into(),
            ".ALIYUNCS.com".into(),
            "gitee.com".into(),
            String::new(),
        ]);
        assert_eq!(got, vec!["gitee.com", ".aliyuncs.com"]);
    }

    #[test]
    fn parses_script_json_output() {
        let raw = r#"{"host":"","port":"10808","envOn":false,"httpProxy":"未初始化","applied":"","bypass":["gitee.com",".aliyuncs.com"],"modules":[{"name":"env","label":"环境变量(bash/zsh)","configured":false,"detail":"未初始化"},{"name":"apt","label":"apt 装包","configured":true,"detail":"http://1.2.3.4:10808"}]}"#;
        let status: ProxyStatus = serde_json::from_str(raw).unwrap();
        assert!(!status.env_on);
        assert_eq!(status.bypass, vec!["gitee.com", ".aliyuncs.com"]);
        assert_eq!(status.modules.len(), 2);
        assert!(status.modules[1].configured);
        assert_eq!(status.modules[1].label, "apt 装包");
    }
}
