//! 统一管理组件：运行时 / 系统服务 / Shell / 系统概况。
//!
//! 所有组件共享同一套契约与作业管道：探测结果经 `::knoshop:result:` 回传并缓存，
//! 安装/卸载/版本切换/服务命令均为白名单动作，参数经校验后以环境变量注入脚本，
//! 杜绝用户输入进入 shell 字符串。

use crate::contracts::{
    ComponentAction, ComponentCategory, ComponentConfigField, ComponentState, ComponentUpdateCheck,
    ConfigOption, JobEvent, JobInfo, JobStatus, ManagedComponent, ServerOverview, StateEvent,
};
use crate::core::deploy::server_row_for;
use crate::core::fetcher;
use crate::core::job::{local_fingerprint, CtxSink};
use crate::core::runner::{run_local, RunEnv, RunSink};
use crate::core::ssh;
use crate::error::{AppError, AppResult, CODE_JOB_LOCKED};
use crate::state::Ctx;
use crate::store::{now_iso, ServerRow};
use std::collections::HashMap;
use std::sync::Arc;

const COMPONENT_SCRIPT: &str = include_str!("../../scripts/components/manage.sh");
pub const COMPONENT_PACK_PREFIX: &str = "component:";

struct ComponentDef {
    key: &'static str,
    category: ComponentCategory,
    name: &'static str,
    description: &'static str,
    capabilities: &'static [ComponentAction],
    config_schema: Vec<ComponentConfigField>,
}

fn text_field(
    key: &str,
    label: &str,
    required: bool,
    placeholder: Option<&str>,
    help: Option<&str>,
) -> ComponentConfigField {
    ComponentConfigField {
        key: key.into(),
        label: label.into(),
        field_type: "text".into(),
        required,
        options: Vec::new(),
        placeholder: placeholder.map(str::to_string),
        help: help.map(str::to_string),
        default: None,
    }
}

fn select_field(
    key: &str,
    label: &str,
    options: &[(&str, &str)],
    default: &str,
    help: Option<&str>,
) -> ComponentConfigField {
    ComponentConfigField {
        key: key.into(),
        label: label.into(),
        field_type: "select".into(),
        required: true,
        options: options
            .iter()
            .map(|(value, label)| ConfigOption {
                value: (*value).into(),
                label: (*label).into(),
            })
            .collect(),
        placeholder: None,
        help: help.map(str::to_string),
        default: Some(default.into()),
    }
}

fn catalog() -> Vec<ComponentDef> {
    use ComponentAction::*;
    let version = |key: &str| {
        text_field(
            key,
            "版本号",
            true,
            Some("如 22.14.0 / 21"),
            Some("node 使用官方发行版版本号；JDK 使用 Temurin 特性版本（如 21）"),
        )
    };
    vec![
        ComponentDef {
            key: "node",
            category: ComponentCategory::Runtime,
            name: "Node.js",
            description: "官方发行版安装与多版本切换（/opt/knoshop/node）",
            capabilities: &[Probe, Install, Uninstall, SwitchVersion],
            config_schema: vec![version("version")],
        },
        ComponentDef {
            key: "jdk",
            category: ComponentCategory::Runtime,
            name: "JDK / Java",
            description: "Temurin JDK 安装与多版本切换（/opt/knoshop/jdk）",
            capabilities: &[Probe, Install, Uninstall, SwitchVersion],
            config_schema: vec![version("version")],
        },
        ComponentDef {
            key: "python",
            category: ComponentCategory::Runtime,
            name: "Python 3",
            description: "通过系统包管理器安装",
            capabilities: &[Probe, Install, Uninstall],
            config_schema: vec![],
        },
        ComponentDef {
            key: "git",
            category: ComponentCategory::Runtime,
            name: "Git",
            description: "通过系统包管理器安装",
            capabilities: &[Probe, Install, Uninstall],
            config_schema: vec![],
        },
        ComponentDef {
            key: "nginx",
            category: ComponentCategory::Runtime,
            name: "Nginx",
            description: "通过系统包管理器安装",
            capabilities: &[Probe, Install, Uninstall, Start, Stop, Restart],
            config_schema: vec![],
        },
        ComponentDef {
            key: "redis",
            category: ComponentCategory::Runtime,
            name: "Redis",
            description: "通过系统包管理器安装",
            capabilities: &[Probe, Install, Uninstall, Start, Stop, Restart],
            config_schema: vec![],
        },
        ComponentDef {
            key: "mariadb",
            category: ComponentCategory::Runtime,
            name: "MariaDB",
            description: "通过系统包管理器安装",
            capabilities: &[Probe, Install, Uninstall, Start, Stop, Restart],
            config_schema: vec![],
        },
        ComponentDef {
            key: "docker",
            category: ComponentCategory::Runtime,
            name: "Docker",
            description: "通过系统包管理器安装",
            capabilities: &[Probe, Install, Uninstall, Start, Stop, Restart],
            config_schema: vec![],
        },
        ComponentDef {
            key: "ufw",
            category: ComponentCategory::Service,
            name: "UFW 防火墙",
            description: "Ubuntu/Debian 防火墙：放行端口、封禁 IP、启停",
            capabilities: &[Probe, Enable, Disable, Restart, AllowPort, DenyIp],
            config_schema: vec![
                text_field("port", "端口", false, Some("8080"), None),
                text_field("ip", "IP / CIDR", false, Some("192.168.1.10"), None),
            ],
        },
        ComponentDef {
            key: "firewalld",
            category: ComponentCategory::Service,
            name: "firewalld 防火墙",
            description: "RHEL/CentOS 防火墙：放行端口、封禁 IP、启停",
            capabilities: &[Probe, Enable, Disable, Restart, AllowPort, DenyIp],
            config_schema: vec![
                text_field("port", "端口", false, Some("8080"), None),
                text_field("ip", "IP", false, Some("192.168.1.10"), None),
            ],
        },
        ComponentDef {
            key: "fail2ban",
            category: ComponentCategory::Service,
            name: "Fail2Ban",
            description: "防暴力破解：封禁/解封 IP、调整 jail 参数",
            capabilities: &[Probe, Enable, Disable, Restart, BanIp, UnbanIp, SetOption],
            config_schema: vec![
                text_field("ip", "IP", false, Some("1.2.3.4"), None),
                text_field("jail", "Jail", false, Some("sshd"), Some("默认 sshd")),
                select_field(
                    "option",
                    "参数",
                    &[
                        ("bantime", "bantime（封禁秒数）"),
                        ("maxretry", "maxretry（最大重试）"),
                        ("findtime", "findtime（统计窗口）"),
                    ],
                    "bantime",
                    None,
                ),
                text_field("value", "参数值", false, Some("3600"), None),
            ],
        },
        ComponentDef {
            key: "shell",
            category: ComponentCategory::Shell,
            name: "默认 Shell",
            description: "管理组件作业使用的解释器；fish 自动回退 sh",
            capabilities: &[Probe, Select],
            config_schema: vec![select_field(
                "shell",
                "解释器",
                &[
                    ("bash", "bash（默认）"),
                    ("sh", "sh"),
                    ("dash", "dash"),
                    ("zsh", "zsh"),
                    ("fish", "fish（回退 sh 执行作业脚本）"),
                ],
                "bash",
                Some("内置服务包与应用部署脚本固定使用 bash，避免脚本语法不兼容"),
            )],
        },
        ComponentDef {
            key: "system",
            category: ComponentCategory::Service,
            name: "系统概况",
            description: "CPU 负载、内存、磁盘、运行时长等指标",
            capabilities: &[Probe],
            config_schema: vec![],
        },
    ]
}

fn find_def(key: &str) -> Option<ComponentDef> {
    catalog().into_iter().find(|def| def.key == key)
}

pub fn is_valid_component(key: &str) -> bool {
    find_def(key).is_some()
}

pub fn is_valid_action(key: &str, action: ComponentAction) -> bool {
    find_def(key)
        .map(|def| def.capabilities.contains(&action))
        .unwrap_or(false)
}

fn valid_version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_'))
}

fn valid_ip(value: &str, allow_cidr: bool) -> bool {
    let (addr, prefix) = match value.split_once('/') {
        Some((addr, prefix)) if allow_cidr => {
            let max = if addr.contains(':') { 128 } else { 32 };
            match prefix.parse::<u8>() {
                Ok(p) if p as u32 <= max => (addr, true),
                _ => return false,
            }
        }
        Some(_) => return false,
        None => (value, false),
    };
    let _ = prefix;
    addr.parse::<std::net::IpAddr>().is_ok()
}

/// 动作参数白名单校验；返回用于脚本环境变量的规范化参数。
pub fn validate_params(
    key: &str,
    action: ComponentAction,
    raw: &HashMap<String, String>,
) -> AppResult<HashMap<String, String>> {
    use ComponentAction::*;
    let mut out = HashMap::new();
    let put = |out: &mut HashMap<String, String>, k: &str, v: String| {
        out.insert(k.to_string(), v);
    };
    match action {
        Install | SwitchVersion => {
            // 仅官方发行版安装（node/jdk）需要版本号；包管理器组件忽略该参数。
            if matches!(key, "node" | "jdk") {
                let version = raw.get("version").map(String::as_str).unwrap_or("");
                if !valid_version(version) {
                    return Err(AppError::validation("version 格式不合法"));
                }
                put(&mut out, "version", version.to_string());
            }
        }
        AllowPort => {
            let port = raw.get("port").map(String::as_str).unwrap_or("");
            match port.parse::<u16>() {
                Ok(port) if port > 0 => put(&mut out, "port", port.to_string()),
                _ => return Err(AppError::validation("port 必须是 1..65535")),
            }
        }
        DenyIp | BanIp | UnbanIp => {
            let ip = raw.get("ip").map(String::as_str).unwrap_or("");
            let allow_cidr = action == DenyIp;
            if !valid_ip(ip, allow_cidr) {
                return Err(AppError::validation("ip 格式不合法"));
            }
            put(&mut out, "ip", ip.to_string());
            if matches!(action, BanIp | UnbanIp) {
                let jail = raw.get("jail").map(String::as_str).unwrap_or("sshd");
                if jail.is_empty()
                    || jail.len() > 64
                    || !jail
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                {
                    return Err(AppError::validation("jail 格式不合法"));
                }
                put(&mut out, "jail", jail.to_string());
            }
        }
        SetOption => {
            let option = raw.get("option").map(String::as_str).unwrap_or("");
            if !matches!(option, "bantime" | "maxretry" | "findtime") {
                return Err(AppError::validation(
                    "option 只允许 bantime/maxretry/findtime",
                ));
            }
            let value = raw.get("value").map(String::as_str).unwrap_or("");
            if value.is_empty() || value.len() > 12 || !value.chars().all(|c| c.is_ascii_digit()) {
                return Err(AppError::validation("value 必须是数字"));
            }
            put(&mut out, "option", option.to_string());
            put(&mut out, "value", value.to_string());
        }
        Select if key == "shell" => {
            let shell = raw.get("shell").map(String::as_str).unwrap_or("");
            if !matches!(shell, "bash" | "sh" | "dash" | "zsh" | "fish") {
                return Err(AppError::validation("shell 只允许 bash/sh/dash/zsh/fish"));
            }
            put(&mut out, "shell", shell.to_string());
        }
        _ => {}
    }
    Ok(out)
}

/// 配置表单提交校验：只接受 schema 声明的字段与选项，防止任意键落库。
pub fn validate_config(
    key: &str,
    raw: &HashMap<String, String>,
) -> AppResult<HashMap<String, String>> {
    let def = find_def(key).ok_or_else(|| AppError::not_found("component not found"))?;
    let mut out = HashMap::new();
    for field in &def.config_schema {
        if let Some(value) = raw.get(&field.key) {
            if value.len() > 256 {
                return Err(AppError::validation(format!(
                    "{} 长度超过 256",
                    field.label
                )));
            }
            if !field.options.is_empty()
                && !field.options.iter().any(|option| option.value == *value)
            {
                return Err(AppError::validation(format!("{} 选项不合法", field.label)));
            }
            if field.field_type == "number" && !value.chars().all(|c| c.is_ascii_digit()) {
                return Err(AppError::validation(format!("{} 必须是数字", field.label)));
            }
            out.insert(field.key.clone(), value.clone());
        }
    }
    Ok(out)
}

/// 取版本号主段：`v21.0.5+11` → 21；无前导数字返回 None。
fn major_version(version: &str) -> Option<u64> {
    let core = version.trim().trim_start_matches('v');
    let end = core
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(core.len());
    if end == 0 {
        return None;
    }
    core[..end].parse().ok()
}

/// 点分数值比较：candidate 是否比 installed 新。忽略 `v` 前缀，无法解析的段按 0 处理。
fn version_newer(candidate: &str, installed: &str) -> bool {
    let parse = |value: &str| -> Vec<u64> {
        value
            .trim()
            .trim_start_matches('v')
            .split(['.', '+', '-', '_'])
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .take(4)
            .collect()
    };
    let (left, right) = (parse(candidate), parse(installed));
    for index in 0..left.len().max(right.len()) {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        if a != b {
            return a > b;
        }
    }
    false
}

impl Ctx {
    /// 检查组件更新：node/jdk 对比官方发行版最新版本；其余组件给出升级方式提示。
    pub async fn check_component_update(
        &self,
        server_id: &str,
        key: &str,
    ) -> AppResult<ComponentUpdateCheck> {
        if find_def(key).is_none() {
            return Err(AppError::not_found("component not found"));
        }
        let installed = self
            .store
            .list_component_states(server_id)?
            .get(key)
            .cloned()
            .and_then(|state| state.version)
            .map(|version| version.trim().trim_start_matches('v').to_string())
            .filter(|version| !version.is_empty());
        if matches!(key, "node" | "jdk") {
            let item = if key == "node" { "node" } else { "java" };
            let latest = crate::core::fetcher::version_candidates(item)
                .await?
                .into_iter()
                .next();
            let up_to_date: Option<bool> = match (&installed, &latest) {
                (Some(installed_version), Some(latest_version)) => {
                    if key == "jdk" {
                        // JDK 候选为特性版本号（如 25），与已装版本的主段比较。
                        Some(
                            match (
                                major_version(installed_version),
                                major_version(latest_version),
                            ) {
                                (Some(a), Some(b)) => a >= b,
                                _ => installed_version == latest_version,
                            },
                        )
                    } else {
                        Some(!version_newer(latest_version, installed_version))
                    }
                }
                _ => None,
            };
            Ok(ComponentUpdateCheck {
                key: key.into(),
                installed_version: installed.clone(),
                latest_version: latest,
                up_to_date,
                source: "official-dist".into(),
                note: None,
            })
        } else {
            Ok(ComponentUpdateCheck {
                key: key.into(),
                installed_version: installed.clone(),
                latest_version: None,
                up_to_date: None,
                source: "system-package".into(),
                note: Some("组件由系统包管理器管理；重新执行安装动作即可升级到最新稳定版".into()),
            })
        }
    }

    /// 每服务器 Shell：来自 component_config(shell)，缺省 bash。
    pub fn shell_for(&self, server_id: &str) -> String {
        self.store
            .get_component_config(server_id, "shell")
            .ok()
            .and_then(|config| config.get("shell").cloned())
            .filter(|shell| matches!(shell.as_str(), "bash" | "sh" | "dash" | "zsh" | "fish"))
            .unwrap_or_else(|| "bash".into())
    }

    fn acquire_server_slot(&self, server_id: &str) -> AppResult<()> {
        if let Some(active) = self.per_server.lock().unwrap().get(server_id) {
            let status = self
                .store
                .get_job(active)
                .ok()
                .flatten()
                .map(|job| job.status);
            if matches!(status, Some(JobStatus::Queued) | Some(JobStatus::Running)) {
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
        Ok(())
    }

    /// 列出组件：契约 + 每服务器配置 + 最近一次探测状态。
    pub fn list_components(&self, server_id: &str) -> AppResult<Vec<ManagedComponent>> {
        let states = self.store.list_component_states(server_id)?;
        let mut result = Vec::new();
        for def in catalog() {
            let config = self.store.get_component_config(server_id, def.key)?;
            result.push(ManagedComponent {
                key: def.key.into(),
                category: def.category,
                name: def.name.into(),
                description: def.description.into(),
                capabilities: def.capabilities.to_vec(),
                config_schema: def.config_schema.clone(),
                config,
                state: states.get(def.key).cloned(),
            });
        }
        Ok(result)
    }

    /// 服务器概况：缓存指标 + 实时计数 + OS/Shell/组件统计。
    pub fn server_overview(&self, server_id: &str) -> AppResult<ServerOverview> {
        let config = self.config();
        let server = server_row_for(self.store.as_ref(), server_id)?;
        let fingerprint = if server.kind == "local" {
            local_fingerprint()
        } else {
            self.stored_fingerprint(server_id)
                .unwrap_or_else(local_fingerprint)
        };
        let components = self.list_components(server_id)?;
        let (running, failed) = self.store.job_status_counts()?;
        let cached = self.store.get_overview_cache(server_id)?;
        let mut overview = ServerOverview {
            server_id: server_id.into(),
            hostname: server.name.clone(),
            os: fingerprint,
            knoshop_version: Some(env!("CARGO_PKG_VERSION").into()),
            component_count: components.len(),
            installed_count: components
                .iter()
                .filter(|c| c.state.as_ref().is_some_and(|s| s.installed))
                .count(),
            running_job_count: running,
            failed_job_count: failed,
            shell: Some(self.shell_for(server_id)),
            ..Default::default()
        };
        if let Some((payload, checked_at)) = cached.clone() {
            if let Ok(metrics) = serde_json::from_str::<serde_json::Value>(&payload) {
                overview.hostname = metrics
                    .get("hostname")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.is_empty())
                    .unwrap_or(&overview.hostname)
                    .to_string();
                overview.load1 = metrics.get("load1").and_then(|v| v.as_f64());
                overview.mem_total_mb = metrics.get("memTotalMb").and_then(|v| v.as_u64());
                overview.mem_used_mb = metrics.get("memUsedMb").and_then(|v| v.as_u64());
                overview.disk_total_gb = metrics.get("diskTotalGb").and_then(|v| v.as_u64());
                overview.disk_used_gb = metrics.get("diskUsedGb").and_then(|v| v.as_u64());
                overview.uptime_seconds = metrics.get("uptimeSeconds").and_then(|v| v.as_u64());
                overview.checked_at = Some(checked_at);
            }
        } else {
            overview.stale = true;
        }
        // 本机首次访问时同步探测一次，避免概况页全空。
        if overview.stale && server.kind == "local" {
            if let Ok(metrics) =
                probe_overview_sync(&config.storage.data_dir, &self.shell_for(server_id))
            {
                self.store
                    .put_overview_cache(server_id, &metrics, &now_iso())?;
                return self.server_overview(server_id);
            }
        }
        // 资源趋势采样：距上次 ≥60s 才写一条，dashboard 曲线用。
        if let Some((payload, _)) = cached {
            self.maybe_sample_overview(server_id, &payload);
        }
        let _ = config;
        Ok(overview)
    }

    /// 限流写入资源采样：距上次采样不足 60s 则跳过。
    fn maybe_sample_overview(&self, server_id: &str, payload_json: &str) {
        let should_sample = match self.store.latest_overview_sample_at(server_id) {
            Ok(Some(last)) => chrono::DateTime::parse_from_rfc3339(&last)
                .map(|last| last.signed_duration_since(chrono::Utc::now()).num_seconds() >= 60)
                .unwrap_or(true),
            Ok(None) => true,
            Err(_) => false,
        };
        if should_sample {
            let _ = self
                .store
                .put_overview_history(server_id, payload_json, &now_iso());
        }
    }

    /// 资源趋势：最近 points 个采样，按时间正序。
    pub fn overview_history(
        &self,
        server_id: &str,
        points: usize,
    ) -> AppResult<Vec<serde_json::Value>> {
        let mut result = Vec::new();
        for (ts, payload) in self.store.list_overview_history(server_id, points)? {
            let mut entry = serde_json::json!({ "ts": ts });
            if let Ok(metrics) = serde_json::from_str::<serde_json::Value>(&payload) {
                entry["load1"] = metrics
                    .get("load1")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                entry["memUsedMb"] = metrics
                    .get("memUsedMb")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                entry["memTotalMb"] = metrics
                    .get("memTotalMb")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                entry["diskUsedGb"] = metrics
                    .get("diskUsedGb")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                entry["diskTotalGb"] = metrics
                    .get("diskTotalGb")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
            }
            result.push(entry);
        }
        Ok(result)
    }

    /// 创建并异步执行组件动作；返回作业供 UI 用 SSE 跟踪。
    pub async fn create_component_job(
        self: Arc<Ctx>,
        actor_user_id: &str,
        server_id: &str,
        key: &str,
        action: ComponentAction,
        params: &HashMap<String, String>,
    ) -> AppResult<JobInfo> {
        if !is_valid_component(key) {
            return Err(AppError::not_found("component not found"));
        }
        if !is_valid_action(key, action) {
            return Err(AppError::validation(format!(
                "component {key} does not support action {action:?}"
            )));
        }
        let params = validate_params(key, action, params)?;
        server_row_for(self.store.as_ref(), server_id)?;
        self.acquire_server_slot(server_id)?;

        let job_id = uuid::Uuid::now_v7().to_string();
        let pack_code = format!("{COMPONENT_PACK_PREFIX}{key}");
        let params_json = serde_json::json!({
            "componentKey": key,
            "action": action,
            "params": params,
            "serverId": server_id,
        })
        .to_string();
        self.store.insert_job(
            &job_id,
            server_id,
            &pack_code,
            &params_json,
            actor_user_id,
            &now_iso(),
        )?;
        self.store.audit(
            actor_user_id,
            "component-action",
            &job_id,
            Some(&params_json),
        )?;
        self.per_server
            .lock()
            .unwrap()
            .insert(server_id.to_string(), job_id.clone());
        let cancel = Arc::new(tokio::sync::Notify::new());
        self.cancels
            .lock()
            .unwrap()
            .insert(job_id.clone(), cancel.clone());

        let ctx = self.clone();
        let job_id_clone = job_id.clone();
        let server_id_owned = server_id.to_string();
        let key_owned = key.to_string();
        let params_json_owned = params_json.clone();
        tokio::spawn(async move {
            ctx.execute_component_job(
                &job_id_clone,
                &server_id_owned,
                &key_owned,
                action,
                &params_json_owned,
                cancel,
            )
            .await;
        });
        self.store
            .get_job(&job_id)?
            .ok_or_else(|| AppError::internal("job vanished right after insert"))
    }

    async fn execute_component_job(
        self: Arc<Ctx>,
        job_id: &str,
        server_id: &str,
        key: &str,
        action: ComponentAction,
        params_json: &str,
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
                self.fail_component_job(job_id, server_id, "global slots closed");
                return;
            }
        };
        if let Err(error) = std::fs::create_dir_all(&dir)
            .and_then(|_| std::fs::write(dir.join("component.sh"), COMPONENT_SCRIPT))
            .and_then(|_| std::fs::write(dir.join("plan.json"), params_json))
        {
            self.fail_component_job(job_id, server_id, &error.to_string());
            return;
        }

        let params: HashMap<String, String> = serde_json::from_str(params_json)
            .ok()
            .and_then(|v: serde_json::Value| serde_json::from_value(v.get("params")?.clone()).ok())
            .unwrap_or_default();
        let fingerprint = if server_id == "local" {
            local_fingerprint()
        } else {
            self.stored_fingerprint(server_id)
                .unwrap_or_else(local_fingerprint)
        };
        let mut extra_env = HashMap::from([
            ("KSHOP_COMPONENT_KEY".to_string(), key.to_string()),
            ("KSHOP_COMPONENT_ACTION".to_string(), action.to_string()),
            (
                "KSHOP_PARAM_SHELL".to_string(),
                self.shell_for(server_id).to_string(),
            ),
        ]);
        for (name, value) in params {
            extra_env.insert(format!("KSHOP_PARAM_{}", name.to_ascii_uppercase()), value);
        }
        let env = RunEnv {
            job_id: job_id.to_string(),
            pack_code: format!("{COMPONENT_PACK_PREFIX}{key}"),
            fingerprint,
            plan_path: dir.join("plan.json").to_string_lossy().to_string(),
            dry_run: false,
            force: false,
            shell: self.shell_for(server_id),
            extra_env,
        };
        let sink: Arc<dyn RunSink> = Arc::new(CtxSink(self.clone()));
        let server = server_row_for(self.store.as_ref(), server_id);
        let result = match server {
            Ok(server) if server.kind == "local" => {
                run_local(&dir.join("component.sh"), &env, job_id, sink, cancel).await
            }
            Ok(server) => {
                ssh::run_remote(
                    &server,
                    &self.secret_box,
                    COMPONENT_SCRIPT,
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
        self.per_server.lock().unwrap().remove(server_id);
        if self.is_cancelled(job_id) {
            let _ = std::fs::remove_dir_all(&dir);
            self.cleanup_job(job_id);
            return;
        }

        match result {
            Ok(0) => {
                self.cache_component_result(job_id, server_id, key, action);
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
                    &format!("{COMPONENT_PACK_PREFIX}{key}"),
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
            }
            Ok(code) => self.fail_component_job(
                job_id,
                server_id,
                &format!("component script exited with code {code}"),
            ),
            Err(error) => self.fail_component_job(job_id, server_id, &error.to_string()),
        }
        self.cleanup_job(job_id);
    }

    fn cache_component_result(
        &self,
        job_id: &str,
        server_id: &str,
        key: &str,
        action: ComponentAction,
    ) {
        let result_json = match self.store.get_job_result(job_id).ok().flatten() {
            Some(raw) => raw,
            None => return,
        };
        let checked_at = now_iso();
        if key == "system" && action == ComponentAction::Probe {
            let _ = self
                .store
                .put_overview_cache(server_id, &result_json, &checked_at);
            return;
        }
        if action == ComponentAction::Probe {
            if let Ok(state) = serde_json::from_str::<ComponentState>(&result_json) {
                if let Ok(raw) = serde_json::to_string(&state) {
                    let _ = self
                        .store
                        .put_component_state(server_id, key, &raw, &checked_at);
                }
            }
        }
        // 安装/切换后自动刷新探测状态；卸载动作脚本已返回 installed=false。
        if matches!(
            action,
            ComponentAction::Install
                | ComponentAction::SwitchVersion
                | ComponentAction::Uninstall
                | ComponentAction::Select
        ) {
            if let Ok(state) = serde_json::from_str::<ComponentState>(&result_json) {
                if let Ok(raw) = serde_json::to_string(&state) {
                    let _ = self
                        .store
                        .put_component_state(server_id, key, &raw, &checked_at);
                }
            }
        }
    }

    fn fail_component_job(&self, job_id: &str, server_id: &str, message: &str) {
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
        tracing::error!(job_id, message, "component job failed");
    }
}

/// 本机概况同步探测（首次打开概况页时避免空数据）。
fn probe_overview_sync(data_dir: &std::path::Path, shell: &str) -> AppResult<String> {
    let dir = fetcher::scratch_dir(data_dir, &format!("overview-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("component.sh"), COMPONENT_SCRIPT)?;
    let output = std::process::Command::new("sh")
        .arg(dir.join("component.sh"))
        .env("KSHOP_COMPONENT_KEY", "system")
        .env("KSHOP_COMPONENT_ACTION", "probe")
        .env("KSHOP_PARAM_SHELL", shell)
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let _ = std::fs::remove_dir_all(&dir);
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("::knoshop:result:"))
        .map(str::to_string)
        .ok_or_else(|| AppError::internal("overview probe returned no result"))
}

/// 供路由使用：确认 serverId 存在（local 或已注册）。
pub fn check_server(store: &crate::store::Store, server_id: &str) -> AppResult<ServerRow> {
    server_row_for(store, server_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    #[test]
    fn action_whitelist_follows_capabilities() {
        assert!(is_valid_component("node"));
        assert!(is_valid_action("node", ComponentAction::SwitchVersion));
        assert!(!is_valid_action("node", ComponentAction::BanIp));
        assert!(!is_valid_component("../../etc/passwd"));
    }

    #[test]
    fn validates_action_params() {
        use ComponentAction::*;
        assert!(validate_params("node", Install, &params(&[("version", "22.14.0")])).is_ok());
        assert!(validate_params("node", Install, &params(&[("version", "22;rm -rf /")])).is_err());
        assert!(validate_params("ufw", AllowPort, &params(&[("port", "8080")])).is_ok());
        assert!(validate_params("ufw", AllowPort, &params(&[("port", "0")])).is_err());
        assert!(validate_params("ufw", DenyIp, &params(&[("ip", "10.0.0.0/8")])).is_ok());
        assert!(validate_params("ufw", DenyIp, &params(&[("ip", "10.0.0.0/33")])).is_err());
        assert!(validate_params(
            "fail2ban",
            BanIp,
            &params(&[("ip", "1.2.3.4"), ("jail", "sshd")])
        )
        .is_ok());
        assert!(validate_params(
            "fail2ban",
            BanIp,
            &params(&[("ip", "1.2.3.4"), ("jail", "a;b")])
        )
        .is_err());
        assert!(validate_params(
            "fail2ban",
            SetOption,
            &params(&[("option", "bantime"), ("value", "3600")])
        )
        .is_ok());
        assert!(validate_params(
            "fail2ban",
            SetOption,
            &params(&[("option", "drop"), ("value", "1")])
        )
        .is_err());
        assert!(validate_params("shell", Select, &params(&[("shell", "fish")])).is_ok());
        assert!(validate_params("shell", Select, &params(&[("shell", "fish -c evil")])).is_err());
        // 包管理器组件不需要版本号
        assert!(validate_params("python", Install, &HashMap::new()).is_ok());
    }

    #[test]
    fn config_schema_rejects_unknown_options() {
        assert!(validate_config("shell", &params(&[("shell", "zsh")])).is_ok());
        assert!(validate_config("shell", &params(&[("shell", "evil")])).is_err());
        let filtered = validate_config(
            "shell",
            &params(&[("shell", "bash"), ("injected", "value")]),
        )
        .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered.get("shell").map(String::as_str), Some("bash"));
    }

    #[test]
    fn version_compare_semantics() {
        assert!(version_newer("22.15.0", "22.14.0"));
        assert!(version_newer("23.0.0", "22.14.0"));
        assert!(!version_newer("22.14.0", "22.14.0"));
        assert!(!version_newer("21.0.1", "21.0.5+11"));
        assert!(!version_newer("22.14.0", "22.14.1"));
        assert!(!version_newer("bad", "22.14.0"));
        assert!(version_newer("24", "23.9.9"));
        assert_eq!(major_version("21.0.5+11"), Some(21));
        assert_eq!(major_version("v25"), Some(25));
        assert_eq!(major_version("temurin"), None);
        assert_eq!(major_version(""), None);
    }
}
