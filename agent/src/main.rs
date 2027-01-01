//! knoshop-agent：部署到目标机的静态单一二进制。
//!
//! 同步命令与异步作业共用统一 `AgentEvent` NDJSON 输出（见 src/agent/protocol.rs），
//! 不依赖 shell 脚本方言或 Python。

use knoshop_protocol as agent;

use agent::protocol::{
    AgentError, AgentEvent, AgentResult, AgentVersionInfo, Emitter, AGENT_VERSION, PROTOCOL_VERSION,
};
use clap::{Parser, Subcommand};
use serde_json::{json, Value};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

#[derive(Parser)]
#[command(name = "knoshop-agent", version = AGENT_VERSION, about = "knoshop 目标机执行代理")]
struct Cli {
    /// 计划 JSON 路径（默认取环境变量 KSHOP_PLAN_FILE）
    #[arg(long, global = true)]
    plan: Option<String>,
    /// 输出旧版文本协议（供薄 sh 引导与 app.sh 直接消费；内部事件模型相同）
    #[arg(long, global = true)]
    text_protocol: bool,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand)]
enum Command {
    /// 输出 agent 版本与协议版本
    Version {
        #[arg(long)]
        json: bool,
    },
    /// nginx 站点配置（扫描/导入/渲染/生效/回滚）
    Nginx {
        #[command(subcommand)]
        action: NginxAction,
    },
    /// 通用配置与 journald 策略
    Config {
        #[command(subcommand)]
        action: ConfigAction,
    },
    /// 应用部署纯逻辑（已有部署探测/构建准备）
    Deploy {
        #[command(subcommand)]
        action: DeployAction,
    },
    /// 安装计划查询与系统状态核实（纯数据输出，供 shell 捕获）
    Pack {
        #[command(subcommand)]
        action: PackAction,
    },
    /// JSON / 日期 / Docker 配置等通用工具（消除 shell 中的 Python）
    Util {
        #[command(subcommand)]
        action: UtilAction,
    },
    /// 探测目标机基础环境
    Doctor,
}

#[derive(Subcommand)]
enum NginxAction {
    Scan,
    Probe,
    Import { file: String },
    Render,
    Configure,
    Rollback,
    EnableSite { site: String },
    DisableSite { site: String },
    DeleteSite { site: String },
}

#[derive(Subcommand)]
enum ConfigAction {
    Render {
        #[arg(long, default_value = "generic")]
        key: String,
    },
    Configure {
        #[arg(long, default_value = "generic")]
        key: String,
    },
    Rollback {
        #[arg(long, default_value = "generic")]
        key: String,
    },
}

#[derive(Subcommand)]
enum DeployAction {
    ProbeExisting {
        #[arg(long)]
        repo: Option<String>,
    },
    GradlePrepare {
        #[arg(long)]
        code_dir: Option<String>,
    },
    GradleCleanCache,
    BuildPrepare {
        #[arg(long)]
        code_dir: Option<String>,
        #[arg(long)]
        project_type: String,
        /// json（默认，统一事件）或 shell（输出可直接 eval 的安全变量赋值）
        #[arg(long, default_value = "json")]
        format: String,
    },
}

#[derive(Subcommand)]
enum PackAction {
    Get {
        #[arg(long)]
        plan: Option<String>,
        #[arg(long)]
        key: String,
        #[arg(long)]
        field: String,
    },
    Keys {
        #[arg(long)]
        plan: Option<String>,
    },
    Verify {
        #[arg(long)]
        checks: String,
    },
}

#[derive(Subcommand)]
enum UtilAction {
    JsonString {
        text: String,
    },
    ErrorResult {
        #[arg(long)]
        message: String,
    },
    CertResult {
        #[arg(long, default_value = "")]
        expires: String,
        #[arg(long, default_value = "")]
        issuer: String,
        #[arg(long, default_value = "")]
        subject: String,
        #[arg(long, default_value = "")]
        path: String,
    },
    CertExpiry {
        raw: String,
    },
    DockerProxySet {
        #[arg(long)]
        path: String,
        #[arg(long)]
        http: String,
        #[arg(long, default_value = "localhost,127.0.0.1")]
        no_proxy: String,
    },
    DockerProxyOff {
        #[arg(long)]
        path: String,
    },
    /// 供薄 sh 层发射统一 install 事件
    InstallEvent {
        #[arg(long)]
        package: String,
        #[arg(long)]
        manager: String,
        #[arg(long, default_value = "")]
        version: String,
        #[arg(long, default_value = "running")]
        status: String,
        #[arg(long, default_value = "")]
        detail: String,
    },
    /// 供薄 sh 层发射统一 configure 事件
    ConfigureEvent {
        #[arg(long)]
        component: String,
        #[arg(long)]
        target: String,
        #[arg(long)]
        path: String,
        #[arg(long, default_value = "applied")]
        status: String,
        #[arg(long, default_value = "")]
        detail: String,
    },
    /// 供薄 sh 层发射统一 progress 事件
    ProgressEvent {
        #[arg(long)]
        percent: u8,
        #[arg(long, default_value = "")]
        label: String,
    },
}

fn version_info() -> AgentVersionInfo {
    AgentVersionInfo {
        version: AGENT_VERSION.to_string(),
        protocol: PROTOCOL_VERSION,
        arch: std::env::consts::ARCH.to_string(),
        platform: format!("{}-{}", std::env::consts::OS, std::env::consts::ARCH),
    }
}

fn plan_path(cli: &Cli) -> AgentResult<String> {
    cli.plan
        .clone()
        .or_else(|| std::env::var("KSHOP_PLAN_FILE").ok())
        .ok_or_else(|| AgentError::new("missing_plan", "缺少 --plan 或 KSHOP_PLAN_FILE"))
}

fn run(cli: Cli, out: impl Write) -> AgentResult<()> {
    let mut emitter = Emitter::new(out);
    let plan = plan_path(&cli).unwrap_or_default();
    match cli.command {
        Command::Version { json: plain_json } => {
            let info = version_info();
            if plain_json {
                println!("{}", serde_json::to_string(&info)?);
            } else {
                emitter.result(serde_json::to_value(&info)?)?;
                println!("knoshop-agent {}", info.version);
            }
        }
        Command::Doctor => {
            emitter.step_begin("doctor", "探测目标机环境")?;
            let paths = agent::nginx::NginxPaths::from_env();
            let nginx_version = agent::nginx::nginx_version(&paths.binary);
            emitter.install(
                "nginx",
                "system",
                if nginx_version.is_empty() {
                    None
                } else {
                    Some(nginx_version.clone())
                },
                if nginx_version.is_empty() {
                    "missing"
                } else {
                    "installed"
                },
                Some(paths.binary.clone()),
            )?;
            emitter.configure(
                "nginx",
                "layout",
                &paths.available.to_string_lossy(),
                "detected",
                None,
                None,
            )?;
            emitter.step_end("doctor", "ok")?;
            emitter.result(json!({
                "version": AGENT_VERSION,
                "protocol": PROTOCOL_VERSION,
                "arch": std::env::consts::ARCH,
                "os": std::env::consts::OS,
                "nginxVersion": nginx_version,
                "nginxAvailableDir": paths.available.to_string_lossy(),
            }))?;
        }
        Command::Nginx { action } => {
            let paths = agent::nginx::NginxPaths::from_env();
            match action {
                NginxAction::Scan => {
                    emitter.result(agent::nginx::scan(&paths)?)?;
                }
                NginxAction::Probe => {
                    let value = agent::nginx::probe(&paths, &mut emitter)?;
                    emitter.result(value)?;
                }
                NginxAction::Import { file } => {
                    let path = agent::nginx::find_import_file(&file, &paths)?;
                    emitter.result(agent::nginx::import_site(&path)?)?;
                }
                NginxAction::Render => {
                    emitter.step_begin("nginx-render", "渲染 nginx 配置预览")?;
                    let plan = agent::nginx::load_plan(&plan)?;
                    let rendered = agent::nginx::render(&plan, &paths.available);
                    emitter.info(format!("generated config:\n{}", rendered.config_text))?;
                    emitter.step_end("nginx-render", "ok")?;
                    emitter.result(serde_json::to_value(&rendered)?)?;
                }
                NginxAction::Configure => {
                    let plan = agent::nginx::load_plan(&plan)?;
                    let value = agent::nginx::configure(&plan, &paths, &mut emitter)?;
                    emitter.result(value)?;
                }
                NginxAction::Rollback => {
                    let plan = agent::nginx::load_plan(&plan)?;
                    let value = agent::nginx::rollback(&plan, &paths, &mut emitter)?;
                    emitter.result(value)?;
                }
                NginxAction::EnableSite { site } => {
                    let value =
                        agent::nginx::site_action("enable-site", &site, &paths, &mut emitter)?;
                    emitter.result(value)?;
                }
                NginxAction::DisableSite { site } => {
                    let value =
                        agent::nginx::site_action("disable-site", &site, &paths, &mut emitter)?;
                    emitter.result(value)?;
                }
                NginxAction::DeleteSite { site } => {
                    let value =
                        agent::nginx::site_action("delete-site", &site, &paths, &mut emitter)?;
                    emitter.result(value)?;
                }
            }
        }
        Command::Config { action } => {
            let (action_name, key) = match action {
                ConfigAction::Render { key } => ("render", key),
                ConfigAction::Configure { key } => ("configure", key),
                ConfigAction::Rollback { key } => ("rollback", key),
            };
            let value = agent::config::run(action_name, &key, &plan, &mut emitter)?;
            emitter.result(value)?;
        }
        Command::Deploy { action } => match action {
            DeployAction::ProbeExisting { repo } => {
                let repo = repo
                    .or_else(|| std::env::var("KSHOP_DEPLOY_GIT_REPO").ok())
                    .ok_or_else(|| AgentError::new("missing_param", "缺少 --repo"))?;
                emitter.step_begin("probe-existing", "探测已有部署")?;
                let result = agent::deploy::probe_existing(&repo)?;
                emitter.progress(100, "已有部署探测完成", None, None)?;
                emitter.step_end("probe-existing", "ok")?;
                emitter.result(result)?;
            }
            DeployAction::GradlePrepare { code_dir } => {
                let dir = code_dir
                    .or_else(|| std::env::var("KSHOP_DEPLOY_CODE_DIR").ok())
                    .unwrap_or_else(|| ".".to_string());
                agent::deploy::gradle_clean_corrupt_cache(&mut emitter)?;
                let value =
                    agent::deploy::gradle_prepare(PathBuf::from(dir).as_path(), &mut emitter)?;
                emitter.result(value)?;
            }
            DeployAction::GradleCleanCache => {
                let cleaned = agent::deploy::gradle_clean_corrupt_cache(&mut emitter)?;
                emitter.result(json!({"cleaned": cleaned}))?;
            }
            DeployAction::BuildPrepare {
                code_dir,
                project_type,
                format,
            } => {
                let dir = code_dir
                    .or_else(|| std::env::var("KSHOP_DEPLOY_CODE_DIR").ok())
                    .unwrap_or_else(|| ".".to_string());
                let value =
                    agent::deploy::build_prepare(PathBuf::from(dir).as_path(), &project_type)?;
                if format == "shell" {
                    let sh_quote = |v: &str| format!("'{}'", v.replace('\'', "'\\''"));
                    println!(
                        "KSHOP_BUILD_MANAGER={}\nKSHOP_BUILD_INSTALL_CMD={}\nKSHOP_BUILD_CMD={}\nKSHOP_BUILD_NEEDS_INSTALL={}",
                        sh_quote(value["manager"].as_str().unwrap_or("")),
                        sh_quote(&format!(
                            "{} {}",
                            value["installCmd"].as_str().unwrap_or(""),
                            value["installArgs"]
                                .as_array()
                                .map(|args| args
                                    .iter()
                                    .filter_map(Value::as_str)
                                    .collect::<Vec<_>>()
                                    .join(" "))
                                .unwrap_or_default()
                        ).trim()),
                        sh_quote(value["buildCmd"].as_str().unwrap_or("")),
                        if value["needsInstall"].as_bool().unwrap_or(false) { "1" } else { "0" },
                    );
                } else {
                    emitter.result(value)?;
                }
            }
        },
        Command::Pack { action } => match action {
            PackAction::Get {
                plan: plan_file,
                key,
                field,
            } => {
                let path = plan_file.unwrap_or(plan);
                if path.is_empty() {
                    return Err(AgentError::new(
                        "missing_plan",
                        "缺少 --plan 或 KSHOP_PLAN_FILE",
                    ));
                }
                println!("{}", agent::pack::plan_get(&path, &key, &field)?);
            }
            PackAction::Keys { plan: plan_file } => {
                let path = plan_file.unwrap_or(plan);
                if path.is_empty() {
                    return Err(AgentError::new(
                        "missing_plan",
                        "缺少 --plan 或 KSHOP_PLAN_FILE",
                    ));
                }
                for key in agent::pack::plan_keys(&path)? {
                    println!("{key}");
                }
            }
            PackAction::Verify { checks } => {
                emitter.result(agent::pack::plan_verify(&checks)?)?;
            }
        },
        Command::Util { action } => match action {
            UtilAction::JsonString { text } => println!("{}", agent::pack::json_string(&text)?),
            UtilAction::ErrorResult { message } => {
                println!("{}", agent::pack::error_result(&message)?)
            }
            UtilAction::CertResult {
                expires,
                issuer,
                subject,
                path,
            } => {
                println!(
                    "{}",
                    agent::pack::cert_result(&expires, &issuer, &subject, &path)?
                )
            }
            UtilAction::CertExpiry { raw } => println!("{}", agent::pack::cert_expiry(&raw)),
            UtilAction::DockerProxySet {
                path,
                http,
                no_proxy,
            } => {
                agent::pack::docker_proxy_set(Path::new(&path), &http, &no_proxy)?;
            }
            UtilAction::DockerProxyOff { path } => {
                agent::pack::docker_proxy_off(Path::new(&path))?;
            }
            UtilAction::InstallEvent {
                package,
                manager,
                version,
                status,
                detail,
            } => {
                emitter.install(
                    &package,
                    &manager,
                    (!version.is_empty()).then_some(version),
                    &status,
                    (!detail.is_empty()).then_some(detail),
                )?;
            }
            UtilAction::ConfigureEvent {
                component,
                target,
                path,
                status,
                detail,
            } => {
                emitter.configure(
                    &component,
                    &target,
                    &path,
                    &status,
                    None,
                    (!detail.is_empty()).then_some(detail),
                )?;
            }
            UtilAction::ProgressEvent { percent, label } => {
                emitter.progress(percent, label, None, None)?;
            }
        },
    }
    Ok(())
}

/// 将统一 AgentEvent 转成旧版文本协议行，供薄 sh 引导层直接读取。
struct TextProtocolWriter<W: Write> {
    inner: W,
    pending: Vec<u8>,
}

impl<W: Write> TextProtocolWriter<W> {
    fn emit_line(&mut self, line: &str) -> io::Result<()> {
        let translated = match AgentEvent::parse_line(line) {
            Some(AgentEvent::Log { level, message, .. }) => {
                let level = if level == "warn" || level == "error" {
                    level
                } else {
                    "info".to_string()
                };
                format!("::knoshop:log:{level}:{message}")
            }
            Some(AgentEvent::StepBegin { key, label }) => {
                format!("::knoshop:step:begin:{key}:{label}")
            }
            Some(AgentEvent::StepEnd { key, status }) => {
                format!("::knoshop:step:end:{key}:{status}")
            }
            Some(AgentEvent::Progress { percent, label, .. }) => {
                format!("::knoshop:log:info:[{percent}%] {label}")
            }
            Some(AgentEvent::Install {
                package,
                manager,
                status,
                ..
            }) => format!("::knoshop:log:info:install {package} ({manager}): {status}"),
            Some(AgentEvent::Configure {
                component,
                target,
                path,
                status,
                ..
            }) => format!("::knoshop:log:info:configure {component}/{target} ({path}): {status}"),
            Some(AgentEvent::Result { data }) => {
                format!("::knoshop:result:{data}")
            }
            Some(AgentEvent::Error { code, message, .. }) => {
                format!("::knoshop:log:error:[{code}] {message}")
            }
            Some(AgentEvent::Rollback { record }) => format!("::knoshop:rollback:{record}"),
            None => return Ok(()),
        };
        writeln!(self.inner, "{translated}")
    }
}

impl<W: Write> Write for TextProtocolWriter<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.pending.extend_from_slice(buf);
        while let Some(pos) = self.pending.iter().position(|b| *b == b'\n') {
            let line: Vec<u8> = self.pending.drain(..=pos).collect();
            let text = String::from_utf8_lossy(&line);
            self.emit_line(text.trim_end_matches(['\r', '\n']))?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        self.inner.flush()
    }
}

fn main() {
    let cli = Cli::parse();
    let text_protocol = cli.text_protocol;
    let stdout = io::stdout();
    let result = if text_protocol {
        run(
            cli,
            TextProtocolWriter {
                inner: stdout.lock(),
                pending: Vec::new(),
            },
        )
    } else {
        run(cli, stdout.lock())
    };
    if let Err(error) = result {
        let code = if error.code == "conflict" { 3 } else { 1 };
        let mut stderr = io::stderr().lock();
        let event = AgentEvent::Error {
            code: error.code.clone(),
            message: error.message.clone(),
            details: error.details.clone(),
        };
        let _ = writeln!(stderr, "{}", event.to_line());
        let _ = stderr.flush();
        std::process::exit(code);
    }
}
