//! 探测目标机上已存在的手工部署（git 仓库目录 + nginx 站点），
//! 供「一键自动配置」回填表单，实现已有项目的无损接管。
//!
//! 探测逻辑已迁移至 knoshop-agent：`deploy probe-existing`（纯 Rust，无 Python）。

use crate::core::agent::{run_agent_local, run_agent_remote};
use crate::core::deploy::server_row_for;
use crate::core::runner::RunSink;
use crate::error::{AppError, AppResult};
use crate::state::Ctx;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

#[derive(Debug, Default, Serialize, Deserialize, Clone)]
pub struct ExistingDeployment {
    pub code_path: Option<String>,
    pub app_home: Option<String>,
    pub nginx_site: Option<String>,
    pub nginx_config_path: Option<String>,
    pub domain: Option<String>,
    pub listen: Vec<u16>,
    pub app_port: Option<u16>,
    pub root: Option<String>,
}

#[derive(Debug, Deserialize)]
pub struct ProbeExistingRequest {
    pub git_repo: String,
    pub server_id: String,
}

#[derive(Default)]
struct ResultSink {
    result: Mutex<Option<String>>,
}

impl RunSink for ResultSink {
    fn log_line(&self, _job_id: &str, _stream: &str, line: &str, level: Option<&str>) {
        if level == Some("error") || level == Some("warn") {
            tracing::warn!("probe-existing: {line}");
        } else {
            tracing::debug!("probe-existing: {line}");
        }
    }
    fn step_begin(&self, _job_id: &str, _key: &str, _label: &str) {}
    fn step_end(&self, _job_id: &str, _key: &str, _result: &str) {}
    fn result_json(&self, _job_id: &str, json: &str) {
        *self.result.lock().unwrap() = Some(json.to_string());
    }
}

pub async fn probe_existing_deployment(
    state: &Arc<Ctx>,
    req: &ProbeExistingRequest,
) -> AppResult<ExistingDeployment> {
    let server = server_row_for(state.store.as_ref(), &req.server_id)?;
    let args = vec![
        "deploy".to_string(),
        "probe-existing".to_string(),
        "--repo".to_string(),
        req.git_repo.clone(),
    ];
    let mut extra_env = HashMap::new();
    extra_env.insert("KSHOP_DEPLOY_GIT_REPO".to_string(), req.git_repo.clone());
    let collector = Arc::new(ResultSink::default());
    let sink: Arc<dyn RunSink> = collector.clone();
    let cancel = Arc::new(Notify::new());
    let code = if server.kind == "local" {
        run_agent_local(
            &args,
            None,
            &extra_env,
            sink.clone(),
            "probe-existing",
            cancel,
        )
        .await?
    } else {
        run_agent_remote(
            &server,
            &state.secret_box,
            &args,
            None,
            &extra_env,
            sink.clone(),
            "probe-existing",
            cancel,
        )
        .await?
    };
    let raw = collector
        .result
        .lock()
        .unwrap()
        .clone()
        .ok_or_else(|| AppError::internal("existing deployment probe returned no result"))?;
    if code != 0 {
        return Err(AppError::internal(format!(
            "existing deployment probe failed with code {code}"
        )));
    }
    serde_json::from_str(&raw).map_err(|error| {
        AppError::internal(format!("invalid existing deployment probe output: {error}"))
    })
}
