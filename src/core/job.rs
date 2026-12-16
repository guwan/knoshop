//! 作业状态机与执行编排：queued → running → succeeded | failed | cancelled（不可回退）。

use crate::contracts::{
    CreateJobRequest, JobEvent, JobInfo, JobStatus, LogEvent, OsFingerprint, StateEvent,
};
use crate::core::fetcher;
use crate::core::runner::{run_local, RunEnv, RunSink};
use crate::core::ssh;
use crate::error::{AppError, AppResult, CODE_JOB_LOCKED};
use crate::state::Ctx;
use crate::store::{now_iso, ServerRow};
use std::sync::Arc;
use tokio::sync::broadcast;

pub fn local_fingerprint() -> OsFingerprint {
    let arch = if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        "x86_64"
    };
    if let Ok(release) = std::fs::read_to_string("/etc/os-release") {
        let family = find_field(&release, "ID").unwrap_or_else(|| "unknown".into());
        let version = find_field(&release, "VERSION_ID").unwrap_or_else(|| "unknown".into());
        return OsFingerprint {
            family,
            version,
            arch: arch.into(),
        };
    }
    OsFingerprint {
        family: "linux".into(),
        version: "unknown".into(),
        arch: arch.into(),
    }
}

fn find_field(release: &str, key: &str) -> Option<String> {
    for line in release.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix(&format!("{key}=")) {
            return Some(rest.trim_matches('"').to_string());
        }
    }
    None
}

impl Ctx {
    fn sender(&self, job_id: &str) -> broadcast::Sender<JobEvent> {
        let mut senders = self.senders.lock().unwrap();
        senders
            .entry(job_id.to_string())
            .or_insert_with(|| broadcast::channel(1024).0)
            .clone()
    }

    pub fn subscribe(&self, job_id: &str) -> broadcast::Receiver<JobEvent> {
        self.sender(job_id).subscribe()
    }

    pub fn notify(&self, job_id: &str) -> Option<Arc<tokio::sync::Notify>> {
        self.cancels.lock().unwrap().get(job_id).cloned()
    }

    pub(crate) fn emit(&self, job_id: &str, event: JobEvent) {
        let _ = self.sender(job_id).send(event);
    }

    pub fn stored_fingerprint(&self, server_id: &str) -> Option<OsFingerprint> {
        let raw = self
            .store
            .get_setting(&format!("fingerprint:{server_id}"))
            .ok()??;
        serde_json::from_str(&raw).ok()
    }

    // ---------- RunSink ----------

    pub fn append_log(&self, job_id: &str, stream: &str, line: &str, level: Option<&str>) {
        let seq = match self.store.last_log_seq(job_id) {
            Ok(seq) => seq + 1,
            Err(_) => 1,
        };
        let ts = now_iso();
        let trimmed: String = line.chars().take(4000).collect();
        if self
            .store
            .append_log(job_id, seq, stream, &trimmed, level, &ts)
            .is_err()
        {
            return;
        }
        self.emit(
            job_id,
            JobEvent::Log(LogEvent {
                seq,
                stream: stream.to_string(),
                line: trimmed,
                level: level.map(str::to_string),
                ts,
            }),
        );
    }

    pub fn append_result(&self, job_id: &str, json: &str) {
        let _ = self.store.set_job_result(job_id, json);
    }

    pub fn step_begin(&self, job_id: &str, key: &str, label: &str) {
        let seq = self.store.next_step_seq(job_id).unwrap_or(1);
        let ts = now_iso();
        let _ = self.store.insert_step(job_id, seq, key, label, &ts);
        self.emit(
            job_id,
            JobEvent::State(StateEvent {
                status: JobStatus::Running,
                step: Some(key.to_string()),
                label: Some(label.to_string()),
            }),
        );
    }

    pub fn step_end(&self, job_id: &str, key: &str, result: &str) {
        let status = match result {
            "ok" => "succeeded",
            "skip" => "skipped",
            _ => "failed",
        };
        let _ = self.store.finish_step(job_id, key, status, &now_iso());
    }

    // ---------- create / cancel ----------

    pub async fn create_job(
        self: Arc<Ctx>,
        actor_user_id: &str,
        request: &CreateJobRequest,
    ) -> AppResult<JobInfo> {
        let server = self
            .store
            .get_server(&request.server_id)?
            .ok_or_else(|| AppError::not_found("server not found"))?;

        if let Some(active) = self.per_server.lock().unwrap().get(&request.server_id) {
            let active_status = self
                .store
                .get_job(active)
                .ok()
                .flatten()
                .map(|job| job.status);
            if matches!(
                active_status,
                Some(JobStatus::Queued) | Some(JobStatus::Running)
            ) {
                return Err(AppError::new(
                    axum::http::StatusCode::CONFLICT,
                    CODE_JOB_LOCKED,
                    "another job is already running on this server",
                )
                .with_detail("jobId", active.clone()));
            }
        }
        if self.global_slots.available_permits() == 0 {
            return Err(AppError::new(
                axum::http::StatusCode::TOO_MANY_REQUESTS,
                "KSH-5202",
                "global job concurrency limit reached",
            ));
        }

        let job_id = uuid::Uuid::now_v7().to_string();
        let params_json = serde_json::json!({ "overrides": request.overrides }).to_string();
        self.store.insert_job(
            &job_id,
            &request.server_id,
            &request.pack_code,
            &params_json,
            actor_user_id,
            &now_iso(),
        )?;
        self.store
            .audit(actor_user_id, "create-job", &job_id, Some(&params_json))?;
        self.per_server
            .lock()
            .unwrap()
            .insert(request.server_id.clone(), job_id.clone());

        let cancel = Arc::new(tokio::sync::Notify::new());
        self.cancels
            .lock()
            .unwrap()
            .insert(job_id.clone(), cancel.clone());

        let ctx = self.clone();
        let req_clone = request.clone();
        let server_clone = server.clone();
        let job_id_clone = job_id.clone();
        tokio::spawn(async move {
            ctx.execute_job(&job_id_clone, &server_clone, &req_clone, cancel)
                .await;
        });

        self.store
            .get_job(&job_id)?
            .ok_or_else(|| AppError::internal("job vanished right after insert"))
    }

    pub async fn cancel_job(&self, job_id: &str) -> AppResult<JobInfo> {
        let job = self
            .store
            .get_job(job_id)?
            .ok_or_else(|| AppError::not_found("job not found"))?;
        if !matches!(job.status, JobStatus::Queued | JobStatus::Running) {
            return Ok(job);
        }
        if let Some(cancel) = self.notify(job_id) {
            cancel.notify_one();
        }
        self.store.set_job_status(
            job_id,
            "cancelled",
            None,
            Some(&now_iso()),
            None,
            Some("cancelled by user"),
        )?;
        self.notify_job_finished(
            job_id,
            "cancelled",
            &job.pack_code,
            Some("cancelled by user"),
        );
        self.emit(
            job_id,
            JobEvent::State(StateEvent {
                status: JobStatus::Cancelled,
                step: None,
                label: None,
            }),
        );
        self.per_server.lock().unwrap().remove(&job.server_id);
        self.cleanup_job(job_id);
        self.store
            .get_job(job_id)?
            .ok_or_else(|| AppError::internal("job vanished"))
    }

    pub(crate) fn cleanup_job(&self, job_id: &str) {
        self.cancels.lock().unwrap().remove(job_id);
        self.senders.lock().unwrap().remove(job_id);
    }

    /// 取消后作业进程可能还在收尾；终态一旦写入 cancelled 就不允许被后台任务覆盖。
    pub(crate) fn is_cancelled(&self, job_id: &str) -> bool {
        matches!(
            self.store
                .get_job(job_id)
                .ok()
                .flatten()
                .map(|job| job.status),
            Some(JobStatus::Cancelled)
        )
    }

    async fn fail_job(&self, job_id: &str, server_id: &str, message: &str) {
        if self.is_cancelled(job_id) {
            self.cleanup_job(job_id);
            return;
        }
        let _ = self.store.set_job_status(
            job_id,
            "failed",
            None,
            Some(&now_iso()),
            Some(1),
            Some(message),
        );
        let pack_code = self
            .store
            .get_job(job_id)
            .ok()
            .flatten()
            .map(|job| job.pack_code)
            .unwrap_or_default();
        self.notify_job_finished(job_id, "failed", &pack_code, Some(message));
        self.append_log(job_id, "stderr", message, Some("error"));
        self.emit(
            job_id,
            JobEvent::State(StateEvent {
                status: JobStatus::Failed,
                step: None,
                label: None,
            }),
        );
        self.per_server.lock().unwrap().remove(server_id);
        self.cleanup_job(job_id);
        tracing::error!(job_id, message, "job failed");
    }

    async fn execute_job(
        self: Arc<Ctx>,
        job_id: &str,
        server: &ServerRow,
        request: &CreateJobRequest,
        cancel: Arc<tokio::sync::Notify>,
    ) {
        let config = self.config();
        let dir = fetcher::scratch_dir(&config.storage.data_dir, job_id);
        let _ = self
            .store
            .set_job_status(job_id, "running", Some(&now_iso()), None, None, None);
        self.emit(
            job_id,
            JobEvent::State(StateEvent {
                status: JobStatus::Running,
                step: None,
                label: None,
            }),
        );

        let _permit = match self.global_slots.clone().acquire_owned().await {
            Ok(permit) => permit,
            Err(_) => {
                self.fail_job(job_id, &request.server_id, "global slots closed")
                    .await;
                return;
            }
        };

        let fingerprint = if server.kind == "local" {
            local_fingerprint()
        } else {
            self.stored_fingerprint(&server.id)
                .unwrap_or_else(local_fingerprint)
        };

        let plan = match self
            .resolver
            .resolve(
                &config,
                &fingerprint,
                &request.pack_code,
                &request.overrides,
            )
            .await
        {
            Ok(plan) => plan,
            Err(error) => {
                self.fail_job(job_id, &request.server_id, &error.to_string())
                    .await;
                return;
            }
        };

        let plan_path = match fetcher::write_plan(&dir, &plan) {
            Ok(path) => path,
            Err(error) => {
                self.fail_job(job_id, &request.server_id, &error.to_string())
                    .await;
                return;
            }
        };
        let script_path = match fetcher::download(&config, &plan.script, &dir, "install.sh").await {
            Ok(path) => path,
            Err(error) => {
                self.fail_job(job_id, &request.server_id, &error.to_string())
                    .await;
                return;
            }
        };

        let env = RunEnv {
            job_id: job_id.to_string(),
            pack_code: request.pack_code.clone(),
            fingerprint: fingerprint.clone(),
            plan_path: plan_path.to_string_lossy().to_string(),
            dry_run: false,
            force: false,
            // 内置服务包脚本使用 bash 语法，固定解释器保证兼容；组件脚本可用每服务器 Shell。
            shell: "bash".into(),
            extra_env: Default::default(),
        };
        let sink: Arc<dyn RunSink> = Arc::new(CtxSink(self.clone()));

        let result = if server.kind == "local" {
            run_local(&script_path, &env, job_id, sink, cancel).await
        } else {
            let script_content = match std::fs::read_to_string(&script_path) {
                Ok(content) => content,
                Err(error) => {
                    self.fail_job(
                        job_id,
                        &request.server_id,
                        &format!("read script failed: {error}"),
                    )
                    .await;
                    return;
                }
            };
            let plan_json = match std::fs::read_to_string(&plan_path) {
                Ok(content) => content,
                Err(error) => {
                    self.fail_job(
                        job_id,
                        &request.server_id,
                        &format!("read plan failed: {error}"),
                    )
                    .await;
                    return;
                }
            };
            ssh::run_remote(
                server,
                &self.secret_box,
                &script_content,
                &plan_json,
                &env,
                sink,
                job_id,
                cancel,
                true,
            )
            .await
        };

        self.per_server.lock().unwrap().remove(&request.server_id);
        if self.is_cancelled(job_id) {
            tracing::info!(job_id, "job was cancelled; discarding late result");
            let _ = std::fs::remove_dir_all(&dir);
            self.cleanup_job(job_id);
            return;
        }

        match result {
            Ok(code) if code == 0 => {
                let _ = self.store.set_job_status(
                    job_id,
                    "succeeded",
                    None,
                    Some(&now_iso()),
                    Some(0),
                    None,
                );
                self.notify_job_finished(job_id, "succeeded", &request.pack_code, None);
                self.emit(
                    job_id,
                    JobEvent::State(StateEvent {
                        status: JobStatus::Succeeded,
                        step: None,
                        label: None,
                    }),
                );
                let _ = std::fs::remove_dir_all(&dir);
                tracing::info!(job_id, "job succeeded");
            }
            Ok(code) => {
                let message = format!("install script exited with code {code}");
                self.fail_job(job_id, &request.server_id, &message).await;
            }
            Err(error) => {
                self.fail_job(job_id, &request.server_id, &error.to_string())
                    .await;
            }
        }
        self.cleanup_job(job_id);
    }
}

/// 仅用于把 Arc<Ctx> 转成 RunSink。
pub(crate) struct CtxSink(pub(crate) Arc<Ctx>);

impl RunSink for CtxSink {
    fn log_line(&self, job_id: &str, stream: &str, line: &str, level: Option<&str>) {
        self.0.append_log(job_id, stream, line, level);
    }
    fn step_begin(&self, job_id: &str, key: &str, label: &str) {
        self.0.step_begin(job_id, key, label);
    }
    fn step_end(&self, job_id: &str, key: &str, result: &str) {
        self.0.step_end(job_id, key, result);
    }
    fn result_json(&self, job_id: &str, json: &str) {
        self.0.append_result(job_id, json);
    }
}

// 占位清理：无其他模块依赖
