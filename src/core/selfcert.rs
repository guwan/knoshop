//! 自签 TLS 证书：无 server.tlsCert/tlsKey 配置且监听非回环地址时，
//! 首次启动自动生成自签证书并启用内置 HTTPS，免去远程明文登录限制。
//! 证书落盘 data_dir/tls/，重启复用（指纹稳定）；显式配置 TLS 或
//! security.allowRemoteWithoutTls=true 时跳过（用户自行管理）。

use crate::config::AppConfig;
use crate::error::AppResult;
use std::net::IpAddr;
use std::path::PathBuf;

/// 是否回环监听（仅本机访问，无远程明文风险）。
fn is_loopback_host(host: &str) -> bool {
    matches!(
        host.trim().to_ascii_lowercase().as_str(),
        "127.0.0.1" | "::1" | "localhost"
    )
}

/// 尽力探测本机局域网出口 IP（UDP connect 不发包，仅查路由）。
fn local_lan_ip() -> Option<IpAddr> {
    let sock = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    sock.connect("8.8.8.8:80").ok()?;
    Some(sock.local_addr().ok()?.ip())
}

/// 判断是否需要自动自签 TLS；需要则生成（或复用）证书，返回 (certPath, keyPath)。
/// 返回 None 表示跳过：回环监听 / dev 模式 / 用户显式放弃 TLS。
pub fn ensure_self_signed(config: &AppConfig) -> AppResult<Option<(PathBuf, PathBuf)>> {
    let host = config.server.host.trim();
    if is_loopback_host(host) || config.dev || config.security.allow_remote_without_tls {
        return Ok(None);
    }

    let dir = config.storage.data_dir.join("tls");
    let cert_path = dir.join("self-signed.crt.pem");
    let key_path = dir.join("self-signed.key.pem");
    if cert_path.exists() && key_path.exists() {
        return Ok(Some((cert_path, key_path)));
    }

    let (cert_pem, key_pem) = generate_pem(host)?;
    std::fs::create_dir_all(&dir)?;
    std::fs::write(&cert_path, cert_pem)?;
    std::fs::write(&key_path, key_pem)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&key_path, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(Some((cert_path, key_path)))
}

/// 生成自签 PEM（ECDSA P256，10 年有效期，SAN 覆盖绑定地址/本机回环/局域网出口 IP）。
fn generate_pem(host: &str) -> AppResult<(String, String)> {
    use rcgen::{DnType, KeyPair, SanType};
    use time::{Duration, OffsetDateTime};

    let mut sans: Vec<SanType> = Vec::new();
    let ia5 = rcgen::Ia5String::try_from("localhost")
        .map_err(|e| crate::error::AppError::internal(format!("SAN 名称不合法 localhost: {e}")))?;
    sans.push(SanType::DnsName(ia5));
    let mut ips: Vec<IpAddr> = vec![IpAddr::from([127, 0, 0, 1])];
    if let Ok(ip) = host.parse::<IpAddr>() {
        if !ip.is_unspecified() {
            ips.push(ip);
        }
    }
    if let Some(ip) = local_lan_ip() {
        ips.push(ip);
    }
    ips.sort();
    ips.dedup();
    for ip in ips {
        sans.push(SanType::IpAddress(ip));
    }

    let mut params = rcgen::CertificateParams::default();
    params.subject_alt_names = sans;
    params
        .distinguished_name
        .push(DnType::CommonName, "knoshop");
    let now = OffsetDateTime::now_utc();
    params.not_before = now - Duration::days(1);
    params.not_after = now + Duration::days(3650);

    let key_pair = KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
        .map_err(|e| crate::error::AppError::internal(format!("生成 TLS 私钥失败: {e}")))?;
    let cert = params
        .self_signed(&key_pair)
        .map_err(|e| crate::error::AppError::internal(format!("生成自签证书失败: {e}")))?;
    Ok((cert.pem(), key_pair.serialize_pem()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loopback_host_detection() {
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("::1"));
        assert!(is_loopback_host(" LocalHost "));
        assert!(!is_loopback_host("0.0.0.0"));
        assert!(!is_loopback_host("192.168.10.30"));
        assert!(!is_loopback_host(""));
    }

    #[test]
    fn generates_self_signed_pem() {
        let (cert, key) = generate_pem("0.0.0.0").unwrap();
        assert!(cert.starts_with("-----BEGIN CERTIFICATE-----"));
        assert!(key.starts_with("-----BEGIN PRIVATE KEY-----"));
        // 解码 DER 后断言 SAN(localhost/127.0.0.1) 与 CN(knoshop)
        let der: Vec<u8> = {
            use base64::Engine;
            let body: String = cert.lines().filter(|l| !l.starts_with("-----")).collect();
            base64::engine::general_purpose::STANDARD
                .decode(body)
                .unwrap()
        };
        let text: Vec<u8> = der
            .iter()
            .map(|b| if b.is_ascii() { *b } else { 0 })
            .collect();
        let find = |needle: &[u8]| text.windows(needle.len()).any(|w| w == needle);
        assert!(find(b"knoshop"), "CN 缺失");
        assert!(find(b"localhost"), "DNS SAN 缺失");
        assert!(text.windows(4).any(|w| w == [127, 0, 0, 1]), "IP SAN 缺失");
    }
}
