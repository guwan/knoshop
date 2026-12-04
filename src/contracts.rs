//! 共享契约类型（与 `contracts/ts/index.ts` 一一对应，四侧 DTO 的唯一事实来源）。
//! 修改任何字段必须同步 `contracts/ts/index.ts`，并视为破坏性变更（手册 §13.4）。

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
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
#[serde(tag = "type", content = "data", rename_all = "lowercase")]
pub enum JobEvent {
    Log(LogEvent),
    State(StateEvent),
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
}

#[derive(Debug, Clone, Deserialize)]
pub struct CreateJobRequest {
    #[serde(rename = "serverId")]
    pub server_id: String,
    #[serde(rename = "packCode")]
    pub pack_code: String,
    #[serde(default)]
    pub overrides: std::collections::HashMap<String, String>,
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
    #[serde(default)]
    pub auth_type: Option<String>,
    #[serde(default)]
    pub secret: Option<String>,
    #[serde(default)]
    pub sudo_mode: Option<String>,
    #[serde(default)]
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
