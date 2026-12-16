//! Web Terminal：WebSocket ↔ SSH PTY 通道桥接（远程），本机回退到管道 shell。
//!
//! 协议（text JSON）：客户端→服务端 `{"type":"input","data":…}` / `{"type":"resize","cols":…,"rows":…}`；
//! 服务端→客户端 `{"type":"output","data":…}` / `{"type":"exit"}` / `{"type":"error","message":…}`。
//! 输出按 UTF-8 有损解码，终端控制序列原样透传给 xterm.js。

use crate::http::routes::{query_server_id, require_user};
use crate::state::AppState;
use crate::store::ServerRow;
use axum::extract::ws::{Message, WebSocket, WebSocketUpgrade};
use axum::extract::{Query, State};
use axum::response::{IntoResponse, Response};
use futures::StreamExt;
use std::collections::HashMap;

const DEFAULT_COLS: u32 = 120;
const DEFAULT_ROWS: u32 = 32;

pub async fn terminal_ws(
    State(state): State<AppState>,
    user: axum::Extension<Option<crate::contracts::CurrentUser>>,
    Query(query): Query<HashMap<String, String>>,
    upgrade: WebSocketUpgrade,
) -> Response {
    let actor = match require_user(&user) {
        Ok(actor) => actor,
        Err(error) => return error.into_response(),
    };
    let server_id = query_server_id(&query);
    let server = match crate::core::components::check_server(&state.store, &server_id) {
        Ok(server) => server,
        Err(error) => return error.into_response(),
    };
    state
        .store
        .audit(
            &actor.username,
            "terminal-open",
            &server.id,
            Some(&server.host),
        )
        .ok();
    upgrade.on_upgrade(move |socket| terminal_bridge(socket, state, server))
}

fn output_frame(kind: &str, data: &str) -> String {
    serde_json::json!({ "type": kind, "data": data }).to_string()
}

async fn error_frame(socket: &mut WebSocket, message: &str) {
    let _ = socket
        .send(Message::Text(
            serde_json::json!({ "type": "error", "message": message })
                .to_string()
                .into(),
        ))
        .await;
}

async fn terminal_bridge(mut socket: WebSocket, state: AppState, server: ServerRow) {
    let banner = format!(
        "knoshop terminal → {}@{} [{}]\r\n输入 exit 或关闭抽屉结束会话。\r\n",
        server.username, server.host, server.kind
    );
    let _ = socket
        .send(Message::Text(output_frame("output", &banner).into()))
        .await;

    if server.kind == "local" {
        local_bridge(socket).await;
    } else {
        remote_bridge(socket, state, server).await;
    }
}

/// 远程：SSH PTY 双向桥。
async fn remote_bridge(mut socket: WebSocket, state: AppState, server: ServerRow) {
    let (handle, mut channel) = match crate::core::ssh::open_shell_channel(
        &server,
        &state.secret_box,
        DEFAULT_COLS,
        DEFAULT_ROWS,
    )
    .await
    {
        Ok(pair) => pair,
        Err(error) => {
            error_frame(&mut socket, &error.to_string()).await;
            return;
        }
    };

    loop {
        tokio::select! {
            message = socket.next() => match message {
                Some(Ok(Message::Text(text))) => match parse_input(&text) {
                    Input::Data(data) => {
                        if channel.data(data.as_bytes()).await.is_err() {
                            break;
                        }
                    }
                    Input::Resize(cols, rows) => {
                        let _ = channel.window_change(cols, rows, 0, 0).await;
                    }
                    Input::Close => break,
                    Input::Invalid => {}
                },
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(_)) => {}
                Some(Err(_)) => break,
            },
            output = channel.wait() => match output {
                Some(russh::ChannelMsg::Data { ref data }) => {
                    if socket
                        .send(Message::Text(output_frame("output", &String::from_utf8_lossy(data)).into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Some(russh::ChannelMsg::ExtendedData { ref data, .. }) => {
                    if socket
                        .send(Message::Text(output_frame("output", &String::from_utf8_lossy(data)).into()))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
                Some(russh::ChannelMsg::ExitStatus { .. }) => {}
                Some(russh::ChannelMsg::Close) | None => {
                    let _ = socket.send(Message::Text(output_frame("exit", "").into())).await;
                    break;
                }
                _ => {}
            },
        }
    }
    let _ = handle
        .disconnect(
            russh::Disconnect::ByApplication,
            "terminal closed",
            "english",
        )
        .await;
}

/// 本机：管道 shell（无伪终端，提示交互程序受限）。
async fn local_bridge(mut socket: WebSocket) {
    let _ = socket
        .send(Message::Text(
            output_frame(
                "output",
                "本机模式：管道 shell（无伪终端，vim/top 等全屏交互程序受限）\r\n",
            )
            .into(),
        ))
        .await;
    let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/bash".into());
    let mut child = match tokio::process::Command::new(&shell)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env("TERM", "dumb")
        .spawn()
    {
        Ok(child) => child,
        Err(error) => {
            error_frame(&mut socket, &format!("spawn {shell} failed: {error}")).await;
            return;
        }
    };
    let mut stdin = child.stdin.take().expect("piped stdin");
    let mut stdout = child.stdout.take().expect("piped stdout");
    let mut stderr = child.stderr.take().expect("piped stderr");
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    loop {
        let mut out_buf = [0u8; 8192];
        let mut err_buf = [0u8; 8192];
        tokio::select! {
            message = socket.next() => match message {
                Some(Ok(Message::Text(text))) => match parse_input(&text) {
                    Input::Data(data) => {
                        if stdin.write_all(data.as_bytes()).await.is_err() {
                            let _ = socket.send(Message::Text(output_frame("exit", "").into())).await;
                            break;
                        }
                        let _ = stdin.flush().await;
                    }
                    Input::Close => break,
                    _ => {}
                },
                Some(Ok(Message::Close(_))) | None => break,
                Some(Ok(_)) => {}
                Some(Err(_)) => break,
            },
            read = stdout.read(&mut out_buf) => match read {
                Ok(0) | Err(_) => {
                    let _ = socket.send(Message::Text(output_frame("exit", "").into())).await;
                    break;
                }
                Ok(n) => {
                    let chunk = String::from_utf8_lossy(&out_buf[..n]).to_string();
                    if socket.send(Message::Text(output_frame("output", &chunk).into())).await.is_err() {
                        break;
                    }
                }
            },
            read = stderr.read(&mut err_buf) => match read {
                Ok(0) | Err(_) => {}
                Ok(n) => {
                    let chunk = String::from_utf8_lossy(&err_buf[..n]).to_string();
                    if socket.send(Message::Text(output_frame("output", &chunk).into())).await.is_err() {
                        break;
                    }
                }
            },
        }
    }
    let _ = child.kill().await;
}

enum Input {
    Data(String),
    Resize(u32, u32),
    Close,
    Invalid,
}

fn parse_input(text: &str) -> Input {
    let value: serde_json::Value = match serde_json::from_str(text) {
        Ok(value) => value,
        Err(_) => return Input::Invalid,
    };
    match value.get("type").and_then(|v| v.as_str()) {
        Some("input") => match value.get("data").and_then(|v| v.as_str()) {
            Some(data) if data.len() <= 4096 => Input::Data(data.to_string()),
            _ => Input::Invalid,
        },
        Some("resize") => {
            let cols = value
                .get("cols")
                .and_then(|v| v.as_u64())
                .unwrap_or(DEFAULT_COLS as u64);
            let rows = value
                .get("rows")
                .and_then(|v| v.as_u64())
                .unwrap_or(DEFAULT_ROWS as u64);
            let clamp = |v: u64, max: u64| v.clamp(2, max) as u32;
            Input::Resize(clamp(cols, 500), clamp(rows, 300))
        }
        Some("close") => Input::Close,
        _ => Input::Invalid,
    }
}
