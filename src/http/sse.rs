//! SSE 日志流：支持 Last-Event-ID 从文件偏移续传（手册 §4.4）。

use crate::contracts::{JobEvent, LogEvent, StateEvent};
use crate::error::{AppError, AppResult};
use crate::state::AppState;
use axum::extract::{Path, Query, State};
use axum::response::sse::{Event, KeepAlive, Sse};
use futures::stream::Stream;
use std::collections::HashMap;
use std::convert::Infallible;
use tokio_stream::wrappers::BroadcastStream;
use tokio_stream::StreamExt;

pub async fn job_stream(
    State(state): State<AppState>,
    Path(id): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    headers: axum::http::HeaderMap,
) -> AppResult<Sse<impl Stream<Item = Result<Event, Infallible>>>> {
    if state.store.get_job(&id)?.is_none() {
        return Err(AppError::not_found("job not found"));
    }

    let after_seq: i64 = query
        .get("after")
        .and_then(|v| v.parse().ok())
        .or_else(|| {
            headers
                .get("last-event-id")
                .and_then(|v| v.to_str().ok())
                .and_then(|v| v.parse().ok())
        })
        .unwrap_or(0);

    let replay: Vec<JobEvent> = state
        .store
        .logs_after(&id, after_seq, 5000)?
        .into_iter()
        .map(JobEvent::Log)
        .collect();

    let receiver = state.subscribe(&id);
    let live = BroadcastStream::new(receiver).filter_map(|result| match result {
        Ok(event) => Some(event),
        Err(_) => None,
    });

    let job_id = id.clone();
    let stream = futures::stream::iter(replay).chain(live).map(move |event| {
        Ok(match event {
            JobEvent::Log(log) => log_event(&job_id, log),
            JobEvent::State(state) => state_event(&job_id, state),
            JobEvent::Progress(progress) => data_event(&job_id, "progress", progress),
            JobEvent::Install(install) => data_event(&job_id, "install", install),
            JobEvent::Configure(configure) => data_event(&job_id, "configure", configure),
            JobEvent::Error(error) => data_event(&job_id, "error", error),
        })
    });

    Ok(Sse::new(stream).keep_alive(KeepAlive::default()))
}

fn log_event(job_id: &str, log: LogEvent) -> Event {
    Event::default()
        .event("log")
        .id(format!("{}:{}", job_id, log.seq))
        .data(serde_json::to_string(&log).unwrap_or_default())
}

fn state_event(job_id: &str, state: StateEvent) -> Event {
    Event::default()
        .event("state")
        .id(format!("{}:state:{}", job_id, uuid::Uuid::now_v7()))
        .data(serde_json::to_string(&state).unwrap_or_default())
}

fn data_event<T: serde::Serialize>(job_id: &str, name: &str, value: T) -> Event {
    Event::default()
        .event(name)
        .id(format!("{}:{}:{}", job_id, name, uuid::Uuid::now_v7()))
        .data(serde_json::to_string(&value).unwrap_or_default())
}
