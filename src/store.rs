//! SQLite 存储（WAL）：账号、会话、服务器、作业、日志、设置、审计与解析快照。

use crate::contracts::{
    BackupInfo, ComponentState, DeployAppInfo, JobInfo, JobStatus, JobStep, LogEvent, ServerInfo,
};
use crate::error::{AppError, AppResult, CODE_JOB_LOCKED};
use rusqlite::{params, Connection, OptionalExtension, Row};
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::Duration;

const DDL: &str = r#"
CREATE TABLE IF NOT EXISTS user (
  id TEXT PRIMARY KEY, username TEXT NOT NULL UNIQUE, password_hash TEXT NOT NULL,
  role TEXT NOT NULL DEFAULT 'admin', created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS session (
  id TEXT PRIMARY KEY, user_id TEXT NOT NULL REFERENCES user(id), token_hash TEXT NOT NULL UNIQUE,
  expires_at TEXT NOT NULL, ip TEXT, ua TEXT
);
CREATE TABLE IF NOT EXISTS server (
  id TEXT PRIMARY KEY, name TEXT NOT NULL, kind TEXT NOT NULL, host TEXT NOT NULL DEFAULT '',
  port INTEGER NOT NULL DEFAULT 22, username TEXT NOT NULL DEFAULT '', auth_type TEXT NOT NULL DEFAULT 'none',
  secret_enc TEXT, sudo_mode TEXT NOT NULL DEFAULT 'nopasswd', host_key_fp TEXT,
  status TEXT NOT NULL DEFAULT 'unknown', last_checked_at TEXT, tags TEXT NOT NULL DEFAULT '[]',
  fingerprint TEXT, created_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS job (
  id TEXT PRIMARY KEY, server_id TEXT NOT NULL REFERENCES server(id), pack_code TEXT NOT NULL,
  status TEXT NOT NULL DEFAULT 'queued', params_json TEXT NOT NULL DEFAULT '{}', exit_code INTEGER,
  error TEXT, created_by TEXT NOT NULL, created_at TEXT NOT NULL, started_at TEXT, finished_at TEXT,
  result_json TEXT
);
CREATE TABLE IF NOT EXISTS job_step (
  id TEXT PRIMARY KEY, job_id TEXT NOT NULL REFERENCES job(id), seq INTEGER NOT NULL,
  key TEXT NOT NULL, label TEXT NOT NULL, status TEXT NOT NULL DEFAULT 'pending',
  started_at TEXT, finished_at TEXT, UNIQUE(job_id, seq)
);
CREATE TABLE IF NOT EXISTS job_log (
  id INTEGER PRIMARY KEY AUTOINCREMENT, job_id TEXT NOT NULL REFERENCES job(id), seq INTEGER NOT NULL,
  stream TEXT NOT NULL, line TEXT NOT NULL, level TEXT, ts TEXT NOT NULL, UNIQUE(job_id, seq)
);
CREATE INDEX IF NOT EXISTS idx_job_log_job ON job_log(job_id);
CREATE INDEX IF NOT EXISTS idx_job_server ON job(server_id);
CREATE TABLE IF NOT EXISTS custom_pack (
  id TEXT PRIMARY KEY, code TEXT NOT NULL UNIQUE,
  yaml TEXT NOT NULL, created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS setting (key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS audit_log (
  id TEXT PRIMARY KEY, actor TEXT NOT NULL, action TEXT NOT NULL, target TEXT NOT NULL,
  detail_json TEXT, ts TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS resolve_cache (
  key TEXT PRIMARY KEY, payload TEXT NOT NULL, fetched_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS deploy_app (
  id TEXT PRIMARY KEY, name TEXT NOT NULL UNIQUE, project_type TEXT NOT NULL,
  server_id TEXT NOT NULL, git_repo TEXT NOT NULL, git_branch TEXT NOT NULL DEFAULT 'main',
  code_path TEXT NOT NULL DEFAULT '', app_home TEXT NOT NULL DEFAULT '',
  log_path TEXT NOT NULL DEFAULT '',
  java_home TEXT NOT NULL DEFAULT '', spring_profile TEXT NOT NULL DEFAULT 'dev,local',
  jvm_xms TEXT NOT NULL DEFAULT '256m', jvm_xmx TEXT NOT NULL DEFAULT '1024m',
  jvm_extra_opts TEXT NOT NULL DEFAULT '-XX:+UseG1GC -XX:+HeapDumpOnOutOfMemoryError',
  app_config_file TEXT NOT NULL DEFAULT '',
  node_home TEXT NOT NULL DEFAULT '', pkg_manager TEXT NOT NULL DEFAULT 'pnpm',
  dist_dir TEXT NOT NULL DEFAULT 'dist',
  jdk_version TEXT NOT NULL DEFAULT '',
  gradle_mirror TEXT NOT NULL DEFAULT 'official',
  java_repo_mirror TEXT NOT NULL DEFAULT 'official',
  node_version TEXT NOT NULL DEFAULT '',
  pkg_version TEXT NOT NULL DEFAULT '',
  npm_registry_mirror TEXT NOT NULL DEFAULT 'official',
  domain TEXT NOT NULL DEFAULT '',
  app_port INTEGER NOT NULL DEFAULT 0,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS component_config (
  server_id TEXT NOT NULL, component_key TEXT NOT NULL, config_json TEXT NOT NULL DEFAULT '{}',
  updated_at TEXT NOT NULL, updated_by TEXT NOT NULL DEFAULT '',
  PRIMARY KEY (server_id, component_key)
);
CREATE TABLE IF NOT EXISTS component_state (
  server_id TEXT NOT NULL, component_key TEXT NOT NULL, state_json TEXT NOT NULL DEFAULT '{}',
  checked_at TEXT NOT NULL, PRIMARY KEY (server_id, component_key)
);
CREATE TABLE IF NOT EXISTS overview_cache (
  server_id TEXT PRIMARY KEY, payload_json TEXT NOT NULL DEFAULT '{}', checked_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS overview_history (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  server_id TEXT NOT NULL, payload_json TEXT NOT NULL DEFAULT '{}', sampled_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_overview_history ON overview_history (server_id, id);
CREATE TABLE IF NOT EXISTS ssl_cert (
  id TEXT PRIMARY KEY,
  server_id TEXT NOT NULL,
  domain TEXT NOT NULL,
  ca TEXT NOT NULL DEFAULT 'letsencrypt',
  email TEXT NOT NULL DEFAULT '',
  eab_kid TEXT NOT NULL DEFAULT '',
  eab_hmac_key TEXT NOT NULL DEFAULT '',
  app_port INTEGER NOT NULL DEFAULT 0,
  auto_renew INTEGER NOT NULL DEFAULT 1,
  cert_path TEXT NOT NULL DEFAULT '',
  expires_at TEXT NOT NULL DEFAULT '',
  issuer TEXT NOT NULL DEFAULT '',
  last_checked_at TEXT NOT NULL DEFAULT '',
  last_job_id TEXT NOT NULL DEFAULT '',
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL,
  UNIQUE(server_id, domain)
);
-- 组件契约 v2：配置历史（diff/回滚）与多版本注册表
CREATE TABLE IF NOT EXISTS component_config_history (
  id TEXT PRIMARY KEY,
  server_id TEXT NOT NULL, component_key TEXT NOT NULL,
  config_json TEXT NOT NULL, files_json TEXT NOT NULL DEFAULT '[]',
  created_by TEXT NOT NULL, created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_comp_cfg_history ON component_config_history (server_id, component_key, created_at);
CREATE TABLE IF NOT EXISTS component_version (
  server_id TEXT NOT NULL, component_key TEXT NOT NULL, version TEXT NOT NULL,
  install_path TEXT NOT NULL, source TEXT NOT NULL DEFAULT 'component',
  is_active INTEGER NOT NULL DEFAULT 0, is_default INTEGER NOT NULL DEFAULT 0,
  installed_at TEXT NOT NULL,
  PRIMARY KEY (server_id, component_key, version)
);
-- Git 托管平台凭据：host 唯一，token 由 SecretBox 加密后存储，永不明文回传。
CREATE TABLE IF NOT EXISTS git_credential (
  host TEXT PRIMARY KEY, provider TEXT NOT NULL DEFAULT 'github',
  username TEXT NOT NULL DEFAULT '', token_enc TEXT NOT NULL,
  created_at TEXT NOT NULL, updated_at TEXT NOT NULL
);
-- 监控告警状态与历史：key 唯一用于冷却去重，history 保留每次触发/恢复记录。
CREATE TABLE IF NOT EXISTS alert_event (
  key TEXT PRIMARY KEY,
  kind TEXT NOT NULL,
  server_id TEXT NOT NULL DEFAULT '',
  title TEXT NOT NULL,
  message TEXT NOT NULL,
  severity TEXT NOT NULL DEFAULT 'warning',
  status TEXT NOT NULL DEFAULT 'firing',
  first_seen_at TEXT NOT NULL,
  last_seen_at TEXT NOT NULL,
  last_notified_at TEXT NOT NULL DEFAULT '',
  resolved_at TEXT NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_alert_event_status ON alert_event (status, last_seen_at);
CREATE TABLE IF NOT EXISTS alert_history (
  id TEXT PRIMARY KEY,
  alert_key TEXT NOT NULL,
  kind TEXT NOT NULL,
  server_id TEXT NOT NULL DEFAULT '',
  title TEXT NOT NULL,
  message TEXT NOT NULL,
  severity TEXT NOT NULL,
  status TEXT NOT NULL,
  created_at TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_alert_history_created ON alert_history (created_at DESC);
"#;

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertEvent {
    pub key: String,
    pub kind: String,
    pub server_id: String,
    pub title: String,
    pub message: String,
    pub severity: String,
    pub status: String,
    pub first_seen_at: String,
    pub last_seen_at: String,
    pub last_notified_at: String,
    pub resolved_at: String,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AlertHistory {
    pub id: String,
    pub alert_key: String,
    pub kind: String,
    pub server_id: String,
    pub title: String,
    pub message: String,
    pub severity: String,
    pub status: String,
    pub created_at: String,
}

pub struct UserRow {
    pub id: String,
    pub username: String,
    pub password_hash: String,
    pub role: String,
    pub created_at: String,
}

#[derive(Clone)]
pub struct ServerRow {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub host: String,
    pub port: i64,
    pub username: String,
    pub auth_type: String,
    pub secret_enc: Option<String>,
    pub sudo_mode: String,
    pub host_key_fp: Option<String>,
    pub status: String,
    pub last_checked_at: Option<String>,
    pub tags: String,
    pub fingerprint: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct CustomPackRow {
    pub id: String,
    pub code: String,
    pub yaml: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct ConfigHistoryRow {
    pub id: String,
    pub server_id: String,
    pub component_key: String,
    pub config_json: String,
    pub files_json: String,
    pub created_by: String,
    pub created_at: String,
}

#[derive(Debug, Clone)]
pub struct ComponentVersionRow {
    pub version: String,
    pub install_path: String,
    pub source: String,
    pub is_active: bool,
    pub is_default: bool,
    pub installed_at: String,
}

#[derive(Debug, Clone)]
pub struct SslCertRow {
    pub id: String,
    pub server_id: String,
    pub domain: String,
    pub ca: String,
    pub email: String,
    pub eab_kid: String,
    pub eab_hmac_key: String,
    pub app_port: i64,
    pub auto_renew: bool,
    pub cert_path: String,
    pub expires_at: String,
    pub issuer: String,
    pub last_checked_at: String,
    pub last_job_id: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone)]
pub struct GitCredentialRow {
    pub host: String,
    pub provider: String,
    pub username: String,
    pub token_enc: String,
    #[allow(dead_code)]
    pub created_at: String,
    pub updated_at: String,
}

pub struct Store {
    conn: Mutex<Connection>,
    pub data_dir: PathBuf,
}

fn parse_job_status(value: &str) -> JobStatus {
    match value {
        "queued" => JobStatus::Queued,
        "running" => JobStatus::Running,
        "succeeded" => JobStatus::Succeeded,
        "cancelled" => JobStatus::Cancelled,
        _ => JobStatus::Failed,
    }
}

/// 存量数据库列迁移：CREATE TABLE IF NOT EXISTS 不会为旧库补列，这里按需 ALTER。
fn migrate(conn: &Connection) -> AppResult<()> {
    const DEPLOY_COLUMNS: &[(&str, &str)] = &[
        ("jdk_version", "jdk_version TEXT NOT NULL DEFAULT ''"),
        (
            "gradle_mirror",
            "gradle_mirror TEXT NOT NULL DEFAULT 'official'",
        ),
        (
            "java_repo_mirror",
            "java_repo_mirror TEXT NOT NULL DEFAULT 'official'",
        ),
        ("node_version", "node_version TEXT NOT NULL DEFAULT ''"),
        ("pkg_version", "pkg_version TEXT NOT NULL DEFAULT ''"),
        (
            "npm_registry_mirror",
            "npm_registry_mirror TEXT NOT NULL DEFAULT 'official'",
        ),
        ("domain", "domain TEXT NOT NULL DEFAULT ''"),
        ("app_port", "app_port INTEGER NOT NULL DEFAULT 0"),
    ];
    for (name, definition) in DEPLOY_COLUMNS {
        let exists: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('deploy_app') WHERE name = ?1",
            params![name],
            |r| r.get(0),
        )?;
        if exists == 0 {
            conn.execute(
                &format!("ALTER TABLE deploy_app ADD COLUMN {definition}"),
                [],
            )?;
        }
    }
    const JOB_COLUMNS: &[(&str, &str)] = &[
        ("result_json", "result_json TEXT"),
        ("idempotency_key", "idempotency_key TEXT"),
        ("pre_state_json", "pre_state_json TEXT"),
        ("rollback_json", "rollback_json TEXT"),
        ("verification_json", "verification_json TEXT"),
    ];
    for (name, definition) in JOB_COLUMNS {
        let exists: i64 = conn.query_row(
            "SELECT COUNT(*) FROM pragma_table_info('job') WHERE name = ?1",
            params![name],
            |r| r.get(0),
        )?;
        if exists == 0 {
            conn.execute(&format!("ALTER TABLE job ADD COLUMN {definition}"), [])?;
        }
    }
    // 崩溃恢复：进程重启后不存在仍在运行的执行上下文，将残留的 queued/running 作业明确标记为失败，
    // 并停止其中未结束的步骤；要求人工核实目标系统状态后再重试。
    recover_interrupted_jobs(conn)?;
    conn.execute_batch(
        "CREATE UNIQUE INDEX IF NOT EXISTS idx_job_active_server
           ON job(server_id) WHERE status IN ('queued','running');
         CREATE UNIQUE INDEX IF NOT EXISTS idx_job_idempotency
           ON job(idempotency_key) WHERE idempotency_key IS NOT NULL;",
    )?;
    migrate_component_configs_v2(conn)?;
    Ok(())
}

fn recover_interrupted_jobs(conn: &Connection) -> AppResult<usize> {
    let stale: Vec<(String, String)> = {
        let mut stmt =
            conn.prepare("SELECT id, server_id FROM job WHERE status IN ('queued','running')")?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
        rows.collect::<Result<Vec<_>, _>>()?
    };
    let ts = now_iso();
    let message =
        "process restarted while job was active; verify target system state before retrying";
    for (id, server_id) in &stale {
        conn.execute(
            "UPDATE job SET status='failed', finished_at=?2, exit_code=-1, error=?3 WHERE id=?1",
            params![id, ts, message],
        )?;
        conn.execute(
            "UPDATE job_step SET status='failed', finished_at=?2 WHERE job_id=?1 AND status='running'",
            params![id, ts],
        )?;
        conn.execute(
            "INSERT INTO audit_log (id, actor, action, target, detail_json, ts)
             VALUES (?1,'system','job-crash-recovery',?2,?3,?4)",
            params![
                uuid::Uuid::now_v7().to_string(),
                id,
                serde_json::json!({ "serverId": server_id, "reason": message }).to_string(),
                ts
            ],
        )?;
    }
    if !stale.is_empty() {
        tracing::warn!(
            count = stale.len(),
            "recovered jobs interrupted by previous process"
        );
    }
    Ok(stale.len())
}

/// v1 扁平 config_json → v2 文档：原值原样备份进历史表（created_by=migration），再包一层 schemaVersion。
fn migrate_component_configs_v2(conn: &Connection) -> AppResult<()> {
    let rows: Vec<(String, String, String)> = {
        let mut stmt =
            conn.prepare("SELECT server_id, component_key, config_json FROM component_config")?;
        let mapped = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        mapped.collect::<Result<Vec<_>, _>>()?
    };
    for (server_id, key, raw) in rows {
        let value: serde_json::Value = match serde_json::from_str(&raw) {
            Ok(value) => value,
            Err(_) => continue,
        };
        let object = match value.as_object() {
            Some(object) => object,
            None => continue,
        };
        if object.contains_key("schemaVersion") {
            continue;
        }
        let mut migrated = object.clone();
        migrated.insert(
            "schemaVersion".to_string(),
            serde_json::Value::Number(serde_json::Number::from(2)),
        );
        let ts = now_iso();
        conn.execute(
            "INSERT INTO component_config_history
             (id, server_id, component_key, config_json, files_json, created_by, created_at)
             VALUES (?1,?2,?3,?4,'[]','migration',?5)",
            params![uuid::Uuid::now_v7().to_string(), server_id, key, raw, ts],
        )?;
        conn.execute(
            "UPDATE component_config SET config_json=?3, updated_at=?4
             WHERE server_id=?1 AND component_key=?2",
            params![server_id, key, serde_json::to_string(&migrated)?, ts],
        )?;
    }
    Ok(())
}

impl Store {
    pub fn open(data_dir: &Path) -> AppResult<Self> {
        std::fs::create_dir_all(data_dir)?;
        let conn = Connection::open(data_dir.join("knoshop.db"))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "busy_timeout", 5000)?;
        conn.execute_batch(DDL)?;
        migrate(&conn)?;
        // 已初始化（存在用户）时清理可能残留的首次初始化令牌，避免误导。
        let user_rows: i64 = conn.query_row("SELECT COUNT(*) FROM user", [], |r| r.get(0))?;
        if user_rows > 0 {
            let token_path = data_dir.join("first-run.token");
            if token_path.exists() {
                let _ = std::fs::remove_file(token_path);
            }
        }
        // 内置本机服务器：随存储初始化自动存在，无需手动添加。
        conn.execute(
            "INSERT OR IGNORE INTO server (id, name, kind, host, port, username, auth_type, secret_enc, sudo_mode, host_key_fp, tags, created_at)
             VALUES ('local', '本机', 'local', '127.0.0.1', 0, '', 'none', NULL, 'nopasswd', NULL, '[]', ?1)",
            params![now_iso()],
        )?;
        // 示例部署应用：固定 id 幂等种子（前端 knoshop-server-web + 后端 knoshop-server，
        // 可自由编辑；删除后重启服务会重新出现）。
        let ts = now_iso();
        let _ = conn.execute(
            "INSERT OR IGNORE INTO deploy_app (id, name, project_type, server_id, git_repo, git_branch,
             code_path, app_home, log_path, java_home, spring_profile, jvm_xms, jvm_xmx,
             jvm_extra_opts, app_config_file, node_home, pkg_manager, dist_dir,
             jdk_version, gradle_mirror, java_repo_mirror, node_version, pkg_version,
             npm_registry_mirror, domain, app_port, created_at, updated_at)
             VALUES ('example-knoshop-server', 'knoshop-server', 'kotlin', 'local',
             'https://github.com/guwan/knoshop-server.git', 'main',
             '/data/codes', '/app/knoshop-server', '/var/backend/logs/knoshop-server',
             '', 'prod', '', '', '', '', '', '', '',
             '26', 'official', 'official', '', '', 'official', '', 0, ?1, ?1)",
            params![ts],
        );
        let _ = conn.execute(
            "INSERT OR IGNORE INTO deploy_app (id, name, project_type, server_id, git_repo, git_branch,
             code_path, app_home, log_path, java_home, spring_profile, jvm_xms, jvm_xmx,
             jvm_extra_opts, app_config_file, node_home, pkg_manager, dist_dir,
             jdk_version, gradle_mirror, java_repo_mirror, node_version, pkg_version,
             npm_registry_mirror, domain, app_port, created_at, updated_at)
             VALUES ('example-knoshop-server-web', 'knoshop-server-web', 'frontend', 'local',
             'https://github.com/guwan/knoshop-server-web.git', 'main',
             '/data/codes/frontend', '/app/knoshop-server-web', '',
             '', '', '', '', '', '', '', 'pnpm', 'dist',
             '', '', '', '26.15.0', '', 'official', '', 0, ?1, ?1)",
            params![ts],
        );
        // 修复 v0.1.6 种子 SQL 列错位产生的脏数据（node_home='dist' 等特征指纹）
        let _ = conn.execute(
            "UPDATE deploy_app SET app_config_file='', node_home='', pkg_manager='pnpm',
             dist_dir='dist', jdk_version='', gradle_mirror='official', java_repo_mirror='official',
             node_version='26.15.0', pkg_version='', npm_registry_mirror='official'
             WHERE id='example-knoshop-server-web' AND node_home='dist' AND app_config_file='pnpm'",
            [],
        );
        Ok(Self {
            conn: Mutex::new(conn),
            data_dir: data_dir.to_path_buf(),
        })
    }

    // ---------- users & sessions ----------

    pub fn user_count(&self) -> AppResult<i64> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.query_row("SELECT COUNT(*) FROM user", [], |r| r.get(0))?)
    }

    pub fn list_users(&self) -> AppResult<Vec<UserRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT id, username, password_hash, role, created_at FROM user ORDER BY created_at, username",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(UserRow {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    password_hash: r.get(2)?,
                    role: r.get(3)?,
                    created_at: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_user_by_username(&self, username: &str) -> AppResult<Option<UserRow>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT id, username, password_hash, role, created_at FROM user WHERE username = ?1",
                params![username],
                |r| Ok(UserRow {
                    id: r.get(0)?,
                    username: r.get(1)?,
                    password_hash: r.get(2)?,
                    role: r.get(3)?,
                    created_at: r.get(4)?,
                }),
            )
            .optional()?)
    }

    pub fn insert_user(
        &self,
        id: &str,
        username: &str,
        password_hash: &str,
        created_at: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO user (id, username, password_hash, role, created_at) VALUES (?1, ?2, ?3, 'admin', ?4)",
            params![id, username, password_hash, created_at],
        )?;
        Ok(())
    }

    pub fn update_password(&self, user_id: &str, password_hash: &str) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE user SET password_hash = ?2 WHERE id = ?1",
            params![user_id, password_hash],
        )?;
        Ok(())
    }

    pub fn insert_session(
        &self,
        id: &str,
        user_id: &str,
        token_hash: &str,
        expires_at: &str,
        ip: &str,
        ua: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO session (id, user_id, token_hash, expires_at, ip, ua) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![id, user_id, token_hash, expires_at, ip, ua],
        )?;
        Ok(())
    }

    pub fn find_session_user(&self, token_hash: &str) -> AppResult<Option<UserRow>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT u.id, u.username, u.password_hash, u.role, u.created_at FROM session s
                 JOIN user u ON u.id = s.user_id
                 WHERE s.token_hash = ?1 AND s.expires_at > ?2",
                params![token_hash, chrono::Utc::now().to_rfc3339()],
                |r| {
                    Ok(UserRow {
                        id: r.get(0)?,
                        username: r.get(1)?,
                        password_hash: r.get(2)?,
                        role: r.get(3)?,
                        created_at: r.get(4)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn delete_session(&self, token_hash: &str) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM session WHERE token_hash = ?1",
            params![token_hash],
        )?;
        Ok(())
    }

    pub fn delete_sessions_for_user(&self, user_id: &str) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM session WHERE user_id = ?1", params![user_id])?;
        Ok(())
    }

    // ---------- servers ----------

    pub fn list_servers(&self) -> AppResult<Vec<ServerInfo>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT * FROM server ORDER BY CASE WHEN kind = 'local' THEN 0 ELSE 1 END, created_at DESC",
        )?;
        let rows: Vec<ServerRow> = stmt
            .query_map([], map_server)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows.iter().map(to_server_info).collect())
    }

    pub fn get_server(&self, id: &str) -> AppResult<Option<ServerRow>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT * FROM server WHERE id = ?1",
                params![id],
                map_server,
            )
            .optional()?)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_server(
        &self,
        id: &str,
        name: &str,
        kind: &str,
        host: &str,
        port: i64,
        username: &str,
        auth_type: &str,
        secret_enc: Option<&str>,
        sudo_mode: &str,
        host_key_fp: Option<&str>,
        tags: &str,
        created_at: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO server (id, name, kind, host, port, username, auth_type, secret_enc, sudo_mode, host_key_fp, tags, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
            params![id, name, kind, host, port, username, auth_type, secret_enc, sudo_mode, host_key_fp, tags, created_at],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_server(
        &self,
        id: &str,
        name: &str,
        host: &str,
        port: i64,
        username: &str,
        auth_type: &str,
        secret_enc: Option<&str>,
        sudo_mode: &str,
        host_key_fp: Option<&str>,
        tags: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE server SET name=?2, host=?3, port=?4, username=?5, auth_type=?6, secret_enc=?7, sudo_mode=?8, host_key_fp=?9, tags=?10 WHERE id=?1",
            params![id, name, host, port, username, auth_type, secret_enc, sudo_mode, host_key_fp, tags],
        )?;
        Ok(())
    }

    pub fn delete_server(&self, id: &str) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM server WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn update_server_check(
        &self,
        id: &str,
        status: &str,
        last_checked_at: &str,
        host_key_fp: Option<&str>,
        fingerprint: Option<&str>,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE server SET status=?2, last_checked_at=?3,
             host_key_fp = COALESCE(?4, host_key_fp),
             fingerprint = COALESCE(?5, fingerprint) WHERE id=?1",
            params![id, status, last_checked_at, host_key_fp, fingerprint],
        )?;
        Ok(())
    }

    // ---------- jobs ----------

    #[allow(clippy::too_many_arguments)]
    pub fn insert_job(
        &self,
        id: &str,
        server_id: &str,
        pack_code: &str,
        params_json: &str,
        created_by: &str,
        created_at: &str,
        idempotency_key: Option<&str>,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        let result = conn.execute(
            "INSERT INTO job (id, server_id, pack_code, status, params_json, created_by, created_at, idempotency_key)
             VALUES (?1, ?2, ?3, 'queued', ?4, ?5, ?6, ?7)",
            params![
                id,
                server_id,
                pack_code,
                params_json,
                created_by,
                created_at,
                idempotency_key
            ],
        );
        match result {
            Ok(_) => Ok(()),
            Err(rusqlite::Error::SqliteFailure(error, Some(message)))
                if error.code == rusqlite::ErrorCode::ConstraintViolation =>
            {
                // SQLite 对部分唯一索引通常返回 "UNIQUE constraint failed: job.server_id"，
                // 不携带索引名；同时兼容索引名以覆盖不同 SQLite 版本。
                if message.contains("idx_job_active_server")
                    || message.contains("UNIQUE constraint failed: job.server_id")
                {
                    return Err(AppError::new(
                        axum::http::StatusCode::CONFLICT,
                        CODE_JOB_LOCKED,
                        "another job is already running on this server",
                    )
                    .with_detail("serverId", server_id));
                }
                if message.contains("idx_job_idempotency")
                    || message.contains("UNIQUE constraint failed: job.idempotency_key")
                {
                    return Err(AppError::conflict("duplicate job idempotency key"));
                }
                Err(AppError::internal(format!(
                    "database constraint error: {message}"
                )))
            }
            Err(error) => Err(error.into()),
        }
    }

    pub fn find_job_by_idempotency_key(&self, key: &str) -> AppResult<Option<JobInfo>> {
        let conn = self.conn.lock().unwrap();
        let row = conn
            .query_row(
                "SELECT * FROM job WHERE idempotency_key = ?1",
                params![key],
                map_job,
            )
            .optional()?;
        match row {
            Some(row) => Ok(Some(self_job_info(&conn, row)?)),
            None => Ok(None),
        }
    }

    /// 记录一次安装事务的三个阶段产物：执行前状态、回滚日志与执行后核实结果。
    pub fn set_job_artifacts(
        &self,
        id: &str,
        pre_state: Option<&str>,
        rollback: Option<&str>,
        verification: Option<&str>,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE job SET
               pre_state_json = COALESCE(?2, pre_state_json),
               rollback_json = COALESCE(?3, rollback_json),
               verification_json = COALESCE(?4, verification_json)
             WHERE id = ?1",
            params![id, pre_state, rollback, verification],
        )?;
        Ok(())
    }

    pub fn get_job_artifacts(
        &self,
        id: &str,
    ) -> AppResult<Option<(Option<String>, Option<String>, Option<String>)>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT pre_state_json, rollback_json, verification_json FROM job WHERE id = ?1",
            params![id],
            |r| {
                Ok((
                    r.get::<_, Option<String>>(0)?,
                    r.get::<_, Option<String>>(1)?,
                    r.get::<_, Option<String>>(2)?,
                ))
            },
        )
        .optional()
        .map_err(Into::into)
    }

    // ---------- SQLite 在线备份与恢复 ----------

    /// 使用 SQLite backup API 生成一致性在线快照（不中断 WAL 写入）。
    pub fn backup_to(&self, target: &Path) -> AppResult<BackupInfo> {
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let integrity;
        let bytes;
        {
            let src = self.conn.lock().unwrap();
            let mut dst = Connection::open(target)?;
            rusqlite::backup::Backup::new(&src, &mut dst)?.run_to_completion(
                500,
                Duration::from_millis(100),
                None,
            )?;
            drop(dst);
            integrity = Connection::open(target)?
                .query_row("PRAGMA integrity_check", [], |r| r.get::<_, String>(0))?;
            bytes = std::fs::read(target)?;
        }
        if integrity != "ok" {
            return Err(AppError::internal(format!(
                "backup integrity check failed: {integrity}"
            )));
        }
        Ok(BackupInfo {
            path: target.display().to_string(),
            size_bytes: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(&bytes)),
            created_at: now_iso(),
            integrity_check: integrity,
        })
    }

    /// 自动启动备份：保留最近 10 份，为升级/回滚提供本地恢复点。
    pub fn auto_backup(&self, reason: &str) -> AppResult<Option<BackupInfo>> {
        let dir = self.data_dir.join("backups");
        let name = format!(
            "knoshop-{}-{}.db",
            reason,
            chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
        );
        let info = self.backup_to(&dir.join(name))?;
        let mut files: Vec<PathBuf> = std::fs::read_dir(&dir)?
            .filter_map(|entry| entry.ok().map(|e| e.path()))
            .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("db"))
            .collect();
        files.sort();
        while files.len() > 10 {
            let old = files.remove(0);
            let _ = std::fs::remove_file(old);
        }
        Ok(Some(info))
    }

    /// 从备份恢复：校验 SQLite 文件头与完整性 → 自动留存恢复前快照 → 暂存目标文件 → 关闭旧连接并原子替换。
    /// 直接向 WAL 模式的在线连接回放备份会被 WAL 中较新的帧遮蔽，因此采用文件级替换并清理旧 WAL。
    pub fn restore_from(&self, source: &Path) -> AppResult<BackupInfo> {
        let bytes = std::fs::read(source)?;
        if !bytes.starts_with(b"SQLite format 3\0") {
            return Err(AppError::validation("backup file is not a SQLite database"));
        }
        let src = Connection::open_with_flags(source, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        let integrity: String = src.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
        if integrity != "ok" {
            return Err(AppError::validation(format!(
                "backup integrity check failed: {integrity}"
            )));
        }
        let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
        let safety = self
            .data_dir
            .join(format!("knoshop.db.pre-restore-{stamp}.bak"));
        self.backup_to(&safety)?;

        let staged = self
            .data_dir
            .join(format!("knoshop.db.restore-{stamp}.tmp"));
        {
            let mut staged_conn = Connection::open(&staged)?;
            rusqlite::backup::Backup::new(&src, &mut staged_conn)?.run_to_completion(
                500,
                Duration::from_millis(100),
                None,
            )?;
            let check: String =
                staged_conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
            if check != "ok" {
                return Err(AppError::internal(format!(
                    "staged backup integrity check failed: {check}"
                )));
            }
        }

        let live = self.data_dir.join("knoshop.db");
        let wal = self.data_dir.join("knoshop.db-wal");
        let shm = self.data_dir.join("knoshop.db-shm");
        {
            let mut guard = self.conn.lock().unwrap();
            let _ = guard.pragma_update(None, "wal_checkpoint", "TRUNCATE");
            let old = std::mem::replace(&mut *guard, Connection::open_in_memory()?);
            drop(old);
            let swap = (|| -> AppResult<()> {
                let _ = std::fs::remove_file(&wal);
                let _ = std::fs::remove_file(&shm);
                if live.exists() {
                    std::fs::remove_file(&live)?;
                }
                std::fs::rename(&staged, &live)?;
                Ok(())
            })();
            match swap {
                Ok(()) => {
                    let conn = Connection::open(&live)?;
                    conn.pragma_update(None, "journal_mode", "WAL")?;
                    conn.pragma_update(None, "foreign_keys", "ON")?;
                    conn.pragma_update(None, "busy_timeout", 5000)?;
                    let after: String =
                        conn.query_row("PRAGMA integrity_check", [], |r| r.get(0))?;
                    if after != "ok" {
                        return Err(AppError::internal(format!(
                            "post-restore integrity check failed: {after}"
                        )));
                    }
                    *guard = conn;
                }
                Err(error) => {
                    // 替换失败时用恢复前快照兜底，避免留下不可用的数据库文件。
                    let mut recovery = Connection::open(&live)?;
                    let safety_conn = Connection::open_with_flags(
                        &safety,
                        rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
                    )?;
                    rusqlite::backup::Backup::new(&safety_conn, &mut recovery)?.run_to_completion(
                        500,
                        Duration::from_millis(100),
                        None,
                    )?;
                    *guard = recovery;
                    return Err(error);
                }
            }
        }
        Ok(BackupInfo {
            path: source.display().to_string(),
            size_bytes: bytes.len() as u64,
            sha256: hex::encode(Sha256::digest(&bytes)),
            created_at: now_iso(),
            integrity_check: "ok".to_string(),
        })
    }

    pub fn set_job_status(
        &self,
        id: &str,
        status: &str,
        started_at: Option<&str>,
        finished_at: Option<&str>,
        exit_code: Option<i64>,
        error: Option<&str>,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE job SET status=?2,
             started_at = COALESCE(?3, started_at),
             finished_at = COALESCE(?4, finished_at),
             exit_code = COALESCE(?5, exit_code),
             error = COALESCE(?6, error) WHERE id=?1",
            params![id, status, started_at, finished_at, exit_code, error],
        )?;
        Ok(())
    }

    pub fn get_job(&self, id: &str) -> AppResult<Option<JobInfo>> {
        let conn = self.conn.lock().unwrap();
        let job = conn
            .query_row("SELECT * FROM job WHERE id = ?1", params![id], map_job)
            .optional()?;
        match job {
            Some(row) => Ok(Some(self_job_info(&conn, row)?)),
            None => Ok(None),
        }
    }

    pub fn list_jobs(&self, limit: i64) -> AppResult<Vec<JobInfo>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM job ORDER BY created_at DESC LIMIT ?1")?;
        let rows: Vec<JobRow> = stmt
            .query_map(params![limit], map_job)?
            .collect::<Result<Vec<_>, _>>()?;
        let mut result = Vec::with_capacity(rows.len());
        for row in rows {
            result.push(self_job_info(&conn, row)?);
        }
        Ok(result)
    }

    // ---------- job steps ----------

    pub fn next_step_seq(&self, job_id: &str) -> AppResult<i64> {
        let conn = self.conn.lock().unwrap();
        let seq: i64 = conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM job_step WHERE job_id = ?1",
            params![job_id],
            |r| r.get(0),
        )?;
        Ok(seq + 1)
    }

    pub fn insert_step(
        &self,
        job_id: &str,
        seq: i64,
        key: &str,
        label: &str,
        started_at: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO job_step (id, job_id, seq, key, label, status, started_at) VALUES (?1, ?2, ?3, ?4, ?5, 'running', ?6)",
            params![uuid::Uuid::now_v7().to_string(), job_id, seq, key, label, started_at],
        )?;
        Ok(())
    }

    pub fn finish_step(
        &self,
        job_id: &str,
        key: &str,
        status: &str,
        finished_at: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE job_step SET status=?3, finished_at=?4 WHERE job_id=?1 AND key=?2",
            params![job_id, key, status, finished_at],
        )?;
        Ok(())
    }

    // ---------- job logs ----------

    pub fn last_log_seq(&self, job_id: &str) -> AppResult<i64> {
        let conn = self.conn.lock().unwrap();
        let seq: i64 = conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM job_log WHERE job_id = ?1",
            params![job_id],
            |r| r.get(0),
        )?;
        Ok(seq)
    }

    pub fn append_log(
        &self,
        job_id: &str,
        seq: i64,
        stream: &str,
        line: &str,
        level: Option<&str>,
        ts: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO job_log (job_id, seq, stream, line, level, ts) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![job_id, seq, stream, line, level, ts],
        )?;
        Ok(())
    }

    pub fn logs_after(&self, job_id: &str, after_seq: i64, limit: i64) -> AppResult<Vec<LogEvent>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT seq, stream, line, level, ts FROM job_log WHERE job_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(params![job_id, after_seq, limit], |r| {
                Ok(LogEvent {
                    seq: r.get(0)?,
                    stream: r.get(1)?,
                    line: r.get(2)?,
                    level: r.get(3)?,
                    ts: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // ---------- deploy apps（应用部署，backend/frontend） ----------

    pub fn list_deploy_apps(&self) -> AppResult<Vec<DeployAppInfo>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM deploy_app ORDER BY created_at DESC")?;
        let rows: Vec<DeployAppRow> = stmt
            .query_map([], map_deploy_app)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows.iter().map(to_deploy_app_info).collect())
    }

    pub fn get_deploy_app(&self, id: &str) -> AppResult<Option<DeployAppRow>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT * FROM deploy_app WHERE id = ?1",
                params![id],
                map_deploy_app,
            )
            .optional()?)
    }

    pub fn get_deploy_app_by_name(&self, name: &str) -> AppResult<Option<DeployAppRow>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT * FROM deploy_app WHERE name = ?1",
                params![name],
                map_deploy_app,
            )
            .optional()?)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn insert_deploy_app(&self, row: &DeployAppRow) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO deploy_app (id, name, project_type, server_id, git_repo, git_branch,
             code_path, app_home, log_path, java_home, spring_profile, jvm_xms, jvm_xmx,
             jvm_extra_opts, app_config_file, node_home, pkg_manager, dist_dir,
             jdk_version, gradle_mirror, java_repo_mirror, node_version, pkg_version,
             npm_registry_mirror, domain, app_port, created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22,?23,?24,?25,?26,?27,?28)",
            params![
                row.id,
                row.name,
                row.project_type,
                row.server_id,
                row.git_repo,
                row.git_branch,
                row.code_path,
                row.app_home,
                row.log_path,
                row.java_home,
                row.spring_profile,
                row.jvm_xms,
                row.jvm_xmx,
                row.jvm_extra_opts,
                row.app_config_file,
                row.node_home,
                row.pkg_manager,
                row.dist_dir,
                row.jdk_version,
                row.gradle_mirror,
                row.java_repo_mirror,
                row.node_version,
                row.pkg_version,
                row.npm_registry_mirror,
                row.domain,
                row.app_port,
                row.created_at,
                row.updated_at,
            ],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn update_deploy_app(&self, row: &DeployAppRow) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE deploy_app SET name=?2, project_type=?3, server_id=?4, git_repo=?5,
             git_branch=?6, code_path=?7, app_home=?8, log_path=?9, java_home=?10,
             spring_profile=?11, jvm_xms=?12, jvm_xmx=?13, jvm_extra_opts=?14,
             app_config_file=?15, node_home=?16, pkg_manager=?17, dist_dir=?18,
             jdk_version=?19, gradle_mirror=?20, java_repo_mirror=?21, node_version=?22,
             pkg_version=?23, npm_registry_mirror=?24, domain=?25, app_port=?26,
             updated_at=?27 WHERE id=?1",
            params![
                row.id,
                row.name,
                row.project_type,
                row.server_id,
                row.git_repo,
                row.git_branch,
                row.code_path,
                row.app_home,
                row.log_path,
                row.java_home,
                row.spring_profile,
                row.jvm_xms,
                row.jvm_xmx,
                row.jvm_extra_opts,
                row.app_config_file,
                row.node_home,
                row.pkg_manager,
                row.dist_dir,
                row.jdk_version,
                row.gradle_mirror,
                row.java_repo_mirror,
                row.node_version,
                row.pkg_version,
                row.npm_registry_mirror,
                row.domain,
                row.app_port,
                row.updated_at,
            ],
        )?;
        Ok(())
    }

    pub fn delete_deploy_app(&self, id: &str) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM deploy_app WHERE id = ?1", params![id])?;
        Ok(())
    }

    // ---------- SSL 证书（签发/检测/续期记录） ----------

    fn ssl_cert_from_row(&self, row: &Row) -> rusqlite::Result<SslCertRow> {
        Ok(SslCertRow {
            id: row.get("id")?,
            server_id: row.get("server_id")?,
            domain: row.get("domain")?,
            ca: row.get("ca")?,
            email: row.get("email")?,
            eab_kid: row.get("eab_kid")?,
            eab_hmac_key: row.get("eab_hmac_key")?,
            app_port: row.get("app_port")?,
            auto_renew: row.get::<_, i64>("auto_renew")? != 0,
            cert_path: row.get("cert_path")?,
            expires_at: row.get("expires_at")?,
            issuer: row.get("issuer")?,
            last_checked_at: row.get("last_checked_at")?,
            last_job_id: row.get("last_job_id")?,
            created_at: row.get("created_at")?,
            updated_at: row.get("updated_at")?,
        })
    }

    pub fn list_ssl_certs(&self, server_id: Option<&str>) -> AppResult<Vec<SslCertRow>> {
        let conn = self.conn.lock().unwrap();
        let fetch = |sql: &str, params: &[&dyn rusqlite::ToSql]| -> AppResult<Vec<SslCertRow>> {
            let mut stmt = conn.prepare(sql)?;
            let rows = stmt
                .query_map(params, |r| self.ssl_cert_from_row(r))?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        };
        let rows = match server_id {
            Some(id) => fetch(
                "SELECT * FROM ssl_cert WHERE server_id = ?1 ORDER BY created_at",
                &[&id],
            )?,
            None => fetch("SELECT * FROM ssl_cert ORDER BY created_at", &[])?,
        };
        Ok(rows)
    }

    pub fn get_ssl_cert(&self, id: &str) -> AppResult<Option<SslCertRow>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row("SELECT * FROM ssl_cert WHERE id = ?1", params![id], |r| {
            self.ssl_cert_from_row(r)
        })
        .optional()
        .map_err(Into::into)
    }

    pub fn insert_ssl_cert(&self, row: &SslCertRow) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO ssl_cert (id, server_id, domain, ca, email, eab_kid, eab_hmac_key,
             app_port, auto_renew, cert_path, expires_at, issuer, last_checked_at, last_job_id,
             created_at, updated_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16)",
            params![
                row.id,
                row.server_id,
                row.domain,
                row.ca,
                row.email,
                row.eab_kid,
                row.eab_hmac_key,
                row.app_port,
                row.auto_renew as i64,
                row.cert_path,
                row.expires_at,
                row.issuer,
                row.last_checked_at,
                row.last_job_id,
                row.created_at,
                row.updated_at,
            ],
        )?;
        Ok(())
    }

    /// 更新 nginx 反代后端端口（nginx-config 动作前修改）。
    pub fn update_ssl_cert_app_port(&self, id: &str, app_port: i64) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE ssl_cert SET app_port=?2, updated_at=?3 WHERE id=?1",
            params![id, app_port, crate::store::now_iso()],
        )?;
        Ok(())
    }

    /// 作业结果回写：更新检测时间/到期时间/签发者/证书路径/最近作业。
    pub fn update_ssl_cert_state(
        &self,
        id: &str,
        cert_path: Option<&str>,
        expires_at: Option<&str>,
        issuer: Option<&str>,
        job_id: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE ssl_cert SET
             cert_path = COALESCE(?2, cert_path),
             expires_at = COALESCE(?3, expires_at),
             issuer = COALESCE(?4, issuer),
             last_checked_at = ?5,
             last_job_id = ?6,
             updated_at = ?5
             WHERE id = ?1",
            params![
                id,
                cert_path,
                expires_at,
                issuer,
                crate::store::now_iso(),
                job_id,
            ],
        )?;
        Ok(())
    }

    pub fn set_ssl_cert_auto_renew(&self, id: &str, auto_renew: bool) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE ssl_cert SET auto_renew=?2, updated_at=?3 WHERE id=?1",
            params![id, auto_renew as i64, crate::store::now_iso()],
        )?;
        Ok(())
    }

    pub fn delete_ssl_cert(&self, id: &str) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM ssl_cert WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// 批量切换全部部署应用的镜像源（一键切换）；None 的列保持不变。
    pub fn update_all_deploy_app_mirrors(
        &self,
        gradle: Option<&str>,
        java_repo: Option<&str>,
        npm_registry: Option<&str>,
    ) -> AppResult<usize> {
        let mut sets: Vec<String> = Vec::new();
        let mut values: Vec<String> = Vec::new();
        if let Some(v) = gradle {
            values.push(v.to_string());
            sets.push(format!("gradle_mirror=?{}", values.len()));
        }
        if let Some(v) = java_repo {
            values.push(v.to_string());
            sets.push(format!("java_repo_mirror=?{}", values.len()));
        }
        if let Some(v) = npm_registry {
            values.push(v.to_string());
            sets.push(format!("npm_registry_mirror=?{}", values.len()));
        }
        let sql = format!("UPDATE deploy_app SET {} WHERE 1=1", sets.join(", "));
        let conn = self.conn.lock().unwrap();
        let n = conn.execute(&sql, rusqlite::params_from_iter(values.iter()))?;
        Ok(n)
    }

    // ---------- custom packs（用户复制/编辑的服务包定义，脚本复用内置 standard install.sh） ----------
    pub fn list_custom_packs(&self) -> AppResult<Vec<CustomPackRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare("SELECT * FROM custom_pack ORDER BY created_at DESC")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(CustomPackRow {
                    id: r.get("id")?,
                    code: r.get("code")?,
                    yaml: r.get("yaml")?,
                    created_at: r.get("created_at")?,
                    updated_at: r.get("updated_at")?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn get_custom_pack(&self, id: &str) -> AppResult<Option<CustomPackRow>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT * FROM custom_pack WHERE id = ?1",
                params![id],
                |r| {
                    Ok(CustomPackRow {
                        id: r.get("id")?,
                        code: r.get("code")?,
                        yaml: r.get("yaml")?,
                        created_at: r.get("created_at")?,
                        updated_at: r.get("updated_at")?,
                    })
                },
            )
            .optional()?)
    }

    pub fn get_custom_pack_by_code(&self, code: &str) -> AppResult<Option<CustomPackRow>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT * FROM custom_pack WHERE code = ?1",
                params![code],
                |r| {
                    Ok(CustomPackRow {
                        id: r.get("id")?,
                        code: r.get("code")?,
                        yaml: r.get("yaml")?,
                        created_at: r.get("created_at")?,
                        updated_at: r.get("updated_at")?,
                    })
                },
            )
            .optional()?)
    }

    pub fn insert_custom_pack(&self, row: &CustomPackRow) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO custom_pack (id, code, yaml, created_at, updated_at) VALUES (?1,?2,?3,?4,?5)",
            params![row.id, row.code, row.yaml, row.created_at, row.updated_at],
        )?;
        Ok(())
    }

    pub fn update_custom_pack(&self, row: &CustomPackRow) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE custom_pack SET code=?2, yaml=?3, updated_at=?4 WHERE id=?1",
            params![row.id, row.code, row.yaml, row.updated_at],
        )?;
        Ok(())
    }

    pub fn delete_custom_pack(&self, id: &str) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute("DELETE FROM custom_pack WHERE id = ?1", params![id])?;
        Ok(())
    }

    // ---------- git credentials ----------

    pub fn list_git_credentials(&self) -> AppResult<Vec<GitCredentialRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT host, provider, username, token_enc, created_at, updated_at
             FROM git_credential ORDER BY host",
        )?;
        let rows = stmt.query_map([], |r| {
            Ok(GitCredentialRow {
                host: r.get(0)?,
                provider: r.get(1)?,
                username: r.get(2)?,
                token_enc: r.get(3)?,
                created_at: r.get(4)?,
                updated_at: r.get(5)?,
            })
        })?;
        rows.collect::<Result<Vec<_>, _>>().map_err(Into::into)
    }

    pub fn get_git_credential(&self, host: &str) -> AppResult<Option<GitCredentialRow>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT host, provider, username, token_enc, created_at, updated_at
                 FROM git_credential WHERE host = ?1",
                params![host],
                |r| {
                    Ok(GitCredentialRow {
                        host: r.get(0)?,
                        provider: r.get(1)?,
                        username: r.get(2)?,
                        token_enc: r.get(3)?,
                        created_at: r.get(4)?,
                        updated_at: r.get(5)?,
                    })
                },
            )
            .optional()?)
    }

    pub fn upsert_git_credential(
        &self,
        host: &str,
        provider: &str,
        username: &str,
        token_enc: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        let now = now_iso();
        conn.execute(
            "INSERT INTO git_credential (host, provider, username, token_enc, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT(host) DO UPDATE SET
               provider = excluded.provider, username = excluded.username,
               token_enc = excluded.token_enc, updated_at = excluded.updated_at",
            params![host, provider, username, token_enc, now],
        )?;
        Ok(())
    }

    pub fn delete_git_credential(&self, host: &str) -> AppResult<bool> {
        let conn = self.conn.lock().unwrap();
        Ok(conn.execute("DELETE FROM git_credential WHERE host = ?1", params![host])? > 0)
    }

    // ---------- settings, audit, resolve cache ----------

    pub fn get_setting(&self, key: &str) -> AppResult<Option<String>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT value FROM setting WHERE key = ?1",
                params![key],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    }

    pub fn audit(
        &self,
        actor: &str,
        action: &str,
        target: &str,
        detail_json: Option<&str>,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO audit_log (id, actor, action, target, detail_json, ts) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                uuid::Uuid::now_v7().to_string(),
                actor,
                action,
                target,
                detail_json,
                chrono::Utc::now().to_rfc3339()
            ],
        )?;
        Ok(())
    }

    pub fn put_resolve_snapshot(
        &self,
        key: &str,
        payload: &str,
        fetched_at: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO resolve_cache (key, payload, fetched_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(key) DO UPDATE SET payload = ?2, fetched_at = ?3",
            params![key, payload, fetched_at],
        )?;
        Ok(())
    }

    pub fn get_resolve_snapshot(&self, key: &str) -> AppResult<Option<String>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT payload FROM resolve_cache WHERE key = ?1",
                params![key],
                |r| r.get::<_, String>(0),
            )
            .optional()?)
    }

    // ---------- 管理组件：配置 / 探测状态 / 概况缓存 ----------

    /// 将脚本执行期间产生的回滚记录追加到 job.rollback_json 数组。
    pub fn append_rollback_record(&self, id: &str, record: &str) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        let raw: Option<String> = conn
            .query_row(
                "SELECT rollback_json FROM job WHERE id = ?1",
                params![id],
                |r| r.get::<_, Option<String>>(0),
            )
            .optional()?
            .unwrap_or_default();
        let mut records: Vec<serde_json::Value> = raw
            .as_deref()
            .and_then(|value| serde_json::from_str(value).ok())
            .unwrap_or_default();
        let parts: Vec<&str> = record.split('|').collect();
        if parts.len() < 3 {
            return Ok(());
        }
        records.push(serde_json::json!({
            "kind": parts[0],
            "target": parts[1],
            "backup": parts[2],
            "at": now_iso(),
        }));
        conn.execute(
            "UPDATE job SET rollback_json = ?2 WHERE id = ?1",
            params![id, serde_json::to_string(&records)?],
        )?;
        Ok(())
    }

    pub fn set_job_result(&self, id: &str, result_json: &str) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE job SET result_json = ?2 WHERE id = ?1",
            params![id, result_json],
        )?;
        Ok(())
    }

    pub fn get_job_result(&self, id: &str) -> AppResult<Option<String>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT result_json FROM job WHERE id = ?1",
                params![id],
                |r| r.get(0),
            )
            .optional()?
            .flatten())
    }

    pub fn get_component_config(
        &self,
        server_id: &str,
        component_key: &str,
    ) -> AppResult<HashMap<String, String>> {
        let conn = self.conn.lock().unwrap();
        let raw: Option<String> = conn
            .query_row(
                "SELECT config_json FROM component_config WHERE server_id = ?1 AND component_key = ?2",
                params![server_id, component_key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(match raw {
            Some(raw) => serde_json::from_str::<serde_json::Value>(&raw)
                .ok()
                .and_then(|value| value.as_object().cloned())
                .map(|map| {
                    map.into_iter()
                        .filter_map(|(key, value)| value.as_str().map(|s| (key, s.to_string())))
                        .collect()
                })
                .unwrap_or_default(),
            None => HashMap::new(),
        })
    }

    pub fn put_component_config(
        &self,
        server_id: &str,
        component_key: &str,
        config_json: &str,
        updated_at: &str,
        updated_by: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO component_config (server_id, component_key, config_json, updated_at, updated_by)
             VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT(server_id, component_key) DO UPDATE SET
               config_json = excluded.config_json, updated_at = excluded.updated_at, updated_by = excluded.updated_by",
            params![server_id, component_key, config_json, updated_at, updated_by],
        )?;
        Ok(())
    }

    // ---------- 组件契约 v2：配置文档 / 历史 / 版本注册表 ----------

    pub fn get_component_config_v2(
        &self,
        server_id: &str,
        component_key: &str,
    ) -> AppResult<crate::contracts::ComponentConfigV2> {
        let conn = self.conn.lock().unwrap();
        let raw: Option<String> = conn
            .query_row(
                "SELECT config_json FROM component_config WHERE server_id = ?1 AND component_key = ?2",
                params![server_id, component_key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(match raw {
            Some(raw) => serde_json::from_str(&raw).unwrap_or_default(),
            None => crate::contracts::ComponentConfigV2 {
                schema_version: 2,
                ..Default::default()
            },
        })
    }

    pub fn put_component_config_v2(
        &self,
        server_id: &str,
        component_key: &str,
        config: &crate::contracts::ComponentConfigV2,
        updated_by: &str,
    ) -> AppResult<()> {
        let raw = serde_json::to_string(config)?;
        self.put_component_config(
            server_id,
            component_key,
            &raw,
            &crate::store::now_iso(),
            updated_by,
        )
    }

    pub fn insert_config_history(
        &self,
        id: &str,
        server_id: &str,
        component_key: &str,
        config_json: &str,
        files_json: &str,
        created_by: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO component_config_history
             (id, server_id, component_key, config_json, files_json, created_by, created_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7)",
            params![
                id,
                server_id,
                component_key,
                config_json,
                files_json,
                created_by,
                now_iso()
            ],
        )?;
        Ok(())
    }

    pub fn get_config_history(&self, id: &str) -> AppResult<Option<ConfigHistoryRow>> {
        let conn = self.conn.lock().unwrap();
        conn.query_row(
            "SELECT * FROM component_config_history WHERE id = ?1",
            params![id],
            |r| {
                Ok(ConfigHistoryRow {
                    id: r.get("id")?,
                    server_id: r.get("server_id")?,
                    component_key: r.get("component_key")?,
                    config_json: r.get("config_json")?,
                    files_json: r.get("files_json")?,
                    created_by: r.get("created_by")?,
                    created_at: r.get("created_at")?,
                })
            },
        )
        .optional()
        .map_err(Into::into)
    }

    pub fn list_config_history(
        &self,
        server_id: &str,
        component_key: &str,
        limit: usize,
    ) -> AppResult<Vec<ConfigHistoryRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT * FROM component_config_history
             WHERE server_id = ?1 AND component_key = ?2 ORDER BY created_at DESC LIMIT ?3",
        )?;
        let rows = stmt
            .query_map(params![server_id, component_key, limit as i64], |r| {
                Ok(ConfigHistoryRow {
                    id: r.get("id")?,
                    server_id: r.get("server_id")?,
                    component_key: r.get("component_key")?,
                    config_json: r.get("config_json")?,
                    files_json: r.get("files_json")?,
                    created_by: r.get("created_by")?,
                    created_at: r.get("created_at")?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn upsert_component_version(
        &self,
        server_id: &str,
        component_key: &str,
        version: &str,
        install_path: &str,
        source: &str,
        is_active: bool,
        is_default: bool,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO component_version
             (server_id, component_key, version, install_path, source, is_active, is_default, installed_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8)
             ON CONFLICT(server_id, component_key, version) DO UPDATE SET
               install_path=excluded.install_path, source=excluded.source,
               is_active=excluded.is_active, is_default=excluded.is_default",
            params![
                server_id,
                component_key,
                version,
                install_path,
                source,
                is_active as i64,
                is_default as i64,
                now_iso()
            ],
        )?;
        Ok(())
    }

    pub fn list_component_versions(
        &self,
        server_id: &str,
        component_key: &str,
    ) -> AppResult<Vec<ComponentVersionRow>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT * FROM component_version
             WHERE server_id = ?1 AND component_key = ?2 ORDER BY installed_at",
        )?;
        let rows = stmt
            .query_map(params![server_id, component_key], |r| {
                Ok(ComponentVersionRow {
                    version: r.get("version")?,
                    install_path: r.get("install_path")?,
                    source: r.get("source")?,
                    is_active: r.get::<_, i64>("is_active")? != 0,
                    is_default: r.get::<_, i64>("is_default")? != 0,
                    installed_at: r.get("installed_at")?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn set_component_version_active(
        &self,
        server_id: &str,
        component_key: &str,
        version: &str,
        as_default: bool,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE component_version SET is_active=0 WHERE server_id=?1 AND component_key=?2",
            params![server_id, component_key],
        )?;
        conn.execute(
            "UPDATE component_version SET is_active=1, is_default=CASE WHEN ?4 THEN 1 ELSE is_default END
             WHERE server_id=?1 AND component_key=?2 AND version=?3",
            params![server_id, component_key, version, as_default as i64],
        )?;
        Ok(())
    }

    pub fn set_component_version_default(
        &self,
        server_id: &str,
        component_key: &str,
        version: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "UPDATE component_version SET is_default=0 WHERE server_id=?1 AND component_key=?2",
            params![server_id, component_key],
        )?;
        conn.execute(
            "UPDATE component_version SET is_default=1
             WHERE server_id=?1 AND component_key=?2 AND version=?3",
            params![server_id, component_key, version],
        )?;
        Ok(())
    }

    pub fn remove_component_version(
        &self,
        server_id: &str,
        component_key: &str,
        version: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM component_version WHERE server_id=?1 AND component_key=?2 AND version=?3",
            params![server_id, component_key, version],
        )?;
        Ok(())
    }

    pub fn list_component_states(
        &self,
        server_id: &str,
    ) -> AppResult<HashMap<String, ComponentState>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT component_key, state_json FROM component_state WHERE server_id = ?1",
        )?;
        let rows = stmt.query_map(params![server_id], |r| {
            Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
        })?;
        let mut result = HashMap::new();
        for row in rows {
            let (key, raw) = row?;
            if let Ok(state) = serde_json::from_str::<ComponentState>(&raw) {
                result.insert(key, state);
            }
        }
        Ok(result)
    }

    pub fn put_component_state(
        &self,
        server_id: &str,
        component_key: &str,
        state_json: &str,
        checked_at: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO component_state (server_id, component_key, state_json, checked_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(server_id, component_key) DO UPDATE SET
               state_json = excluded.state_json, checked_at = excluded.checked_at",
            params![server_id, component_key, state_json, checked_at],
        )?;
        Ok(())
    }

    pub fn get_overview_cache(&self, server_id: &str) -> AppResult<Option<(String, String)>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT payload_json, checked_at FROM overview_cache WHERE server_id = ?1",
                params![server_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?)
    }

    pub fn put_overview_cache(
        &self,
        server_id: &str,
        payload_json: &str,
        checked_at: &str,
    ) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO overview_cache (server_id, payload_json, checked_at) VALUES (?1, ?2, ?3)
             ON CONFLICT(server_id) DO UPDATE SET payload_json = excluded.payload_json, checked_at = excluded.checked_at",
            params![server_id, payload_json, checked_at],
        )?;
        Ok(())
    }

    /// 资源趋势采样：每机保留最近 OVERVIEW_HISTORY_MAX 条（超过即删最旧）。
    pub fn put_overview_history(
        &self,
        server_id: &str,
        payload_json: &str,
        sampled_at: &str,
    ) -> AppResult<()> {
        const OVERVIEW_HISTORY_MAX: i64 = 1440;
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO overview_history (server_id, payload_json, sampled_at) VALUES (?1, ?2, ?3)",
            params![server_id, payload_json, sampled_at],
        )?;
        conn.execute(
            "DELETE FROM overview_history WHERE server_id = ?1 AND id NOT IN (
                 SELECT id FROM overview_history WHERE server_id = ?1 ORDER BY id DESC LIMIT ?2
             )",
            params![server_id, OVERVIEW_HISTORY_MAX],
        )?;
        Ok(())
    }

    /// 最近一次采样时间（ISO 字符串）；无记录返回 None。
    pub fn latest_overview_sample_at(&self, server_id: &str) -> AppResult<Option<String>> {
        let conn = self.conn.lock().unwrap();
        let ts: Option<String> = conn
            .query_row(
                "SELECT sampled_at FROM overview_history WHERE server_id = ?1 ORDER BY id DESC LIMIT 1",
                params![server_id],
                |r| r.get(0),
            )
            .ok();
        Ok(ts)
    }

    /// 按时间正序返回最近 points 个采样（ts + payload JSON）。
    pub fn list_overview_history(
        &self,
        server_id: &str,
        points: usize,
    ) -> AppResult<Vec<(String, String)>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT sampled_at, payload_json FROM (
                 SELECT id, sampled_at, payload_json FROM overview_history
                 WHERE server_id = ?1 ORDER BY id DESC LIMIT ?2
             ) ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map(params![server_id, points as i64], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn job_status_counts(&self) -> AppResult<(usize, usize)> {
        let conn = self.conn.lock().unwrap();
        let running: i64 = conn.query_row(
            "SELECT COUNT(*) FROM job WHERE status IN ('queued', 'running')",
            [],
            |r| r.get(0),
        )?;
        let failed: i64 = conn.query_row(
            "SELECT COUNT(*) FROM job WHERE status = 'failed'",
            [],
            |r| r.get(0),
        )?;
        Ok((running as usize, failed as usize))
    }
}

// ---------- row mapping ----------

pub struct JobRow {
    pub id: String,
    pub server_id: String,
    pub pack_code: String,
    pub status: String,
    pub params_json: String,
    pub result_json: Option<String>,
    pub exit_code: Option<i64>,
    pub error: Option<String>,
    pub created_by: String,
    pub created_at: String,
    pub started_at: Option<String>,
    pub finished_at: Option<String>,
}

fn map_server(r: &Row<'_>) -> rusqlite::Result<ServerRow> {
    Ok(ServerRow {
        id: r.get("id")?,
        name: r.get("name")?,
        kind: r.get("kind")?,
        host: r.get("host")?,
        port: r.get("port")?,
        username: r.get("username")?,
        auth_type: r.get("auth_type")?,
        secret_enc: r.get("secret_enc")?,
        sudo_mode: r.get("sudo_mode")?,
        host_key_fp: r.get("host_key_fp")?,
        status: r.get("status")?,
        last_checked_at: r.get("last_checked_at")?,
        tags: r.get("tags")?,
        fingerprint: r.get("fingerprint")?,
        created_at: r.get("created_at")?,
    })
}

fn to_server_info(row: &ServerRow) -> ServerInfo {
    ServerInfo {
        id: row.id.clone(),
        name: row.name.clone(),
        kind: row.kind.clone(),
        host: row.host.clone(),
        port: row.port,
        username: row.username.clone(),
        auth_type: row.auth_type.clone(),
        sudo_mode: row.sudo_mode.clone(),
        host_key_fp: row.host_key_fp.clone(),
        status: row.status.clone(),
        last_checked_at: row.last_checked_at.clone(),
        fingerprint: row
            .fingerprint
            .as_ref()
            .and_then(|raw| serde_json::from_str(raw).ok()),
        tags: serde_json::from_str(&row.tags).unwrap_or_default(),
        created_at: row.created_at.clone(),
    }
}

#[derive(Debug, Clone)]
pub struct DeployAppRow {
    pub id: String,
    pub name: String,
    pub project_type: String,
    pub server_id: String,
    pub git_repo: String,
    pub git_branch: String,
    pub code_path: String,
    pub app_home: String,
    pub log_path: String,
    pub java_home: String,
    pub spring_profile: String,
    pub jvm_xms: String,
    pub jvm_xmx: String,
    pub jvm_extra_opts: String,
    pub app_config_file: String,
    pub node_home: String,
    pub pkg_manager: String,
    pub dist_dir: String,
    pub jdk_version: String,
    pub gradle_mirror: String,
    pub java_repo_mirror: String,
    pub node_version: String,
    pub pkg_version: String,
    pub npm_registry_mirror: String,
    /// nginx server_name；留空用 catch-all _
    pub domain: String,
    /// 后端监听端口（nginx 反向代理目标）；0 = 未配置
    pub app_port: i64,
    pub created_at: String,
    pub updated_at: String,
}

fn map_deploy_app(r: &Row<'_>) -> rusqlite::Result<DeployAppRow> {
    Ok(DeployAppRow {
        id: r.get("id")?,
        name: r.get("name")?,
        project_type: r.get("project_type")?,
        server_id: r.get("server_id")?,
        git_repo: r.get("git_repo")?,
        git_branch: r.get("git_branch")?,
        code_path: r.get("code_path")?,
        app_home: r.get("app_home")?,
        log_path: r.get("log_path")?,
        java_home: r.get("java_home")?,
        spring_profile: r.get("spring_profile")?,
        jvm_xms: r.get("jvm_xms")?,
        jvm_xmx: r.get("jvm_xmx")?,
        jvm_extra_opts: r.get("jvm_extra_opts")?,
        app_config_file: r.get("app_config_file")?,
        node_home: r.get("node_home")?,
        pkg_manager: r.get("pkg_manager")?,
        dist_dir: r.get("dist_dir")?,
        jdk_version: r.get("jdk_version").unwrap_or_default(),
        gradle_mirror: r
            .get("gradle_mirror")
            .unwrap_or_else(|_| "official".to_string()),
        java_repo_mirror: r
            .get("java_repo_mirror")
            .unwrap_or_else(|_| "official".to_string()),
        node_version: r.get("node_version").unwrap_or_default(),
        pkg_version: r.get("pkg_version").unwrap_or_default(),
        npm_registry_mirror: r
            .get("npm_registry_mirror")
            .unwrap_or_else(|_| "official".to_string()),
        domain: r.get("domain").unwrap_or_default(),
        app_port: r.get("app_port").unwrap_or_default(),
        created_at: r.get("created_at")?,
        updated_at: r.get("updated_at")?,
    })
}

fn to_deploy_app_info(row: &DeployAppRow) -> DeployAppInfo {
    DeployAppInfo {
        id: row.id.clone(),
        name: row.name.clone(),
        project_type: row.project_type.clone(),
        server_id: row.server_id.clone(),
        git_repo: row.git_repo.clone(),
        git_branch: row.git_branch.clone(),
        code_path: row.code_path.clone(),
        app_home: row.app_home.clone(),
        log_path: row.log_path.clone(),
        java_home: row.java_home.clone(),
        spring_profile: row.spring_profile.clone(),
        jvm_xms: row.jvm_xms.clone(),
        jvm_xmx: row.jvm_xmx.clone(),
        jvm_extra_opts: row.jvm_extra_opts.clone(),
        app_config_file: row.app_config_file.clone(),
        node_home: row.node_home.clone(),
        pkg_manager: row.pkg_manager.clone(),
        dist_dir: row.dist_dir.clone(),
        jdk_version: row.jdk_version.clone(),
        gradle_mirror: row.gradle_mirror.clone(),
        java_repo_mirror: row.java_repo_mirror.clone(),
        node_version: row.node_version.clone(),
        pkg_version: row.pkg_version.clone(),
        npm_registry_mirror: row.npm_registry_mirror.clone(),
        domain: row.domain.clone(),
        app_port: row.app_port,
        created_at: row.created_at.clone(),
        updated_at: row.updated_at.clone(),
    }
}

fn map_job(r: &Row<'_>) -> rusqlite::Result<JobRow> {
    Ok(JobRow {
        id: r.get("id")?,
        server_id: r.get("server_id")?,
        pack_code: r.get("pack_code")?,
        status: r.get("status")?,
        params_json: r.get("params_json")?,
        result_json: r.get("result_json")?,
        exit_code: r.get("exit_code")?,
        error: r.get("error")?,
        created_by: r.get("created_by")?,
        created_at: r.get("created_at")?,
        started_at: r.get("started_at")?,
        finished_at: r.get("finished_at")?,
    })
}

fn self_job_info(conn: &Connection, row: JobRow) -> rusqlite::Result<JobInfo> {
    let mut stmt = conn.prepare("SELECT job_id, seq, key, label, status, started_at, finished_at FROM job_step WHERE job_id = ?1 ORDER BY seq")?;
    let steps: Vec<JobStep> = stmt
        .query_map(params![row.id], |r| {
            Ok(JobStep {
                job_id: r.get(0)?,
                seq: r.get(1)?,
                key: r.get(2)?,
                label: r.get(3)?,
                status: r.get(4)?,
                started_at: r.get(5)?,
                finished_at: r.get(6)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let result = row
        .result_json
        .as_deref()
        .and_then(|raw| serde_json::from_str::<serde_json::Value>(raw).ok());
    Ok(JobInfo {
        id: row.id,
        server_id: row.server_id,
        pack_code: row.pack_code,
        status: parse_job_status(&row.status),
        params: serde_json::from_str(&row.params_json).unwrap_or(serde_json::Value::Null),
        result,
        exit_code: row.exit_code,
        error: row.error,
        created_by: row.created_by,
        created_at: row.created_at,
        started_at: row.started_at,
        finished_at: row.finished_at,
        steps,
    })
}

pub fn now_iso() -> String {
    chrono::Utc::now().to_rfc3339()
}

// ---------- 监控告警 ----------

impl Store {
    pub fn get_alert(&self, key: &str) -> AppResult<Option<AlertEvent>> {
        let conn = self.conn.lock().unwrap();
        Ok(conn
            .query_row(
                "SELECT * FROM alert_event WHERE key = ?1",
                params![key],
                map_alert_event,
            )
            .optional()?)
    }

    pub fn list_alerts(&self) -> AppResult<Vec<AlertEvent>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn.prepare(
            "SELECT * FROM alert_event ORDER BY CASE WHEN status='firing' THEN 0 ELSE 1 END, last_seen_at DESC",
        )?;
        let rows = stmt
            .query_map([], map_alert_event)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn list_alert_history(&self, limit: usize) -> AppResult<Vec<AlertHistory>> {
        let conn = self.conn.lock().unwrap();
        let mut stmt = conn
            .prepare("SELECT * FROM alert_history ORDER BY created_at DESC, rowid DESC LIMIT ?1")?;
        let rows = stmt
            .query_map(params![limit as i64], map_alert_history)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn upsert_alert(&self, event: &AlertEvent) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO alert_event (key, kind, server_id, title, message, severity, status, first_seen_at, last_seen_at, last_notified_at, resolved_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(key) DO UPDATE SET
               kind=excluded.kind, server_id=excluded.server_id, title=excluded.title,
               message=excluded.message, severity=excluded.severity, status=excluded.status,
               first_seen_at=excluded.first_seen_at, last_seen_at=excluded.last_seen_at,
               last_notified_at=excluded.last_notified_at, resolved_at=excluded.resolved_at",
            params![
                event.key, event.kind, event.server_id, event.title, event.message,
                event.severity, event.status, event.first_seen_at, event.last_seen_at,
                event.last_notified_at, event.resolved_at
            ],
        )?;
        Ok(())
    }

    pub fn insert_alert_history(&self, entry: &AlertHistory) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "INSERT INTO alert_history (id, alert_key, kind, server_id, title, message, severity, status, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                entry.id, entry.alert_key, entry.kind, entry.server_id, entry.title,
                entry.message, entry.severity, entry.status, entry.created_at
            ],
        )?;
        Ok(())
    }

    pub fn prune_alert_history(&self, keep: usize) -> AppResult<()> {
        let conn = self.conn.lock().unwrap();
        conn.execute(
            "DELETE FROM alert_history WHERE rowid NOT IN (SELECT rowid FROM alert_history ORDER BY rowid DESC LIMIT ?1)",
            params![keep as i64],
        )?;
        Ok(())
    }
}

fn map_alert_event(row: &Row<'_>) -> rusqlite::Result<AlertEvent> {
    Ok(AlertEvent {
        key: row.get("key")?,
        kind: row.get("kind")?,
        server_id: row.get("server_id")?,
        title: row.get("title")?,
        message: row.get("message")?,
        severity: row.get("severity")?,
        status: row.get("status")?,
        first_seen_at: row.get("first_seen_at")?,
        last_seen_at: row.get("last_seen_at")?,
        last_notified_at: row.get("last_notified_at")?,
        resolved_at: row.get("resolved_at")?,
    })
}

fn map_alert_history(row: &Row<'_>) -> rusqlite::Result<AlertHistory> {
    Ok(AlertHistory {
        id: row.get("id")?,
        alert_key: row.get("alert_key")?,
        kind: row.get("kind")?,
        server_id: row.get("server_id")?,
        title: row.get("title")?,
        message: row.get("message")?,
        severity: row.get("severity")?,
        status: row.get("status")?,
        created_at: row.get("created_at")?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn update_all_deploy_app_mirrors_updates_only_given_columns() {
        let dir = std::env::temp_dir().join(format!("knoshop-test-{}", uuid::Uuid::now_v7()));
        let store = Store::open(&dir).unwrap();
        let seeded = store.list_deploy_apps().unwrap().len();
        // 三个都传：验证动态占位符 ?1..?3 与参数个数匹配（回归：曾生成 ?2..?4 报参数个数错误）
        let n = store
            .update_all_deploy_app_mirrors(Some("tencent"), Some("aliyun"), Some("npmmirror"))
            .unwrap();
        assert_eq!(n, seeded);
        for app in store.list_deploy_apps().unwrap() {
            assert_eq!(app.gradle_mirror, "tencent");
            assert_eq!(app.java_repo_mirror, "aliyun");
            assert_eq!(app.npm_registry_mirror, "npmmirror");
        }
        // 只传部分列：占位符仍须连续，未提供的列保持不变
        let n = store
            .update_all_deploy_app_mirrors(None, Some("official"), None)
            .unwrap();
        assert_eq!(n, seeded);
        for app in store.list_deploy_apps().unwrap() {
            assert_eq!(app.gradle_mirror, "tencent");
            assert_eq!(app.java_repo_mirror, "official");
            assert_eq!(app.npm_registry_mirror, "npmmirror");
        }
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn component_version_registry_tracks_active_and_default() {
        let dir =
            std::env::temp_dir().join(format!("knoshop-version-test-{}", uuid::Uuid::now_v7()));
        let store = Store::open(&dir).unwrap();
        store
            .upsert_component_version(
                "local",
                "jdk",
                "21",
                "/opt/knoshop/jdk-21",
                "component",
                true,
                false,
            )
            .unwrap();
        store
            .upsert_component_version(
                "local",
                "jdk",
                "25",
                "/opt/knoshop/jdk-25",
                "pack",
                false,
                false,
            )
            .unwrap();
        store
            .set_component_version_default("local", "jdk", "25")
            .unwrap();
        store
            .set_component_version_active("local", "jdk", "25", false)
            .unwrap();

        let rows = store.list_component_versions("local", "jdk").unwrap();
        assert_eq!(rows.len(), 2);
        let v21 = rows.iter().find(|row| row.version == "21").unwrap();
        let v25 = rows.iter().find(|row| row.version == "25").unwrap();
        assert!(!v21.is_active && !v21.is_default);
        assert!(v25.is_active && v25.is_default);
        assert_eq!(v25.source, "pack");

        store
            .remove_component_version("local", "jdk", "25")
            .unwrap();
        assert_eq!(
            store.list_component_versions("local", "jdk").unwrap().len(),
            1
        );
        std::fs::remove_dir_all(&dir).ok();
    }

    fn test_dir(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("knoshop-phase2-{tag}-{}", uuid::Uuid::now_v7()))
    }

    #[test]
    fn enforces_single_active_job_and_idempotency_key() {
        let dir = test_dir("lock");
        let store = Store::open(&dir).unwrap();
        store
            .insert_job(
                "job-1",
                "local",
                "standard",
                "{}",
                "admin",
                &now_iso(),
                Some("idem-1"),
            )
            .unwrap();
        let conflict = store
            .insert_job(
                "job-2",
                "local",
                "standard",
                "{}",
                "admin",
                &now_iso(),
                None,
            )
            .unwrap_err();
        assert_eq!(conflict.code, CODE_JOB_LOCKED);

        let replay = store
            .find_job_by_idempotency_key("idem-1")
            .unwrap()
            .unwrap();
        assert_eq!(replay.id, "job-1");
        let dup = store
            .insert_job(
                "job-3",
                "local",
                "standard",
                "{}",
                "admin",
                &now_iso(),
                Some("idem-1"),
            )
            .unwrap_err();
        assert_eq!(dup.code, crate::error::CODE_CONFLICT);
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn recovers_interrupted_jobs_on_reopen() {
        let dir = test_dir("recovery");
        {
            let store = Store::open(&dir).unwrap();
            store
                .insert_job(
                    "job-crash",
                    "local",
                    "standard",
                    "{}",
                    "admin",
                    &now_iso(),
                    None,
                )
                .unwrap();
            store
                .set_job_status("job-crash", "running", Some(&now_iso()), None, None, None)
                .unwrap();
            store
                .insert_step("job-crash", 1, "nginx", "install nginx", &now_iso())
                .unwrap();
        }
        let store = Store::open(&dir).unwrap();
        let job = store.get_job("job-crash").unwrap().unwrap();
        assert_eq!(job.status, JobStatus::Failed);
        assert!(job
            .error
            .unwrap_or_default()
            .contains("verify target system state"));
        let steps = store.get_job("job-crash").unwrap().unwrap().steps;
        assert_eq!(steps[0].status, "failed");
        std::fs::remove_dir_all(&dir).ok();
    }

    fn set_marker(store: &Store, value: &str) {
        store
            .conn
            .lock()
            .unwrap()
            .execute(
                "INSERT INTO setting (key, value) VALUES ('marker', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = ?1",
                params![value],
            )
            .unwrap();
    }

    #[test]
    fn backup_and_restore_preserves_data_with_integrity_check() {
        let dir = test_dir("backup");
        let store = Store::open(&dir).unwrap();
        set_marker(&store, "before-backup");
        let backup_path = dir.join("backups/snapshot.db");
        let info = store.backup_to(&backup_path).unwrap();
        assert_eq!(info.integrity_check, "ok");
        assert!(info.size_bytes > 0);
        assert_eq!(info.sha256.len(), 64);
        {
            let snapshot = Connection::open(&backup_path).unwrap();
            let value: String = snapshot
                .query_row("SELECT value FROM setting WHERE key='marker'", [], |r| {
                    r.get(0)
                })
                .unwrap();
            assert_eq!(value, "before-backup");
        }

        set_marker(&store, "after-backup");
        store
            .insert_job(
                "job-x",
                "local",
                "standard",
                "{}",
                "admin",
                &now_iso(),
                None,
            )
            .unwrap();
        store
            .append_rollback_record(
                "job-x",
                "file|/usr/local/bin/node|/var/lib/knoshop/packs/standard/backup/node",
            )
            .unwrap();
        set_job_artifacts_for_test(&store, "job-x");

        let restored = store.restore_from(&backup_path).unwrap();
        assert_eq!(restored.integrity_check, "ok");
        assert_eq!(
            store.get_setting("marker").unwrap().as_deref(),
            Some("before-backup")
        );
        assert!(dir.join("backups").exists());
        std::fs::remove_dir_all(&dir).ok();
    }

    fn set_job_artifacts_for_test(store: &Store, job_id: &str) {
        store
            .set_job_artifacts(job_id, Some("{}"), None, Some("{\"ok\":true}"))
            .unwrap();
        let (pre, rollback, verification) = store.get_job_artifacts(job_id).unwrap().unwrap();
        assert!(rollback.unwrap().contains("/usr/local/bin/node"));
        assert_eq!(pre.as_deref(), Some("{}"));
        assert_eq!(verification.as_deref(), Some("{\"ok\":true}"));
    }
}
