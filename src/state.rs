//! 应用共享上下文：配置、存储、加密、解析器、作业事件通道与并发控制。

use crate::config::AppConfig;
use crate::security::{RateLimiter, SecretBox};
use crate::store::Store;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, RwLock};
use std::time::Instant;
use tokio::sync::{broadcast, Semaphore};

pub struct Ctx {
    pub config: RwLock<Arc<AppConfig>>,
    pub store: Arc<Store>,
    pub secret_box: SecretBox,
    pub resolver: crate::core::resolver::Resolver,
    pub login_limiter: RateLimiter,
    pub started_at: Instant,
    /// serverId → 正在运行的 jobId（同一目标机同时只允许 1 个作业，手册 §4.4）
    pub per_server: Mutex<HashMap<String, String>>,
    /// 全局并发上限 4
    pub global_slots: Arc<Semaphore>,
    /// jobId → SSE 广播通道
    pub senders: Mutex<HashMap<String, broadcast::Sender<crate::contracts::JobEvent>>>,
    /// jobId → 取消通知
    pub cancels: Mutex<HashMap<String, Arc<tokio::sync::Notify>>>,
}

pub type AppState = Arc<Ctx>;

impl Ctx {
    pub fn config(&self) -> Arc<AppConfig> {
        self.config.read().unwrap().clone()
    }

    /// 作业终态 Webhook 通知：raw JSON 或飞书/钉钉/企微文本消息；失败仅记日志，不影响作业。
    pub fn notify_job_finished(
        &self,
        job_id: &str,
        status: &str,
        pack_code: &str,
        detail: Option<&str>,
    ) {
        let config = self.config();
        let url = config.notify.webhook_url.trim().to_string();
        if url.is_empty() {
            return;
        }
        let kind = match config.notify.webhook_kind.as_str() {
            "wecom" | "dingtalk" | "feishu" => config.notify.webhook_kind.clone(),
            _ => "raw".to_string(),
        };
        let status_label = match status {
            "succeeded" => "成功",
            "failed" => "失败",
            "cancelled" => "已取消",
            other => other,
        };
        let text = match detail {
            Some(detail) if !detail.is_empty() => {
                format!("【knoshop】作业{status_label}：{pack_code}\n作业 {job_id}\n{detail}")
            }
            _ => format!("【knoshop】作业{status_label}：{pack_code}\n作业 {job_id}"),
        };
        let payload: serde_json::Value = match kind.as_str() {
            "feishu" => serde_json::json!({ "msg_type": "text", "content": { "text": text } }),
            "wecom" | "dingtalk" => {
                serde_json::json!({ "msgtype": "text", "text": { "content": text } })
            }
            _ => serde_json::json!({
                "event": "job.finished",
                "jobId": job_id.to_string(),
                "status": status.to_string(),
                "packCode": pack_code.to_string(),
                "detail": detail.map(str::to_string),
                "knoshopVersion": env!("CARGO_PKG_VERSION"),
            }),
        };
        let job_id_log = job_id.to_string();
        tokio::spawn(async move {
            let client = reqwest::Client::new();
            let result = client
                .post(&url)
                .timeout(std::time::Duration::from_secs(5))
                .json(&payload)
                .send()
                .await;
            match result {
                Ok(response) if !response.status().is_success() => {
                    tracing::warn!(job_id = %job_id_log, status = %response.status(), "notify webhook returned non-2xx");
                }
                Err(error) => {
                    tracing::warn!(job_id = %job_id_log, error = %error, "notify webhook request failed");
                }
                _ => {}
            }
        });
    }
}
