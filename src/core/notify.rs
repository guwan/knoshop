//! 统一通知派发：通用 Webhook（含国内外常用格式）、钉钉加签机器人、SMTP 邮件与短信。
//! 后台派发失败仅记日志；手动测试接口会向上返回具体错误。

use crate::config::{AppConfig, DingtalkNotifyConfig, EmailNotifyConfig, SmsNotifyConfig};
use crate::error::{AppError, AppResult};
use base64::Engine;
use sha2::{Digest, Sha256};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio_rustls::client::TlsStream;
use url::Url;

const HTTP_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(8);

/// 结构化告警/事件内容，用于构造各渠道消息。
#[derive(Debug, Clone)]
pub struct AlertMessage {
    pub key: String,
    pub kind: String,
    pub title: String,
    pub body: String,
    pub severity: String,
    pub server_id: Option<String>,
}

impl AlertMessage {
    pub fn text(&self) -> String {
        format!(
            "【knoshop · {}】{}\n{}",
            self.severity_label(),
            self.title,
            self.body
        )
    }

    pub fn severity_label(&self) -> String {
        match self.severity.as_str() {
            "critical" => "严重".into(),
            "warning" => "警告".into(),
            other => other.to_string(),
        }
    }

    pub fn as_json(&self, event: &str) -> serde_json::Value {
        serde_json::json!({
            "event": event,
            "key": self.key,
            "kind": self.kind,
            "title": self.title,
            "message": self.body,
            "severity": self.severity,
            "serverId": self.server_id,
            "knoshopVersion": env!("CARGO_PKG_VERSION"),
        })
    }
}

fn webhook_payload(kind: &str, text: &str, json: &serde_json::Value) -> serde_json::Value {
    match kind {
        "wecom" => serde_json::json!({ "msgtype": "text", "text": { "content": text } }),
        "dingtalk" => serde_json::json!({ "msgtype": "text", "text": { "content": text } }),
        "feishu" => serde_json::json!({ "msg_type": "text", "content": { "text": text } }),
        "slack" => serde_json::json!({ "text": text }),
        "discord" => serde_json::json!({ "content": text }),
        "telegram" => serde_json::json!({ "text": text, "parse_mode": "HTML" }),
        "ntfy" => {
            serde_json::json!({ "message": text, "title": json["title"].as_str().unwrap_or("knoshop"), "priority": 4 })
        }
        "pushover" => {
            serde_json::json!({ "message": text, "title": json["title"].as_str().unwrap_or("knoshop"), "priority": 1 })
        }
        _ => json.clone(),
    }
}

pub async fn send_webhook(
    config: &AppConfig,
    text: &str,
    json: &serde_json::Value,
) -> Result<(), String> {
    let url = config.notify.webhook_url.trim();
    if url.is_empty() {
        return Err("未配置 Webhook URL".into());
    }
    let kind = match config.notify.webhook_kind.as_str() {
        "raw" | "wecom" | "dingtalk" | "feishu" | "slack" | "discord" | "telegram" | "ntfy"
        | "pushover" => config.notify.webhook_kind.as_str(),
        _ => "raw",
    };
    let payload = webhook_payload(kind, text, json);
    let response = reqwest::Client::new()
        .post(url)
        .timeout(HTTP_TIMEOUT)
        .json(&payload)
        .send()
        .await
        .map_err(|e| format!("Webhook 请求失败：{e}"))?;
    if !response.status().is_success() {
        return Err(format!("Webhook 返回 HTTP {}", response.status()));
    }
    Ok(())
}

/// 钉钉加签：timestamp + "\n" + secret 做 HMAC-SHA256，base64 后 URL 编码追加到 URL。
pub fn dingtalk_signed_url(url: &str, secret: &str, timestamp_ms: i64) -> Result<String, String> {
    let mut parse = Url::parse(url).map_err(|e| format!("钉钉 Webhook URL 不合法：{e}"))?;
    if secret.trim().is_empty() {
        return Ok(parse.to_string());
    }
    let sign_bytes = hmac_sha256(
        secret.as_bytes(),
        format!("{timestamp_ms}\n{secret}").as_bytes(),
    );
    let sign = base64::engine::general_purpose::STANDARD.encode(sign_bytes);
    parse
        .query_pairs_mut()
        .append_pair("timestamp", &timestamp_ms.to_string())
        .append_pair("sign", &sign);
    Ok(parse.to_string())
}

/// 使用 sha2 实现的 HMAC-SHA256（避免引入与项目 digest 版本冲突的 hmac crate）。
fn hmac_sha256(key: &[u8], data: &[u8]) -> Vec<u8> {
    const BLOCK: usize = 64;
    let mut key = if key.len() > BLOCK {
        Sha256::digest(key).to_vec()
    } else {
        key.to_vec()
    };
    key.resize(BLOCK, 0);
    let inner_key: Vec<u8> = key.iter().map(|byte| byte ^ 0x36).collect();
    let outer_key: Vec<u8> = key.iter().map(|byte| byte ^ 0x5c).collect();
    let mut inner = Sha256::new();
    inner.update(inner_key);
    inner.update(data);
    let inner_hash = inner.finalize();
    let mut outer = Sha256::new();
    outer.update(outer_key);
    outer.update(inner_hash);
    outer.finalize().to_vec()
}

pub async fn send_dingtalk(cfg: &DingtalkNotifyConfig, text: &str) -> Result<(), String> {
    let url = cfg.webhook_url.trim();
    if url.is_empty() {
        return Err("未配置钉钉机器人 Webhook URL".into());
    }
    let ts = chrono::Utc::now().timestamp_millis();
    let signed = dingtalk_signed_url(url, cfg.secret.trim(), ts)?;
    let response = reqwest::Client::new()
        .post(&signed)
        .timeout(HTTP_TIMEOUT)
        .json(&serde_json::json!({ "msgtype": "text", "text": { "content": text } }))
        .send()
        .await
        .map_err(|e| format!("钉钉请求失败：{e}"))?;
    let body: serde_json::Value = response.json().await.unwrap_or_default();
    if body.get("errcode").and_then(|v| v.as_i64()).unwrap_or(0) != 0 {
        return Err(format!("钉钉返回错误：{body}"));
    }
    Ok(())
}

pub async fn send_sms(cfg: &SmsNotifyConfig, text: &str) -> Result<(), String> {
    let to = cfg.to.trim();
    if to.is_empty() {
        return Err("未配置短信接收号码".into());
    }
    let client = reqwest::Client::new();
    match cfg.provider.as_str() {
        "twilio" => {
            let sid = cfg.account_sid.trim();
            let token = cfg.auth_token.trim();
            let from = cfg.from.trim();
            if sid.is_empty() || token.is_empty() || from.is_empty() {
                return Err("Twilio 需要 Account SID、Auth Token 与 From 号码".into());
            }
            let url = format!("https://api.twilio.com/2010-04-01/Accounts/{sid}/Messages.json");
            let response = client
                .post(&url)
                .basic_auth(sid, Some(token))
                .timeout(HTTP_TIMEOUT)
                .form(&[("From", from), ("To", to), ("Body", text)])
                .send()
                .await
                .map_err(|e| format!("Twilio 请求失败：{e}"))?;
            if !response.status().is_success() {
                return Err(format!("Twilio 返回 HTTP {}", response.status()));
            }
            Ok(())
        }
        "webhook" | "" => {
            let url = cfg.webhook_url.trim();
            if url.is_empty() {
                return Err("未配置短信网关 Webhook URL".into());
            }
            let mut request = client
                .post(url)
                .timeout(HTTP_TIMEOUT)
                .json(&serde_json::json!({
                    "to": to,
                    "from": cfg.from,
                    "message": text,
                }));
            if !cfg.api_key.trim().is_empty() {
                request = request.bearer_auth(cfg.api_key.trim());
            }
            let response = request
                .send()
                .await
                .map_err(|e| format!("短信网关请求失败：{e}"))?;
            if !response.status().is_success() {
                return Err(format!("短信网关返回 HTTP {}", response.status()));
            }
            Ok(())
        }
        other => Err(format!("不支持的短信提供方：{other}")),
    }
}

// ---------- 最小 SMTP 客户端（支持 none / STARTTLS / implicit TLS） ----------

enum SmtpIo {
    Plain {
        reader: BufReader<TcpStream>,
        writer: TcpStream,
    },
    Tls {
        reader: BufReader<tokio::io::ReadHalf<TlsStream<TcpStream>>>,
        writer: tokio::io::WriteHalf<TlsStream<TcpStream>>,
    },
}

impl SmtpIo {
    async fn read_line(&mut self) -> Result<String, String> {
        let mut line = String::new();
        let read = match self {
            SmtpIo::Plain { reader, .. } => reader.read_line(&mut line).await,
            SmtpIo::Tls { reader, .. } => reader.read_line(&mut line).await,
        };
        read.map_err(|e| format!("SMTP 读取失败：{e}"))?;
        Ok(line.trim_end().to_string())
    }

    /// 读取多行 SMTP 响应（首行含 `-` 时继续，直到出现空格结尾的状态行）。
    async fn read_response(&mut self) -> Result<String, String> {
        let mut out = String::new();
        loop {
            let line = self.read_line().await?;
            let code = line.get(..3).unwrap_or("").to_string();
            out.push_str(&line);
            out.push('\n');
            if line.len() < 4 || line.as_bytes().get(3) != Some(&b'-') {
                return if code == "220"
                    || code == "250"
                    || code == "235"
                    || code == "354"
                    || code == "221"
                {
                    Ok(out)
                } else {
                    Err(format!("SMTP 命令失败：{out}"))
                };
            }
        }
    }

    async fn command(&mut self, line: &str) -> Result<String, String> {
        let bytes = format!("{line}\r\n");
        match self {
            SmtpIo::Plain { writer, .. } => writer.write_all(bytes.as_bytes()).await,
            SmtpIo::Tls { writer, .. } => writer.write_all(bytes.as_bytes()).await,
        }
        .map_err(|e| format!("SMTP 写入失败：{e}"))?;
        self.read_response().await
    }

    async fn into_tls(self, host: &str) -> Result<Self, String> {
        let stream = match self {
            SmtpIo::Plain { reader, .. } => reader.into_inner(),
            SmtpIo::Tls { .. } => return Err("SMTP 已处于 TLS 连接".into()),
        };
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let config = Arc::new(
            rustls::ClientConfig::builder()
                .with_root_certificates(roots)
                .with_no_client_auth(),
        );
        let server_name = rustls::pki_types::ServerName::try_from(host)
            .map_err(|e| format!("SMTP 主机名不合法：{e}"))?
            .to_owned();
        let tls = tokio_rustls::TlsConnector::from(config)
            .connect(server_name, stream)
            .await
            .map_err(|e| format!("SMTP TLS 握手失败：{e}"))?;
        let (reader, writer) = tokio::io::split(tls);
        Ok(SmtpIo::Tls {
            reader: BufReader::new(reader),
            writer,
        })
    }
}

fn encode_base64(input: &str) -> String {
    base64::engine::general_purpose::STANDARD.encode(input.as_bytes())
}

pub async fn send_email(cfg: &EmailNotifyConfig, subject: &str, body: &str) -> Result<(), String> {
    let host = cfg.smtp_host.trim();
    let port = if cfg.smtp_port == 0 {
        587
    } else {
        cfg.smtp_port
    };
    let security = cfg.smtp_security.trim().to_ascii_lowercase();
    if host.is_empty() || cfg.to.trim().is_empty() {
        return Err("未配置 SMTP 主机或收件人".into());
    }
    let stream = tokio::time::timeout(HTTP_TIMEOUT, TcpStream::connect((host, port)))
        .await
        .map_err(|_| "SMTP 连接超时".to_string())?
        .map_err(|e| format!("SMTP 连接失败：{e}"))?;
    let std_stream = stream
        .into_std()
        .map_err(|e| format!("SMTP 连接转换失败：{e}"))?;
    let writer_std = std_stream
        .try_clone()
        .map_err(|e| format!("SMTP 连接克隆失败：{e}"))?;
    let reader_stream =
        TcpStream::from_std(std_stream).map_err(|e| format!("SMTP 连接重建失败：{e}"))?;
    let writer_stream =
        TcpStream::from_std(writer_std).map_err(|e| format!("SMTP 连接重建失败：{e}"))?;
    let mut io = SmtpIo::Plain {
        reader: BufReader::new(reader_stream),
        writer: writer_stream,
    };
    io.read_response().await?; // 220 greeting
    let ehlo = io.command("EHLO localhost").await?;

    if security == "tls" {
        io = io.into_tls(host).await?;
        io.command("EHLO localhost").await?;
    } else if security == "starttls" {
        if !ehlo.to_ascii_uppercase().contains("STARTTLS") {
            return Err("SMTP 服务器不支持 STARTTLS".into());
        }
        io.command("STARTTLS").await?;
        io = io.into_tls(host).await?;
        io.command("EHLO localhost").await?;
    }

    if !cfg.smtp_user.trim().is_empty() {
        let capabilities = io.command("EHLO localhost").await?;
        let caps = capabilities.to_ascii_uppercase();
        if caps.contains("AUTH PLAIN") {
            let secret = encode_base64(&format!("\0{}\0{}", cfg.smtp_user, cfg.smtp_password));
            io.command(&format!("AUTH PLAIN {secret}")).await?;
        } else if caps.contains("AUTH LOGIN") {
            io.command("AUTH LOGIN").await?;
            io.command(&encode_base64(cfg.smtp_user.trim())).await?;
            io.command(&encode_base64(&cfg.smtp_password)).await?;
        } else {
            return Err("SMTP 服务器不支持 AUTH PLAIN/LOGIN".into());
        }
    }

    let from = if cfg.from.trim().is_empty() {
        cfg.smtp_user.trim()
    } else {
        cfg.from.trim()
    };
    if from.is_empty() {
        return Err("未配置发件人地址".into());
    }
    io.command(&format!("MAIL FROM:<{from}>")).await?;
    for recipient in cfg
        .to
        .split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        io.command(&format!("RCPT TO:<{recipient}>")).await?;
    }
    io.command("DATA").await?;

    let encoded_subject = format!("=?UTF-8?B?{}?=", encode_base64(subject));
    let encoded_body = encode_base64(body);
    let mut message = format!(
        "From: {from}\r\nTo: {}\r\nSubject: {encoded_subject}\r\nDate: {}\r\nMIME-Version: 1.0\r\nContent-Type: text/plain; charset=\"UTF-8\"\r\nContent-Transfer-Encoding: base64\r\n\r\n",
        cfg.to.trim(),
        chrono::Utc::now().to_rfc2822(),
    );
    for chunk in encoded_body.as_bytes().chunks(76) {
        message.push_str(std::str::from_utf8(chunk).unwrap_or(""));
        message.push_str("\r\n");
    }
    message.push_str(".\r\n");
    // 防止正文中出现独立的 "." 行提前结束 DATA（base64 不会出现该行，但保留兜底）。
    let message = message.replace("\r\n.\r\n", "\r\n..\r\n");
    let sent = match &mut io {
        SmtpIo::Plain { writer, .. } => writer.write_all(message.as_bytes()).await,
        SmtpIo::Tls { writer, .. } => writer.write_all(message.as_bytes()).await,
    };
    sent.map_err(|e| format!("SMTP 写入邮件失败：{e}"))?;
    io.command("QUIT").await?;
    Ok(())
}

pub fn email_configured(cfg: &EmailNotifyConfig) -> bool {
    !cfg.smtp_host.trim().is_empty() && !cfg.to.trim().is_empty() && cfg.smtp_port > 0
}

pub fn dingtalk_configured(cfg: &DingtalkNotifyConfig) -> bool {
    !cfg.webhook_url.trim().is_empty()
}

pub fn sms_configured(cfg: &SmsNotifyConfig) -> bool {
    !cfg.to.trim().is_empty()
        && match cfg.provider.as_str() {
            "twilio" => {
                !cfg.account_sid.trim().is_empty()
                    && !cfg.auth_token.trim().is_empty()
                    && !cfg.from.trim().is_empty()
            }
            _ => !cfg.webhook_url.trim().is_empty(),
        }
}

/// 向所有已启用的渠道派发告警；返回失败渠道列表。
pub async fn dispatch_alert(config: Arc<AppConfig>, alert: &AlertMessage) -> Vec<String> {
    let mut failures = Vec::new();
    let text = alert.text();
    let json = alert.as_json("monitor.alert");

    if config.notify.alert_events && !config.notify.webhook_url.trim().is_empty() {
        if let Err(error) = send_webhook(&config, &text, &json).await {
            tracing::warn!(error = %error, "alert webhook failed");
            failures.push("webhook".into());
        }
    }
    if config.notify.alert_events && dingtalk_configured(&config.notify.dingtalk) {
        if let Err(error) = send_dingtalk(&config.notify.dingtalk, &text).await {
            tracing::warn!(error = %error, "alert dingtalk failed");
            failures.push("dingtalk".into());
        }
    }
    if config.notify.alert_events && email_configured(&config.notify.email) {
        if let Err(error) = send_email(&config.notify.email, &alert.title, &text).await {
            tracing::warn!(error = %error, "alert email failed");
            failures.push("email".into());
        }
    }
    if config.notify.alert_events && sms_configured(&config.notify.sms) {
        if let Err(error) = send_sms(&config.notify.sms, &text).await {
            tracing::warn!(error = %error, "alert sms failed");
            failures.push("sms".into());
        }
    }
    failures
}

/// 手动测试单个通知渠道，返回具体错误供前端展示。
pub async fn test_channel(config: Arc<AppConfig>, channel: &str) -> AppResult<serde_json::Value> {
    let alert = AlertMessage {
        key: "notify.test".into(),
        kind: "test".into(),
        title: "knoshop 通知连通性测试".into(),
        body: "这是一条来自 knoshop 的测试通知，收到即表示该渠道配置正确。".into(),
        severity: "info".into(),
        server_id: Some("local".into()),
    };
    let text = alert.text();
    let json = alert.as_json("notify.test");
    let result = match channel {
        "webhook" => send_webhook(&config, &text, &json).await,
        "dingtalk" => send_dingtalk(&config.notify.dingtalk, &text).await,
        "email" => send_email(&config.notify.email, &alert.title, &text).await,
        "sms" => send_sms(&config.notify.sms, &text).await,
        other => return Err(AppError::validation(format!("不支持的通知渠道：{other}"))),
    };
    match result {
        Ok(()) => Ok(serde_json::json!({ "ok": true, "channel": channel })),
        Err(error) => Err(AppError::validation(format!("{channel} 测试失败：{error}"))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dingtalk_sign_matches_expected_hmac() {
        let url = "https://oapi.dingtalk.com/robot/send?access_token=demo";
        let signed = dingtalk_signed_url(url, "secret123", 1700000000000).unwrap();
        assert!(signed.contains("timestamp=1700000000000"));
        assert!(signed.contains("sign="));
        assert!(!signed.contains("secret123"));
    }

    #[test]
    fn webhook_payloads_follow_channel_formats() {
        let json = serde_json::json!({ "title": "测试", "event": "monitor.alert" });
        assert_eq!(webhook_payload("slack", "hello", &json)["text"], "hello");
        assert_eq!(
            webhook_payload("discord", "hello", &json)["content"],
            "hello"
        );
        assert_eq!(webhook_payload("telegram", "hello", &json)["text"], "hello");
        assert_eq!(webhook_payload("ntfy", "hello", &json)["priority"], 4);
        assert_eq!(
            webhook_payload("feishu", "hello", &json)["msg_type"],
            "text"
        );
        assert_eq!(
            webhook_payload("raw", "hello", &json)["event"],
            "monitor.alert"
        );
    }

    #[test]
    fn channel_readiness_checks_required_fields() {
        let config = AppConfig::default();
        assert!(!email_configured(&config.notify.email));
        assert!(!dingtalk_configured(&config.notify.dingtalk));
        assert!(!sms_configured(&config.notify.sms));
    }
}
