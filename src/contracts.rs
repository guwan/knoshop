//! 共享契约类型（与 `contracts/ts/index.ts` 一一对应，四侧 DTO 的唯一事实来源）。
//! 修改任何字段必须同步 `contracts/ts/index.ts`，并视为破坏性变更（手册 §13.4）。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct OsFingerprint {
    pub family: String,
    pub version: String,
    pub arch: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedItem {
    pub key: String,
    pub version: String,
    pub method: String,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub package: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vendor: Option<String>,
    #[serde(default)]
    pub alternatives: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolvedScript {
    pub repo: String,
    #[serde(rename = "ref")]
    pub script_ref: String,
    pub path: String,
    pub sha256: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct OsMatch {
    pub family: String,
    pub version: String,
    pub arch: String,
    pub matched: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub from_version: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackInfo {
    pub code: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResolveResponse {
    #[serde(rename = "traceId")]
    pub trace_id: String,
    pub os: OsMatch,
    pub pack: PackInfo,
    pub items: Vec<ResolvedItem>,
    pub script: ResolvedScript,
    #[serde(default)]
    pub cached: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobStatus {
    Queued,
    Running,
    Succeeded,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEvent {
    pub seq: i64,
    pub stream: String,
    pub line: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub level: Option<String>,
    pub ts: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StateEvent {
    pub status: JobStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub step: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProgressEvent {
    pub percent: u8,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<u64>,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct InstallEvent {
    pub package: String,
    pub manager: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigureEvent {
    pub component: String,
    pub target: String,
    pub path: String,
    pub status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub checksum: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentErrorEvent {
    pub code: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", content = "data", rename_all = "lowercase")]
pub enum JobEvent {
    Log(LogEvent),
    State(StateEvent),
    Progress(ProgressEvent),
    Install(InstallEvent),
    Configure(ConfigureEvent),
    Error(AgentErrorEvent),
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobStep {
    #[serde(rename = "jobId")]
    pub job_id: String,
    pub seq: i64,
    pub key: String,
    pub label: String,
    pub status: String,
    #[serde(rename = "startedAt", skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(rename = "finishedAt", skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct JobInfo {
    pub id: String,
    #[serde(rename = "serverId")]
    pub server_id: String,
    #[serde(rename = "packCode")]
    pub pack_code: String,
    pub status: JobStatus,
    pub params: serde_json::Value,
    #[serde(rename = "exitCode", skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(rename = "createdBy")]
    pub created_by: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "startedAt", skip_serializing_if = "Option::is_none")]
    pub started_at: Option<String>,
    #[serde(rename = "finishedAt", skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<String>,
    pub steps: Vec<JobStep>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub result: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateJobRequest {
    #[serde(rename = "serverId")]
    pub server_id: String,
    #[serde(rename = "packCode")]
    pub pack_code: String,
    #[serde(default)]
    pub overrides: std::collections::HashMap<String, String>,
    /// 幂等键：相同 key 的重复提交直接返回已有作业，避免重复安装。
    #[serde(rename = "idempotencyKey", default)]
    pub idempotency_key: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BackupInfo {
    pub path: String,
    #[serde(rename = "sizeBytes")]
    pub size_bytes: u64,
    pub sha256: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "integrityCheck")]
    pub integrity_check: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerInfo {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub host: String,
    pub port: i64,
    pub username: String,
    #[serde(rename = "authType")]
    pub auth_type: String,
    #[serde(rename = "sudoMode")]
    pub sudo_mode: String,
    #[serde(rename = "hostKeyFp", skip_serializing_if = "Option::is_none")]
    pub host_key_fp: Option<String>,
    pub status: String,
    #[serde(rename = "lastCheckedAt", skip_serializing_if = "Option::is_none")]
    pub last_checked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<OsFingerprint>,
    pub tags: Vec<String>,
    #[serde(rename = "createdAt")]
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateServerRequest {
    pub name: String,
    pub kind: String,
    #[serde(default)]
    pub host: Option<String>,
    #[serde(default)]
    pub port: Option<i64>,
    #[serde(default)]
    pub username: Option<String>,
    // 前端发送 camelCase；alias 保证 authType/sudoMode/hostKeyFp 不被 serde 静默忽略
    #[serde(default, alias = "authType")]
    pub auth_type: Option<String>,
    #[serde(default)]
    pub secret: Option<String>,
    #[serde(default, alias = "sudoMode")]
    pub sudo_mode: Option<String>,
    #[serde(default, alias = "hostKeyFp")]
    pub host_key_fp: Option<String>,
    #[serde(default)]
    pub tags: Option<Vec<String>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TestServerResult {
    pub ok: bool,
    #[serde(rename = "latencyMs")]
    pub latency_ms: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fingerprint: Option<OsFingerprint>,
    #[serde(rename = "hostKeyFp", skip_serializing_if = "Option::is_none")]
    pub host_key_fp: Option<String>,
    #[serde(rename = "sudoAvailable")]
    pub sudo_available: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PackSummary {
    pub code: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub items: Vec<ResolvedItem>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub unresolved: Option<bool>,
    /// 用户自定义包（可编辑/删除）；内置包仅可复制
    #[serde(default)]
    pub custom: bool,
    #[serde(rename = "customId", skip_serializing_if = "Option::is_none")]
    pub custom_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct CustomPackInfo {
    pub id: String,
    pub code: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub yaml: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveCustomPackRequest {
    pub code: String,
    pub yaml: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct PackDetail {
    pub code: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    pub items: Vec<ResolvedItem>,
    pub script: ResolvedScript,
    pub os: OsMatch,
}

#[derive(Debug, Clone, Serialize)]
pub struct SetupStatus {
    pub initialized: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct CurrentUser {
    pub id: String,
    pub username: String,
    pub role: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct SystemInfo {
    pub family: String,
    pub version: String,
    pub arch: String,
    pub hostname: String,
    #[serde(rename = "knoshopVersion")]
    pub knoshop_version: String,
    pub port: u16,
    #[serde(rename = "uptimeSeconds")]
    pub uptime_seconds: u64,
}

// ---------- 应用部署（doc/deploy.sh 的移植，backend=Java / frontend=Node） ----------

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DeployAppInfo {
    pub id: String,
    pub name: String,
    #[serde(rename = "projectType")]
    pub project_type: String,
    #[serde(rename = "serverId")]
    pub server_id: String,
    #[serde(rename = "gitRepo")]
    pub git_repo: String,
    #[serde(rename = "gitBranch")]
    pub git_branch: String,
    /// 代码存放父目录（代码目录 = codePath/name，同 deploy.sh 的 CODE_PATH_PARENT）
    #[serde(rename = "codePath")]
    pub code_path: String,
    #[serde(rename = "appHome")]
    pub app_home: String,
    #[serde(rename = "logPath", skip_serializing_if = "String::is_empty")]
    pub log_path: String,
    // backend/kotlin 专属
    #[serde(rename = "javaHome", skip_serializing_if = "String::is_empty")]
    pub java_home: String,
    #[serde(rename = "springProfile", skip_serializing_if = "String::is_empty")]
    pub spring_profile: String,
    #[serde(rename = "jvmXms", skip_serializing_if = "String::is_empty")]
    pub jvm_xms: String,
    #[serde(rename = "jvmXmx", skip_serializing_if = "String::is_empty")]
    pub jvm_xmx: String,
    #[serde(rename = "jvmExtraOpts", skip_serializing_if = "String::is_empty")]
    pub jvm_extra_opts: String,
    /// 外部配置文件（application-secret.yml 路径，留空则用 APP_HOME 默认约定）
    #[serde(rename = "appConfigFile", skip_serializing_if = "String::is_empty")]
    pub app_config_file: String,
    /// JDK 特性版本（如 21/26）；留空用目标机现有 java，缺失时自动安装 Temurin
    #[serde(rename = "jdkVersion", skip_serializing_if = "String::is_empty")]
    pub jdk_version: String,
    /// Gradle 发行版镜像：official | tencent | aliyun
    #[serde(rename = "gradleMirror", skip_serializing_if = "String::is_empty")]
    pub gradle_mirror: String,
    /// Java 依赖仓库镜像：official | tencent | aliyun
    #[serde(rename = "javaRepoMirror", skip_serializing_if = "String::is_empty")]
    pub java_repo_mirror: String,
    // frontend 专属
    #[serde(rename = "nodeHome", skip_serializing_if = "String::is_empty")]
    pub node_home: String,
    #[serde(rename = "pkgManager", skip_serializing_if = "String::is_empty")]
    pub pkg_manager: String,
    #[serde(rename = "distDir", skip_serializing_if = "String::is_empty")]
    pub dist_dir: String,
    /// Node 版本（如 22.14.0）；留空用目标机现有 node，缺失时自动安装
    #[serde(rename = "nodeVersion", skip_serializing_if = "String::is_empty")]
    pub node_version: String,
    /// pnpm/yarn 版本；留空用目标机现有版本或最新版
    #[serde(rename = "pkgVersion", skip_serializing_if = "String::is_empty")]
    pub pkg_version: String,
    /// npm registry 镜像：official | npmmirror | tencent
    #[serde(rename = "npmRegistryMirror", skip_serializing_if = "String::is_empty")]
    pub npm_registry_mirror: String,
    /// nginx server_name（域名/IP）；留空用 catch-all _
    #[serde(skip_serializing_if = "String::is_empty")]
    pub domain: String,
    /// 后端监听端口（nginx 反向代理目标）；0 = 未配置
    #[serde(rename = "appPort", skip_serializing_if = "is_zero_port")]
    pub app_port: i64,
    #[serde(rename = "createdAt")]
    pub created_at: String,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateDeployAppRequest {
    pub name: String,
    #[serde(rename = "projectType")]
    pub project_type: String,
    #[serde(rename = "serverId")]
    pub server_id: String,
    #[serde(rename = "gitRepo")]
    pub git_repo: String,
    #[serde(rename = "gitBranch", default)]
    pub git_branch: Option<String>,
    #[serde(rename = "codePath", default)]
    pub code_path: Option<String>,
    #[serde(rename = "appHome", default)]
    pub app_home: Option<String>,
    #[serde(rename = "logPath", default)]
    pub log_path: Option<String>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(rename = "appPort", default)]
    pub app_port: Option<i64>,
    #[serde(rename = "javaHome", default)]
    pub java_home: Option<String>,
    #[serde(rename = "springProfile", default)]
    pub spring_profile: Option<String>,
    #[serde(rename = "jvmXms", default)]
    pub jvm_xms: Option<String>,
    #[serde(rename = "jvmXmx", default)]
    pub jvm_xmx: Option<String>,
    #[serde(rename = "jvmExtraOpts", default)]
    pub jvm_extra_opts: Option<String>,
    #[serde(rename = "appConfigFile", default)]
    pub app_config_file: Option<String>,
    #[serde(rename = "jdkVersion", default)]
    pub jdk_version: Option<String>,
    #[serde(rename = "gradleMirror", default)]
    pub gradle_mirror: Option<String>,
    #[serde(rename = "javaRepoMirror", default)]
    pub java_repo_mirror: Option<String>,
    #[serde(rename = "nodeHome", default)]
    pub node_home: Option<String>,
    #[serde(rename = "pkgManager", default)]
    pub pkg_manager: Option<String>,
    #[serde(rename = "distDir", default)]
    pub dist_dir: Option<String>,
    #[serde(rename = "nodeVersion", default)]
    pub node_version: Option<String>,
    #[serde(rename = "pkgVersion", default)]
    pub pkg_version: Option<String>,
    #[serde(rename = "npmRegistryMirror", default)]
    pub npm_registry_mirror: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct DeployActionRequest {
    /// deploy | start | stop | restart | nginx | status（frontend 仅 deploy/nginx）
    pub action: String,
}

fn is_zero_port(port: &i64) -> bool {
    *port == 0
}

#[derive(Debug, Clone, Serialize)]
pub struct DeployAppStatus {
    pub running: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pid: Option<i64>,
}

// ---------- 统一管理组件（运行时 / 系统服务 / Shell / 系统概况） ----------
// 与 `contracts/ts/index.ts` 一一对应；新增字段视为破坏性变更。

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ComponentCategory {
    Runtime,
    Service,
    Shell,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ComponentAction {
    Probe,
    Install,
    Uninstall,
    SwitchVersion,
    Start,
    Stop,
    Restart,
    Enable,
    Disable,
    AllowPort,
    DenyIp,
    BanIp,
    UnbanIp,
    SetOption,
    Select,
    // 组件契约 v2（doc/组件契约v2.md）
    Configure,
    Render,
    Rollback,
    Versions,
    Use,
    #[serde(rename = "default")]
    DefaultVersion,
    RemoveVersion,
    EnableSite,
    DisableSite,
    DeleteSite,
    ImportSite,
}

impl std::fmt::Display for ComponentAction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let value = match self {
            ComponentAction::Probe => "probe",
            ComponentAction::Install => "install",
            ComponentAction::Uninstall => "uninstall",
            ComponentAction::SwitchVersion => "switch-version",
            ComponentAction::Start => "start",
            ComponentAction::Stop => "stop",
            ComponentAction::Restart => "restart",
            ComponentAction::Enable => "enable",
            ComponentAction::Disable => "disable",
            ComponentAction::AllowPort => "allow-port",
            ComponentAction::DenyIp => "deny-ip",
            ComponentAction::BanIp => "ban-ip",
            ComponentAction::UnbanIp => "unban-ip",
            ComponentAction::SetOption => "set-option",
            ComponentAction::Select => "select",
            ComponentAction::Configure => "configure",
            ComponentAction::Render => "render",
            ComponentAction::Rollback => "rollback",
            ComponentAction::Versions => "versions",
            ComponentAction::Use => "use",
            ComponentAction::DefaultVersion => "default",
            ComponentAction::RemoveVersion => "remove-version",
            ComponentAction::EnableSite => "enable-site",
            ComponentAction::DisableSite => "disable-site",
            ComponentAction::DeleteSite => "delete-site",
            ComponentAction::ImportSite => "import-site",
        };
        f.write_str(value)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ConfigOption {
    pub value: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComponentConfigField {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub field_type: String,
    #[serde(default)]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<ConfigOption>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub placeholder: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub help: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ComponentState {
    #[serde(default)]
    pub installed: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub running: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(rename = "checkedAt", skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// 领域扩展：nginx 站点列表（来自脚本结构化结果）。
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sites: Option<serde_json::Value>,
    #[serde(rename = "configText", skip_serializing_if = "Option::is_none")]
    pub config_text: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManagedComponent {
    pub key: String,
    pub category: ComponentCategory,
    pub name: String,
    pub description: String,
    pub capabilities: Vec<ComponentAction>,
    #[serde(rename = "configSchema")]
    pub config_schema: Vec<ComponentConfigField>,
    pub config: std::collections::HashMap<String, String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<ComponentState>,
}

/// 组件更新检查结果：node/jdk 对比官方发行版；包管理器组件仅提示升级方式。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ComponentUpdateCheck {
    pub key: String,
    #[serde(rename = "installedVersion", skip_serializing_if = "Option::is_none")]
    pub installed_version: Option<String>,
    #[serde(rename = "latestVersion", skip_serializing_if = "Option::is_none")]
    pub latest_version: Option<String>,
    /// None 表示无法比较（系统包管理器组件 / 未探测）。
    #[serde(rename = "upToDate", skip_serializing_if = "Option::is_none")]
    pub up_to_date: Option<bool>,
    pub source: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ComponentActionRequest {
    pub action: ComponentAction,
    #[serde(default)]
    pub params: std::collections::HashMap<String, String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SaveComponentConfigRequest {
    pub config: std::collections::HashMap<String, String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ServerOverview {
    #[serde(rename = "serverId")]
    pub server_id: String,
    pub hostname: String,
    pub os: OsFingerprint,
    #[serde(rename = "knoshopVersion", skip_serializing_if = "Option::is_none")]
    pub knoshop_version: Option<String>,
    #[serde(rename = "cpuUsagePercent", skip_serializing_if = "Option::is_none")]
    pub cpu_usage_percent: Option<f64>,
    #[serde(rename = "load1", skip_serializing_if = "Option::is_none")]
    pub load1: Option<f64>,
    #[serde(rename = "memTotalMb", skip_serializing_if = "Option::is_none")]
    pub mem_total_mb: Option<u64>,
    #[serde(rename = "memUsedMb", skip_serializing_if = "Option::is_none")]
    pub mem_used_mb: Option<u64>,
    #[serde(rename = "diskTotalGb", skip_serializing_if = "Option::is_none")]
    pub disk_total_gb: Option<u64>,
    #[serde(rename = "diskUsedGb", skip_serializing_if = "Option::is_none")]
    pub disk_used_gb: Option<u64>,
    #[serde(rename = "uptimeSeconds", skip_serializing_if = "Option::is_none")]
    pub uptime_seconds: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<String>,
    #[serde(rename = "componentCount")]
    pub component_count: usize,
    #[serde(rename = "installedCount")]
    pub installed_count: usize,
    #[serde(rename = "runningJobCount")]
    pub running_job_count: usize,
    #[serde(rename = "failedJobCount")]
    pub failed_job_count: usize,
    #[serde(rename = "checkedAt", skip_serializing_if = "Option::is_none")]
    pub checked_at: Option<String>,
    #[serde(default)]
    pub stale: bool,
}

/// SSL 证书记录（签发/检测/续期）。
#[derive(Debug, Clone, Serialize)]
pub struct SslCertInfo {
    pub id: String,
    #[serde(rename = "serverId")]
    pub server_id: String,
    pub domain: String,
    /// letsencrypt | zerossl
    pub ca: String,
    pub email: String,
    /// nginx 反代的后端端口；0 = 仅生成 80→443 跳转配置
    #[serde(rename = "appPort")]
    pub app_port: i64,
    #[serde(rename = "autoRenew")]
    pub auto_renew: bool,
    #[serde(rename = "certPath", skip_serializing_if = "Option::is_none")]
    pub cert_path: Option<String>,
    /// 证书到期时间（RFC3339 或 openssl 原文，来自 openssl x509 -enddate）
    #[serde(rename = "expiresAt", skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub issuer: Option<String>,
    #[serde(rename = "lastCheckedAt", skip_serializing_if = "Option::is_none")]
    pub last_checked_at: Option<String>,
    #[serde(rename = "lastJobId", skip_serializing_if = "Option::is_none")]
    pub last_job_id: Option<String>,
    #[serde(rename = "createdAt")]
    pub created_at: String,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct CreateSslCertRequest {
    pub server_id: String,
    pub domain: String,
    /// letsencrypt | zerossl，默认 letsencrypt
    pub ca: String,
    pub email: String,
    /// ZeroSSL EAB 凭据（CA=zerossl 时必填）
    pub eab_kid: String,
    pub eab_hmac_key: String,
    /// nginx 反代后端端口；0 = 仅跳转
    pub app_port: i64,
    #[serde(default = "default_true")]
    pub auto_renew: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SslCertPatchRequest {
    pub auto_renew: Option<bool>,
}

// ---------- 组件契约 v2（doc/组件契约v2.md） ----------

/// v2 配置 schema：后端为唯一事实源，UI 按此渲染表单。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct ComponentSchemaV2 {
    #[serde(rename = "schemaVersion")]
    pub schema_version: u32,
    pub groups: Vec<SchemaGroup>,
    pub fields: Vec<SchemaField>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SchemaGroup {
    pub key: String,
    pub label: String,
    #[serde(rename = "itemKey")]
    pub item_key: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SchemaField {
    pub key: String,
    pub label: String,
    #[serde(rename = "type")]
    pub field_type: String,
    #[serde(default)]
    pub required: bool,
    pub default: Option<serde_json::Value>,
    #[serde(default)]
    pub options: Vec<ConfigOption>,
    pub help: Option<String>,
    #[serde(default)]
    pub validators: Vec<FieldValidator>,
    #[serde(rename = "visibleWhen")]
    pub visible_when: Option<VisibleWhen>,
    /// list 类型元素的子字段
    #[serde(default)]
    pub item: Option<Box<SchemaField>>,
    /// struct/list-item 的字段集合
    #[serde(default)]
    pub fields: Vec<SchemaField>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct FieldValidator {
    /// required|min|max|pattern|enum|unique|pathPrefix|portRange
    pub kind: String,
    pub value: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct VisibleWhen {
    pub field: String,
    pub equals: Option<serde_json::Value>,
}

/// v2 配置文档：schemaVersion + 顶层字段（其余字段扁平展开）。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct ComponentConfigV2 {
    #[serde(rename = "schemaVersion", default)]
    pub schema_version: u32,
    #[serde(flatten)]
    pub values: serde_json::Map<String, serde_json::Value>,
}

#[derive(Debug, Clone, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct SaveComponentConfigV2Request {
    pub config: ComponentConfigV2,
}

#[derive(Debug, Clone, Serialize)]
pub struct ComponentConfigView {
    pub key: String,
    pub schema: ComponentSchemaV2,
    pub config: ComponentConfigV2,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub state: Option<ComponentState>,
    /// schema 来源：catalog = 中台按 OS 下发；builtin = 执行体内置默认（离线回退）。
    #[serde(rename = "source", skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// 中台组件配置目录条目：按 OS 匹配后下发的全量 schema 与默认配置。
#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct CatalogOsMatch {
    pub family: String,
    pub version: String,
    pub arch: String,
    pub matched: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase", default)]
pub struct CatalogComponentConfig {
    pub component_key: String,
    pub os: CatalogOsMatch,
    pub schema: ComponentSchemaV2,
    pub config: ComponentConfigV2,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConfigHistoryInfo {
    pub id: String,
    #[serde(rename = "serverId")]
    pub server_id: String,
    #[serde(rename = "componentKey")]
    pub component_key: String,
    pub config: ComponentConfigV2,
    #[serde(rename = "createdBy")]
    pub created_by: String,
    #[serde(rename = "createdAt")]
    pub created_at: String,
}

/// 本地已安装版本（来自 component_version 注册表）。
#[derive(Debug, Clone, Serialize)]
pub struct InstalledComponentVersion {
    pub version: String,
    #[serde(rename = "installPath")]
    pub install_path: String,
    pub source: String,
    #[serde(rename = "isActive")]
    pub is_active: bool,
    #[serde(rename = "isDefault")]
    pub is_default: bool,
    #[serde(rename = "installedAt")]
    pub installed_at: String,
}

/// Git 托管平台凭据视图（token 永不回传，只回传是否已配置）。
#[derive(Debug, Clone, Serialize)]
pub struct GitCredentialView {
    pub host: String,
    pub provider: String,
    pub username: String,
    #[serde(rename = "hasToken")]
    pub has_token: bool,
    #[serde(rename = "updatedAt")]
    pub updated_at: String,
}

/// 保存 Git 凭据请求体。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SaveGitCredentialRequest {
    pub host: String,
    #[serde(default = "default_git_provider")]
    pub provider: String,
    #[serde(default)]
    pub username: String,
    /// 留空表示保留已有 token（编辑其他字段时）。
    #[serde(default)]
    pub token: String,
}

fn default_git_provider() -> String {
    "github".into()
}

/// 仓库探测结果：一键自动配置回填建议。
#[derive(Debug, Clone, Serialize)]
pub struct RepoProbeResult {
    #[serde(rename = "gitRepo")]
    pub git_repo: String,
    pub host: String,
    pub provider: String,
    pub name: String,
    pub description: String,
    #[serde(rename = "defaultBranch")]
    pub default_branch: String,
    #[serde(rename = "projectType")]
    pub project_type: String,
    #[serde(rename = "jdkVersion")]
    pub jdk_version: String,
    #[serde(rename = "nodeVersion")]
    pub node_version: String,
    #[serde(rename = "pkgManager")]
    pub pkg_manager: String,
    #[serde(rename = "pkgVersion")]
    pub pkg_version: String,
    #[serde(rename = "distDir")]
    pub dist_dir: String,
    #[serde(rename = "springProfile")]
    pub spring_profile: String,
    #[serde(rename = "appPort")]
    pub app_port: i64,
    pub evidence: Vec<String>,
    pub source: String,
    pub note: String,
    #[serde(rename = "credentialRequired")]
    pub credential_required: bool,
}

/// 仓库探测请求体。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoProbeRequest {
    #[serde(rename = "gitRepo")]
    pub git_repo: String,
    #[serde(default)]
    pub branch: String,
}

/// 一键自动配置进度事件（SSE `progress` 事件负载）。
#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RepoProbeProgress {
    /// parse / api / clone / diagnose / infer / done
    pub stage: String,
    /// 面向用户的中文阶段说明
    pub label: String,
    /// 0..=100
    pub percent: u8,
}

/// 代理模块配置状态（由 proxy.sh json 子命令采集）。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyModuleStatus {
    pub name: String,
    pub label: String,
    pub configured: bool,
    pub detail: String,
}

/// 代理管理状态视图。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProxyStatus {
    /// 脚本记住的代理服务器地址（可能为空 = 未设置）
    pub host: String,
    pub port: String,
    /// 环境变量模块是否处于开启状态
    #[serde(rename = "envOn")]
    pub env_on: bool,
    /// env 模块当前生效的 http_proxy 值
    #[serde(rename = "httpProxy")]
    pub http_proxy: String,
    /// 脚本 applied 列表（最近一次 on 实际配置的模块，逗号分隔）
    pub applied: String,
    /// 直连域名列表（这些域名不走代理）
    pub bypass: Vec<String>,
    pub modules: Vec<ProxyModuleStatus>,
}

/// 代理开关请求体：action = on | off。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyToggleRequest {
    #[serde(default = "default_local_server")]
    pub server_id: String,
    pub action: String,
    #[serde(default)]
    pub host: String,
    #[serde(default)]
    pub port: u16,
    /// 直连域名列表（如 gitee.com、.aliyuncs.com），不走代理
    #[serde(default)]
    pub bypass: Vec<String>,
}

fn default_local_server() -> String {
    "local".into()
}

/// 代理连通性检查请求体。
#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProxyCheckRequest {
    pub host: String,
    pub port: u16,
}

#[cfg(test)]
mod tests {
    use super::CreateServerRequest;

    #[test]
    fn create_server_request_accepts_camel_case_fields() {
        // 回归：前端发送 authType/sudoMode/hostKeyFp，曾被 serde 静默忽略，
        // 导致选择「密码」认证仍按已保存的私钥类型校验。
        let body: CreateServerRequest = serde_json::from_str(
            r#"{"name":"n1","kind":"ssh","host":"10.0.0.5","port":22,
                "username":"root","authType":"password","secret":"P@ssw0rd",
                "sudoMode":"nopasswd","hostKeyFp":"SHA256:abc"}"#,
        )
        .unwrap();
        assert_eq!(body.auth_type.as_deref(), Some("password"));
        assert_eq!(body.sudo_mode.as_deref(), Some("nopasswd"));
        assert_eq!(body.host_key_fp.as_deref(), Some("SHA256:abc"));
    }
}
