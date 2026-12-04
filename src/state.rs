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
}
