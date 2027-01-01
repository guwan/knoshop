//! 统一 Agent 事件协议（同步命令与异步作业共用同一套结构化输出）。
//!
//! 所有事件以单行 `::knoshop:event:<json>` 输出到 stdout，兼容既有
//! `::knoshop:step:*` / `::knoshop:result:*` 文本协议；控制端 `runner.rs`
//! 统一解析后分别投递日志、步骤、进度、安装、配置、结果与回滚事件。

use serde::{Deserialize, Serialize};
use std::io::Write;

pub const EVENT_PREFIX: &str = "::knoshop:event:";
pub const PROTOCOL_VERSION: u32 = 2;
pub const AGENT_VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum AgentEvent {
    /// 统一日志（同步命令打印与异步作业流共用）。
    Log {
        level: String,
        stream: String,
        message: String,
    },
    StepBegin {
        key: String,
        label: String,
    },
    StepEnd {
        key: String,
        status: String,
    },
    /// 统一进度展示：percent 0..=100。
    Progress {
        percent: u8,
        #[serde(skip_serializing_if = "Option::is_none")]
        current: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        total: Option<u64>,
        label: String,
    },
    /// 统一安装接口事件（包管理器 / 依赖 / 组件安装）。
    Install {
        package: String,
        manager: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        version: Option<String>,
        status: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// 统一配置接口事件（nginx / 应用 / 系统配置生效）。
    Configure {
        component: String,
        target: String,
        path: String,
        status: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        checksum: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        detail: Option<String>,
    },
    /// 结构化返回值；同步模式取最后一个 result，作业模式写入 job.result。
    Result {
        data: serde_json::Value,
    },
    /// 结构化错误（替代 shell 里散落的纯文本错误）。
    Error {
        code: String,
        message: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        details: Option<serde_json::Value>,
    },
    /// 原子回滚记录；格式与既有 `::knoshop:rollback:` 一致。
    Rollback {
        record: String,
    },
}

impl AgentEvent {
    pub fn to_line(&self) -> String {
        format!(
            "{}{}",
            EVENT_PREFIX,
            serde_json::to_string(self).unwrap_or_else(|_| "{}".to_string())
        )
    }

    pub fn parse_line(raw: &str) -> Option<Self> {
        serde_json::from_str(raw.strip_prefix(EVENT_PREFIX)?).ok()
    }

    pub fn log(level: &str, message: impl Into<String>) -> Self {
        Self::Log {
            level: level.to_string(),
            stream: if level == "error" { "stderr" } else { "stdout" }.to_string(),
            message: message.into(),
        }
    }

    pub fn info(message: impl Into<String>) -> Self {
        Self::log("info", message)
    }

    pub fn warn(message: impl Into<String>) -> Self {
        Self::log("warn", message)
    }

    pub fn error_message(code: &str, message: impl Into<String>) -> Self {
        Self::Error {
            code: code.to_string(),
            message: message.into(),
            details: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentVersionInfo {
    pub version: String,
    pub protocol: u32,
    pub arch: String,
    pub platform: String,
}

/// 统一事件发射器；所有 agent 子命令只能通过它输出，保证同步/异步格式一致。
pub struct Emitter<W: Write> {
    writer: W,
}

impl<W: Write> Emitter<W> {
    pub fn new(writer: W) -> Self {
        Self { writer }
    }

    pub fn emit(&mut self, event: &AgentEvent) -> std::io::Result<()> {
        writeln!(self.writer, "{}", event.to_line())?;
        self.writer.flush()
    }

    pub fn log(&mut self, level: &str, message: impl Into<String>) -> std::io::Result<()> {
        self.emit(&AgentEvent::log(level, message))
    }

    pub fn info(&mut self, message: impl Into<String>) -> std::io::Result<()> {
        self.emit(&AgentEvent::info(message))
    }

    pub fn warn(&mut self, message: impl Into<String>) -> std::io::Result<()> {
        self.emit(&AgentEvent::warn(message))
    }

    pub fn step_begin(&mut self, key: &str, label: &str) -> std::io::Result<()> {
        self.emit(&AgentEvent::StepBegin {
            key: key.to_string(),
            label: label.to_string(),
        })
    }

    pub fn step_end(&mut self, key: &str, status: &str) -> std::io::Result<()> {
        self.emit(&AgentEvent::StepEnd {
            key: key.to_string(),
            status: status.to_string(),
        })
    }

    pub fn progress(
        &mut self,
        percent: u8,
        label: impl Into<String>,
        current: Option<u64>,
        total: Option<u64>,
    ) -> std::io::Result<()> {
        self.emit(&AgentEvent::Progress {
            percent: percent.min(100),
            current,
            total,
            label: label.into(),
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn install(
        &mut self,
        package: &str,
        manager: &str,
        version: Option<String>,
        status: &str,
        detail: Option<String>,
    ) -> std::io::Result<()> {
        self.emit(&AgentEvent::Install {
            package: package.to_string(),
            manager: manager.to_string(),
            version,
            status: status.to_string(),
            detail,
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn configure(
        &mut self,
        component: &str,
        target: &str,
        path: &str,
        status: &str,
        checksum: Option<String>,
        detail: Option<String>,
    ) -> std::io::Result<()> {
        self.emit(&AgentEvent::Configure {
            component: component.to_string(),
            target: target.to_string(),
            path: path.to_string(),
            status: status.to_string(),
            checksum,
            detail,
        })
    }

    pub fn result(&mut self, data: serde_json::Value) -> std::io::Result<()> {
        self.emit(&AgentEvent::Result { data })
    }

    pub fn error(&mut self, code: &str, message: impl Into<String>) -> std::io::Result<()> {
        self.emit(&AgentEvent::error_message(code, message))
    }

    pub fn rollback(&mut self, record: impl Into<String>) -> std::io::Result<()> {
        self.emit(&AgentEvent::Rollback {
            record: record.into(),
        })
    }
}

/// 统一的命令错误类型： agent 退出前必须发射 `error` 事件并带明确错误码。
#[derive(Debug)]
pub struct AgentError {
    pub code: String,
    pub message: String,
    pub details: Option<serde_json::Value>,
}

impl AgentError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            details: None,
        }
    }

    pub fn with_details(mut self, details: serde_json::Value) -> Self {
        self.details = Some(details);
        self
    }
}

impl std::fmt::Display for AgentError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for AgentError {}

impl From<std::io::Error> for AgentError {
    fn from(error: std::io::Error) -> Self {
        Self::new("io_error", error.to_string())
    }
}

impl From<serde_json::Error> for AgentError {
    fn from(error: serde_json::Error) -> Self {
        Self::new("json_error", error.to_string())
    }
}

pub type AgentResult<T> = Result<T, AgentError>;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip_all_event_kinds() {
        let events = vec![
            AgentEvent::info("hello"),
            AgentEvent::StepBegin {
                key: "s1".into(),
                label: "安装".into(),
            },
            AgentEvent::StepEnd {
                key: "s1".into(),
                status: "ok".into(),
            },
            AgentEvent::Progress {
                percent: 42,
                current: Some(4),
                total: Some(10),
                label: "下载".into(),
            },
            AgentEvent::Install {
                package: "node".into(),
                manager: "apt".into(),
                version: Some("22".into()),
                status: "done".into(),
                detail: None,
            },
            AgentEvent::Configure {
                component: "nginx".into(),
                target: "configure".into(),
                path: "/etc/nginx".into(),
                status: "applied".into(),
                checksum: None,
                detail: None,
            },
            AgentEvent::Result {
                data: serde_json::json!({"ok": true}),
            },
            AgentEvent::error_message("E_BAD", "bad input"),
            AgentEvent::Rollback {
                record: "file|a|b".into(),
            },
        ];
        for event in events {
            let line = event.to_line();
            assert!(line.starts_with(EVENT_PREFIX));
            let parsed = AgentEvent::parse_line(&line).expect("parse event");
            assert_eq!(
                serde_json::to_value(&parsed).unwrap(),
                serde_json::to_value(&event).unwrap()
            );
        }
    }

    #[test]
    fn emitter_writes_ndjson() {
        let mut buf = Vec::new();
        {
            let mut emitter = Emitter::new(&mut buf);
            emitter.info("step one").unwrap();
            emitter.result(serde_json::json!({"count": 1})).unwrap();
        }
        let text = String::from_utf8(buf).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(
            AgentEvent::parse_line(lines[0]).unwrap().to_line(),
            lines[0]
        );
        assert_eq!(
            AgentEvent::parse_line(lines[1]).unwrap().to_line(),
            lines[1]
        );
    }
}
