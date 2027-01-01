//! 统一管理组件：运行时 / 系统服务 / Shell / 系统概况。
//!
//! 所有组件共享同一套契约与作业管道：探测结果经 `::knoshop:result:` 回传并缓存，
//! 安装/卸载/版本切换/服务命令均为白名单动作，参数经校验后以环境变量注入脚本，
//! 杜绝用户输入进入 shell 字符串。

use crate::contracts::{
    ComponentAction, ComponentCategory, ComponentConfigField, ComponentState, ComponentUpdateCheck,
    ConfigOption, JobEvent, JobInfo, JobStatus, ManagedComponent, ServerOverview, StateEvent,
};
use crate::core::agent::{run_agent_local, run_agent_remote};
use crate::core::deploy::server_row_for;
use crate::core::fetcher;
use crate::core::job::{local_fingerprint, CtxSink};
use crate::core::runner::{run_local, RunEnv, RunSink};
use crate::core::ssh;
use crate::error::{AppError, AppResult, CODE_JOB_LOCKED};
use crate::state::Ctx;
use crate::store::{now_iso, ServerRow};
use std::collections::HashMap;
use std::sync::Arc;

pub(crate) const COMPONENT_SCRIPT: &str = include_str!("../../scripts/components/manage.sh");
pub const COMPONENT_PACK_PREFIX: &str = "component:";

/// 组件配置与 nginx 动作全部交由 knoshop-agent 执行（纯 Rust，无 Python heredoc）。
fn component_agent_args(
    key: &str,
    action: ComponentAction,
    params: &HashMap<String, String>,
) -> Option<Vec<String>> {
    if key == "nginx" {
        let args = match action {
            ComponentAction::Probe => vec!["nginx".into(), "probe".into()],
            ComponentAction::Render => vec!["nginx".into(), "render".into()],
            ComponentAction::Configure => vec!["nginx".into(), "configure".into()],
            ComponentAction::Rollback => vec!["nginx".into(), "rollback".into()],
            ComponentAction::ImportSite => vec![
                "nginx".into(),
                "import".into(),
                params.get("KSHOP_PARAM_FILE")?.clone(),
            ],
            ComponentAction::EnableSite => vec![
                "nginx".into(),
                "enable-site".into(),
                params.get("KSHOP_PARAM_SITE")?.clone(),
            ],
            ComponentAction::DisableSite => vec![
                "nginx".into(),
                "disable-site".into(),
                params.get("KSHOP_PARAM_SITE")?.clone(),
            ],
            ComponentAction::DeleteSite => vec![
                "nginx".into(),
                "delete-site".into(),
                params.get("KSHOP_PARAM_SITE")?.clone(),
            ],
            _ => return None,
        };
        return Some(args);
    }
    match action {
        ComponentAction::Render | ComponentAction::Configure | ComponentAction::Rollback => {
            let verb = match action {
                ComponentAction::Render => "render",
                ComponentAction::Configure => "configure",
                _ => "rollback",
            };
            Some(vec![
                "config".into(),
                verb.into(),
                "--key".into(),
                key.into(),
            ])
        }
        _ => None,
    }
}

struct ComponentDef {
    key: &'static str,
    category: ComponentCategory,
    name: &'static str,
    description: &'static str,
    capabilities: &'static [ComponentAction],
    config_schema: Vec<ComponentConfigField>,
}

fn text_field(
    key: &str,
    label: &str,
    required: bool,
    placeholder: Option<&str>,
    help: Option<&str>,
) -> ComponentConfigField {
    ComponentConfigField {
        key: key.into(),
        label: label.into(),
        field_type: "text".into(),
        required,
        options: Vec::new(),
        placeholder: placeholder.map(str::to_string),
        help: help.map(str::to_string),
        default: None,
    }
}

fn select_field(
    key: &str,
    label: &str,
    options: &[(&str, &str)],
    default: &str,
    help: Option<&str>,
) -> ComponentConfigField {
    ComponentConfigField {
        key: key.into(),
        label: label.into(),
        field_type: "select".into(),
        required: true,
        options: options
            .iter()
            .map(|(value, label)| ConfigOption {
                value: (*value).into(),
                label: (*label).into(),
            })
            .collect(),
        placeholder: None,
        help: help.map(str::to_string),
        default: Some(default.into()),
    }
}

fn catalog() -> Vec<ComponentDef> {
    use ComponentAction::*;
    let version = |key: &str| {
        text_field(
            key,
            "版本号",
            true,
            Some("如 22.14.0 / 21"),
            Some("node 使用官方发行版版本号；JDK 使用 Temurin 特性版本（如 21）"),
        )
    };
    vec![
        ComponentDef {
            key: "node",
            category: ComponentCategory::Runtime,
            name: "Node.js",
            description: "官方发行版安装与多版本切换（/opt/knoshop/node）",
            capabilities: &[Probe, Install, Uninstall, SwitchVersion],
            config_schema: vec![version("version")],
        },
        ComponentDef {
            key: "jdk",
            category: ComponentCategory::Runtime,
            name: "JDK / Java",
            description: "Temurin JDK 安装与多版本切换（/opt/knoshop/jdk）",
            capabilities: &[Probe, Install, Uninstall, SwitchVersion],
            config_schema: vec![version("version")],
        },
        ComponentDef {
            key: "python",
            category: ComponentCategory::Runtime,
            name: "Python 3",
            description: "通过系统包管理器安装",
            capabilities: &[Probe, Install, Uninstall],
            config_schema: vec![],
        },
        ComponentDef {
            key: "git",
            category: ComponentCategory::Runtime,
            name: "Git",
            description: "通过系统包管理器安装",
            capabilities: &[Probe, Install, Uninstall],
            config_schema: vec![],
        },
        ComponentDef {
            key: "nginx",
            category: ComponentCategory::Runtime,
            name: "Nginx",
            description: "通过系统包管理器安装",
            capabilities: &[Probe, Install, Uninstall, Start, Stop, Restart],
            config_schema: vec![],
        },
        ComponentDef {
            key: "redis",
            category: ComponentCategory::Runtime,
            name: "Redis",
            description: "通过系统包管理器安装",
            capabilities: &[Probe, Install, Uninstall, Start, Stop, Restart],
            config_schema: vec![],
        },
        ComponentDef {
            key: "mariadb",
            category: ComponentCategory::Runtime,
            name: "MariaDB",
            description: "通过系统包管理器安装",
            capabilities: &[Probe, Install, Uninstall, Start, Stop, Restart],
            config_schema: vec![],
        },
        ComponentDef {
            key: "docker",
            category: ComponentCategory::Runtime,
            name: "Docker",
            description: "通过系统包管理器安装",
            capabilities: &[Probe, Install, Uninstall, Start, Stop, Restart],
            config_schema: vec![],
        },
        ComponentDef {
            key: "journald",
            category: ComponentCategory::Service,
            name: "Journald 日志",
            description: "systemd 日志持久化与保留策略（journald.conf.d drop-in）",
            capabilities: &[Probe, Restart],
            config_schema: vec![],
        },
        ComponentDef {
            key: "ufw",
            category: ComponentCategory::Service,
            name: "UFW 防火墙",
            description: "Ubuntu/Debian 防火墙：放行端口、封禁 IP、启停",
            capabilities: &[Probe, Enable, Disable, Restart, AllowPort, DenyIp],
            config_schema: vec![
                text_field("port", "端口", false, Some("8080"), None),
                text_field("ip", "IP / CIDR", false, Some("192.168.1.10"), None),
            ],
        },
        ComponentDef {
            key: "firewalld",
            category: ComponentCategory::Service,
            name: "firewalld 防火墙",
            description: "RHEL/CentOS 防火墙：放行端口、封禁 IP、启停",
            capabilities: &[Probe, Enable, Disable, Restart, AllowPort, DenyIp],
            config_schema: vec![
                text_field("port", "端口", false, Some("8080"), None),
                text_field("ip", "IP", false, Some("192.168.1.10"), None),
            ],
        },
        ComponentDef {
            key: "fail2ban",
            category: ComponentCategory::Service,
            name: "Fail2Ban",
            description: "防暴力破解：封禁/解封 IP、调整 jail 参数",
            capabilities: &[Probe, Enable, Disable, Restart, BanIp, UnbanIp, SetOption],
            config_schema: vec![
                text_field("ip", "IP", false, Some("1.2.3.4"), None),
                text_field("jail", "Jail", false, Some("sshd"), Some("默认 sshd")),
                select_field(
                    "option",
                    "参数",
                    &[
                        ("bantime", "bantime（封禁秒数）"),
                        ("maxretry", "maxretry（最大重试）"),
                        ("findtime", "findtime（统计窗口）"),
                    ],
                    "bantime",
                    None,
                ),
                text_field("value", "参数值", false, Some("3600"), None),
            ],
        },
        ComponentDef {
            key: "shell",
            category: ComponentCategory::Shell,
            name: "默认 Shell",
            description: "管理组件作业使用的解释器；fish 自动回退 sh",
            capabilities: &[Probe, Select],
            config_schema: vec![select_field(
                "shell",
                "解释器",
                &[
                    ("bash", "bash（默认）"),
                    ("sh", "sh"),
                    ("dash", "dash"),
                    ("zsh", "zsh"),
                    ("fish", "fish（回退 sh 执行作业脚本）"),
                ],
                "bash",
                Some("内置服务包与应用部署脚本固定使用 bash，避免脚本语法不兼容"),
            )],
        },
        ComponentDef {
            key: "system",
            category: ComponentCategory::Service,
            name: "系统概况",
            description: "CPU 负载、内存、磁盘、运行时长等指标",
            capabilities: &[Probe],
            config_schema: vec![],
        },
    ]
}

fn find_def(key: &str) -> Option<ComponentDef> {
    catalog().into_iter().find(|def| def.key == key)
}

pub fn is_valid_component(key: &str) -> bool {
    find_def(key).is_some()
}

pub fn is_valid_action(key: &str, action: ComponentAction) -> bool {
    use ComponentAction::*;
    // v2 通用配置动作：所有组件都可预览/应用/回滚
    if matches!(action, Configure | Render | Rollback) {
        return find_def(key).is_some();
    }
    if matches!(action, Versions | Use | DefaultVersion | RemoveVersion) {
        return matches!(key, "node" | "jdk");
    }
    if matches!(action, EnableSite | DisableSite | DeleteSite | ImportSite) {
        return key == "nginx";
    }
    find_def(key)
        .map(|def| def.capabilities.contains(&action))
        .unwrap_or(false)
}

fn valid_version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '+' | '_'))
}

fn valid_ip(value: &str, allow_cidr: bool) -> bool {
    let (addr, prefix) = match value.split_once('/') {
        Some((addr, prefix)) if allow_cidr => {
            let max = if addr.contains(':') { 128 } else { 32 };
            match prefix.parse::<u8>() {
                Ok(p) if p as u32 <= max => (addr, true),
                _ => return false,
            }
        }
        Some(_) => return false,
        None => (value, false),
    };
    let _ = prefix;
    addr.parse::<std::net::IpAddr>().is_ok()
}

/// 动作参数白名单校验；返回用于脚本环境变量的规范化参数。
pub fn validate_params(
    key: &str,
    action: ComponentAction,
    raw: &HashMap<String, String>,
) -> AppResult<HashMap<String, String>> {
    use ComponentAction::*;
    let mut out = HashMap::new();
    let put = |out: &mut HashMap<String, String>, k: &str, v: String| {
        out.insert(k.to_string(), v);
    };
    match action {
        Install | SwitchVersion => {
            // 仅官方发行版安装（node/jdk）需要版本号；包管理器组件忽略该参数。
            if matches!(key, "node" | "jdk") {
                let version = raw.get("version").map(String::as_str).unwrap_or("");
                if !valid_version(version) {
                    return Err(AppError::validation("version 格式不合法"));
                }
                put(&mut out, "version", version.to_string());
            }
        }
        AllowPort => {
            let port = raw.get("port").map(String::as_str).unwrap_or("");
            match port.parse::<u16>() {
                Ok(port) if port > 0 => put(&mut out, "port", port.to_string()),
                _ => return Err(AppError::validation("port 必须是 1..65535")),
            }
        }
        DenyIp | BanIp | UnbanIp => {
            let ip = raw.get("ip").map(String::as_str).unwrap_or("");
            let allow_cidr = action == DenyIp;
            if !valid_ip(ip, allow_cidr) {
                return Err(AppError::validation("ip 格式不合法"));
            }
            put(&mut out, "ip", ip.to_string());
            if matches!(action, BanIp | UnbanIp) {
                let jail = raw.get("jail").map(String::as_str).unwrap_or("sshd");
                if jail.is_empty()
                    || jail.len() > 64
                    || !jail
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
                {
                    return Err(AppError::validation("jail 格式不合法"));
                }
                put(&mut out, "jail", jail.to_string());
            }
        }
        SetOption => {
            let option = raw.get("option").map(String::as_str).unwrap_or("");
            if !matches!(option, "bantime" | "maxretry" | "findtime") {
                return Err(AppError::validation(
                    "option 只允许 bantime/maxretry/findtime",
                ));
            }
            let value = raw.get("value").map(String::as_str).unwrap_or("");
            if value.is_empty() || value.len() > 12 || !value.chars().all(|c| c.is_ascii_digit()) {
                return Err(AppError::validation("value 必须是数字"));
            }
            put(&mut out, "option", option.to_string());
            put(&mut out, "value", value.to_string());
        }
        Select if key == "shell" => {
            let shell = raw.get("shell").map(String::as_str).unwrap_or("");
            if !matches!(shell, "bash" | "sh" | "dash" | "zsh" | "fish") {
                return Err(AppError::validation("shell 只允许 bash/sh/dash/zsh/fish"));
            }
            put(&mut out, "shell", shell.to_string());
        }
        // 组件契约 v2：配置类动作由 schema 校验文档本身，这里只校验附加参数
        Rollback => {
            let id = raw.get("historyId").map(String::as_str).unwrap_or("");
            if id.is_empty()
                || id.len() > 64
                || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
            {
                return Err(AppError::validation("historyId 格式不合法"));
            }
            put(&mut out, "historyId", id.to_string());
        }
        Use | DefaultVersion | RemoveVersion => {
            let version = raw.get("version").map(String::as_str).unwrap_or("");
            if !valid_version(version) {
                return Err(AppError::validation("version 格式不合法"));
            }
            put(&mut out, "version", version.to_string());
        }
        EnableSite | DisableSite | DeleteSite => {
            let site = raw.get("site").map(String::as_str).unwrap_or("");
            if site.is_empty()
                || site.len() > 64
                || !site
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_'))
            {
                return Err(AppError::validation("site 格式不合法"));
            }
            put(&mut out, "site", site.to_string());
        }
        ImportSite => {
            // 仅允许导入文件名（nginx 配置目录内的 basename），禁止路径穿越
            let file = raw.get("file").map(String::as_str).unwrap_or("");
            if file.is_empty()
                || file.len() > 128
                || file.starts_with('.')
                || !file
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
                || file.contains("..")
            {
                return Err(AppError::validation("file 格式不合法"));
            }
            put(&mut out, "file", file.to_string());
        }
        _ => {}
    }
    Ok(out)
}

/// 配置表单提交校验：只接受 schema 声明的字段与选项，防止任意键落库。
pub fn validate_config(
    key: &str,
    raw: &HashMap<String, String>,
) -> AppResult<HashMap<String, String>> {
    let def = find_def(key).ok_or_else(|| AppError::not_found("component not found"))?;
    let mut out = HashMap::new();
    for field in &def.config_schema {
        if let Some(value) = raw.get(&field.key) {
            if value.len() > 256 {
                return Err(AppError::validation(format!(
                    "{} 长度超过 256",
                    field.label
                )));
            }
            if !field.options.is_empty()
                && !field.options.iter().any(|option| option.value == *value)
            {
                return Err(AppError::validation(format!("{} 选项不合法", field.label)));
            }
            if field.field_type == "number" && !value.chars().all(|c| c.is_ascii_digit()) {
                return Err(AppError::validation(format!("{} 必须是数字", field.label)));
            }
            out.insert(field.key.clone(), value.clone());
        }
    }
    Ok(out)
}

/// nginx 结构化站点模型（doc/组件契约v2.md §1.4）。
fn nginx_schema_v2() -> crate::contracts::ComponentSchemaV2 {
    use crate::contracts::{
        ComponentSchemaV2, ConfigOption, FieldValidator, SchemaField, SchemaGroup, VisibleWhen,
    };
    let site_fields = vec![
        SchemaField {
            key: "name".to_string(),
            label: "站点名".to_string(),
            field_type: "slug".to_string(),
            required: true,
            help: Some("生成 knoshop-<name> 文件名，只允许小写字母、数字和连字符".to_string()),
            ..Default::default()
        },
        SchemaField {
            key: "domain".to_string(),
            label: "域名".to_string(),
            field_type: "domain".to_string(),
            required: true,
            ..Default::default()
        },
        SchemaField {
            key: "listen".to_string(),
            label: "监听端口".to_string(),
            field_type: "ports".to_string(),
            default: Some(serde_json::json!([80, 443])),
            item: Some(Box::new(SchemaField {
                field_type: "port".to_string(),
                ..Default::default()
            })),
            ..Default::default()
        },
        SchemaField {
            key: "root".to_string(),
            label: "网站根目录".to_string(),
            field_type: "path".to_string(),
            visible_when: Some(VisibleWhen {
                field: "mode".to_string(),
                equals: Some(serde_json::json!("static")),
            }),
            ..Default::default()
        },
        SchemaField {
            key: "index".to_string(),
            label: "默认首页".to_string(),
            field_type: "string".to_string(),
            default: Some(serde_json::json!("index.html")),
            ..Default::default()
        },
        SchemaField {
            key: "mode".to_string(),
            label: "站点类型".to_string(),
            field_type: "select".to_string(),
            required: true,
            default: Some(serde_json::json!("static")),
            options: vec![
                ConfigOption {
                    value: "static".to_string(),
                    label: "静态站点".to_string(),
                },
                ConfigOption {
                    value: "proxy".to_string(),
                    label: "反向代理".to_string(),
                },
                ConfigOption {
                    value: "mixed".to_string(),
                    label: "静态 + 代理混合".to_string(),
                },
            ],
            ..Default::default()
        },
        SchemaField {
            key: "upstreams".to_string(),
            label: "proxy_pass 地址".to_string(),
            field_type: "upstreamList".to_string(),
            visible_when: Some(VisibleWhen {
                field: "mode".to_string(),
                equals: Some(serde_json::json!("proxy")),
            }),
            item: Some(Box::new(SchemaField {
                field_type: "string".to_string(),
                ..Default::default()
            })),
            ..Default::default()
        },
        SchemaField {
            key: "locations".to_string(),
            label: "路由规则".to_string(),
            field_type: "list".to_string(),
            help: Some("同一 server 内混合部署：静态前台 + /api 等代理转发".to_string()),
            item: Some(Box::new(SchemaField {
                field_type: "struct".to_string(),
                fields: vec![
                    SchemaField {
                        key: "path".to_string(),
                        label: "匹配路径".to_string(),
                        field_type: "string".to_string(),
                        required: true,
                        help: Some("如 / 或 /api".to_string()),
                        ..Default::default()
                    },
                    SchemaField {
                        key: "type".to_string(),
                        label: "类型".to_string(),
                        field_type: "select".to_string(),
                        default: Some(serde_json::json!("proxy")),
                        options: vec![
                            ConfigOption {
                                value: "static".to_string(),
                                label: "静态资源".to_string(),
                            },
                            ConfigOption {
                                value: "proxy".to_string(),
                                label: "反向代理".to_string(),
                            },
                        ],
                        ..Default::default()
                    },
                    SchemaField {
                        key: "proxyPass".to_string(),
                        label: "代理地址".to_string(),
                        field_type: "string".to_string(),
                        help: Some("如 http://127.0.0.1:8080，可带后缀路径".to_string()),
                        ..Default::default()
                    },
                    SchemaField {
                        key: "root".to_string(),
                        label: "资源目录".to_string(),
                        field_type: "string".to_string(),
                        ..Default::default()
                    },
                    SchemaField {
                        key: "alias".to_string(),
                        label: "别名目录".to_string(),
                        field_type: "string".to_string(),
                        ..Default::default()
                    },
                    SchemaField {
                        key: "index".to_string(),
                        label: "首页".to_string(),
                        field_type: "string".to_string(),
                        ..Default::default()
                    },
                    SchemaField {
                        key: "tryFiles".to_string(),
                        label: "try_files".to_string(),
                        field_type: "string".to_string(),
                        help: Some("如 $uri $uri/index.html /index.html".to_string()),
                        ..Default::default()
                    },
                    SchemaField {
                        key: "headers".to_string(),
                        label: "自定义 Header".to_string(),
                        field_type: "keyvalue".to_string(),
                        ..Default::default()
                    },
                    SchemaField {
                        key: "extra".to_string(),
                        label: "附加指令".to_string(),
                        field_type: "textarea".to_string(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            })),
            ..Default::default()
        },
        SchemaField {
            key: "clientMaxBodySize".to_string(),
            label: "上传大小上限".to_string(),
            field_type: "size".to_string(),
            default: Some(serde_json::json!("10m")),
            ..Default::default()
        },
        SchemaField {
            key: "sslCertId".to_string(),
            label: "SSL 证书".to_string(),
            field_type: "string".to_string(),
            help: Some("来自 SSL 证书管理页的证书记录 ID".to_string()),
            ..Default::default()
        },
        SchemaField {
            key: "sslOnly".to_string(),
            label: "强制 HTTPS".to_string(),
            field_type: "boolean".to_string(),
            default: Some(serde_json::json!(true)),
            ..Default::default()
        },
        SchemaField {
            key: "headers".to_string(),
            label: "自定义 Header".to_string(),
            field_type: "keyvalue".to_string(),
            ..Default::default()
        },
        SchemaField {
            key: "extra".to_string(),
            label: "高级指令".to_string(),
            field_type: "textarea".to_string(),
            help: Some("原样写入 server 块，需自行保证语法".to_string()),
            ..Default::default()
        },
        SchemaField {
            key: "enabled".to_string(),
            label: "启用站点".to_string(),
            field_type: "boolean".to_string(),
            default: Some(serde_json::json!(true)),
            ..Default::default()
        },
        SchemaField {
            key: "importSource".to_string(),
            label: "导入来源文件".to_string(),
            field_type: "string".to_string(),
            help: Some("从外部 nginx 配置文件导入时保留，应用配置后原文件将被备份接管".to_string()),
            ..Default::default()
        },
        SchemaField {
            key: "ssl".to_string(),
            label: "是否启用 SSL（只读标记）".to_string(),
            field_type: "boolean".to_string(),
            ..Default::default()
        },
    ];
    ComponentSchemaV2 {
        schema_version: 2,
        groups: vec![
            SchemaGroup {
                key: "general".to_string(),
                label: "全局参数".to_string(),
                item_key: None,
            },
            SchemaGroup {
                key: "sites".to_string(),
                label: "站点管理".to_string(),
                item_key: Some("name".to_string()),
            },
        ],
        fields: vec![
            SchemaField {
                key: "workerProcesses".to_string(),
                label: "Worker 进程数".to_string(),
                field_type: "string".to_string(),
                default: Some(serde_json::json!("auto")),
                help: Some("auto 或数字".to_string()),
                ..Default::default()
            },
            SchemaField {
                key: "sites".to_string(),
                label: "站点列表".to_string(),
                field_type: "list".to_string(),
                item: Some(Box::new(SchemaField {
                    field_type: "struct".to_string(),
                    fields: site_fields,
                    ..Default::default()
                })),
                validators: vec![FieldValidator {
                    kind: "unique".to_string(),
                    value: Some(serde_json::Value::String("name".to_string())),
                }],
                ..Default::default()
            },
            SchemaField {
                key: "importSources".to_string(),
                label: "待接管配置文件".to_string(),
                field_type: "list".to_string(),
                item: Some(Box::new(SchemaField {
                    field_type: "string".to_string(),
                    ..Default::default()
                })),
                help: Some(
                    "导入外部站点时记录原始配置文件路径，应用配置后自动备份并移除".to_string(),
                ),
                ..Default::default()
            },
        ],
    }
}

/// v2 schema：journald 日志策略（SOP §8 示范组件：仅 schema + adapter，无专用 UI）。
fn journald_schema_v2() -> crate::contracts::ComponentSchemaV2 {
    use crate::contracts::{ComponentSchemaV2, ConfigOption, SchemaField, SchemaGroup};
    ComponentSchemaV2 {
        schema_version: 2,
        groups: vec![SchemaGroup {
            key: "general".to_string(),
            label: "日志策略".to_string(),
            item_key: None,
        }],
        fields: vec![
            SchemaField {
                key: "storage".to_string(),
                label: "存储模式".to_string(),
                field_type: "select".to_string(),
                required: true,
                default: Some(serde_json::json!("auto")),
                options: vec![
                    ConfigOption {
                        value: "auto".to_string(),
                        label: "自动（跟随系统）".to_string(),
                    },
                    ConfigOption {
                        value: "persistent".to_string(),
                        label: "持久化（重启保留）".to_string(),
                    },
                    ConfigOption {
                        value: "volatile".to_string(),
                        label: "仅内存（重启丢失）".to_string(),
                    },
                ],
                ..Default::default()
            },
            SchemaField {
                key: "compress".to_string(),
                label: "压缩历史日志".to_string(),
                field_type: "boolean".to_string(),
                default: Some(serde_json::json!(true)),
                ..Default::default()
            },
            SchemaField {
                key: "forwardToSyslog".to_string(),
                label: "转发到 syslog".to_string(),
                field_type: "boolean".to_string(),
                default: Some(serde_json::json!(true)),
                ..Default::default()
            },
            SchemaField {
                key: "maxUse".to_string(),
                label: "日志占用上限".to_string(),
                field_type: "size".to_string(),
                default: Some(serde_json::json!("1G")),
                help: Some("如 1G / 500M；留空使用系统默认".to_string()),
                ..Default::default()
            },
            SchemaField {
                key: "keepDays".to_string(),
                label: "保留天数".to_string(),
                field_type: "number".to_string(),
                default: Some(serde_json::json!(30)),
                help: Some("0 表示不限制".to_string()),
                validators: vec![crate::contracts::FieldValidator {
                    kind: "min".to_string(),
                    value: Some(serde_json::json!(0)),
                }],
                ..Default::default()
            },
        ],
    }
}

/// v2 schema：由 v1 声明映射而来；node/jdk 额外声明 defaultVersion 供多版本管理消费。
pub fn schema_v2_for(key: &str) -> crate::contracts::ComponentSchemaV2 {
    if key == "nginx" {
        return nginx_schema_v2();
    }
    if key == "journald" {
        return journald_schema_v2();
    }
    use crate::contracts::{ComponentSchemaV2, SchemaField, SchemaGroup};
    let def = find_def(key);
    let mut fields: Vec<SchemaField> = def
        .as_ref()
        .map(|def| {
            def.config_schema
                .iter()
                .map(|field| SchemaField {
                    key: field.key.clone(),
                    label: field.label.clone(),
                    field_type: if field.field_type == "select" {
                        "select".to_string()
                    } else {
                        "string".to_string()
                    },
                    required: field.required,
                    default: field
                        .default
                        .as_ref()
                        .map(|v| serde_json::Value::String(v.clone())),
                    options: field.options.clone(),
                    help: field.help.clone(),
                    ..Default::default()
                })
                .collect()
        })
        .unwrap_or_default();
    if matches!(key, "node" | "jdk") && !fields.iter().any(|field| field.key == "defaultVersion") {
        let is_jdk = key == "jdk";
        let validators = if is_jdk {
            vec![crate::contracts::FieldValidator {
                kind: "pattern".to_string(),
                value: Some(serde_json::Value::String("^\\d+$".to_string())),
            }]
        } else {
            Vec::new()
        };
        fields.push(SchemaField {
            key: "defaultVersion".to_string(),
            label: if is_jdk {
                "默认 JDK 版本"
            } else {
                "默认 Node 版本"
            }
            .to_string(),
            field_type: "string".to_string(),
            help: Some(format!(
                "未指定版本时使用的 {} 版本；由多版本管理使用",
                if is_jdk { "JDK 特性" } else { "Node" }
            )),
            validators,
            ..Default::default()
        });
    }
    ComponentSchemaV2 {
        schema_version: 2,
        groups: vec![SchemaGroup {
            key: "general".to_string(),
            label: "通用参数".to_string(),
            item_key: None,
        }],
        fields,
    }
}

/// v2 配置文档校验：未知字段拒绝、必填/类型/枚举/校验器逐字段检查（路径精确到 sites[2].key）。
pub fn validate_config_v2(
    key: &str,
    config: &crate::contracts::ComponentConfigV2,
) -> AppResult<()> {
    validate_config_v2_with(&schema_v2_for(key), config)
}

/// 使用调用方指定的 schema 校验（目录 schema 优先，回退内置）。
pub fn validate_config_v2_with(
    schema: &crate::contracts::ComponentSchemaV2,
    config: &crate::contracts::ComponentConfigV2,
) -> AppResult<()> {
    if config.schema_version != 2 {
        return Err(AppError::validation("schemaVersion 必须为 2"));
    }
    validate_fields_v2(&schema.fields, &config.values, "")
}

fn validate_fields_v2(
    fields: &[crate::contracts::SchemaField],
    values: &serde_json::Map<String, serde_json::Value>,
    prefix: &str,
) -> AppResult<()> {
    for name in values.keys() {
        if !fields.iter().any(|field| field.key == *name) {
            return Err(AppError::validation(format!(
                "{}{} 是未知字段",
                prefix, name
            )));
        }
    }
    for field in fields {
        let path = format!("{}{}", prefix, field.key);
        let Some(value) = values.get(&field.key) else {
            if field.required {
                return Err(AppError::validation(format!("{path} 为必填字段")));
            }
            continue;
        };
        validate_field_v2(field, value, &path)?;
    }
    Ok(())
}

fn numeric_i64(value: &serde_json::Value) -> Option<i64> {
    value
        .as_i64()
        .or_else(|| value.as_str().and_then(|text| text.parse::<i64>().ok()))
}

fn valid_slug(value: &str) -> bool {
    let mut chars = value.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    (first.is_ascii_lowercase() || first.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
}

fn valid_domain(value: &str) -> bool {
    // nginx 默认 catch-all 站点与本机域名
    if matches!(value, "_" | "*" | "localhost") {
        return true;
    }
    let labels: Vec<&str> = value.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|label| {
            !label.is_empty()
                && label.len() <= 63
                && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
                && !label.starts_with('-')
                && !label.ends_with('-')
        })
}

fn valid_size(value: &str) -> bool {
    let split = value.find(|c: char| !c.is_ascii_digit());
    match split {
        None => !value.is_empty(),
        Some(index) => {
            index > 0
                && index + 1 == value.len()
                && matches!(
                    value.as_bytes()[index],
                    b'k' | b'K' | b'm' | b'M' | b'g' | b'G'
                )
        }
    }
}

fn valid_path(value: &str) -> bool {
    value.starts_with('/') && !value.contains('\0') && value.split('/').all(|part| part != "..")
}

fn valid_upstream(value: &str) -> bool {
    if value.starts_with("unix:") {
        return value.len() > 5;
    }
    let Some(rest) = value.strip_prefix("http://") else {
        return false;
    };
    let (host, port) = rest.rsplit_once(':').unwrap_or((rest, ""));
    !host.is_empty() && port.parse::<u16>().is_ok_and(|port| port > 0)
}

fn validate_field_v2(
    field: &crate::contracts::SchemaField,
    value: &serde_json::Value,
    path: &str,
) -> AppResult<()> {
    let type_ok = match field.field_type.as_str() {
        "string" | "slug" | "domain" | "size" | "path" | "fileContent" | "textarea" => {
            value.is_string()
        }
        "number" | "port" => {
            value.is_number()
                || (value.is_string() && value.as_str().is_some_and(|s| s.parse::<i64>().is_ok()))
        }
        "boolean" => value.is_boolean(),
        "select" => value.is_string(),
        "ports" | "upstreamList" | "list" => value.is_array(),
        "struct" | "keyvalue" => value.is_object(),
        _ => {
            return Err(AppError::validation(format!(
                "{path} 字段类型 {} 未实现",
                field.field_type
            )))
        }
    };
    if !type_ok {
        return Err(AppError::validation(format!(
            "{path} 类型不匹配（期望 {}）",
            field.field_type
        )));
    }
    if let Some(text) = value.as_str() {
        let format_ok = match field.field_type.as_str() {
            "slug" => valid_slug(text),
            "domain" => valid_domain(text),
            "size" => valid_size(text),
            "path" => valid_path(text),
            _ => true,
        };
        if !format_ok {
            return Err(AppError::validation(format!("{path} 格式不合法")));
        }
    }
    if field.field_type == "ports" {
        if let Some(array) = value.as_array() {
            for (index, port) in array.iter().enumerate() {
                if !numeric_i64(port).is_some_and(|port| (1..=65535).contains(&port)) {
                    return Err(AppError::validation(format!("{path}[{index}] 端口不合法")));
                }
            }
        }
    }
    if field.field_type == "upstreamList" {
        if let Some(array) = value.as_array() {
            for (index, upstream) in array.iter().enumerate() {
                if !upstream.as_str().is_some_and(valid_upstream) {
                    return Err(AppError::validation(format!("{path}[{index}] 地址不合法")));
                }
            }
        }
    }
    if field.field_type == "select"
        && !field.options.is_empty()
        && !field
            .options
            .iter()
            .any(|option| option.value == value.as_str().unwrap_or(""))
    {
        return Err(AppError::validation(format!("{path} 选项不合法")));
    }
    for validator in &field.validators {
        let rejected = match validator.kind.as_str() {
            "pattern" => validator
                .value
                .as_ref()
                .and_then(serde_json::Value::as_str)
                .filter(|pattern| *pattern == "^\\d+$")
                .is_some_and(|_| {
                    !value
                        .as_str()
                        .unwrap_or("")
                        .chars()
                        .all(|c| c.is_ascii_digit())
                }),
            "min" => validator
                .value
                .as_ref()
                .and_then(serde_json::Value::as_i64)
                .is_some_and(|min| numeric_i64(value).unwrap_or(i64::MAX) < min),
            "max" => validator
                .value
                .as_ref()
                .and_then(serde_json::Value::as_i64)
                .is_some_and(|max| numeric_i64(value).unwrap_or(i64::MIN) > max),
            "portRange" => !numeric_i64(value).is_some_and(|port| (1..=65535).contains(&port)),
            "enum" => validator
                .value
                .as_ref()
                .and_then(|value| value.as_array())
                .is_some_and(|allowed| !allowed.contains(value)),
            "unique" => {
                let key = validator
                    .value
                    .as_ref()
                    .and_then(|value| value.as_str())
                    .unwrap_or("");
                if key.is_empty() {
                    false
                } else {
                    let mut seen: Vec<&str> = Vec::new();
                    value
                        .as_array()
                        .map(|array| {
                            array
                                .iter()
                                .filter_map(|item| item.get(key))
                                .filter_map(|item| item.as_str())
                                .any(|item| {
                                    if seen.contains(&item) {
                                        true
                                    } else {
                                        seen.push(item);
                                        false
                                    }
                                })
                        })
                        .unwrap_or(false)
                }
            }
            _ => false,
        };
        if rejected {
            return Err(AppError::validation(format!(
                "{path} 不满足校验规则 {}",
                validator.kind
            )));
        }
    }
    let nested_fields = if let Some(item) = field.item.as_deref() {
        if !item.fields.is_empty() {
            Some(item.fields.as_slice())
        } else if !field.fields.is_empty() {
            Some(field.fields.as_slice())
        } else {
            None
        }
    } else if !field.fields.is_empty() {
        Some(field.fields.as_slice())
    } else {
        None
    };
    if let Some(fields) = nested_fields {
        if let Some(array) = value.as_array() {
            for (index, element) in array.iter().enumerate() {
                let object = element
                    .as_object()
                    .ok_or_else(|| AppError::validation(format!("{path}[{index}] 必须是对象")))?;
                validate_fields_v2(fields, object, &format!("{path}[{index}]."))?;
            }
        } else if let Some(object) = value.as_object() {
            validate_fields_v2(fields, object, &format!("{path}."))?;
        }
    }
    Ok(())
}

fn version_prefix(key: &str) -> Option<&'static str> {
    match key {
        "node" | "npm" => Some("node"),
        "jdk" | "java" => Some("jdk"),
        _ => None,
    }
}

fn install_path_from_binary(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind("/bin/") {
        Some(index) if index > 0 => trimmed[..index].to_string(),
        _ => trimmed.to_string(),
    }
}

/// 取版本号主段：`v21.0.5+11` → 21；无前导数字返回 None。
fn major_version(version: &str) -> Option<u64> {
    let core = version.trim().trim_start_matches('v');
    let end = core
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(core.len());
    if end == 0 {
        return None;
    }
    core[..end].parse().ok()
}

/// 点分数值比较：candidate 是否比 installed 新。忽略 `v` 前缀，无法解析的段按 0 处理。
fn version_newer(candidate: &str, installed: &str) -> bool {
    let parse = |value: &str| -> Vec<u64> {
        value
            .trim()
            .trim_start_matches('v')
            .split(['.', '+', '-', '_'])
            .map(|part| part.parse::<u64>().unwrap_or(0))
            .take(4)
            .collect()
    };
    let (left, right) = (parse(candidate), parse(installed));
    for index in 0..left.len().max(right.len()) {
        let a = left.get(index).copied().unwrap_or(0);
        let b = right.get(index).copied().unwrap_or(0);
        if a != b {
            return a > b;
        }
    }
    false
}

/// 从组件探测的原始版本输出中提取纯版本号。
/// 兼容 `nginx version: nginx/1.28.3 (Ubuntu)` → `1.28.3`、
/// `git version 2.47.1` → `2.47.1`、`v22.15.0` → `22.15.0`。
/// 已是纯版本号时返回规范化结果；无法识别返回 None。
fn normalize_version(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let is_version_char = |c: char| c.is_ascii_digit() || matches!(c, '.' | '+' | '-' | '_');
    // 已是纯版本号（可带 v 前缀），直接去掉 v 返回。
    let without_v = trimmed
        .strip_prefix('v')
        .or_else(|| trimmed.strip_prefix('V'))
        .unwrap_or(trimmed);
    if !without_v.is_empty()
        && without_v.chars().next()?.is_ascii_digit()
        && without_v.chars().all(is_version_char)
    {
        return Some(without_v.to_string());
    }
    // 原始输出：定位第一段「数字开头、后跟数字或版本分隔符」的片段。
    let chars: Vec<char> = trimmed.chars().collect();
    let start = chars.iter().position(|c| c.is_ascii_digit())?;
    let mut end = start;
    while end < chars.len() && is_version_char(chars[end]) {
        end += 1;
    }
    let slice: String = chars[start..end].iter().collect();
    let cleaned = slice.trim_matches(|c| matches!(c, '.' | '+' | '-' | '_'));
    if cleaned.is_empty() {
        return None;
    }
    Some(cleaned.to_string())
}

/// 从脚本结果构造 ComponentState，并把 version 规范化为纯版本号，
/// 避免 `nginx version: nginx/1.28.3 (Ubuntu)` 之类的原始输出被直接存储/展示。
fn normalized_state_json(result_json: &str) -> Option<String> {
    let mut state: ComponentState = serde_json::from_str(result_json).ok()?;
    if let Some(version) = state.version.take() {
        state.version = normalize_version(&version);
    }
    serde_json::to_string(&state).ok()
}

impl Ctx {
    /// 检查组件更新：node/jdk 对比官方发行版最新版本；其余组件给出升级方式提示。
    pub async fn check_component_update(
        &self,
        server_id: &str,
        key: &str,
    ) -> AppResult<ComponentUpdateCheck> {
        if find_def(key).is_none() {
            return Err(AppError::not_found("component not found"));
        }
        let installed = self
            .store
            .list_component_states(server_id)?
            .get(key)
            .cloned()
            .and_then(|state| state.version)
            .and_then(|version| normalize_version(&version))
            .filter(|version| !version.is_empty());
        if matches!(key, "node" | "jdk") {
            let item = if key == "node" { "node" } else { "java" };
            let latest = crate::core::fetcher::version_candidates(item)
                .await?
                .into_iter()
                .next();
            let up_to_date: Option<bool> = match (&installed, &latest) {
                (Some(installed_version), Some(latest_version)) => {
                    if key == "jdk" {
                        // JDK 候选为特性版本号（如 25），与已装版本的主段比较。
                        Some(
                            match (
                                major_version(installed_version),
                                major_version(latest_version),
                            ) {
                                (Some(a), Some(b)) => a >= b,
                                _ => installed_version == latest_version,
                            },
                        )
                    } else {
                        Some(!version_newer(latest_version, installed_version))
                    }
                }
                _ => None,
            };
            Ok(ComponentUpdateCheck {
                key: key.into(),
                installed_version: installed.clone(),
                latest_version: latest,
                up_to_date,
                source: "official-dist".into(),
                note: None,
            })
        } else {
            Ok(ComponentUpdateCheck {
                key: key.into(),
                installed_version: installed.clone(),
                latest_version: None,
                up_to_date: None,
                source: "system-package".into(),
                note: Some("组件由系统包管理器管理；重新执行安装动作即可升级到最新稳定版".into()),
            })
        }
    }

    /// 每服务器 Shell：来自 component_config(shell)，缺省 bash。
    pub fn shell_for(&self, server_id: &str) -> String {
        self.store
            .get_component_config(server_id, "shell")
            .ok()
            .and_then(|config| config.get("shell").cloned())
            .filter(|shell| matches!(shell.as_str(), "bash" | "sh" | "dash" | "zsh" | "fish"))
            .unwrap_or_else(|| "bash".into())
    }

    fn acquire_server_slot(&self, server_id: &str) -> AppResult<()> {
        if let Some(active) = self.per_server.lock().unwrap().get(server_id) {
            let status = self
                .store
                .get_job(active)
                .ok()
                .flatten()
                .map(|job| job.status);
            if matches!(status, Some(JobStatus::Queued) | Some(JobStatus::Running)) {
                return Err(AppError::new(
                    axum::http::StatusCode::CONFLICT,
                    CODE_JOB_LOCKED,
                    "another job is already running on this server",
                )
                .with_detail("jobId", active.clone()));
            }
        }
        if self.global_slots.available_permits() == 0 {
            return Err(AppError::new(
                axum::http::StatusCode::TOO_MANY_REQUESTS,
                "KSH-5202",
                "global job concurrency limit reached",
            ));
        }
        Ok(())
    }

    /// 列出组件：契约 + 每服务器配置 + 最近一次探测状态。
    pub fn list_components(&self, server_id: &str) -> AppResult<Vec<ManagedComponent>> {
        let states = self.store.list_component_states(server_id)?;
        let mut result = Vec::new();
        for def in catalog() {
            let config = self.store.get_component_config(server_id, def.key)?;
            let state = states.get(def.key).cloned().map(|mut state| {
                // 兼容旧数据：读取时也规范化一次，避免历史原始输出继续展示。
                if let Some(version) = state.version.take() {
                    state.version = normalize_version(&version);
                }
                state
            });
            result.push(ManagedComponent {
                key: def.key.into(),
                category: def.category,
                name: def.name.into(),
                description: def.description.into(),
                capabilities: def.capabilities.to_vec(),
                config_schema: def.config_schema.clone(),
                config,
                state,
            });
        }
        Ok(result)
    }

    /// 服务器概况：缓存指标 + 实时计数 + OS/Shell/组件统计。
    pub fn server_overview(&self, server_id: &str) -> AppResult<ServerOverview> {
        let config = self.config();
        let server = server_row_for(self.store.as_ref(), server_id)?;
        let fingerprint = if server.kind == "local" {
            local_fingerprint()
        } else {
            server
                .fingerprint
                .as_deref()
                .and_then(|raw| serde_json::from_str::<crate::contracts::OsFingerprint>(raw).ok())
                .unwrap_or_else(local_fingerprint)
        };
        let components = self.list_components(server_id)?;
        let (running, failed) = self.store.job_status_counts()?;
        let cached = self.store.get_overview_cache(server_id)?;
        let mut overview = ServerOverview {
            server_id: server_id.into(),
            hostname: server.name.clone(),
            os: fingerprint,
            knoshop_version: Some(env!("CARGO_PKG_VERSION").into()),
            component_count: components.len(),
            installed_count: components
                .iter()
                .filter(|c| c.state.as_ref().is_some_and(|s| s.installed))
                .count(),
            running_job_count: running,
            failed_job_count: failed,
            shell: Some(self.shell_for(server_id)),
            ..Default::default()
        };
        if let Some((payload, checked_at)) = cached.clone() {
            if let Ok(metrics) = serde_json::from_str::<serde_json::Value>(&payload) {
                overview.hostname = metrics
                    .get("hostname")
                    .and_then(|v| v.as_str())
                    .filter(|v| !v.is_empty())
                    .unwrap_or(&overview.hostname)
                    .to_string();
                overview.load1 = metrics.get("load1").and_then(|v| v.as_f64());
                overview.cpu_usage_percent = metrics
                    .get("cpuUsagePercent")
                    .and_then(|v| v.as_f64())
                    .or_else(|| {
                        let load = overview.load1?;
                        let cores = metrics
                            .get("cpuCores")
                            .and_then(|v| v.as_u64())
                            .unwrap_or(1)
                            .max(1);
                        Some(((load / cores as f64) * 100.0).min(100.0))
                    });
                overview.mem_total_mb = metrics.get("memTotalMb").and_then(|v| v.as_u64());
                overview.mem_used_mb = metrics.get("memUsedMb").and_then(|v| v.as_u64());
                overview.disk_total_gb = metrics.get("diskTotalGb").and_then(|v| v.as_u64());
                overview.disk_used_gb = metrics.get("diskUsedGb").and_then(|v| v.as_u64());
                overview.uptime_seconds = metrics.get("uptimeSeconds").and_then(|v| v.as_u64());
                overview.checked_at = Some(checked_at);
            }
        } else {
            overview.stale = true;
        }
        // 本机首次访问时同步探测一次，避免概况页全空。
        if overview.stale && server.kind == "local" {
            if let Ok(metrics) =
                probe_overview_sync(&config.storage.data_dir, &self.shell_for(server_id))
            {
                self.store
                    .put_overview_cache(server_id, &metrics, &now_iso())?;
                return self.server_overview(server_id);
            }
        }
        // 资源趋势采样：距上次 ≥60s 才写一条，dashboard 曲线用。
        if let Some((payload, _)) = cached {
            self.maybe_sample_overview(server_id, &payload);
        }
        let _ = config;
        Ok(overview)
    }

    /// 限流写入资源采样：距上次采样不足 60s 则跳过。
    fn maybe_sample_overview(&self, server_id: &str, payload_json: &str) {
        let should_sample = match self.store.latest_overview_sample_at(server_id) {
            Ok(Some(last)) => chrono::DateTime::parse_from_rfc3339(&last)
                .map(|last| last.signed_duration_since(chrono::Utc::now()).num_seconds() >= 60)
                .unwrap_or(true),
            Ok(None) => true,
            Err(_) => false,
        };
        if should_sample {
            let _ = self
                .store
                .put_overview_history(server_id, payload_json, &now_iso());
        }
    }

    /// 资源趋势：最近 points 个采样，按时间正序。
    pub fn overview_history(
        &self,
        server_id: &str,
        points: usize,
    ) -> AppResult<Vec<serde_json::Value>> {
        let mut result = Vec::new();
        for (ts, payload) in self.store.list_overview_history(server_id, points)? {
            let mut entry = serde_json::json!({ "ts": ts });
            if let Ok(metrics) = serde_json::from_str::<serde_json::Value>(&payload) {
                entry["load1"] = metrics
                    .get("load1")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                entry["memUsedMb"] = metrics
                    .get("memUsedMb")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                entry["memTotalMb"] = metrics
                    .get("memTotalMb")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                entry["diskUsedGb"] = metrics
                    .get("diskUsedGb")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                entry["diskTotalGb"] = metrics
                    .get("diskTotalGb")
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
            }
            result.push(entry);
        }
        Ok(result)
    }

    /// 创建并异步执行组件动作；返回作业供 UI 用 SSE 跟踪。
    pub async fn create_component_job(
        self: Arc<Ctx>,
        actor_user_id: &str,
        server_id: &str,
        key: &str,
        action: ComponentAction,
        params: &HashMap<String, String>,
    ) -> AppResult<JobInfo> {
        if !is_valid_component(key) {
            return Err(AppError::not_found("component not found"));
        }
        if !is_valid_action(key, action) {
            return Err(AppError::validation(format!(
                "component {key} does not support action {action:?}"
            )));
        }
        let params = validate_params(key, action, params)?;
        server_row_for(self.store.as_ref(), server_id)?;
        self.acquire_server_slot(server_id)?;

        let job_id = uuid::Uuid::now_v7().to_string();
        let pack_code = format!("{COMPONENT_PACK_PREFIX}{key}");
        let mut payload = serde_json::json!({
            "componentKey": key,
            "action": action,
            "params": params,
            "serverId": server_id,
        });
        // v2 配置动作：plan.json 携带配置文档（脚本按 KSHOP_CONFIG_FILE 读取）
        if matches!(action, ComponentAction::Configure | ComponentAction::Render) {
            let config = self.store.get_component_config_v2(server_id, key)?;
            validate_config_v2(key, &config)?;
            let history = self.store.list_config_history(server_id, key, 1)?;
            let prev_files: Vec<serde_json::Value> = history
                .first()
                .and_then(|row| serde_json::from_str(&row.files_json).ok())
                .unwrap_or_default();
            let prev_checksum = prev_files
                .first()
                .and_then(|file| file.get("checksum")?.as_str().map(str::to_string));
            payload["config"] = serde_json::to_value(config)?;
            payload["prevChecksum"] = serde_json::to_value(prev_checksum)?;
            payload["prevFiles"] = serde_json::to_value(prev_files)?;
        }
        if action == ComponentAction::Rollback {
            let history_id = params.get("historyId").map(String::as_str).unwrap_or("");
            let row = self
                .store
                .get_config_history(history_id)?
                .ok_or_else(|| AppError::not_found("config history not found"))?;
            if row.server_id != server_id || row.component_key != key {
                return Err(AppError::not_found("config history not found"));
            }
            let backup_files: Vec<serde_json::Value> =
                serde_json::from_str(&row.files_json).unwrap_or_default();
            let backup_path = backup_files
                .first()
                .and_then(|file| {
                    file.get("backupPath")?
                        .as_str()
                        .filter(|path| !path.is_empty())
                        .map(str::to_string)
                })
                .ok_or_else(|| AppError::validation("该历史记录没有可回滚的备份文件"))?;
            payload["backupPath"] = serde_json::Value::String(backup_path);
            payload["backupFiles"] = serde_json::to_value(&backup_files)?;
            payload["config"] = serde_json::from_str::<serde_json::Value>(&row.config_json)
                .unwrap_or(serde_json::Value::Null);
        }
        let params_json = payload.to_string();
        self.store.insert_job(
            &job_id,
            server_id,
            &pack_code,
            &params_json,
            actor_user_id,
            &now_iso(),
            None,
        )?;
        self.store.audit(
            actor_user_id,
            "component-action",
            &job_id,
            Some(&params_json),
        )?;
        self.per_server
            .lock()
            .unwrap()
            .insert(server_id.to_string(), job_id.clone());
        let cancel = Arc::new(tokio::sync::Notify::new());
        self.cancels
            .lock()
            .unwrap()
            .insert(job_id.clone(), cancel.clone());

        let ctx = self.clone();
        let job_id_clone = job_id.clone();
        let server_id_owned = server_id.to_string();
        let key_owned = key.to_string();
        let params_json_owned = params_json.clone();
        tokio::spawn(async move {
            ctx.execute_component_job(
                &job_id_clone,
                &server_id_owned,
                &key_owned,
                action,
                &params_json_owned,
                cancel,
            )
            .await;
        });
        self.store
            .get_job(&job_id)?
            .ok_or_else(|| AppError::internal("job vanished right after insert"))
    }

    async fn execute_component_job(
        self: Arc<Ctx>,
        job_id: &str,
        server_id: &str,
        key: &str,
        action: ComponentAction,
        params_json: &str,
        cancel: Arc<tokio::sync::Notify>,
    ) {
        let config = self.config();
        let dir = fetcher::scratch_dir(&config.storage.data_dir, job_id);
        let _ = self
            .store
            .set_job_status(job_id, "running", Some(&now_iso()), None, None, None);
        self.emit(
            job_id,
            JobEvent::State(StateEvent {
                status: JobStatus::Running,
                step: None,
                label: None,
            }),
        );
        let _permit = match self.global_slots.clone().acquire_owned().await {
            Ok(permit) => permit,
            Err(_) => {
                self.fail_component_job(job_id, server_id, "global slots closed");
                return;
            }
        };
        if let Err(error) = std::fs::create_dir_all(&dir)
            .and_then(|_| std::fs::write(dir.join("component.sh"), COMPONENT_SCRIPT))
            .and_then(|_| std::fs::write(dir.join("plan.json"), params_json))
        {
            self.fail_component_job(job_id, server_id, &error.to_string());
            return;
        }

        let params: HashMap<String, String> = serde_json::from_str(params_json)
            .ok()
            .and_then(|v: serde_json::Value| serde_json::from_value(v.get("params")?.clone()).ok())
            .unwrap_or_default();
        let fingerprint = if server_id == "local" {
            local_fingerprint()
        } else {
            // 与 job.rs 同源修正：远程目标机指纹未知时必须失败，
            // 不能静默拿控制机本地 OS 做组件操作。
            match self.stored_fingerprint(server_id) {
                Some(fp) => fp,
                None => {
                    self.fail_component_job(
                        job_id,
                        server_id,
                        "target OS fingerprint unknown; run a connection test on the server first, then retry",
                    );
                    return;
                }
            }
        };
        let mut extra_env = HashMap::from([
            ("KSHOP_COMPONENT_KEY".to_string(), key.to_string()),
            ("KSHOP_COMPONENT_ACTION".to_string(), action.to_string()),
            (
                "KSHOP_PARAM_SHELL".to_string(),
                self.shell_for(server_id).to_string(),
            ),
            ("KSHOP_CONFIG_FILE".to_string(), "./plan.json".to_string()),
            (
                "KSHOP_PREV_CHECKSUM".to_string(),
                serde_json::from_str::<serde_json::Value>(params_json)
                    .ok()
                    .and_then(|v| v.get("prevChecksum")?.as_str().map(str::to_string))
                    .unwrap_or_default(),
            ),
        ]);
        if version_prefix(key).is_some() {
            let default_version = self
                .store
                .get_component_config_v2(server_id, key)
                .ok()
                .and_then(|config| {
                    config
                        .values
                        .get("defaultVersion")
                        .and_then(|value| value.as_str())
                        .map(str::to_string)
                })
                .unwrap_or_default();
            extra_env.insert("KSHOP_DEFAULT_VERSION".to_string(), default_version);
        }
        for (name, value) in params {
            extra_env.insert(format!("KSHOP_PARAM_{}", name.to_ascii_uppercase()), value);
        }
        let agent_args = component_agent_args(key, action, &extra_env);
        let env = RunEnv {
            job_id: job_id.to_string(),
            pack_code: format!("{COMPONENT_PACK_PREFIX}{key}"),
            fingerprint,
            plan_path: dir.join("plan.json").to_string_lossy().to_string(),
            dry_run: action == ComponentAction::Render,
            force: false,
            shell: self.shell_for(server_id),
            extra_env,
        };
        let sink: Arc<dyn RunSink> = Arc::new(CtxSink(self.clone()));
        let server = server_row_for(self.store.as_ref(), server_id);
        let result = match (agent_args, server) {
            (Some(args), Ok(server)) if server.kind == "local" => {
                run_agent_local(
                    &args,
                    Some(&env.plan_path),
                    &env.extra_env,
                    sink,
                    job_id,
                    cancel,
                )
                .await
            }
            (Some(args), Ok(server)) => {
                run_agent_remote(
                    &server,
                    &self.secret_box,
                    &args,
                    Some(params_json),
                    &env.extra_env,
                    sink,
                    job_id,
                    cancel,
                )
                .await
            }
            (None, Ok(server)) if server.kind == "local" => {
                run_local(&dir.join("component.sh"), &env, job_id, sink, cancel).await
            }
            (None, Ok(server)) => {
                ssh::run_remote(
                    &server,
                    &self.secret_box,
                    COMPONENT_SCRIPT,
                    params_json,
                    &env,
                    sink,
                    job_id,
                    cancel,
                    true,
                )
                .await
            }
            (_, Err(error)) => Err(error),
        };
        self.per_server.lock().unwrap().remove(server_id);
        if self.is_cancelled(job_id) {
            let _ = std::fs::remove_dir_all(&dir);
            self.cleanup_job(job_id);
            return;
        }

        match result {
            Ok(0) => {
                self.cache_component_result(job_id, server_id, key, action, params_json);
                let _ = self.store.set_job_status(
                    job_id,
                    "succeeded",
                    None,
                    Some(&now_iso()),
                    Some(0),
                    None,
                );
                self.notify_job_finished(
                    job_id,
                    "succeeded",
                    &format!("{COMPONENT_PACK_PREFIX}{key}"),
                    None,
                );
                self.emit(
                    job_id,
                    JobEvent::State(StateEvent {
                        status: JobStatus::Succeeded,
                        step: None,
                        label: None,
                    }),
                );
                let _ = std::fs::remove_dir_all(&dir);
            }
            Ok(code) => self.fail_component_job(
                job_id,
                server_id,
                &format!("component script exited with code {code}"),
            ),
            Err(error) => self.fail_component_job(job_id, server_id, &error.to_string()),
        }
        self.cleanup_job(job_id);
    }

    /// 将脚本结果中的本地版本清单回写到 component_version 注册表。
    fn sync_component_versions(
        &self,
        server_id: &str,
        key: &str,
        action: ComponentAction,
        result: &serde_json::Value,
        updated_by: &str,
    ) {
        if version_prefix(key).is_none() {
            return;
        }
        let field = |name: &str| -> Option<&str> {
            result
                .get(name)
                .and_then(|value| value.as_str())
                .filter(|value| !value.is_empty())
        };
        match action {
            ComponentAction::Probe
            | ComponentAction::Use
            | ComponentAction::DefaultVersion
            | ComponentAction::RemoveVersion => {
                let Some(entries) = result.get("versions").and_then(|value| value.as_array())
                else {
                    return;
                };
                let active = field("activeVersion").unwrap_or("");
                let default = field("defaultVersion").unwrap_or("");
                let mut keep = Vec::new();
                for entry in entries {
                    let Some(version) = entry
                        .get("version")
                        .and_then(|value| value.as_str())
                        .filter(|value| !value.is_empty())
                    else {
                        continue;
                    };
                    let install_path = entry
                        .get("installPath")
                        .and_then(|value| value.as_str())
                        .unwrap_or("");
                    let source = entry
                        .get("source")
                        .and_then(|value| value.as_str())
                        .filter(|value| !value.is_empty())
                        .unwrap_or("component");
                    let is_active = entry
                        .get("active")
                        .and_then(|value| value.as_bool())
                        .unwrap_or(version == active);
                    let is_default = entry
                        .get("default")
                        .and_then(|value| value.as_bool())
                        .unwrap_or(version == default);
                    let _ = self.store.upsert_component_version(
                        server_id,
                        key,
                        version,
                        install_path,
                        source,
                        is_active,
                        is_default,
                    );
                    keep.push(version.to_string());
                }
                if let Ok(existing) = self.store.list_component_versions(server_id, key) {
                    for row in existing {
                        if !keep.iter().any(|version| version == &row.version) {
                            let _ =
                                self.store
                                    .remove_component_version(server_id, key, &row.version);
                        }
                    }
                }
                if !active.is_empty() {
                    let _ = self
                        .store
                        .set_component_version_active(server_id, key, active, false);
                }
                if !default.is_empty() {
                    let _ = self
                        .store
                        .set_component_version_default(server_id, key, default);
                    if action == ComponentAction::DefaultVersion {
                        if let Ok(mut config) = self.store.get_component_config_v2(server_id, key) {
                            config.values.insert(
                                "defaultVersion".to_string(),
                                serde_json::Value::String(default.to_string()),
                            );
                            let _ = self
                                .store
                                .put_component_config_v2(server_id, key, &config, updated_by);
                        }
                    }
                }
            }
            ComponentAction::Install | ComponentAction::SwitchVersion => {
                let Some(version) = field("version") else {
                    return;
                };
                let install_path = install_path_from_binary(field("path").unwrap_or(""));
                let default = self
                    .store
                    .get_component_config_v2(server_id, key)
                    .ok()
                    .and_then(|config| {
                        config
                            .values
                            .get("defaultVersion")
                            .and_then(|value| value.as_str())
                            .map(str::to_string)
                    })
                    .unwrap_or_default();
                let is_default = !default.is_empty() && default == version;
                let _ = self.store.upsert_component_version(
                    server_id,
                    key,
                    &version,
                    &install_path,
                    "component",
                    true,
                    is_default,
                );
                let _ = self
                    .store
                    .set_component_version_active(server_id, key, &version, is_default);
                if is_default {
                    let _ = self
                        .store
                        .set_component_version_default(server_id, key, &version);
                }
            }
            _ => {}
        }
    }

    fn cache_component_result(
        &self,
        job_id: &str,
        server_id: &str,
        key: &str,
        action: ComponentAction,
        params_json: &str,
    ) {
        let result_json = match self.store.get_job_result(job_id).ok().flatten() {
            Some(raw) => raw,
            None => return,
        };
        let checked_at = now_iso();
        let payload: serde_json::Value =
            serde_json::from_str(params_json).unwrap_or(serde_json::Value::Null);
        let created_by = self
            .store
            .get_job(job_id)
            .ok()
            .flatten()
            .map(|job| job.created_by)
            .unwrap_or_default();
        let files_json = |result: &serde_json::Value| -> String {
            if let Some(files) = result.get("files").and_then(|value| value.as_array()) {
                return serde_json::to_string(files).unwrap_or_else(|_| "[]".to_string());
            }
            serde_json::json!([{
                "path": result.get("appliedConfigPath").and_then(|value| value.as_str()).unwrap_or(""),
                "checksum": result.get("checksum").and_then(|value| value.as_str()).unwrap_or(""),
                "backupPath": result.get("backedUpTo").and_then(|value| value.as_str()).unwrap_or(""),
            }])
            .to_string()
        };
        if let Ok(result) = serde_json::from_str::<serde_json::Value>(&result_json) {
            if version_prefix(key).is_some()
                && matches!(
                    action,
                    ComponentAction::Probe
                        | ComponentAction::Install
                        | ComponentAction::SwitchVersion
                        | ComponentAction::Use
                        | ComponentAction::DefaultVersion
                        | ComponentAction::RemoveVersion
                )
            {
                self.sync_component_versions(server_id, key, action, &result, &created_by);
            }
            if key == "nginx"
                && matches!(
                    action,
                    ComponentAction::Probe
                        | ComponentAction::Configure
                        | ComponentAction::Rollback
                        | ComponentAction::EnableSite
                        | ComponentAction::DisableSite
                        | ComponentAction::DeleteSite
                        | ComponentAction::ImportSite
                )
            {
                if let Some(raw) = normalized_state_json(&result_json) {
                    let _ = self
                        .store
                        .put_component_state(server_id, key, &raw, &checked_at);
                }
            }
            if action == ComponentAction::Configure {
                let config_json = payload
                    .get("config")
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "{}".to_string());
                let _ = self.store.insert_config_history(
                    &uuid::Uuid::now_v7().to_string(),
                    server_id,
                    key,
                    &config_json,
                    &files_json(&result),
                    &created_by,
                );
            }
            if action == ComponentAction::Rollback {
                if let Some(history_id) = payload
                    .get("params")
                    .and_then(|params| params.get("historyId"))
                    .and_then(|value| value.as_str())
                {
                    if let Ok(Some(row)) = self.store.get_config_history(history_id) {
                        if row.server_id == server_id && row.component_key == key {
                            let mut config: serde_json::Value =
                                serde_json::from_str(&row.config_json)
                                    .unwrap_or_else(|_| serde_json::json!({}));
                            if config.get("schemaVersion").is_none() {
                                config["schemaVersion"] = serde_json::json!(2);
                            }
                            let _ = self.store.put_component_config(
                                server_id,
                                key,
                                &config.to_string(),
                                &checked_at,
                                &created_by,
                            );
                        }
                    }
                }
                let config_json = payload
                    .get("config")
                    .map(|value| value.to_string())
                    .unwrap_or_else(|| "{}".to_string());
                let _ = self.store.insert_config_history(
                    &uuid::Uuid::now_v7().to_string(),
                    server_id,
                    key,
                    &config_json,
                    &files_json(&result),
                    &created_by,
                );
            }
        }
        if key == "system" && action == ComponentAction::Probe {
            let _ = self
                .store
                .put_overview_cache(server_id, &result_json, &checked_at);
            return;
        }
        if action == ComponentAction::Probe {
            if let Some(raw) = normalized_state_json(&result_json) {
                let _ = self
                    .store
                    .put_component_state(server_id, key, &raw, &checked_at);
            }
        }
        // 安装/切换后自动刷新探测状态；卸载动作脚本已返回 installed=false。
        if matches!(
            action,
            ComponentAction::Install
                | ComponentAction::SwitchVersion
                | ComponentAction::Uninstall
                | ComponentAction::Select
        ) {
            if let Some(raw) = normalized_state_json(&result_json) {
                let _ = self
                    .store
                    .put_component_state(server_id, key, &raw, &checked_at);
            }
        }
    }

    fn fail_component_job(&self, job_id: &str, server_id: &str, message: &str) {
        if self.is_cancelled(job_id) {
            self.cleanup_job(job_id);
            return;
        }
        let _ = self.store.set_job_status(
            job_id,
            "failed",
            None,
            Some(&now_iso()),
            Some(1),
            Some(message),
        );
        let pack_code = self
            .store
            .get_job(job_id)
            .ok()
            .flatten()
            .map(|job| job.pack_code)
            .unwrap_or_default();
        self.notify_job_finished(job_id, "failed", &pack_code, Some(message));
        self.append_log(job_id, "stderr", message, Some("error"));
        self.emit(
            job_id,
            JobEvent::State(StateEvent {
                status: JobStatus::Failed,
                step: None,
                label: None,
            }),
        );
        self.per_server.lock().unwrap().remove(server_id);
        tracing::error!(job_id, message, "component job failed");
    }
}

/// 本机概况同步探测（首次打开概况页时避免空数据）。
pub fn probe_overview_sync(data_dir: &std::path::Path, shell: &str) -> AppResult<String> {
    let dir = fetcher::scratch_dir(data_dir, &format!("overview-{}", uuid::Uuid::now_v7()));
    std::fs::create_dir_all(&dir)?;
    std::fs::write(dir.join("component.sh"), COMPONENT_SCRIPT)?;
    let output = std::process::Command::new("sh")
        .arg(dir.join("component.sh"))
        .env("KSHOP_COMPONENT_KEY", "system")
        .env("KSHOP_COMPONENT_ACTION", "probe")
        .env("KSHOP_PARAM_SHELL", shell)
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout).to_string();
    let _ = std::fs::remove_dir_all(&dir);
    stdout
        .lines()
        .find_map(|line| line.strip_prefix("::knoshop:result:"))
        .map(str::to_string)
        .ok_or_else(|| AppError::internal("overview probe returned no result"))
}

/// 供路由使用：确认 serverId 存在（local 或已注册）。
pub fn check_server(store: &crate::store::Store, server_id: &str) -> AppResult<ServerRow> {
    server_row_for(store, server_id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn params(pairs: &[(&str, &str)]) -> HashMap<String, String> {
        pairs
            .iter()
            .map(|(key, value)| ((*key).to_string(), (*value).to_string()))
            .collect()
    }

    #[test]
    fn action_whitelist_follows_capabilities() {
        assert!(is_valid_component("node"));
        assert!(is_valid_action("node", ComponentAction::SwitchVersion));
        assert!(!is_valid_action("node", ComponentAction::BanIp));
        assert!(!is_valid_component("../../etc/passwd"));
    }

    #[test]
    fn validates_action_params() {
        use ComponentAction::*;
        assert!(validate_params("node", Install, &params(&[("version", "22.14.0")])).is_ok());
        assert!(validate_params("node", Install, &params(&[("version", "22;rm -rf /")])).is_err());
        assert!(validate_params("ufw", AllowPort, &params(&[("port", "8080")])).is_ok());
        assert!(validate_params("ufw", AllowPort, &params(&[("port", "0")])).is_err());
        assert!(validate_params("ufw", DenyIp, &params(&[("ip", "10.0.0.0/8")])).is_ok());
        assert!(validate_params("ufw", DenyIp, &params(&[("ip", "10.0.0.0/33")])).is_err());
        assert!(validate_params(
            "fail2ban",
            BanIp,
            &params(&[("ip", "1.2.3.4"), ("jail", "sshd")])
        )
        .is_ok());
        assert!(validate_params(
            "fail2ban",
            BanIp,
            &params(&[("ip", "1.2.3.4"), ("jail", "a;b")])
        )
        .is_err());
        assert!(validate_params(
            "fail2ban",
            SetOption,
            &params(&[("option", "bantime"), ("value", "3600")])
        )
        .is_ok());
        assert!(validate_params(
            "fail2ban",
            SetOption,
            &params(&[("option", "drop"), ("value", "1")])
        )
        .is_err());
        assert!(validate_params("shell", Select, &params(&[("shell", "fish")])).is_ok());
        assert!(validate_params("shell", Select, &params(&[("shell", "fish -c evil")])).is_err());
        // 包管理器组件不需要版本号
        assert!(validate_params("python", Install, &HashMap::new()).is_ok());
    }

    #[test]
    fn version_actions_validate_schema_and_params() {
        assert!(validate_params("jdk", ComponentAction::Versions, &HashMap::new()).is_ok());
        assert!(
            validate_params("jdk", ComponentAction::Use, &params(&[("version", "21")])).is_ok()
        );
        assert!(validate_params(
            "jdk",
            ComponentAction::Use,
            &params(&[("version", "21;rm -rf /")])
        )
        .is_err());
        assert!(validate_params(
            "node",
            ComponentAction::RemoveVersion,
            &params(&[("version", "22.14.0")])
        )
        .is_ok());
        assert!(is_valid_action("jdk", ComponentAction::DefaultVersion));
        assert!(!is_valid_action("nginx", ComponentAction::Use));

        let node_schema = schema_v2_for("node");
        assert!(node_schema
            .fields
            .iter()
            .any(|field| field.key == "defaultVersion"));
        let jdk_schema = schema_v2_for("jdk");
        let jdk_default = jdk_schema
            .fields
            .iter()
            .find(|field| field.key == "defaultVersion")
            .unwrap();
        assert_eq!(jdk_default.validators.len(), 1);
        assert_eq!(
            install_path_from_binary("/opt/knoshop/jdk-21/bin/java"),
            "/opt/knoshop/jdk-21"
        );
    }

    #[test]
    fn validates_nginx_site_schema() {
        use crate::contracts::ComponentConfigV2;
        let config = |values: serde_json::Value| ComponentConfigV2 {
            schema_version: 2,
            values: values.as_object().cloned().unwrap_or_default(),
        };
        let schema = schema_v2_for("nginx");
        assert_eq!(schema.groups.len(), 2);
        assert_eq!(schema.groups[1].item_key.as_deref(), Some("name"));

        let good = config(serde_json::json!({
            "workerProcesses": "auto",
            "sites": [{
                "name": "app",
                "domain": "app.example.com",
                "mode": "static",
                "root": "/var/www/app",
                "listen": [80, 443],
                "enabled": true
            }]
        }));
        assert!(validate_config_v2("nginx", &good).is_ok());

        let duplicate = config(serde_json::json!({
            "sites": [
                {"name": "app", "domain": "a.example.com", "mode": "static"},
                {"name": "app", "domain": "b.example.com", "mode": "static"}
            ]
        }));
        let err = validate_config_v2("nginx", &duplicate).unwrap_err();
        assert!(err.to_string().contains("unique"), "{err}");

        let bad_domain = config(serde_json::json!({
            "sites": [{"name": "app", "domain": "bad domain", "mode": "static"}]
        }));
        let err = validate_config_v2("nginx", &bad_domain).unwrap_err();
        assert!(err.to_string().contains("sites[0].domain"), "{err}");

        let bad_upstream = config(serde_json::json!({
            "sites": [{
                "name": "api", "domain": "api.example.com", "mode": "proxy",
                "upstreams": ["not-a-url"]
            }]
        }));
        let err = validate_config_v2("nginx", &bad_upstream).unwrap_err();
        assert!(err.to_string().contains("sites[0].upstreams[0]"), "{err}");

        // 混合站点 + 外部配置导入接管字段
        let mixed = config(serde_json::json!({
            "workerProcesses": "auto",
            "importSources": ["/etc/nginx/conf.d/old.conf"],
            "sites": [{
                "name": "repair-show", "domain": "_", "mode": "mixed", "listen": [8010],
                "root": "/app/repair-show", "importSource": "/etc/nginx/conf.d/old.conf",
                "locations": [
                    {"path": "/", "type": "static", "tryFiles": "$uri $uri/index.html /index.html"},
                    {"path": "/api", "type": "proxy", "proxyPass": "http://127.0.0.1:8080"}
                ]
            }]
        }));
        let mixed_result = validate_config_v2("nginx", &mixed);
        assert!(mixed_result.is_ok(), "{mixed_result:?}");

        // 粘贴解析的真实草稿形态（无 server_name、gzip 进入 extra、location 内自定义头）
        let pasted = config(serde_json::json!({
            "workerProcesses": "auto",
            "importSources": [],
            "sites": [{
                "name": "pasted", "domain": "_", "mode": "mixed", "listen": [8000],
                "root": "/app/poffer-backend-web", "ssl": false, "enabled": true,
                "clientMaxBodySize": "10m",
                "extra": "gzip on;\ngzip_min_length 1k;\ngzip_types text/plain application/javascript;",
                "locations": [
                    {"path": "/", "type": "static", "tryFiles": "$uri $uri/index.html /index.html", "extra": ""},
                    {"path": "/api", "type": "proxy", "proxyPass": "http://127.0.0.1:8030",
                     "extra": "proxy_set_header X-Forward-For $remote_addr;"}
                ]
            }]
        }));
        let pasted_result = validate_config_v2("nginx", &pasted);
        assert!(pasted_result.is_ok(), "{pasted_result:?}");
    }

    #[test]
    fn validates_journald_schema() {
        use crate::contracts::ComponentConfigV2;
        let config = |values: serde_json::Value| ComponentConfigV2 {
            schema_version: 2,
            values: values.as_object().cloned().unwrap_or_default(),
        };
        let schema = schema_v2_for("journald");
        assert_eq!(schema.groups.len(), 1);
        assert_eq!(schema.fields.len(), 5);

        let good = config(serde_json::json!({
            "storage": "persistent",
            "compress": true,
            "forwardToSyslog": false,
            "maxUse": "500M",
            "keepDays": 14
        }));
        assert!(validate_config_v2("journald", &good).is_ok());

        let bad_option = config(serde_json::json!({"storage": "infinite"}));
        let err = validate_config_v2("journald", &bad_option).unwrap_err();
        assert!(err.to_string().contains("storage"), "{err}");

        let bad_size = config(serde_json::json!({"storage": "auto", "maxUse": "1TB-and-more"}));
        let err = validate_config_v2("journald", &bad_size).unwrap_err();
        assert!(err.to_string().contains("maxUse"), "{err}");

        let bad_bool = config(serde_json::json!({"storage": "auto", "compress": "yes"}));
        let err = validate_config_v2("journald", &bad_bool).unwrap_err();
        assert!(err.to_string().contains("compress"), "{err}");

        let bad_days = config(serde_json::json!({"storage": "auto", "keepDays": -1}));
        let err = validate_config_v2("journald", &bad_days).unwrap_err();
        assert!(err.to_string().contains("keepDays"), "{err}");

        let unknown = config(serde_json::json!({"storage": "auto", "rotate": true}));
        let err = validate_config_v2("journald", &unknown).unwrap_err();
        assert!(err.to_string().contains("未知字段"), "{err}");
    }

    #[test]
    fn config_schema_rejects_unknown_options() {
        assert!(validate_config("shell", &params(&[("shell", "zsh")])).is_ok());
        assert!(validate_config("shell", &params(&[("shell", "evil")])).is_err());
        let filtered = validate_config(
            "shell",
            &params(&[("shell", "bash"), ("injected", "value")]),
        )
        .unwrap();
        assert_eq!(filtered.len(), 1);
        assert_eq!(filtered.get("shell").map(String::as_str), Some("bash"));
    }

    #[test]
    fn validates_v2_config_documents() {
        use crate::contracts::{ComponentConfigV2, SchemaField};
        let config = |values: serde_json::Value| ComponentConfigV2 {
            schema_version: 2,
            values: values.as_object().cloned().unwrap_or_default(),
        };
        assert!(validate_config_v2("shell", &config(serde_json::json!({"shell": "bash"}))).is_ok());
        let err = validate_config_v2(
            "shell",
            &config(serde_json::json!({"shell": "bash", "injected": 1})),
        )
        .unwrap_err();
        assert!(err.to_string().contains("injected"), "{err}");

        let mut bad_version = config(serde_json::json!({}));
        bad_version.schema_version = 1;
        assert!(validate_config_v2("shell", &bad_version).is_err());

        let err = validate_config_v2(
            "jdk",
            &config(serde_json::json!({"version": "21", "defaultVersion": "21a"})),
        )
        .unwrap_err();
        assert!(err.to_string().contains("defaultVersion"), "{err}");
        assert!(validate_config_v2(
            "jdk",
            &config(serde_json::json!({"version": "21", "defaultVersion": "21"}))
        )
        .is_ok());

        let fields = vec![SchemaField {
            key: "sites".to_string(),
            field_type: "list".to_string(),
            item: Some(Box::new(SchemaField {
                field_type: "struct".to_string(),
                fields: vec![SchemaField {
                    key: "name".to_string(),
                    field_type: "slug".to_string(),
                    required: true,
                    ..Default::default()
                }],
                ..Default::default()
            })),
            ..Default::default()
        }];
        let values = serde_json::json!({"sites": [{"name": "ok"}, {}]})
            .as_object()
            .cloned()
            .unwrap();
        let err = validate_fields_v2(&fields, &values, "").unwrap_err();
        assert!(err.to_string().contains("sites[1].name"), "{err}");
    }

    #[test]
    fn version_compare_semantics() {
        assert!(version_newer("22.15.0", "22.14.0"));
        assert!(version_newer("23.0.0", "22.14.0"));
        assert!(!version_newer("22.14.0", "22.14.0"));
        assert!(!version_newer("21.0.1", "21.0.5+11"));
        assert!(!version_newer("22.14.0", "22.14.1"));
        assert!(!version_newer("bad", "22.14.0"));
        assert!(version_newer("24", "23.9.9"));
        assert_eq!(major_version("21.0.5+11"), Some(21));
        assert_eq!(major_version("v25"), Some(25));
        assert_eq!(major_version("temurin"), None);
        assert_eq!(major_version(""), None);
    }

    #[test]
    fn normalize_version_extracts_pure_version() {
        assert_eq!(
            normalize_version("nginx version: nginx/1.28.3 (Ubuntu)").as_deref(),
            Some("1.28.3")
        );
        assert_eq!(normalize_version("nginx/1.28.3").as_deref(), Some("1.28.3"));
        assert_eq!(
            normalize_version("git version 2.47.1").as_deref(),
            Some("2.47.1")
        );
        assert_eq!(normalize_version("v22.15.0").as_deref(), Some("22.15.0"));
        assert_eq!(normalize_version("21.0.5+11").as_deref(), Some("21.0.5+11"));
        assert_eq!(normalize_version("1.28.3").as_deref(), Some("1.28.3"));
        assert_eq!(normalize_version("  ").as_deref(), None);
        assert_eq!(normalize_version("temurin").as_deref(), None);
    }

    #[test]
    fn normalized_state_json_strips_raw_version() {
        let raw = r#"{"installed":true,"version":"nginx version: nginx/1.28.3 (Ubuntu)","path":"/usr/sbin/nginx","running":true}"#;
        let normalized = normalized_state_json(raw).unwrap();
        let state: ComponentState = serde_json::from_str(&normalized).unwrap();
        assert_eq!(state.version.as_deref(), Some("1.28.3"));
        assert_eq!(state.path.as_deref(), Some("/usr/sbin/nginx"));
    }
}
