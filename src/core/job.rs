//! 作业状态机与执行编排：queued → running → succeeded | failed | cancelled（不可回退）。

use crate::contracts::{
    AgentErrorEvent, ConfigureEvent, CreateJobRequest, InstallEvent, JobEvent, JobInfo, JobStatus,
    LogEvent, OsFingerprint, ProgressEvent, StateEvent,
};
use crate::core::agent;
use crate::core::capabilities;
use crate::core::fetcher;
use crate::core::runner::{run_local, RunEnv, RunSink};
use crate::core::ssh;
use crate::core::transaction;
use crate::error::{AppError, AppResult, CODE_JOB_LOCKED};
use crate::state::Ctx;
use crate::store::{now_iso, ServerRow};
use std::path::Path;
use std::sync::Arc;
use tokio::sync::{broadcast, OwnedSemaphorePermit};

pub fn local_fingerprint() -> OsFingerprint {
    let arch = match std::env::consts::ARCH {
        "aarch64" | "arm64" => "arm64",
        _ => "x86_64",
    };
    let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let mut os = capabilities::fingerprint_from_os_release(&release, arch);
    if os.family == "unknown" {
        os.family = "linux".to_string();
    }
    os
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
        // 与 routes::fingerprint_for 同源：读 server 表的 fingerprint 列（测试连接/探测时写入）。
        // 此前误读 settings 表的 "fingerprint:<id>" 键——该键无任何写入方，导致远程作业
        // 永远回退到控制机本地指纹，把目标机按错误的 OS 版本做安装计划。
        let row = self.store.get_server(server_id).ok()??;
        row.fingerprint
            .as_deref()
            .and_then(|raw| serde_json::from_str(raw).ok())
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

    pub fn append_rollback_record(&self, job_id: &str, record: &str) {
        if let Err(error) = self.store.append_rollback_record(job_id, record) {
            self.append_log(
                job_id,
                "stderr",
                &format!("failed to record rollback journal: {error}"),
                Some("warn"),
            );
        }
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

    /// 统一作业准入：服务器锁、并发许可、幂等落库、取消句柄。
    async fn reserve_job_slot(
        &self,
        actor_user_id: &str,
        server_id: &str,
        pack_code: &str,
        params_json: &str,
        idempotency_key: Option<&str>,
    ) -> AppResult<(String, Arc<tokio::sync::Notify>, OwnedSemaphorePermit)> {
        self.store
            .get_server(server_id)?
            .ok_or_else(|| AppError::not_found("server not found"))?;

        if let Some(active) = self.per_server.lock().unwrap().get(server_id) {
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
        // 先获取全局并发许可再落库，避免作业已标记 running 却仍在等待信号量。
        let permit = match self.global_slots.clone().try_acquire_owned() {
            Ok(permit) => permit,
            Err(_) => {
                return Err(AppError::new(
                    axum::http::StatusCode::TOO_MANY_REQUESTS,
                    "KSH-5202",
                    "global job concurrency limit reached",
                ))
            }
        };

        let job_id = uuid::Uuid::now_v7().to_string();
        // SQLite 局部唯一索引作为并发竞态的最终兜底（同 server 仅 1 个 queued/running）。
        if let Err(error) = self.store.insert_job(
            &job_id,
            server_id,
            pack_code,
            params_json,
            actor_user_id,
            &now_iso(),
            idempotency_key,
        ) {
            drop(permit);
            if let Some(existing) = idempotency_key
                .and_then(|key| self.store.find_job_by_idempotency_key(key).ok().flatten())
            {
                if existing.server_id == server_id && existing.pack_code == pack_code {
                    return Err(AppError::conflict(
                        "idempotency key already used by a completed job; this is a replay",
                    ));
                }
            }
            return Err(error);
        }
        self.store
            .audit(actor_user_id, "create-job", &job_id, Some(params_json))?;
        self.per_server
            .lock()
            .unwrap()
            .insert(server_id.to_string(), job_id.clone());

        let cancel = Arc::new(tokio::sync::Notify::new());
        self.cancels
            .lock()
            .unwrap()
            .insert(job_id.clone(), cancel.clone());
        Ok((job_id, cancel, permit))
    }

    pub async fn create_job(
        self: Arc<Ctx>,
        actor_user_id: &str,
        request: &CreateJobRequest,
    ) -> AppResult<JobInfo> {
        let server = self
            .store
            .get_server(&request.server_id)?
            .ok_or_else(|| AppError::not_found("server not found"))?;
        let idempotency_key = request
            .idempotency_key
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty());

        // 重复操作控制：同一 idempotencyKey 重放直接返回原作业，避免重复安装。
        if let Some(key) = idempotency_key {
            if let Some(existing) = self.store.find_job_by_idempotency_key(key)? {
                if existing.server_id == request.server_id
                    && existing.pack_code == request.pack_code
                {
                    return Ok(existing);
                }
                return Err(AppError::conflict(
                    "idempotency key already used for a different job",
                ));
            }
        }

        let params_json = serde_json::json!({
            "overrides": request.overrides,
            "idempotencyKey": idempotency_key,
        })
        .to_string();
        let (job_id, cancel, permit) = self
            .reserve_job_slot(
                actor_user_id,
                &request.server_id,
                &request.pack_code,
                &params_json,
                idempotency_key,
            )
            .await?;

        let ctx = self.clone();
        let req_clone = request.clone();
        let server_clone = server.clone();
        let job_id_clone = job_id.clone();
        tokio::spawn(async move {
            ctx.execute_job(&job_id_clone, &server_clone, &req_clone, permit, cancel)
                .await;
        });

        self.store
            .get_job(&job_id)?
            .ok_or_else(|| AppError::internal("job vanished right after insert"))
    }

    /// Agent 健康修复/升级作业：与安装作业共用同一套状态机、锁、事件与日志流。
    pub async fn create_agent_job(
        self: Arc<Ctx>,
        actor_user_id: &str,
        server_id: &str,
        force: bool,
    ) -> AppResult<JobInfo> {
        let _ = self
            .store
            .get_server(server_id)?
            .ok_or_else(|| AppError::not_found("server not found"))?;
        let params_json =
            serde_json::json!({ "action": "agent-repair", "force": force }).to_string();
        let (job_id, cancel, permit) = self
            .reserve_job_slot(
                actor_user_id,
                server_id,
                agent::AGENT_REPAIR_PACK,
                &params_json,
                None,
            )
            .await?;
        let ctx = self.clone();
        let job_id_clone = job_id.clone();
        let server_id_owned = server_id.to_string();
        tokio::spawn(async move {
            ctx.execute_agent_job(&job_id_clone, &server_id_owned, force, permit, cancel)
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
        self.release_server_lock(&job.server_id, job_id);
        self.cleanup_job(job_id);
        self.store
            .get_job(job_id)?
            .ok_or_else(|| AppError::internal("job vanished"))
    }

    pub(crate) fn cleanup_job(&self, job_id: &str) {
        self.cancels.lock().unwrap().remove(job_id);
        self.senders.lock().unwrap().remove(job_id);
    }

    /// 仅当该 server 当前锁仍指向指定 job 时释放，避免旧作业清理掉新作业的执行锁。
    pub(crate) fn release_server_lock(&self, server_id: &str, job_id: &str) {
        let mut map = self.per_server.lock().unwrap();
        if map.get(server_id).map(String::as_str) == Some(job_id) {
            map.remove(server_id);
        }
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

    pub(crate) fn take_job_timeout(&self, job_id: &str) -> Option<String> {
        let timed_out = self.job_timeouts.lock().unwrap().remove(job_id);
        if timed_out {
            Some(format!(
                "job exceeded timeout of {}s; execution interrupted, verifying target state",
                job_timeout_secs()
            ))
        } else {
            None
        }
    }

    /// 作业看门狗：定期输出心跳日志；超过硬上限时发结构化错误并通知取消执行通道。
    fn spawn_job_watchdog(self: &Arc<Ctx>, job_id: &str, cancel: Arc<tokio::sync::Notify>) {
        let ctx = Arc::clone(self);
        let job_id = job_id.to_string();
        tokio::spawn(async move {
            let mut ticker = tokio::time::interval(heartbeat_interval());
            ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let limit = job_timeout_secs();
            loop {
                ticker.tick().await;
                let job = match ctx.store.get_job(&job_id).ok().flatten() {
                    Some(job) => job,
                    None => return,
                };
                if !matches!(job.status, JobStatus::Queued | JobStatus::Running) {
                    return;
                }
                let elapsed = job
                    .started_at
                    .as_deref()
                    .and_then(|ts| chrono::DateTime::parse_from_rfc3339(ts).ok())
                    .map(|ts| {
                        chrono::Utc::now()
                            .signed_duration_since(ts)
                            .num_seconds()
                            .max(0)
                    })
                    .unwrap_or(0);
                if elapsed >= limit as i64 {
                    let message = format!(
                        "作业已运行 {elapsed}s，超过上限 {limit}s，正在中止并核实目标系统状态"
                    );
                    ctx.append_log(&job_id, "stderr", &message, Some("warn"));
                    ctx.emit(
                        &job_id,
                        JobEvent::Error(AgentErrorEvent {
                            code: "job-timeout".into(),
                            message: message.clone(),
                        }),
                    );
                    ctx.job_timeouts.lock().unwrap().insert(job_id.clone());
                    cancel.notify_waiters();
                    return;
                }
                ctx.append_log(
                    &job_id,
                    "stdout",
                    &format!("作业心跳：已运行 {elapsed}s / 上限 {limit}s"),
                    Some("info"),
                );
            }
        });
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
        self.release_server_lock(server_id, job_id);
        self.cleanup_job(job_id);
        tracing::error!(job_id, message, "job failed");
    }

    /// 执行辅助脚本（状态核实 / 回滚），与安装任务共用本地与 SSH 通道。
    async fn run_aux_script(
        self: &Arc<Ctx>,
        server: &ServerRow,
        dir: &Path,
        name: &str,
        content: &str,
        env: &RunEnv,
        job_id: &str,
        cancel: Arc<tokio::sync::Notify>,
        use_sudo: bool,
    ) -> (i64, Option<String>) {
        let path = dir.join(name);
        if std::fs::write(&path, content).is_err() {
            return (-1, None);
        }
        let sink: Arc<dyn crate::core::runner::RunSink> = Arc::new(CtxSink(Arc::clone(self)));
        let outcome = if server.kind == "local" {
            run_local(&path, env, job_id, sink, cancel).await
        } else {
            ssh::run_remote_script(
                server,
                &self.secret_box,
                name,
                content,
                "{}",
                env,
                sink,
                job_id,
                cancel,
                use_sudo,
            )
            .await
        };
        match outcome {
            Ok(code) => (code, self.store.get_job_result(job_id).ok().flatten()),
            Err(error) => {
                self.append_log(
                    job_id,
                    "stderr",
                    &format!("aux script {name} failed: {error}"),
                    Some("warn"),
                );
                (-1, None)
            }
        }
    }

    /// 验证实际系统状态而非仅依赖安装脚本退出码。
    async fn verify_state(
        self: &Arc<Ctx>,
        server: &ServerRow,
        dir: &Path,
        plan: &crate::contracts::ResolveResponse,
        env: &RunEnv,
        job_id: &str,
        cancel: Arc<tokio::sync::Notify>,
    ) -> Option<transaction::VerificationReport> {
        let script = transaction::build_verification_script(plan);
        let (code, result_json) = self
            .run_aux_script(server, dir, "verify.sh", &script, env, job_id, cancel, true)
            .await;
        let mut report = result_json
            .as_deref()
            .and_then(transaction::parse_verification_result)
            .unwrap_or(transaction::VerificationReport {
                ok: false,
                items: Vec::new(),
                reason: "no verification result returned".to_string(),
            });
        if code != 0 {
            report.ok = false;
            if report.reason.is_empty() {
                report.reason = format!("verification script exited with {code}");
            }
        }
        if let Ok(json) = serde_json::to_string(&report) {
            let _ = self
                .store
                .set_job_artifacts(job_id, None, None, Some(&json));
        }
        self.append_log(
            job_id,
            "stdout",
            &format!(
                "post-execution state verification: {} ({})",
                if report.ok { "ok" } else { "failed" },
                report.reason
            ),
            Some(if report.ok { "info" } else { "warn" }),
        );
        Some(report)
    }

    /// 按已记录的回滚日志回放回滚；无记录时返回 false。
    async fn run_rollback(
        self: &Arc<Ctx>,
        server: &ServerRow,
        dir: &Path,
        env: &RunEnv,
        job_id: &str,
        cancel: Arc<tokio::sync::Notify>,
    ) -> bool {
        let records = self
            .store
            .get_job_artifacts(job_id)
            .ok()
            .flatten()
            .and_then(|(_, rollback, _)| rollback)
            .unwrap_or_default();
        let records = transaction::parse_rollback_records(Some(&records));
        if records.is_empty() {
            return false;
        }
        let script = transaction::build_rollback_script(&records);
        self.append_log(
            job_id,
            "stdout",
            &format!(
                "executing rollback for {} recorded change(s)",
                records.len()
            ),
            Some("warn"),
        );
        let (code, _) = self
            .run_aux_script(
                server,
                dir,
                "rollback.sh",
                &script,
                env,
                job_id,
                cancel,
                true,
            )
            .await;
        self.append_log(
            job_id,
            "stdout",
            &format!("rollback script exit code: {code}"),
            Some(if code == 0 { "info" } else { "warn" }),
        );
        true
    }

    async fn execute_job(
        self: Arc<Ctx>,
        job_id: &str,
        server: &ServerRow,
        request: &CreateJobRequest,
        _permit: OwnedSemaphorePermit,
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
        self.spawn_job_watchdog(job_id, cancel.clone());

        let fingerprint = if server.kind == "local" {
            local_fingerprint()
        } else {
            // 远程目标机指纹未知时必须失败，绝不能静默用控制机自己的 OS 做安装计划。
            match self.stored_fingerprint(&server.id) {
                Some(fp) => fp,
                None => {
                    self.fail_job(
                        job_id,
                        &request.server_id,
                        "target OS fingerprint unknown; run a connection test on the server first, then retry",
                    )
                    .await;
                    return;
                }
            }
        };

        // 执行前能力预检查（本地作业）：能力缺失时直接失败，避免进入半安装状态。
        // 未测试系统只记录告警，不因发行版标签直接阻断。
        let mut extra_env = std::collections::HashMap::new();
        if server.kind == "local" && cfg!(target_os = "linux") {
            let caps = capabilities::detect();
            let missing = caps.missing_required();
            if !missing.is_empty() {
                self.fail_job(
                    job_id,
                    &request.server_id,
                    &format!("capability precheck failed: {}", missing.join("; ")),
                )
                .await;
                return;
            }
            if caps.support.status != capabilities::SupportStatus::Tested {
                tracing::warn!(
                    os = %caps.os.family,
                    version = %caps.os.version,
                    note = %caps.support.note,
                    "untested OS detected; proceeding by capability precheck"
                );
            }
            extra_env.extend(caps.script_env());
        }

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

        // 安装事务开始：记录执行前状态与回滚日志位置，用于失败/断线后的核实与恢复。
        let pre = transaction::build_pre_state(job_id, &request.server_id, &plan);
        if let Ok(json) = serde_json::to_string(&pre) {
            let _ = self
                .store
                .set_job_artifacts(job_id, Some(&json), None, None);
        }
        if server.kind == "local" {
            extra_env.insert(
                "KSHOP_ROLLBACK_FILE".to_string(),
                dir.join("rollback.journal").to_string_lossy().to_string(),
            );
        }

        let env = RunEnv {
            job_id: job_id.to_string(),
            pack_code: request.pack_code.clone(),
            fingerprint: fingerprint.clone(),
            plan_path: plan_path.to_string_lossy().to_string(),
            dry_run: false,
            force: false,
            // 内置服务包脚本使用 bash 语法，固定解释器保证兼容；组件脚本可用每服务器 Shell。
            shell: "bash".into(),
            extra_env,
        };
        let sink: Arc<dyn RunSink> = Arc::new(CtxSink(self.clone()));

        let result = if server.kind == "local" {
            run_local(&script_path, &env, job_id, sink, cancel.clone()).await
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
                cancel.clone(),
                true,
            )
            .await
        };

        self.release_server_lock(&request.server_id, job_id);
        if self.is_cancelled(job_id) {
            tracing::info!(job_id, "job was cancelled; discarding late result");
            let _ = std::fs::remove_dir_all(&dir);
            self.cleanup_job(job_id);
            return;
        }
        let timeout_reason = self.take_job_timeout(job_id);
        let result = match timeout_reason {
            Some(reason) => Err(crate::error::AppError::internal(reason)),
            None => result,
        };

        let cancel_for_checks = cancel.clone();
        match result {
            Ok(0) => {
                // 成功确认前先核实实际系统状态，而不是只信退出码。
                let report = self
                    .verify_state(server, &dir, &plan, &env, job_id, cancel_for_checks.clone())
                    .await;
                if report.as_ref().map(|r| r.ok).unwrap_or(false) {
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
                    tracing::info!(job_id, "job succeeded and state verified");
                } else {
                    let rolled_back = self
                        .run_rollback(server, &dir, &env, job_id, cancel_for_checks.clone())
                        .await;
                    let reason = report
                        .as_ref()
                        .map(|r| r.reason.as_str())
                        .filter(|s| !s.is_empty())
                        .unwrap_or("unknown");
                    self.fail_job(
                        job_id,
                        &request.server_id,
                        &format!(
                            "post-install state verification failed: {reason}; rollback={}",
                            if rolled_back {
                                "executed"
                            } else {
                                "no journal"
                            }
                        ),
                    )
                    .await;
                }
            }
            Ok(code) => {
                // 脚本已通过 EXIT trap 回放回滚日志；再核实实际状态留档。
                self.verify_state(server, &dir, &plan, &env, job_id, cancel_for_checks.clone())
                    .await;
                let message = format!(
                    "install script exited with code {code}; rollback attempted by script trap"
                );
                self.fail_job(job_id, &request.server_id, &message).await;
            }
            Err(error) => {
                // SSH 断线/通道异常：重新连接核实目标系统实际状态，再按日志尝试回滚。
                self.append_log(
                    job_id,
                    "stderr",
                    &format!("SSH/execution interrupted ({error}); verifying actual target state"),
                    Some("warn"),
                );
                let report = self
                    .verify_state(server, &dir, &plan, &env, job_id, cancel_for_checks.clone())
                    .await;
                let state = match &report {
                    Some(report) if report.ok => "installed",
                    Some(report) => report.reason.as_str(),
                    None => "state unknown (target unreachable)",
                };
                let rolled_back = self
                    .run_rollback(server, &dir, &env, job_id, cancel_for_checks)
                    .await;
                self.fail_job(
                    job_id,
                    &request.server_id,
                    &format!(
                        "SSH/execution error: {error}; disconnect state verification: {state}; rollback={}",
                        if rolled_back { "executed" } else { "not needed or unavailable" }
                    ),
                )
                .await;
            }
        }
        self.cleanup_job(job_id);
    }

    /// Agent 修复/升级作业：复用作业状态机、锁与统一事件通道。
    async fn execute_agent_job(
        self: Arc<Ctx>,
        job_id: &str,
        server_id: &str,
        force: bool,
        _permit: OwnedSemaphorePermit,
        cancel: Arc<tokio::sync::Notify>,
    ) {
        let server = match self.store.get_server(server_id).ok().flatten() {
            Some(server) => server,
            None => {
                self.fail_job(job_id, server_id, "server not found").await;
                self.cleanup_job(job_id);
                return;
            }
        };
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
        self.spawn_job_watchdog(job_id, cancel.clone());
        let sink: Arc<dyn RunSink> = Arc::new(CtxSink(self.clone()));
        let outcome: Result<(), String> = async {
            self.step_begin(job_id, "agent-repair", "探测并修复 Agent");
            sink.progress(job_id, 10, None, None, "校验 Agent 版本");
            if server.kind == "ssh" {
                agent::ensure_agent_with_options(
                    &server,
                    &self.secret_box,
                    sink.as_ref(),
                    job_id,
                    force,
                )
                .await
                .map_err(|e| e.to_string())?;
            } else {
                let binary = agent::local_agent_binary(None).ok_or_else(|| {
                    "本地未找到 knoshop-agent 二进制；请运行 scripts/build-agent.sh".to_string()
                })?;
                sink.install(
                    job_id,
                    agent::AGENT_BIN_NAME,
                    "local",
                    Some(crate::agent::protocol::AGENT_VERSION),
                    "up-to-date",
                    Some(&binary.display().to_string()),
                );
            }
            sink.progress(job_id, 55, None, None, "执行 Agent doctor 自检");
            let empty = std::collections::HashMap::new();
            let code = if server.kind == "ssh" {
                agent::run_agent_remote(
                    &server,
                    &self.secret_box,
                    &["doctor".to_string()],
                    None,
                    &empty,
                    sink.clone(),
                    job_id,
                    cancel.clone(),
                )
                .await
            } else {
                agent::run_agent_local(
                    &["doctor".to_string()],
                    None,
                    &empty,
                    sink.clone(),
                    job_id,
                    cancel.clone(),
                )
                .await
            }
            .map_err(|e| e.to_string())?;
            sink.progress(job_id, 90, None, None, "核实 doctor 结果");
            let result = self
                .store
                .get_job(job_id)
                .ok()
                .flatten()
                .and_then(|job| job.result)
                .ok_or_else(|| "agent doctor 未返回结构化结果".to_string())?;
            let version = result
                .get("version")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let protocol = result
                .get("protocol")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            if code != 0
                || version != crate::agent::protocol::AGENT_VERSION
                || protocol != crate::agent::protocol::PROTOCOL_VERSION as u64
            {
                return Err(format!(
                    "agent doctor 校验失败: exit={code}, version={version}, protocol={protocol}"
                ));
            }
            self.step_end(job_id, "agent-repair", "ok");
            sink.progress(job_id, 100, None, None, "Agent 就绪");
            Ok(())
        }
        .await;
        self.release_server_lock(server_id, job_id);
        if self.is_cancelled(job_id) {
            self.cleanup_job(job_id);
            return;
        }
        if self.take_job_timeout(job_id).is_some() {
            sink.structured_error(job_id, "job-timeout", "Agent 修复作业超时中止");
            self.fail_job(
                job_id,
                server_id,
                &format!(
                    "agent repair job exceeded timeout of {}s",
                    job_timeout_secs()
                ),
            )
            .await;
            self.cleanup_job(job_id);
            return;
        }
        match outcome {
            Ok(()) => {
                let _ = self.store.set_job_status(
                    job_id,
                    "succeeded",
                    None,
                    Some(&now_iso()),
                    Some(0),
                    None,
                );
                self.emit(
                    job_id,
                    JobEvent::State(StateEvent {
                        status: JobStatus::Succeeded,
                        step: None,
                        label: None,
                    }),
                );
            }
            Err(message) => {
                sink.structured_error(job_id, "agent-repair-failed", &message);
                self.fail_job(job_id, server_id, &message).await;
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
    fn rollback_record(&self, job_id: &str, record: &str) {
        self.0.append_rollback_record(job_id, record);
    }
    fn progress(
        &self,
        job_id: &str,
        percent: u8,
        current: Option<u64>,
        total: Option<u64>,
        label: &str,
    ) {
        self.0.emit(
            job_id,
            JobEvent::Progress(ProgressEvent {
                percent,
                current,
                total,
                label: label.to_string(),
            }),
        );
    }
    fn install(
        &self,
        job_id: &str,
        package: &str,
        manager: &str,
        version: Option<&str>,
        status: &str,
        detail: Option<&str>,
    ) {
        self.0.emit(
            job_id,
            JobEvent::Install(InstallEvent {
                package: package.to_string(),
                manager: manager.to_string(),
                version: version.map(str::to_string),
                status: status.to_string(),
                detail: detail.map(str::to_string),
            }),
        );
    }
    fn configure(
        &self,
        job_id: &str,
        component: &str,
        target: &str,
        path: &str,
        status: &str,
        detail: Option<&str>,
    ) {
        self.0.emit(
            job_id,
            JobEvent::Configure(ConfigureEvent {
                component: component.to_string(),
                target: target.to_string(),
                path: path.to_string(),
                status: status.to_string(),
                checksum: None,
                detail: detail.map(str::to_string),
            }),
        );
    }
    fn structured_error(&self, job_id: &str, code: &str, message: &str) {
        self.0.emit(
            job_id,
            JobEvent::Error(AgentErrorEvent {
                code: code.to_string(),
                message: message.to_string(),
            }),
        );
        self.0.append_log(
            job_id,
            "stderr",
            &format!("[{code}] {message}"),
            Some("error"),
        );
    }
}

fn env_secs(key: &str, default: u64, min: u64, max: u64) -> u64 {
    std::env::var(key)
        .ok()
        .and_then(|raw| raw.parse::<u64>().ok())
        .unwrap_or(default)
        .clamp(min, max)
}

fn heartbeat_interval() -> std::time::Duration {
    std::time::Duration::from_secs(env_secs("KSHOP_JOB_HEARTBEAT_SECS", 30, 1, 600))
}

fn job_timeout_secs() -> u64 {
    env_secs("KSHOP_JOB_TIMEOUT_SECS", 1800, 10, 86400)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn watchdog_limits_are_bounded() {
        assert!((1..=600).contains(&heartbeat_interval().as_secs()));
        assert!((10..=86400).contains(&job_timeout_secs()));
    }
}

// 占位清理：无其他模块依赖
