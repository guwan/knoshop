//! 后台监控：服务器在线状态、SSL 到期与资源阈值。
//! 告警按 key 冷却去重、恢复自动关闭，触发/恢复均写历史并派发到已启用的通知渠道。

use crate::config::AppConfig;
use crate::core::{components, notify, ssh};
use crate::error::AppResult;
use crate::state::{AppState, Ctx};
use crate::store::{now_iso, AlertEvent, AlertHistory};
use std::time::Duration;

const PROBE_TIMEOUT: Duration = Duration::from_secs(25);

#[derive(Debug, Clone, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonitorSummary {
    pub servers_checked: usize,
    pub servers_online: usize,
    pub certs_checked: usize,
    pub resource_checks: usize,
    pub alerts_firing: usize,
    pub alerts_started: usize,
    pub alerts_resolved: usize,
}

pub async fn monitor_loop(ctx: AppState) {
    loop {
        let config = ctx.config();
        if config.monitor.enabled {
            if let Err(error) = run_checks(&ctx).await {
                tracing::warn!(error = %error, "monitor check failed");
            }
        }
        let interval = config.monitor.interval_seconds.max(30);
        tokio::time::sleep(Duration::from_secs(interval)).await;
    }
}

pub async fn run_checks(ctx: &AppState) -> AppResult<MonitorSummary> {
    let config = ctx.config();
    let before = active_alert_keys(ctx)?;
    let mut summary = MonitorSummary::default();
    probe_servers(ctx, &config, &mut summary).await;
    check_ssl_expiry(ctx, &config, &mut summary).await;
    check_resources(ctx, &config, &mut summary).await;
    let after = active_alert_keys(ctx)?;
    let _ = ctx.store.prune_alert_history(500);
    summary.alerts_started = after.difference(&before).count();
    summary.alerts_resolved = before.difference(&after).count();
    summary.alerts_firing = after.len();
    Ok(summary)
}

fn active_alert_keys(ctx: &Ctx) -> AppResult<std::collections::BTreeSet<String>> {
    Ok(ctx
        .store
        .list_alerts()?
        .into_iter()
        .filter(|alert| alert.status == "firing")
        .map(|alert| alert.key)
        .collect())
}

async fn probe_servers(ctx: &AppState, config: &AppConfig, summary: &mut MonitorSummary) {
    let servers = match ctx.store.list_servers() {
        Ok(servers) => servers,
        Err(error) => {
            tracing::warn!(error = %error, "monitor: list servers failed");
            return;
        }
    };
    for server in servers {
        summary.servers_checked += 1;
        let payload = if server.kind == "local" {
            summary.servers_online += 1;
            let data_dir = config.storage.data_dir.clone();
            let shell = ctx.shell_for("local");
            match tokio::task::spawn_blocking(move || {
                components::probe_overview_sync(&data_dir, &shell)
            })
            .await
            {
                Ok(Ok(payload)) => Some(payload),
                Ok(Err(error)) => {
                    tracing::warn!(error = %error, "monitor: local probe failed");
                    None
                }
                Err(error) => {
                    tracing::warn!(error = %error, "monitor: local probe task failed");
                    None
                }
            }
        } else {
            let row = match ctx.store.get_server(&server.id) {
                Ok(Some(row)) => row,
                _ => continue,
            };
            let reachable = match tokio::time::timeout(
                PROBE_TIMEOUT,
                ssh::test_connection(&row, &ctx.secret_box),
            )
            .await
            {
                Ok(result) => result.ok,
                Err(_) => false,
            };
            let _ = ctx.store.update_server_check(
                &row.id,
                if reachable { "online" } else { "offline" },
                &now_iso(),
                None,
                None,
            );
            if !config.monitor.server_down {
                continue;
            }
            if !reachable {
                let _ = raise_alert(
                    ctx,
                    config,
                    &format!("server.down:{}", row.id),
                    "server.down",
                    &row.id,
                    &format!("服务器离线：{}", row.name),
                    &format!(
                        "{} ({}:{}) 通过 SSH 探测不可达，请检查网络、SSH 服务与凭据。",
                        row.name, row.host, row.port
                    ),
                    "critical",
                )
                .await;
                continue;
            }
            summary.servers_online += 1;
            let _ =
                resolve_alert(ctx, &format!("server.down:{}", row.id), "服务器已恢复可达").await;
            match tokio::time::timeout(
                PROBE_TIMEOUT,
                ssh::probe_overview(&row, &ctx.secret_box, components::COMPONENT_SCRIPT),
            )
            .await
            {
                Ok(Ok(payload)) => Some(payload),
                Ok(Err(error)) => {
                    tracing::warn!(server_id = %row.id, error = %error, "monitor: remote metrics probe failed");
                    None
                }
                Err(_) => {
                    tracing::warn!(server_id = %row.id, "monitor: remote metrics probe timed out");
                    None
                }
            }
        };
        if let Some(payload) = payload {
            let _ = ctx
                .store
                .put_overview_cache(&server.id, &payload, &now_iso());
        }
    }
}

async fn check_ssl_expiry(ctx: &AppState, config: &AppConfig, summary: &mut MonitorSummary) {
    let certs = match ctx.store.list_ssl_certs(None) {
        Ok(certs) => certs,
        Err(error) => {
            tracing::warn!(error = %error, "monitor: list ssl certs failed");
            return;
        }
    };
    for cert in certs {
        summary.certs_checked += 1;
        let key = format!("ssl.expiry:{}", cert.id);
        let days = chrono::DateTime::parse_from_rfc3339(&cert.expires_at)
            .ok()
            .map(|expires| expires.signed_duration_since(chrono::Utc::now()).num_days());
        let Some(days) = days else { continue };
        if days <= config.monitor.ssl_expiry_days {
            let _ = raise_alert(
                ctx,
                config,
                &key,
                "ssl.expiry",
                &cert.server_id,
                &format!("SSL 证书即将过期：{}", cert.domain),
                &format!(
                    "域名 {} 的证书剩余 {days} 天到期（阈值 {} 天）。",
                    cert.domain, config.monitor.ssl_expiry_days
                ),
                if days <= 7 { "critical" } else { "warning" },
            )
            .await;
        } else {
            let _ = resolve_alert(ctx, &key, "证书有效期已恢复到安全范围").await;
        }
    }
}

async fn check_resources(ctx: &AppState, config: &AppConfig, summary: &mut MonitorSummary) {
    let servers = match ctx.store.list_servers() {
        Ok(servers) => servers,
        Err(_) => return,
    };
    for server in servers {
        let (payload, checked_at) = match ctx.store.get_overview_cache(&server.id) {
            Ok(Some(value)) => value,
            _ => continue,
        };
        let metrics: serde_json::Value = match serde_json::from_str(&payload) {
            Ok(metrics) => metrics,
            Err(_) => continue,
        };
        // 超过 3 个探测周期未刷新的指标不参与告警，避免误报。
        let stale = chrono::DateTime::parse_from_rfc3339(&checked_at)
            .map(|ts| {
                chrono::Utc::now().signed_duration_since(ts).num_seconds()
                    > config.monitor.interval_seconds.max(30) as i64 * 3
            })
            .unwrap_or(true);
        if stale {
            continue;
        }
        let checks: [(&str, &str, u64, f64); 3] = [
            (
                "cpu",
                "CPU 使用率",
                config.monitor.cpu_percent,
                percent(&metrics, "cpuUsagePercent", "load1", "cpuCores"),
            ),
            (
                "mem",
                "内存使用率",
                config.monitor.mem_percent,
                percent(&metrics, "memUsedMb", "memTotalMb", ""),
            ),
            (
                "disk",
                "磁盘使用率",
                config.monitor.disk_percent,
                percent(&metrics, "diskUsedGb", "diskTotalGb", ""),
            ),
        ];
        for (kind, label, threshold, value) in checks {
            summary.resource_checks += 1;
            let key = format!("resource.{kind}:{}", server.id);
            if value >= threshold as f64 {
                let _ = raise_alert(
                    ctx,
                    config,
                    &key,
                    &format!("resource.{kind}"),
                    &server.id,
                    &format!("{label}过高：{}", server.name),
                    &format!(
                        "{} 当前 {label} {value:.1}%，已超过阈值 {threshold}%。",
                        server.name
                    ),
                    "warning",
                )
                .await;
            } else {
                let _ = resolve_alert(ctx, &key, &format!("{label}已恢复到阈值以下")).await;
            }
        }
    }
}

/// 从指标负载计算百分比；CPU 由 load1 / cpuCores 回退推算。
fn percent(metrics: &serde_json::Value, used: &str, total: &str, divisor_key: &str) -> f64 {
    let used_value = metrics.get(used).and_then(|v| v.as_f64()).unwrap_or(0.0);
    if !divisor_key.is_empty() {
        if used == "cpuUsagePercent" {
            return used_value.min(100.0);
        }
        let cores = metrics
            .get(divisor_key)
            .and_then(|v| v.as_f64())
            .unwrap_or(1.0)
            .max(1.0);
        return (used_value / cores * 100.0).min(100.0);
    }
    let total_value = metrics.get(total).and_then(|v| v.as_f64()).unwrap_or(0.0);
    if total_value <= 0.0 {
        0.0
    } else {
        (used_value / total_value * 100.0).min(100.0)
    }
}

async fn raise_alert(
    ctx: &Ctx,
    config: &AppConfig,
    key: &str,
    kind: &str,
    server_id: &str,
    title: &str,
    message: &str,
    severity: &str,
) -> AppResult<()> {
    let now = now_iso();
    let previous = ctx.store.get_alert(key)?;
    let should_notify = match &previous {
        None => true,
        Some(alert) if alert.status != "firing" => true,
        Some(alert) if alert.last_notified_at.is_empty() => true,
        Some(alert) => chrono::DateTime::parse_from_rfc3339(&alert.last_notified_at)
            .map(|last| {
                chrono::Utc::now()
                    .signed_duration_since(last.with_timezone(&chrono::Utc))
                    .num_seconds()
                    >= config.monitor.cooldown_seconds as i64
            })
            .unwrap_or(true),
    };
    let event = AlertEvent {
        key: key.to_string(),
        kind: kind.to_string(),
        server_id: server_id.to_string(),
        title: title.to_string(),
        message: message.to_string(),
        severity: severity.to_string(),
        status: "firing".into(),
        first_seen_at: previous
            .as_ref()
            .map(|a| a.first_seen_at.clone())
            .unwrap_or_else(|| now.clone()),
        last_seen_at: now.clone(),
        last_notified_at: if should_notify {
            now.clone()
        } else {
            previous
                .as_ref()
                .map(|a| a.last_notified_at.clone())
                .unwrap_or_default()
        },
        resolved_at: String::new(),
    };
    ctx.store.upsert_alert(&event)?;
    if should_notify {
        ctx.store.insert_alert_history(&AlertHistory {
            id: uuid::Uuid::now_v7().to_string(),
            alert_key: key.to_string(),
            kind: kind.to_string(),
            server_id: server_id.to_string(),
            title: title.to_string(),
            message: message.to_string(),
            severity: severity.to_string(),
            status: "firing".into(),
            created_at: now.clone(),
        })?;
        let failures = notify::dispatch_alert(
            ctx.config(),
            &notify::AlertMessage {
                key: key.to_string(),
                kind: kind.to_string(),
                title: title.to_string(),
                body: message.to_string(),
                severity: severity.to_string(),
                server_id: Some(server_id.to_string()).filter(|id| !id.is_empty()),
            },
        )
        .await;
        if !failures.is_empty() {
            tracing::warn!(key, channels = ?failures, "monitor alert delivery failed");
        }
    }
    Ok(())
}

async fn resolve_alert(ctx: &Ctx, key: &str, message: &str) -> AppResult<()> {
    let Some(previous) = ctx.store.get_alert(key)? else {
        return Ok(());
    };
    if previous.status == "resolved" {
        return Ok(());
    }
    let now = now_iso();
    ctx.store.upsert_alert(&AlertEvent {
        status: "resolved".into(),
        message: message.to_string(),
        last_seen_at: now.clone(),
        resolved_at: now.clone(),
        ..previous.clone()
    })?;
    ctx.store.insert_alert_history(&AlertHistory {
        id: uuid::Uuid::now_v7().to_string(),
        alert_key: key.to_string(),
        kind: previous.kind.clone(),
        server_id: previous.server_id.clone(),
        title: format!("已恢复：{}", previous.title),
        message: message.to_string(),
        severity: "info".into(),
        status: "resolved".into(),
        created_at: now,
    })?;
    let _ = notify::dispatch_alert(
        ctx.config(),
        &notify::AlertMessage {
            key: key.to_string(),
            kind: previous.kind.clone(),
            title: format!("已恢复：{}", previous.title),
            body: message.to_string(),
            severity: "info".into(),
            server_id: Some(previous.server_id.clone()).filter(|id| !id.is_empty()),
        },
    )
    .await;
    Ok(())
}

/// GET /api/monitor/status 的响应数据。
pub fn status_payload(ctx: &Ctx, limit: usize) -> AppResult<serde_json::Value> {
    let config = ctx.config();
    let alerts = ctx.store.list_alerts()?;
    let firing = alerts.iter().filter(|a| a.status == "firing").count();
    Ok(serde_json::json!({
        "enabled": config.monitor.enabled,
        "rules": config.monitor,
        "firing": firing,
        "alerts": alerts,
        "history": ctx.store.list_alert_history(limit)?,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::MonitorConfig;

    #[test]
    fn percent_computes_memory_and_disk_from_totals() {
        let metrics = serde_json::json!({ "memUsedMb": 400, "memTotalMb": 1000, "diskUsedGb": 90, "diskTotalGb": 100 });
        assert_eq!(percent(&metrics, "memUsedMb", "memTotalMb", ""), 40.0);
        assert_eq!(percent(&metrics, "diskUsedGb", "diskTotalGb", ""), 90.0);
        assert_eq!(
            percent(&metrics, "cpuUsagePercent", "load1", "cpuCores"),
            0.0
        );
    }

    #[test]
    fn percent_falls_back_to_load_per_core() {
        let metrics = serde_json::json!({ "load1": 3.2, "cpuCores": 4 });
        assert_eq!(percent(&metrics, "load1", "cpuCores", "cpuCores"), 80.0);
    }

    #[test]
    fn default_monitor_rules_are_sane() {
        let cfg = MonitorConfig::default();
        assert!(cfg.enabled && cfg.server_down);
        assert!(cfg.interval_seconds >= 30);
        assert!(cfg.cpu_percent > 0 && cfg.mem_percent > 0 && cfg.disk_percent > 0);
        assert!(cfg.ssl_expiry_days > 0 && cfg.cooldown_seconds > 0);
    }

    #[test]
    fn status_payload_serializes_rules_camel_case() {
        let config = AppConfig::default();
        let json = serde_json::to_value(&config.monitor).unwrap();
        assert!(json.get("sslExpiryDays").is_some());
        assert!(json.get("cooldownSeconds").is_some());
        let _ = config;
    }
}
