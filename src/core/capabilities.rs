//! OS 能力探测与兼容性矩阵（第一阶段基础）。
//!
//! 设计原则：以「实际具备的能力」决定能否执行，而不是不断增加发行版判断分支。
//! 发行版身份仅用于标注测试覆盖状态，并在 doctor / 执行前预检查中明确报告。

use crate::contracts::OsFingerprint;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageManager {
    Apt,
    Dnf,
    Yum,
    Zypper,
    Apk,
    Unknown,
}

impl PackageManager {
    pub fn binary(self) -> &'static str {
        match self {
            Self::Apt => "apt-get",
            Self::Dnf => "dnf",
            Self::Yum => "yum",
            Self::Zypper => "zypper",
            Self::Apk => "apk",
            Self::Unknown => "",
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Apt => "apt",
            Self::Dnf => "dnf",
            Self::Yum => "yum",
            Self::Zypper => "zypper",
            Self::Apk => "apk",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SupportStatus {
    Tested,
    Untested,
    Unsupported,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Firewall {
    Ufw,
    Firewalld,
    Unknown,
}

#[derive(Debug, Clone, Copy)]
pub struct MatrixEntry {
    pub family: &'static str,
    pub version_prefix: &'static str,
    pub status: SupportStatus,
    pub note: &'static str,
}

/// 声明的兼容性矩阵，与 `.github/workflows/compatibility.yml` 和 `doc/兼容性矩阵.md` 保持一致。
/// 只有被 CI 实际验证过的条目才标记为 `tested`；其余目标系统明确标注未测试。
pub const COMPATIBILITY_MATRIX: &[MatrixEntry] = &[
    MatrixEntry {
        family: "ubuntu",
        version_prefix: "24",
        status: SupportStatus::Tested,
        note: "CI ubuntu-latest (cargo fmt/clippy/build/test)",
    },
    MatrixEntry {
        family: "ubuntu",
        version_prefix: "22",
        status: SupportStatus::Untested,
        note: "declared matrix target (ubuntu:22.04), pending CI verification",
    },
    MatrixEntry {
        family: "debian",
        version_prefix: "12",
        status: SupportStatus::Untested,
        note: "declared matrix target (debian:12), pending CI verification",
    },
    MatrixEntry {
        family: "debian",
        version_prefix: "13",
        status: SupportStatus::Untested,
        note: "declared matrix target (debian:13), pending CI verification",
    },
    MatrixEntry {
        family: "rocky",
        version_prefix: "8",
        status: SupportStatus::Untested,
        note: "declared matrix target (rockylinux:8), pending CI verification",
    },
    MatrixEntry {
        family: "rocky",
        version_prefix: "9",
        status: SupportStatus::Untested,
        note: "declared matrix target (rockylinux:9), pending CI verification",
    },
    MatrixEntry {
        family: "almalinux",
        version_prefix: "8",
        status: SupportStatus::Untested,
        note: "declared matrix target (almalinux:8), pending CI verification",
    },
    MatrixEntry {
        family: "almalinux",
        version_prefix: "9",
        status: SupportStatus::Untested,
        note: "declared matrix target (almalinux:9), pending CI verification",
    },
];

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SupportAssessment {
    pub status: SupportStatus,
    pub note: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OsCapabilities {
    pub os: OsFingerprint,
    pub kernel: String,
    pub support: SupportAssessment,
    pub package_manager: PackageManager,
    pub systemd: bool,
    pub systemd_running: bool,
    pub shells: Vec<String>,
    pub firewall: Firewall,
    pub python3: bool,
    pub curl: bool,
    pub tar: bool,
    pub timeout: bool,
    pub sudo: bool,
    pub root: bool,
    pub arch_supported: bool,
}

/// 仅规范化发行版标识，不改变安装逻辑。
pub fn normalize_family(id: &str) -> String {
    let id = id.trim().to_ascii_lowercase();
    match id.as_str() {
        "rockylinux" | "rocky-linux" => "rocky".to_string(),
        "alma" | "alma-linux" => "almalinux".to_string(),
        "opensuse-leap" | "opensuse-tumbleweed" | "sles" | "suse" => "suse".to_string(),
        "rhel" => "rhel".to_string(),
        _ => id,
    }
}

pub fn normalize_arch(arch: &str) -> &'static str {
    match arch {
        "x86_64" | "amd64" => "x86_64",
        "aarch64" | "arm64" => "arm64",
        _ => "any",
    }
}

pub fn assess_support(family: &str, version: &str) -> SupportAssessment {
    let family = normalize_family(family);
    let version = version.trim().to_ascii_lowercase();
    if let Some(entry) = COMPATIBILITY_MATRIX.iter().find(|entry| {
        entry.family == family
            && (!entry.version_prefix.is_empty() && version.starts_with(entry.version_prefix))
    }) {
        return SupportAssessment {
            status: entry.status,
            note: entry.note.to_string(),
        };
    }
    SupportAssessment {
        status: SupportStatus::Unsupported,
        note: "not in declared compatibility matrix; compatibility is unverified".to_string(),
    }
}

/// 解析 `/etc/os-release` 内容；统一处理引号与 `ID_LIKE`。
pub fn parse_os_release(text: &str) -> HashMap<String, String> {
    let mut fields = HashMap::new();
    for line in text.lines() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if let Some((key, value)) = line.split_once('=') {
            let value = value
                .trim()
                .trim_matches('\'')
                .trim_matches('"')
                .trim_matches('\'')
                .to_string();
            fields.insert(key.trim().to_ascii_uppercase(), value);
        }
    }
    fields
}

pub fn fingerprint_from_os_release(text: &str, arch: &str) -> OsFingerprint {
    let fields = parse_os_release(text);
    let family = fields
        .get("ID")
        .map(|id| normalize_family(id))
        .unwrap_or_else(|| "unknown".to_string());
    let version = fields
        .get("VERSION_ID")
        .cloned()
        .unwrap_or_else(|| "unknown".to_string());
    OsFingerprint {
        family,
        version,
        arch: normalize_arch(arch).to_string(),
    }
}

/// 通过 PATH 查找可执行文件（探测能力，不依赖 shell）。
pub fn command_exists(name: &str) -> bool {
    let paths = std::env::var_os("PATH").unwrap_or_default();
    for dir in std::env::split_paths(&paths) {
        let candidate = dir.join(name);
        if candidate.is_file() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                if std::fs::metadata(&candidate)
                    .map(|m| m.permissions().mode() & 0o111 != 0)
                    .unwrap_or(false)
                {
                    return true;
                }
            }
            #[cfg(not(unix))]
            {
                return true;
            }
        }
    }
    false
}

pub fn detect_package_manager() -> PackageManager {
    // dnf 优先于 yum（RHEL 8+ 的 yum 通常只是 dnf 的兼容链接）。
    for (name, manager) in [
        ("apt-get", PackageManager::Apt),
        ("dnf", PackageManager::Dnf),
        ("yum", PackageManager::Yum),
        ("zypper", PackageManager::Zypper),
        ("apk", PackageManager::Apk),
    ] {
        if command_exists(name) {
            return manager;
        }
    }
    PackageManager::Unknown
}

pub fn detect_firewall() -> Firewall {
    if command_exists("ufw") {
        Firewall::Ufw
    } else if command_exists("firewall-cmd") {
        Firewall::Firewalld
    } else {
        Firewall::Unknown
    }
}

fn read_kernel() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease")
        .map(|s| s.trim().to_string())
        .unwrap_or_else(|_| std::env::consts::OS.to_string())
}

pub fn detect() -> OsCapabilities {
    let arch = match std::env::consts::ARCH {
        "aarch64" => "arm64",
        "x86_64" => "x86_64",
        other => other,
    };
    let release = std::fs::read_to_string("/etc/os-release").unwrap_or_default();
    let os = fingerprint_from_os_release(&release, arch);
    let support = assess_support(&os.family, &os.version);
    let systemd_dir =
        Path::new("/etc/systemd/system").exists() || Path::new("/usr/lib/systemd/system").exists();
    let systemctl = command_exists("systemctl");
    let shells = ["bash", "sh", "dash", "zsh", "fish"]
        .into_iter()
        .filter(|name| command_exists(name))
        .map(str::to_string)
        .collect();
    #[cfg(target_os = "linux")]
    let root = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find(|l| l.starts_with("Uid:"))
                .map(|l| l.split_whitespace().nth(1) == Some("0"))
        })
        .unwrap_or(false);
    #[cfg(not(target_os = "linux"))]
    let root = false;

    OsCapabilities {
        os,
        kernel: read_kernel(),
        support,
        package_manager: detect_package_manager(),
        systemd: systemd_dir && systemctl,
        systemd_running: Path::new("/run/systemd/system").exists(),
        shells,
        firewall: detect_firewall(),
        python3: command_exists("python3"),
        curl: command_exists("curl"),
        tar: command_exists("tar"),
        timeout: command_exists("timeout"),
        sudo: command_exists("sudo"),
        root,
        arch_supported: matches!(normalize_arch(arch), "x86_64" | "arm64"),
    }
}

impl OsCapabilities {
    /// 执行前能力预检查：只检查必需能力，不因「未测试」标签直接阻断安装。
    pub fn missing_required(&self) -> Vec<String> {
        let mut missing = Vec::new();
        if !cfg!(target_os = "linux") {
            missing.push("Linux kernel is required".to_string());
        }
        if !self.arch_supported {
            missing.push(format!("unsupported architecture: {}", self.os.arch));
        }
        if !self.systemd {
            missing.push("systemd is not available (systemctl + unit directory)".to_string());
        }
        if self.package_manager == PackageManager::Unknown {
            missing.push(
                "no supported package manager found (apt-get/dnf/yum/zypper/apk)".to_string(),
            );
        }
        if !self.python3 {
            missing.push("python3 is required to read install plans".to_string());
        }
        if !self.curl {
            missing.push("curl is required to download scripts and artifacts".to_string());
        }
        if !self.tar {
            missing.push("tar is required to unpack service packs".to_string());
        }
        if !self.root && !self.sudo {
            missing.push("root privileges or passwordless sudo are required".to_string());
        }
        missing
    }

    /// 注入脚本的环境变量，使脚本统一按能力执行。
    pub fn script_env(&self) -> HashMap<String, String> {
        let mut env = HashMap::new();
        env.insert(
            "KSHOP_PKG_MANAGER".into(),
            self.package_manager.as_str().into(),
        );
        env.insert(
            "KSHOP_PKG_BIN".into(),
            self.package_manager.binary().to_string(),
        );
        env.insert("KSHOP_SYSTEMD".into(), self.systemd.to_string());
        env.insert(
            "KSHOP_FIREWALL".into(),
            match self.firewall {
                Firewall::Ufw => "ufw",
                Firewall::Firewalld => "firewalld",
                Firewall::Unknown => "unknown",
            }
            .to_string(),
        );
        env.insert(
            "KSHOP_SUPPORT_STATUS".into(),
            match self.support.status {
                SupportStatus::Tested => "tested",
                SupportStatus::Untested => "untested",
                SupportStatus::Unsupported => "unsupported",
            }
            .to_string(),
        );
        env
    }

    pub fn format_report(&self) -> String {
        let mut out = String::new();
        out.push_str(&format!(
            "os: {} {} ({}) on kernel {}\n",
            self.os.family, self.os.version, self.os.arch, self.kernel
        ));
        out.push_str(&format!(
            "support: {} | {}\n",
            match self.support.status {
                SupportStatus::Tested => "tested",
                SupportStatus::Untested => "untested",
                SupportStatus::Unsupported => "unsupported (untested)",
            },
            self.support.note
        ));
        out.push_str(&format!(
            "package manager: {} | systemd: {} (running: {}) | firewall: {}\n",
            self.package_manager.as_str(),
            self.systemd,
            self.systemd_running,
            match self.firewall {
                Firewall::Ufw => "ufw",
                Firewall::Firewalld => "firewalld",
                Firewall::Unknown => "unknown",
            }
        ));
        out.push_str(&format!(
            "shells: {} | python3: {} | curl: {} | tar: {} | timeout: {} | root: {} | sudo: {}\n",
            if self.shells.is_empty() {
                "none".to_string()
            } else {
                self.shells.join(",")
            },
            self.python3,
            self.curl,
            self.tar,
            self.timeout,
            self.root,
            self.sudo
        ));
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_os_release_and_normalizes_family() {
        let sample = "NAME=\"Rocky Linux\"\nID=\"rockylinux\"\nVERSION_ID=\"9.4\"\nID_LIKE=\"rhel centos fedora\"\n";
        let fp = fingerprint_from_os_release(sample, "aarch64");
        assert_eq!(fp.family, "rocky");
        assert_eq!(fp.version, "9.4");
        assert_eq!(fp.arch, "arm64");
        let fp = fingerprint_from_os_release("ID=almalinux\nVERSION_ID=8.10\n", "x86_64");
        assert_eq!(fp.family, "almalinux");
        assert_eq!(fp.arch, "x86_64");
    }

    #[test]
    fn marks_matrix_and_unverified_systems_explicitly() {
        assert_eq!(
            assess_support("ubuntu", "24.04").status,
            SupportStatus::Tested
        );
        assert_eq!(
            assess_support("rocky", "9.4").status,
            SupportStatus::Untested
        );
        assert_eq!(
            assess_support("almalinux", "8.10").status,
            SupportStatus::Untested
        );
        let other = assess_support("gentoo", "2.14");
        assert_eq!(other.status, SupportStatus::Unsupported);
        assert!(other.note.contains("unverified"));
    }

    #[test]
    fn package_manager_binary_mapping() {
        assert_eq!(detect_package_manager(), detect_package_manager());
        assert_eq!(PackageManager::Apt.binary(), "apt-get");
        assert_eq!(PackageManager::Dnf.binary(), "dnf");
        assert_eq!(PackageManager::Yum.binary(), "yum");
        assert_eq!(PackageManager::Zypper.binary(), "zypper");
        assert_eq!(PackageManager::Unknown.as_str(), "unknown");
    }

    #[test]
    fn script_env_exposes_capability_contract() {
        let caps = detect();
        let env = caps.script_env();
        assert_eq!(env["KSHOP_PKG_MANAGER"], caps.package_manager.as_str());
        assert_eq!(env["KSHOP_SYSTEMD"], caps.systemd.to_string());
        assert!(matches!(
            env["KSHOP_SUPPORT_STATUS"].as_str(),
            "tested" | "untested" | "unsupported"
        ));
        assert!(!caps.format_report().is_empty());
    }
}
