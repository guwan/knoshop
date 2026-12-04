//! 脚本下载与 sha256 校验（手册 §11 脚本供应链）。

use crate::config::AppConfig;
use crate::contracts::ResolveResponse;
use crate::error::{AppError, AppResult, CODE_SCRIPT_CHECKSUM};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

pub async fn download(
    config: &AppConfig,
    script: &crate::contracts::ResolvedScript,
    dest_dir: &Path,
    file_name: &str,
) -> AppResult<PathBuf> {
    let base = config.scripts.base_url.trim_end_matches('/');
    let url = format!(
        "{}/{}/{}",
        base,
        script.script_ref,
        script.path.trim_start_matches('/')
    );
    tracing::info!(url = %url, script_ref = %script.script_ref, "fetching pack script");

    let response = reqwest::get(&url)
        .await
        .map_err(|e| AppError::internal(format!("script download failed: {e}")))?;
    if !response.status().is_success() {
        return Err(AppError::internal(format!(
            "script download failed: HTTP {}",
            response.status()
        ))
        .with_detail("url", url));
    }
    let bytes = response
        .bytes()
        .await
        .map_err(|e| AppError::internal(format!("script read failed: {e}")))?;

    if config.scripts.verify_sha256 {
        let actual = hex::encode(Sha256::digest(&bytes));
        if !actual.eq_ignore_ascii_case(&script.sha256) {
            return Err(AppError::new(
                axum::http::StatusCode::INTERNAL_SERVER_ERROR,
                CODE_SCRIPT_CHECKSUM,
                "script checksum mismatch",
            )
            .with_detail("expected", script.sha256.clone())
            .with_detail("actual", actual)
            .with_detail("url", url));
        }
    }

    std::fs::create_dir_all(dest_dir)?;
    let target = dest_dir.join(file_name);
    std::fs::write(&target, &bytes)?;
    Ok(target)
}

pub fn write_plan(dest_dir: &Path, plan: &ResolveResponse) -> AppResult<PathBuf> {
    std::fs::create_dir_all(dest_dir)?;
    let file = dest_dir.join("plan.json");
    std::fs::write(&file, serde_json::to_vec_pretty(plan)?)?;
    Ok(file)
}

pub fn scratch_dir(data_dir: &Path, job_id: &str) -> PathBuf {
    data_dir.join("jobs").join(job_id)
}
