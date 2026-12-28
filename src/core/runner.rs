//! 输出协议解析与本地 bash 执行（手册 §10.2 / §10.3）。

use std::path::Path;
use tokio::io::{AsyncBufReadExt, BufReader};

pub struct RunEnv {
    pub job_id: String,
    pub pack_code: String,
    pub fingerprint: crate::contracts::OsFingerprint,
    pub plan_path: String,
    pub dry_run: bool,
    pub force: bool,
    /// 作业脚本解释器；内置服务包/部署脚本固定 bash，管理组件脚本按每服务器配置选择
    pub shell: String,
    /// 额外注入脚本的 KSHOP_* 环境变量（如应用部署配置，见 core/deploy.rs）
    pub extra_env: std::collections::HashMap<String, String>,
}

pub trait RunSink: Send + Sync {
    fn log_line(&self, job_id: &str, stream: &str, line: &str, level: Option<&str>);
    fn step_begin(&self, job_id: &str, key: &str, label: &str);
    fn step_end(&self, job_id: &str, key: &str, result: &str);
    /// `::knoshop:result:<json>` 结构化结果（探测/概况回传），默认忽略。
    fn result_json(&self, _job_id: &str, _json: &str) {}
    /// `::knoshop:rollback:<record>` 原子回滚日志记录；默认忽略。
    fn rollback_record(&self, _job_id: &str, _record: &str) {}
}

/// 每服务器 Shell 白名单；fish 与 POSIX 作业脚本不兼容，回退 sh 并由调用方告警。
pub fn normalize_shell(shell: &str) -> (&'static str, bool) {
    match shell {
        "sh" => ("sh", false),
        "dash" => ("dash", false),
        "zsh" => ("zsh", false),
        "fish" => ("sh", true),
        _ => ("bash", false),
    }
}

pub fn handle_line(job_id: &str, raw: &str, stream: &str, sink: &dyn RunSink) {
    let line = strip_ansi(raw);
    let line = line.trim_end();
    if line.is_empty() {
        return;
    }
    if let Some(rest) = line.strip_prefix("::knoshop:step:begin:") {
        let (key, label) = split_once_colon(rest);
        sink.step_begin(job_id, key, label);
        return;
    }
    if let Some(rest) = line.strip_prefix("::knoshop:step:end:") {
        let (key, result) = split_once_colon_last(rest);
        sink.step_end(job_id, key, result);
        return;
    }
    if let Some(rest) = line.strip_prefix("::knoshop:log:") {
        let (level, message) = split_once_colon(rest);
        let level = match level {
            "warn" | "error" => Some(level.to_string()),
            _ => Some("info".to_string()),
        };
        sink.log_line(job_id, stream, message, level.as_deref());
        return;
    }
    if let Some(rest) = line.strip_prefix("::knoshop:result:") {
        sink.result_json(job_id, rest);
        return;
    }
    if let Some(rest) = line.strip_prefix("::knoshop:rollback:") {
        sink.rollback_record(job_id, rest);
        return;
    }
    sink.log_line(job_id, stream, line, None);
}

fn split_once_colon(rest: &str) -> (&str, &str) {
    match rest.split_once(':') {
        Some((key, label)) => (key, label),
        None => (rest, rest),
    }
}

fn split_once_colon_last(rest: &str) -> (&str, &str) {
    match rest.rsplit_once(':') {
        Some((key, result)) => (key, result),
        None => (rest, "ok"),
    }
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch == '\u{1b}' {
            for skip in chars.by_ref() {
                if skip.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(ch);
        }
    }
    out
}

/// 本地执行：进程组隔离 + 取消通知（tokio Child::kill 兜底）。
pub async fn run_local(
    script_path: &Path,
    env: &RunEnv,
    job_id: &str,
    sink: std::sync::Arc<dyn RunSink>,
    cancel: std::sync::Arc<tokio::sync::Notify>,
) -> Result<i64, crate::error::AppError> {
    let (interpreter, fallback) = normalize_shell(&env.shell);
    if fallback {
        sink.log_line(
            job_id,
            "stderr",
            "fish 与 POSIX 作业脚本不兼容，已回退到 sh 执行",
            Some("warn"),
        );
    }
    let mut command = tokio::process::Command::new(interpreter);
    command
        .arg(script_path)
        .env("KSHOP_JOB_ID", &env.job_id)
        .env("KSHOP_PACK_CODE", &env.pack_code)
        .env("KSHOP_OS_FAMILY", &env.fingerprint.family)
        .env("KSHOP_OS_VERSION", &env.fingerprint.version)
        .env("KSHOP_ARCH", &env.fingerprint.arch)
        .env("KSHOP_PLAN_FILE", &env.plan_path)
        .env("KSHOP_DRY_RUN", if env.dry_run { "1" } else { "0" })
        .env("KSHOP_FORCE", if env.force { "1" } else { "0" });
    for (key, value) in &env.extra_env {
        command.env(key, value);
    }
    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;
        command.process_group(0);
    }

    let mut child = command
        .spawn()
        .map_err(|e| crate::error::AppError::internal(format!("spawn failed: {e}")))?;
    let stdout = child.stdout.take().expect("stdout piped");
    let stderr = child.stderr.take().expect("stderr piped");

    let job = job_id.to_string();
    let sink_out = sink.clone();
    let job_out = job.clone();
    let out_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stdout).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            handle_line(&job_out, &line, "stdout", sink_out.as_ref());
        }
    });
    let sink_err = sink.clone();
    let err_task = tokio::spawn(async move {
        let mut lines = BufReader::new(stderr).lines();
        while let Ok(Some(line)) = lines.next_line().await {
            handle_line(&job, &line, "stderr", sink_err.as_ref());
        }
    });

    let exit_code = tokio::select! {
        _ = cancel.notified() => {
            tracing::warn!(job_id, "cancelling local job");
            let _ = child.kill().await;
            let _ = out_task.await;
            let _ = err_task.await;
            return Ok(-1);
        }
        status = child.wait() => match status {
            Ok(status) => status.code().unwrap_or(1) as i64,
            Err(e) => return Err(crate::error::AppError::internal(format!("wait failed: {e}"))),
        }
    };

    let _ = out_task.await;
    let _ = err_task.await;
    Ok(exit_code)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[derive(Default)]
    struct Collector {
        logs: Vec<(String, String, Option<String>)>,
        begins: Vec<(String, String)>,
        ends: Vec<(String, String)>,
        results: Vec<String>,
    }

    impl RunSink for Mutex<Collector> {
        fn log_line(&self, job_id: &str, stream: &str, line: &str, level: Option<&str>) {
            self.lock().unwrap().logs.push((
                job_id.to_string(),
                format!("{stream}:{line}"),
                level.map(str::to_string),
            ));
        }
        fn step_begin(&self, job_id: &str, key: &str, label: &str) {
            self.lock()
                .unwrap()
                .begins
                .push((job_id.to_string(), format!("{key}:{label}")));
        }
        fn step_end(&self, job_id: &str, key: &str, result: &str) {
            self.lock()
                .unwrap()
                .ends
                .push((job_id.to_string(), format!("{key}:{result}")));
        }
        fn result_json(&self, _job_id: &str, json: &str) {
            self.lock().unwrap().results.push(json.to_string());
        }
        fn rollback_record(&self, _job_id: &str, record: &str) {
            self.lock().unwrap().results.push(record.to_string());
        }
    }

    #[test]
    fn parses_step_protocol() {
        let sink: Mutex<Collector> = Mutex::new(Collector::default());
        handle_line(
            "job1",
            "::knoshop:step:begin:s1:安装 nginx",
            "stdout",
            &sink,
        );
        handle_line("job1", "::knoshop:log:warn:版本不一致", "stdout", &sink);
        handle_line("job1", "::knoshop:step:end:s1:skip", "stdout", &sink);
        handle_line("job1", "plain output", "stdout", &sink);
        let collector = sink.lock().unwrap();
        assert_eq!(
            collector.begins,
            vec![("job1".to_string(), "s1:安装 nginx".to_string())]
        );
        assert_eq!(
            collector.ends,
            vec![("job1".to_string(), "s1:skip".to_string())]
        );
        assert_eq!(collector.logs.len(), 2);
        assert_eq!(collector.logs[0].2.as_deref(), Some("warn"));
        assert_eq!(collector.logs[1].1, "stdout:plain output");
    }

    #[test]
    fn strips_ansi_and_ignores_empty_lines() {
        let sink: Mutex<Collector> = Mutex::new(Collector::default());
        handle_line("j", "\u{1b}[31mred\u{1b}[0m", "stderr", &sink);
        handle_line("j", "   ", "stdout", &sink);
        let collector = sink.lock().unwrap();
        assert_eq!(collector.logs.len(), 1);
        assert_eq!(collector.logs[0].1, "stderr:red");
    }

    #[test]
    fn routes_structured_result_without_logging_it() {
        let sink: Mutex<Collector> = Mutex::new(Collector::default());
        handle_line(
            "j",
            "::knoshop:result:{\"installed\":true}",
            "stdout",
            &sink,
        );
        let collector = sink.lock().unwrap();
        assert_eq!(collector.results, vec!["{\"installed\":true}"]);
        assert!(collector.logs.is_empty());
    }

    #[test]
    fn routes_rollback_record() {
        let sink: Mutex<Collector> = Mutex::new(Collector::default());
        handle_line(
            "j",
            "::knoshop:rollback:file|/usr/local/bin/nginx|/var/lib/knoshop/backup/nginx",
            "stdout",
            &sink,
        );
        let collector = sink.lock().unwrap();
        assert_eq!(
            collector.results,
            vec!["file|/usr/local/bin/nginx|/var/lib/knoshop/backup/nginx"]
        );
        assert!(collector.logs.is_empty());
    }
}
