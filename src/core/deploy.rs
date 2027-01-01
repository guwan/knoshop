//! 应用部署（doc/deploy.sh 的移植）：backend = Java/Spring Boot jar，frontend = Node 静态站点。
//!
//! 复用作业管道（步骤/日志/SSE/取消/每机并发锁），部署脚本内嵌于执行体
//! （`include_str!`，不经过供应链下载），本机与 SSH 远程机均可执行。
//! frontend 无守护进程，仅支持 deploy 动作；backend 支持
//! deploy | start | stop | restart | status。

use crate::contracts::{DeployAppStatus, JobEvent, JobInfo, JobStatus, StateEvent};
use crate::core::fetcher;
use crate::core::job::{local_fingerprint, CtxSink};
use crate::core::runner::{run_local, RunEnv, RunSink};
use crate::core::ssh;
use crate::error::{AppError, AppResult, CODE_JOB_LOCKED};
use crate::state::Ctx;
use crate::store::{now_iso, DeployAppRow, ServerRow};
use std::collections::HashMap;
use std::sync::Arc;

pub const DEPLOY_PACK_CODE: &str = "app-deploy";
const DEPLOY_SCRIPT: &str = include_str!("../../scripts/deploy/app.sh");
const DEPLOY_ACTIONS: [&str; 5] = ["deploy", "start", "stop", "restart", "nginx"];

pub fn is_valid_action(action: &str) -> bool {
    DEPLOY_ACTIONS.contains(&action)
}

/// 应用名用于 pgrep 匹配与 jar/日志文件名，只允许安全字符，防止注入。
pub fn validate_app_name(name: &str) -> AppResult<()> {
    let ok = !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'));
    if ok {
        Ok(())
    } else {
        Err(AppError::validation(
            "应用名只允许字母、数字与 . _ -（长度 1..=64）",
        ))
    }
}

impl Ctx {
    /// 创建并异步执行一次应用部署动作（复用 job 表与 SSE 管道）。
    pub async fn create_deploy_job(
        self: Arc<Ctx>,
        actor_user_id: &str,
        app: &DeployAppRow,
        action: &str,
    ) -> AppResult<JobInfo> {
        if !is_valid_action(action) {
            return Err(AppError::validation(format!(
                "unknown deploy action: {action}"
            )));
        }
        // frontend 无守护进程，仅支持 deploy 与 nginx（配置/沿用静态站点）动作
        if app.project_type == "frontend" && !matches!(action, "deploy" | "nginx") {
            return Err(AppError::validation(
                "frontend project only supports the deploy and nginx actions",
            ));
        }
        server_row_for(self.store.as_ref(), &app.server_id)?;
        if let Some(active) = self.per_server.lock().unwrap().get(&app.server_id) {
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
        let params_json = serde_json::json!({
            "appId": app.id,
            "appName": app.name,
            "projectType": app.project_type,
            "action": action,
            "gitRepo": app.git_repo,
            "gitBranch": app.git_branch,
        })
        .to_string();
        self.store.insert_job(
            &job_id,
            &app.server_id,
            DEPLOY_PACK_CODE,
            &params_json,
            actor_user_id,
            &now_iso(),
            None,
        )?;
        self.store
            .audit(actor_user_id, "deploy-app", &app.id, Some(&params_json))?;
        self.per_server
            .lock()
            .unwrap()
            .insert(app.server_id.clone(), job_id.clone());

        let cancel = Arc::new(tokio::sync::Notify::new());
        self.cancels
            .lock()
            .unwrap()
            .insert(job_id.clone(), cancel.clone());

        let ctx = self.clone();
        let app_clone = app.clone();
        let action_clone = action.to_string();
        let job_id_clone = job_id.clone();
        tokio::spawn(async move {
            ctx.execute_deploy_job(&job_id_clone, &app_clone, &action_clone, cancel)
                .await;
        });

        self.store
            .get_job(&job_id)?
            .ok_or_else(|| AppError::internal("job vanished right after insert"))
    }

    /// 同步查询守护进程状态（pgrep 匹配按项目类型区分的模式）。
    pub async fn deploy_app_status(&self, app: &DeployAppRow) -> AppResult<DeployAppStatus> {
        if app.project_type == "frontend" {
            return Err(AppError::validation(
                "frontend project has no daemon process",
            ));
        }
        let is_node_service = app.project_type == "node-service";
        let pattern = daemon_pattern(app);
        // Node 服务用 PID 文件识别：cat pidfile 且 kill -0 校验进程存活。
        let pid_file = format!(
            "{}/{}.node.pid",
            app.log_path.trim_end_matches('/'),
            app.name
        );
        let node_cmd = format!(
            "p=$(cat {} 2>/dev/null || true); if [ -n \"$p\" ] && kill -0 \"$p\" 2>/dev/null; then echo \"$p\"; fi",
            sh_quote(&pid_file)
        );
        let server = server_row_for(self.store.as_ref(), &app.server_id)?;
        let stdout = if server.kind == "local" {
            if is_node_service {
                let output = tokio::process::Command::new("sh")
                    .arg("-c")
                    .arg(&node_cmd)
                    .output()
                    .await
                    .map_err(|e| AppError::internal(format!("status check failed: {e}")))?;
                String::from_utf8_lossy(&output.stdout).to_string()
            } else {
                let output = tokio::process::Command::new("pgrep")
                    .arg("-f")
                    .arg(&pattern)
                    .output()
                    .await
                    .map_err(|e| AppError::internal(format!("pgrep failed: {e}")))?;
                if !output.status.success() {
                    return Ok(DeployAppStatus {
                        running: false,
                        pid: None,
                    });
                }
                String::from_utf8_lossy(&output.stdout).to_string()
            }
        } else {
            let command = if is_node_service {
                node_cmd
            } else {
                format!("pgrep -f {} || true", sh_quote(&pattern))
            };
            let (stdout, _stderr, _code) =
                ssh::exec_command(&server, &self.secret_box, &command).await?;
            stdout
        };
        let pid = stdout
            .lines()
            .next()
            .and_then(|line| line.trim().parse::<i64>().ok());
        Ok(DeployAppStatus {
            running: pid.is_some(),
            pid,
        })
    }

    async fn execute_deploy_job(
        self: Arc<Ctx>,
        job_id: &str,
        app: &DeployAppRow,
        action: &str,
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
                self.fail_deploy_job(job_id, &app.server_id, "global slots closed");
                return;
            }
        };

        // plan.json 记录本次部署的完整配置（审计与排查用）
        let plan_json = match serde_json::to_vec_pretty(&serde_json::json!({
            "appId": app.id,
            "appName": app.name,
            "projectType": app.project_type,
            "serverId": app.server_id,
            "gitRepo": app.git_repo,
            "gitBranch": app.git_branch,
            "codePath": app.code_path,
            "appHome": app.app_home,
            "logPath": app.log_path,
            "action": action,
        })) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.fail_deploy_job(job_id, &app.server_id, &error.to_string());
                return;
            }
        };
        if let Err(error) = std::fs::create_dir_all(&dir).and_then(|_| {
            std::fs::write(dir.join("plan.json"), &plan_json)?;
            std::fs::write(dir.join("app.sh"), DEPLOY_SCRIPT)
        }) {
            self.fail_deploy_job(job_id, &app.server_id, &error.to_string());
            return;
        }

        let fingerprint = if app.server_id == "local" {
            local_fingerprint()
        } else {
            self.stored_fingerprint(&app.server_id)
                .unwrap_or_else(local_fingerprint)
        };
        let mut deploy_env = build_deploy_env(app, action);
        // 私有仓库：按仓库 host 从凭据库解密 token，仅通过环境变量传给脚本，
        // 不写入 plan.json / 作业参数日志 / 审计。解析失败时静默跳过（公开仓库仍可拉取）。
        if let Some(host) = git_host_of(&app.git_repo) {
            if let Ok(Some(row)) = self.store.get_git_credential(&host) {
                if let Ok(token) = self.secret_box.decrypt(&row.token_enc) {
                    if !token.is_empty() {
                        deploy_env.insert("KSHOP_DEPLOY_GIT_TOKEN".to_string(), token);
                    }
                }
            }
        }
        let env = RunEnv {
            job_id: job_id.to_string(),
            pack_code: DEPLOY_PACK_CODE.to_string(),
            fingerprint,
            plan_path: dir.join("plan.json").to_string_lossy().to_string(),
            dry_run: false,
            force: false,
            shell: "bash".into(),
            extra_env: deploy_env,
        };
        let sink: Arc<dyn RunSink> = Arc::new(CtxSink(self.clone()));

        let server = server_row_for(self.store.as_ref(), &app.server_id);
        // 首次连接下发并保持 knoshop-agent 版本同步；app.sh 通过它执行 Gradle 预取与校验。
        if let Ok(server) = &server {
            if server.kind != "local" {
                if let Err(error) = crate::core::agent::ensure_agent(
                    server,
                    &self.secret_box,
                    sink.as_ref(),
                    job_id,
                )
                .await
                {
                    sink.log_line(
                        job_id,
                        "stderr",
                        &format!("knoshop-agent 下发失败（将使用兼容路径）: {error}"),
                        Some("warn"),
                    );
                }
            }
        }
        let result = match server {
            Ok(server) if server.kind == "local" => {
                run_local(&dir.join("app.sh"), &env, job_id, sink, cancel).await
            }
            Ok(server) => {
                ssh::run_remote(
                    &server,
                    &self.secret_box,
                    DEPLOY_SCRIPT,
                    std::str::from_utf8(&plan_json).unwrap_or("{}"),
                    &env,
                    sink,
                    job_id,
                    cancel,
                    false,
                )
                .await
            }
            Err(error) => Err(error),
        };

        self.per_server.lock().unwrap().remove(&app.server_id);
        if self.is_cancelled(job_id) {
            let _ = std::fs::remove_dir_all(&dir);
            self.cleanup_job(job_id);
            return;
        }

        match result {
            Ok(0) => {
                let _ = self.store.set_job_status(
                    job_id,
                    "succeeded",
                    None,
                    Some(&now_iso()),
                    Some(0),
                    None,
                );
                self.notify_job_finished(
                    job_id,
                    "succeeded",
                    &format!("deploy:{}", app.name),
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
                let _ = std::fs::remove_dir_all(&dir);
                tracing::info!(job_id, app = %app.name, action, "deploy job succeeded");
            }
            Ok(code) => {
                let message = format!("deploy script exited with code {code}");
                self.fail_deploy_job(job_id, &app.server_id, &message);
            }
            Err(error) => {
                self.fail_deploy_job(job_id, &app.server_id, &error.to_string());
            }
        }
        self.cleanup_deploy_job(job_id);
    }

    fn fail_deploy_job(&self, job_id: &str, server_id: &str, message: &str) {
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
        tracing::error!(job_id, message, "deploy job failed");
    }

    fn cleanup_deploy_job(&self, job_id: &str) {
        self.cancels.lock().unwrap().remove(job_id);
        self.senders.lock().unwrap().remove(job_id);
    }
}

/// server_id 允许 "local"（执行体本机，可能没有对应 server 行）。
pub fn server_row_for(store: &crate::store::Store, server_id: &str) -> AppResult<ServerRow> {
    if server_id == "local" {
        return Ok(ServerRow {
            id: "local".into(),
            name: "local".into(),
            kind: "local".into(),
            host: String::new(),
            port: 0,
            username: String::new(),
            auth_type: "none".into(),
            secret_enc: None,
            sudo_mode: "none".into(),
            host_key_fp: None,
            status: "online".into(),
            last_checked_at: None,
            tags: "[]".into(),
            fingerprint: None,
            created_at: String::new(),
        });
    }
    store
        .get_server(server_id)?
        .ok_or_else(|| AppError::not_found("server not found"))
}

/// 部署脚本所需的 KSHOP_DEPLOY_* 环境变量（backend / frontend 各取所需）。
/// 从 git 仓库地址提取 host（小写），用于匹配凭据。
fn git_host_of(repo: &str) -> Option<String> {
    let value = repo.trim();
    let rest = value
        .strip_prefix("https://")
        .or_else(|| value.strip_prefix("http://"))?;
    let host = rest.split('/').next().unwrap_or("").to_ascii_lowercase();
    if host.is_empty() {
        None
    } else {
        Some(host)
    }
}

fn build_deploy_env(app: &DeployAppRow, action: &str) -> HashMap<String, String> {
    let mut vars = HashMap::from([
        ("KSHOP_DEPLOY_ACTION".to_string(), action.to_string()),
        ("KSHOP_DEPLOY_APP_NAME".to_string(), app.name.clone()),
        (
            "KSHOP_DEPLOY_PROJECT_TYPE".to_string(),
            app.project_type.clone(),
        ),
        ("KSHOP_DEPLOY_GIT_REPO".to_string(), app.git_repo.clone()),
        (
            "KSHOP_DEPLOY_GIT_BRANCH".to_string(),
            app.git_branch.clone(),
        ),
        ("KSHOP_DEPLOY_CODE_PATH".to_string(), app.code_path.clone()),
        ("KSHOP_DEPLOY_APP_HOME".to_string(), app.app_home.clone()),
        ("KSHOP_DEPLOY_DOMAIN".to_string(), app.domain.clone()),
        (
            "KSHOP_DEPLOY_APP_PORT".to_string(),
            app.app_port.to_string(),
        ),
    ]);
    let server_side = app.project_type != "frontend";
    if server_side {
        vars.insert("KSHOP_DEPLOY_LOG_PATH".to_string(), app.log_path.clone());
        vars.insert("KSHOP_DEPLOY_JAVA_HOME".to_string(), app.java_home.clone());
        vars.insert(
            "KSHOP_DEPLOY_SPRING_PROFILE".to_string(),
            app.spring_profile.clone(),
        );
        vars.insert("KSHOP_DEPLOY_JVM_XMS".to_string(), app.jvm_xms.clone());
        vars.insert("KSHOP_DEPLOY_JVM_XMX".to_string(), app.jvm_xmx.clone());
        vars.insert(
            "KSHOP_DEPLOY_JVM_EXTRA_OPTS".to_string(),
            app.jvm_extra_opts.clone(),
        );
        vars.insert(
            "KSHOP_DEPLOY_APP_CONFIG_FILE".to_string(),
            app.app_config_file.clone(),
        );
        vars.insert(
            "KSHOP_DEPLOY_JDK_VERSION".to_string(),
            app.jdk_version.clone(),
        );
        vars.insert(
            "KSHOP_DEPLOY_GRADLE_MIRROR".to_string(),
            app.gradle_mirror.clone(),
        );
        vars.insert(
            "KSHOP_DEPLOY_JAVA_REPO_MIRROR".to_string(),
            app.java_repo_mirror.clone(),
        );
    } else {
        vars.insert("KSHOP_DEPLOY_NODE_HOME".to_string(), app.node_home.clone());
        vars.insert(
            "KSHOP_DEPLOY_PKG_MANAGER".to_string(),
            app.pkg_manager.clone(),
        );
        vars.insert("KSHOP_DEPLOY_DIST_DIR".to_string(), app.dist_dir.clone());
        vars.insert(
            "KSHOP_DEPLOY_NODE_VERSION".to_string(),
            app.node_version.clone(),
        );
        vars.insert(
            "KSHOP_DEPLOY_PKG_VERSION".to_string(),
            app.pkg_version.clone(),
        );
        vars.insert(
            "KSHOP_DEPLOY_NPM_REGISTRY_MIRROR".to_string(),
            app.npm_registry_mirror.clone(),
        );
    }
    vars
}

/// 守护进程 pgrep 模式：与 scripts/deploy/app.sh 的 daemon_pattern() 保持一致。
fn daemon_pattern(app: &DeployAppRow) -> String {
    match app.project_type.as_str() {
        "go" => format!("{}/{}", app.app_home.trim_end_matches('/'), app.name),
        "python" => format!("{}/{}", app.code_path.trim_end_matches('/'), app.name),
        // backend / kotlin：jar 产物名
        _ => format!("{}.jar", app.name),
    }
}

pub(crate) fn sh_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}
