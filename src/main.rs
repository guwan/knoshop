//! knoshop CLI：serve / install / doctor / reset-password / version。

mod config;
mod contracts;
mod core;
mod error;
mod http;
mod security;
mod state;
mod store;

use crate::config::AppConfig;
use crate::error::AppError;
use crate::security::hash_password;
use crate::state::Ctx;
use clap::{Parser, Subcommand};
use std::sync::Arc;

const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Parser)]
#[command(name = "knoshop", version = VERSION, about = "单机自托管的服务器软件安装器")]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// 启动 Web 控制台服务
    Serve {
        #[arg(long, value_name = "PATH")]
        config: Option<String>,
        #[arg(long, value_name = "PORT")]
        port: Option<u16>,
        #[arg(long, value_name = "ADDR")]
        host: Option<String>,
        /// 开发模式：Cookie 不带 Secure，静态资源目录缺省时给出提示
        #[arg(long)]
        dev: bool,
    },
    /// 在指定目标机安装服务包
    Install {
        #[arg(long, value_name = "CODE", default_value = "standard")]
        pack: String,
        #[arg(long, value_name = "ID", default_value = "local")]
        server: String,
        #[arg(long)]
        yes: bool,
    },
    /// 环境自检：root、systemd、目录权限、中台连通
    Doctor {
        #[arg(long, value_name = "PATH")]
        config: Option<String>,
    },
    /// 交互式重置管理员密码
    ResetPassword,
    /// 打印版本
    Version,
}

fn build_ctx(config: Arc<AppConfig>) -> error::AppResult<Arc<Ctx>> {
    let store = Arc::new(store::Store::open(&config.storage.data_dir)?);
    let secret_box = security::SecretBox::new(&config.storage.data_dir)?;
    let resolver = core::resolver::Resolver::new(store.clone());
    let login_limiter = security::RateLimiter::from_spec(&config.security.login_rate_limit);
    Ok(Arc::new(Ctx {
        config: std::sync::RwLock::new(config),
        store,
        secret_box,
        resolver,
        login_limiter,
        started_at: std::time::Instant::now(),
        per_server: std::sync::Mutex::new(Default::default()),
        global_slots: Arc::new(tokio::sync::Semaphore::new(4)),
        senders: std::sync::Mutex::new(Default::default()),
        cancels: std::sync::Mutex::new(Default::default()),
    }))
}

async fn serve(
    config_path: Option<String>,
    port: Option<u16>,
    host: Option<String>,
    dev: bool,
) -> error::AppResult<()> {
    let mut overrides = AppConfig::default();
    overrides.dev = dev;
    if let Some(port) = port {
        overrides.server.port = port;
    }
    if let Some(host) = host {
        overrides.server.host = host;
    }
    let config = config::load(config_path.as_deref(), overrides)?;
    let ctx = build_ctx(config)?;
    let (host, port) = {
        let config = ctx.config();
        (config.server.host.clone(), config.server.port)
    };
    let app = http::build_router(ctx.clone());
    // SSL 证书到期检测与自动续期后台任务
    tokio::spawn(core::ssl::auto_renew_loop(ctx.clone()));
    let listener = tokio::net::TcpListener::bind((host.as_str(), port))
        .await
        .map_err(|e| AppError::internal(format!("bind {host}:{port} failed: {e}")))?;
    tracing::info!(host = %host, port, dev = %ctx.config().dev, "knoshop listening");
    let display_host = if host == "0.0.0.0" || host == "::" || host.is_empty() {
        "127.0.0.1"
    } else {
        host.as_str()
    };
    let public_url = ctx
        .config()
        .server
        .public_url
        .trim()
        .trim_end_matches('/')
        .to_string();
    let console_url = if public_url.is_empty() {
        format!("http://{display_host}:{port}")
    } else {
        public_url
    };
    println!();
    println!("knoshop 已启动，控制台地址：");
    println!("  {console_url}");
    println!();
    if ctx.config().dev {
        println!("（dev 模式：前端联调可用 pnpm dev，API 代理指向本端口）");
        println!();
    }
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
    )
    .await
    .map_err(|e| AppError::internal(format!("server error: {e}")))?;
    Ok(())
}

async fn install(pack: String, server: String) -> error::AppResult<()> {
    let config = config::load(None, AppConfig::default())?;
    let ctx = build_ctx(config)?;
    let admin = ctx.store.list_servers()?; // 仅确认存储可用
    let _ = admin;
    let user = ctx.store.user_count().map_err(AppError::from)?;
    if user == 0 {
        return Err(AppError::internal(
            "knoshop is not initialized; open the web console first",
        ));
    }
    let users = ctx.store.get_user_by_username("admin")?;
    let actor = users.ok_or_else(|| AppError::internal("admin user not found"))?;
    let job = ctx
        .create_job(
            &actor.id,
            &contracts::CreateJobRequest {
                server_id: server,
                pack_code: pack,
                overrides: Default::default(),
            },
        )
        .await?;
    println!("job {} queued (status={:?})", job.id, job.status);
    Ok(())
}

async fn doctor(config_path: Option<String>) -> error::AppResult<()> {
    let config = config::load(config_path.as_deref(), AppConfig::default())?;
    let mut problems: Vec<String> = Vec::new();
    if !cfg!(target_os = "linux") {
        problems.push("Linux is required for service packs".to_string());
    }
    #[cfg(unix)]
    if users::current_uid() != 0 {
        problems.push("root privileges are required for installation".to_string());
    }
    if !std::path::Path::new("/etc/systemd/system").exists() {
        problems.push("systemd is not available".to_string());
    }
    if !config.storage.data_dir.exists() {
        problems.push(format!(
            "data directory missing: {}",
            config.storage.data_dir.display()
        ));
    }
    let url = format!(
        "{}/actuator/health",
        config.catalog.base_url.trim_end_matches('/')
    );
    let client = reqwest::Client::new();
    match client
        .get(&url)
        .timeout(std::time::Duration::from_millis(
            config.catalog.timeout_ms.max(1),
        ))
        .send()
        .await
    {
        Ok(response) if response.status().is_success() => {}
        Ok(response) => problems.push(format!("catalog health returned {}", response.status())),
        Err(e) => problems.push(format!("catalog unreachable: {e}")),
    }
    if problems.is_empty() {
        println!("doctor: all checks passed");
        return Ok(());
    }
    println!("doctor: problems found");
    for problem in problems {
        println!("  - {problem}");
    }
    std::process::exit(4);
}

fn reset_password() -> error::AppResult<()> {
    let runtime = tokio::runtime::Runtime::new()
        .map_err(|e| AppError::internal(format!("runtime failed: {e}")))?;
    runtime.block_on(async move {
        let config = config::load(None, AppConfig::default())?;
        let ctx = build_ctx(config)?;
        let count = ctx.store.user_count()?;
        if count == 0 {
            return Err(AppError::internal("no admin account found"));
        }
        println!("new password (min 8 chars, 3 of 4 categories): ");
        let password = read_line()?;
        println!("confirm password: ");
        let confirm = read_line()?;
        if password != confirm {
            return Err(AppError::bad_request("confirmation mismatch"));
        }
        crate::security::validate_password(&password)?;
        let admin = ctx
            .store
            .get_user_by_username("admin")?
            .ok_or_else(|| AppError::internal("admin user not found"))?;
        let hash = hash_password(&password)?;
        ctx.store.update_password(&admin.id, &hash)?;
        ctx.store.delete_sessions_for_user(&admin.id)?;
        ctx.store
            .audit(&admin.username, "reset-password", "auth", None)?;
        println!("password updated; all sessions invalidated");
        Ok(())
    })
}

fn read_line() -> error::AppResult<String> {
    let mut buffer = String::new();
    std::io::stdin()
        .read_line(&mut buffer)
        .map_err(|e| AppError::internal(format!("stdin failed: {e}")))?;
    Ok(buffer.trim().to_string())
}

#[cfg(unix)]
mod users {
    pub fn current_uid() -> u32 {
        unsafe { libc_getuid() }
    }
    unsafe fn libc_getuid() -> u32 {
        // 避免 libc 依赖：通过 std 不暴露 uid，这里用 extern "C" 声明
        extern "C" {
            fn getuid() -> u32;
        }
        getuid()
    }
}

#[tokio::main]
async fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();

    let cli = Cli::parse();
    let result = match cli.command {
        Commands::Serve {
            config,
            port,
            host,
            dev,
        } => serve(config, port, host, dev).await,
        Commands::Install {
            pack,
            server,
            yes: _,
        } => install(pack, server).await,
        Commands::Doctor { config } => doctor(config).await,
        Commands::ResetPassword => reset_password(),
        Commands::Version => {
            println!("{VERSION}");
            Ok(())
        }
    };
    if let Err(error) = result {
        eprintln!("knoshop: {error}");
        std::process::exit(1);
    }
}
