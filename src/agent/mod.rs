//! 控制端与 knoshop-agent 共享的协议与纯逻辑模块。
//!
//! 两个二进制都以 `#[path]` 引入本目录源码，避免把控制端依赖带入目标机静态二进制。

#![allow(dead_code)]

pub mod config;
pub mod deploy;
pub mod nginx;
pub mod protocol;
