//! knoshop 控制端与 knoshop-agent 共享的协议与纯逻辑 crate。
//!
//! 两二进制通过标准 Cargo 依赖引用本 crate，统一事件模型、nginx/配置/部署探测
//! 与 JSON 工具只有一份事实来源，避免 `#[path]` 跨目录耦合与协议漂移。

#![allow(dead_code)]

pub mod config;
pub mod deploy;
pub mod nginx;
pub mod pack;
pub mod protocol;
