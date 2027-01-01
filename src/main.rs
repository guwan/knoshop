//! knoshop CLI：serve / install / doctor / reset-password / version。

use knoshop_protocol as agent;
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
    /// 环境自检：OS 能力探测、兼容性矩阵标注、目录权限、中台连通
    Doctor {
        #[arg(long, value_name = "PATH")]
        config: Option<String>,
        /// 以 JSON 输出探测结果（供兼容性矩阵 CI 使用）
        #[arg(long)]
        json: bool,
        /// 跳过中台 /actuator/health 连通性检查（离线能力自检）
        #[arg(long)]
        skip_catalog: bool,
    },
    /// 交互式重置管理员密码
    ResetPassword {
        #[arg(long, value_name = "PATH")]
        config: Option<String>,
        /// 要重置的账号名；缺省时列出全部账号供选择
        #[arg(long, value_name = "NAME")]
        user: Option<String>,
    },
    /// 创建 SQLite 一致性备份
    Backup {
        #[arg(long, value_name = "PATH")]
        config: Option<String>,
        /// 备份文件路径；缺省写入 dataDir/backups
        #[arg(long, value_name = "PATH")]
        file: Option<String>,
    },
    /// 从备份恢复 SQLite 数据库（自动留存恢复前快照）
    Restore {
        #[arg(long, value_name = "PATH")]
        config: Option<String>,
        #[arg(long, value_name = "PATH")]
        file: String,
        /// 确认执行恢复（防止误操作）
        #[arg(long)]
        yes: bool,
    },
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
        job_timeouts: std::sync::Mutex::new(Default::default()),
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
    // 启动/升级前自动生成 SQLite 恢复点（保留最近 10 份）
    match ctx.store.auto_backup("pre-start") {
        Ok(Some(info)) => tracing::info!(path = %info.path, "startup database backup created"),
        Ok(None) => {}
        Err(error) => tracing::warn!(error = %error, "startup database backup failed"),
    }
    let (host, port) = {
        let config = ctx.config();
        (config.server.host.clone(), config.server.port)
    };
    let tls = build_tls_acceptor(&ctx.config())?;
    let app = http::build_router(ctx.clone());
    // SSL 证书到期检测与自动续期后台任务
    tokio::spawn(core::ssl::auto_renew_loop(ctx.clone()));
    // 服务器在线 / SSL 到期 / 资源阈值监控与通知
    tokio::spawn(core::monitor::monitor_loop(ctx.clone()));
    // 定期清理超过 30 天的 Git 探测浅克隆与作业临时缓存
    tokio::spawn(core::repo_probe::cache_cleanup_loop(
        ctx.config().storage.data_dir.clone(),
    ));
    let listener = tokio::net::TcpListener::bind((host.as_str(), port))
        .await
        .map_err(|e| AppError::internal(format!("bind {host}:{port} failed: {e}")))?;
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
        let scheme = if tls.is_some() { "https" } else { "http" };
        format!("{scheme}://{display_host}:{port}")
    } else {
        public_url
    };
    println!();
    println!("knoshop 已启动，控制台地址：");
    println!("  {console_url}");
    if tls.is_some()
        && ctx.config().server.tls_cert.trim().is_empty()
        && ctx.config().server.tls_key.trim().is_empty()
    {
        println!("（内置 HTTPS 使用自动生成的自签证书：浏览器首次访问会提示不安全，");
        println!("  点击「高级 → 继续访问」即可；http:// 地址访问会自动 308 跳转到 https；");
        println!("  如需明文 HTTP，可设置 security.allowRemoteWithoutTls=true）");
    }
    println!();
    if ctx.config().dev {
        println!("（dev 模式：前端联调可用 pnpm dev，API 代理指向本端口）");
        println!();
    }
    if tls.is_some() {
        tracing::info!(host = %host, port, "knoshop listening (HTTPS)");
        serve_tls(listener, port, tls.expect("tls"), app).await;
        Ok(())
    } else {
        tracing::info!(host = %host, port, dev = %ctx.config().dev, "knoshop listening");
        axum::serve(
            listener,
            app.into_make_service_with_connect_info::<std::net::SocketAddr>(),
        )
        .await
        .map_err(|e| AppError::internal(format!("server error: {e}")))?;
        Ok(())
    }
}

/// 加载内置 TLS 配置：server.tlsCert/tlsKey 同时非空才启用；证书页签发的
/// fullchain.pem/privkey.pem 可直接复用。两者均未配置时，若监听非回环且
/// 未显式 allowRemoteWithoutTls，自动生成自签证书启用 HTTPS（selfcert）。
fn build_tls_acceptor(config: &AppConfig) -> error::AppResult<Option<tokio_rustls::TlsAcceptor>> {
    use rustls_pki_types::pem::PemObject;
    let mut cert_path = config.server.tls_cert.trim().to_string();
    let mut key_path = config.server.tls_key.trim().to_string();
    if cert_path.is_empty() && key_path.is_empty() {
        let Some((cert, key)) = core::selfcert::ensure_self_signed(config)? else {
            return Ok(None);
        };
        tracing::info!(
            cert = %cert.display(),
            "未配置 TLS 且监听非回环地址：已自动生成自签证书启用内置 HTTPS（浏览器首次访问需点击「继续访问」）"
        );
        cert_path = cert.display().to_string();
        key_path = key.display().to_string();
    }
    if cert_path.is_empty() || key_path.is_empty() {
        return Err(AppError::validation(
            "server.tlsCert 与 server.tlsKey 必须同时配置",
        ));
    }
    let certs: Vec<rustls_pki_types::CertificateDer> =
        rustls_pki_types::CertificateDer::pem_file_iter(&cert_path)
            .map_err(|e| AppError::validation(format!("tlsCert 读取失败 {cert_path}: {e}")))?
            .collect::<Result<_, _>>()
            .map_err(|e| AppError::validation(format!("tlsCert 解析失败: {e}")))?;
    let key = rustls_pki_types::PrivateKeyDer::from_pem_file(&key_path)
        .map_err(|e| AppError::validation(format!("tlsKey 读取失败 {key_path}: {e}")))?;
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let tls_config = rustls::ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| AppError::validation(format!("TLS 协议版本不可用: {e}")))?
        .with_no_client_auth()
        .with_single_cert(certs, key)
        .map_err(|e| AppError::validation(format!("TLS 证书/私钥不匹配: {e}")))?;
    Ok(Some(tokio_rustls::TlsAcceptor::from(Arc::new(tls_config))))
}

/// HTTPS accept 循环：逐请求插入 SecureTransport 标记与 ConnectInfo，
/// WebSocket 升级经 serve_connection_with_upgrades 保持可用（Web Terminal）。
/// 端口上做协议嗅探：首字节为 TLS ClientHello(0x16) 走 HTTPS，否则视为
/// 明文 HTTP 并 308 重定向到同路径的 https 地址。
async fn serve_tls(
    listener: tokio::net::TcpListener,
    port: u16,
    acceptor: tokio_rustls::TlsAcceptor,
    app: axum::Router,
) {
    use hyper_util::rt::TokioExecutor;
    use hyper_util::server::conn::auto::Builder as ConnBuilder;
    loop {
        let (stream, addr) = match listener.accept().await {
            Ok(pair) => pair,
            Err(e) => {
                tracing::warn!(error = %e, "tls accept failed");
                continue;
            }
        };
        let acceptor = acceptor.clone();
        let app = app.clone();
        tokio::spawn(async move {
            // peek 不消费数据：TLS 握手仍会从内核缓冲读到完整 ClientHello
            let mut probe = [0u8; 1];
            if matches!(
                stream.peek(&mut probe).await,
                Ok(n) if n > 0 && probe[0] != 0x16
            ) {
                let _ = redirect_to_https(stream, port).await;
                return;
            }
            let tls_stream = match acceptor.accept(stream).await {
                Ok(value) => hyper_util::rt::TokioIo::new(value),
                Err(e) => {
                    tracing::warn!(%addr, error = %e, "tls handshake failed");
                    return;
                }
            };
            let service = hyper::service::service_fn(
                move |mut req: axum::http::Request<hyper::body::Incoming>| {
                    let app = app.clone();
                    async move {
                        req.extensions_mut().insert(crate::http::SecureTransport);
                        req.extensions_mut()
                            .insert(axum::extract::ConnectInfo(addr));
                        use tower::ServiceExt;
                        app.oneshot(req).await
                    }
                },
            );
            if let Err(e) = ConnBuilder::new(TokioExecutor::new())
                .serve_connection_with_upgrades(tls_stream, service)
                .await
            {
                tracing::warn!(%addr, error = %e, "https connection error");
            }
        });
    }
}

/// 明文 HTTP 打到 TLS 端口：读取请求头（限时）并 308 重定向到等路径的 https 地址。
async fn redirect_to_https(mut stream: tokio::net::TcpStream, port: u16) -> std::io::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let mut head = Vec::new();
    let mut chunk = [0u8; 512];
    let read_head = async {
        loop {
            let n = stream.read(&mut chunk).await?;
            if n == 0 {
                break;
            }
            head.extend_from_slice(&chunk[..n]);
            if head.windows(4).any(|w| w == b"\r\n\r\n") || head.len() > 16 * 1024 {
                break;
            }
        }
        Ok::<(), std::io::Error>(())
    };
    if tokio::time::timeout(std::time::Duration::from_secs(5), read_head)
        .await
        .is_err()
    {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&head);
    let location = https_location(&text, port);
    let resp = format!(
        "HTTP/1.1 308 Permanent Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.shutdown().await?;
    Ok(())
}

/// 从请求头文本解析出 https 跳转地址：保留路径与查询串，Host 剥掉已有
/// 端口后统一接 TLS 监听端口（跳转只会发生在该端口上）。
fn https_location(head: &str, listen_port: u16) -> String {
    let mut host = String::new();
    let mut path = "/";
    for (i, line) in head.lines().enumerate() {
        if i == 0 {
            // GET /path?query HTTP/1.1
            if let Some(p) = line.split_whitespace().nth(1) {
                if p.starts_with('/') {
                    path = p;
                }
            }
        } else if let Some(rest) = strip_header(line, "Host:") {
            let raw = rest.trim();
            // 剥掉已有端口（兼容 IPv6 [::1]:8899 与无端口主机名）
            let bare = if let Some(bracket) = raw.rfind(']') {
                match raw[bracket..].find(':') {
                    Some(rel) => &raw[..bracket + rel],
                    None => raw,
                }
            } else if raw.matches(':').count() == 1 {
                &raw[..raw.find(':').unwrap()]
            } else {
                raw
            };
            host = bare.to_string();
        }
    }
    if host.is_empty() {
        host = "127.0.0.1".to_string();
    }
    format!("https://{host}:{listen_port}{path}")
}

fn strip_header<'a>(line: &'a str, name: &str) -> Option<&'a str> {
    let prefix = line.trim_start();
    if prefix.len() >= name.len() && prefix[..name.len()].eq_ignore_ascii_case(name) {
        Some(&prefix[name.len()..])
    } else {
        None
    }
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
                idempotency_key: None,
            },
        )
        .await?;
    println!("job {} queued (status={:?})", job.id, job.status);
    Ok(())
}

async fn doctor(
    config_path: Option<String>,
    json: bool,
    skip_catalog: bool,
) -> error::AppResult<()> {
    let config = config::load(config_path.as_deref(), AppConfig::default())?;
    let caps = core::capabilities::detect();
    let mut problems = caps.missing_required();
    let mut warnings: Vec<String> = Vec::new();

    if caps.support.status != core::capabilities::SupportStatus::Tested {
        warnings.push(format!(
            "OS {} {} is marked {:?} ({})",
            caps.os.family, caps.os.version, caps.support.status, caps.support.note
        ));
    }
    if caps.systemd && !caps.systemd_running {
        warnings.push(
            "systemd is installed but not running (container/chroot); systemctl actions may fail"
                .to_string(),
        );
    }
    if !caps.root && caps.sudo {
        warnings.push("running as non-root; installation requires passwordless sudo".to_string());
    }
    if !config.storage.data_dir.exists() {
        problems.push(format!(
            "data directory missing: {}",
            config.storage.data_dir.display()
        ));
    }
    if !skip_catalog {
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
    }

    if json {
        let report = serde_json::json!({
            "ok": problems.is_empty(),
            "capabilities": caps,
            "warnings": warnings,
            "problems": problems,
        });
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", caps.format_report());
        for warning in &warnings {
            println!("doctor: warning: {warning}");
        }
        if problems.is_empty() {
            println!("doctor: all checks passed");
            return Ok(());
        }
        println!("doctor: problems found");
        for problem in &problems {
            println!("  - {problem}");
        }
    }
    if !problems.is_empty() {
        std::process::exit(4);
    }
    Ok(())
}

async fn backup(config_path: Option<String>, file: Option<String>) -> error::AppResult<()> {
    let config = config::load(config_path.as_deref(), AppConfig::default())?;
    let ctx = build_ctx(config.clone())?;
    let target = match file {
        Some(path) if !path.trim().is_empty() => std::path::PathBuf::from(path),
        _ => config.storage.data_dir.join(format!(
            "backups/knoshop-cli-{}.db",
            chrono::Utc::now().format("%Y%m%dT%H%M%SZ")
        )),
    };
    let info = ctx.store.backup_to(&target)?;
    println!("{}", serde_json::to_string_pretty(&info)?);
    Ok(())
}

async fn restore(explicit_config: Option<String>, file: String, yes: bool) -> error::AppResult<()> {
    if !yes {
        return Err(AppError::validation(
            "restore requires --yes confirmation; a pre-restore snapshot will be created automatically",
        ));
    }
    let config = config::load(explicit_config.as_deref(), AppConfig::default())?;
    let ctx = build_ctx(config)?;
    let source = std::path::PathBuf::from(&file);
    if !source.is_file() {
        return Err(AppError::not_found(format!(
            "backup file not found: {file}"
        )));
    }
    let info = ctx.store.restore_from(&source)?;
    println!("{}", serde_json::to_string_pretty(&info)?);
    Ok(())
}

async fn reset_password(
    explicit_config: Option<String>,
    target_user: Option<String>,
) -> error::AppResult<()> {
    let config = config::load(explicit_config.as_deref(), AppConfig::default())?;
    println!("data dir: {}", config.storage.data_dir.display());
    let ctx = build_ctx(config.clone())?;
    let mut users = ctx.store.list_users()?;
    if users.is_empty() {
        return Err(AppError::internal(format!(
            "no user account found in data dir {}; if this service has never been initialized, complete first-run setup at the web console instead",
            config.storage.data_dir.display()
        )));
    }
    let target = match target_user {
        Some(name) => users
            .into_iter()
            .find(|user| user.username == name)
            .ok_or_else(|| {
                AppError::not_found(format!(
                    "user '{name}' not found; run without --user to list accounts"
                ))
            })?,
        None => {
            if users.len() == 1 {
                users.remove(0)
            } else {
                println!("found accounts:");
                for (index, user) in users.iter().enumerate() {
                    println!("  {}) {} ({})", index + 1, user.username, user.role);
                }
                print!("select account [1-{}]: ", users.len());
                use std::io::Write as _;
                std::io::stdout().flush()?;
                let pick = read_line()?;
                let index: usize = if pick.is_empty() {
                    1
                } else {
                    pick.parse()
                        .map_err(|_| AppError::bad_request(format!("invalid selection: {pick}")))?
                };
                if index == 0 || index > users.len() {
                    return Err(AppError::bad_request(format!(
                        "selection out of range: {index}"
                    )));
                }
                users.remove(index - 1)
            }
        }
    };
    println!("resetting password for '{}'", target.username);
    println!("new password (min 8 chars, 3 of 4 categories): ");
    let password = read_line()?;
    println!("confirm password: ");
    let confirm = read_line()?;
    if password != confirm {
        return Err(AppError::bad_request("confirmation mismatch"));
    }
    crate::security::validate_password(&password)?;
    let hash = hash_password(&password)?;
    ctx.store.update_password(&target.id, &hash)?;
    ctx.store.delete_sessions_for_user(&target.id)?;
    ctx.store.audit(
        &target.username,
        "reset-password",
        &format!("user/{}", target.id),
        None,
    )?;
    println!("password updated; all sessions invalidated");
    Ok(())
}

fn read_line() -> error::AppResult<String> {
    let mut buffer = String::new();
    std::io::stdin()
        .read_line(&mut buffer)
        .map_err(|e| AppError::internal(format!("stdin failed: {e}")))?;
    Ok(buffer.trim().to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn https_location_keeps_path_and_port() {
        let head = "GET /login?next=/apps HTTP/1.1\r\nHost: 192.168.10.30:8899\r\n\r\n";
        assert_eq!(
            https_location(head, 8899),
            "https://192.168.10.30:8899/login?next=/apps"
        );
    }

    #[test]
    fn https_location_handles_missing_port_and_ipv6() {
        let head = "GET / HTTP/1.1\r\nHost: example.com\r\n\r\n";
        assert_eq!(https_location(head, 8899), "https://example.com:8899/");

        let head6 = "GET /a/b HTTP/1.1\r\nHost: [::1]:8899\r\n\r\n";
        assert_eq!(https_location(head6, 8899), "https://[::1]:8899/a/b");

        let head6_bare = "GET / HTTP/1.1\r\nHost: ::1\r\n\r\n";
        assert_eq!(https_location(head6_bare, 8899), "https://::1:8899/");
    }

    #[test]
    fn https_location_falls_back_without_host() {
        assert_eq!(
            https_location("GET / HTTP/1.1\r\n\r\n", 8899),
            "https://127.0.0.1:8899/"
        );
    }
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
        Commands::Doctor {
            config,
            json,
            skip_catalog,
        } => doctor(config, json, skip_catalog).await,
        Commands::ResetPassword { config, user } => reset_password(config, user).await,
        Commands::Backup { config, file } => backup(config, file).await,
        Commands::Restore { config, file, yes } => restore(config, file, yes).await,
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
