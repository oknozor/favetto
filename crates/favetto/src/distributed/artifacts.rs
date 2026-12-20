//! Artifact upload/download endpoint for distributed workers.
//!
//! Workers upload git bundles, patches, and output files to the daemon when
//! they cannot push to a git remote. Uploads are authenticated with a
//! short-lived scoped token and verified by SHA-256.

use std::sync::Arc;

use axum::body::Bytes;
use axum::extract::{Path as AxumPath, State as AxumState};
use axum::http::{HeaderMap, StatusCode};
use axum::response::IntoResponse;
use tracing::{info, warn};
use uuid::Uuid;

use crate::db;
use crate::state::State;

/// POST /artifacts/:task_id/:run_id/:kind — upload an artifact.
///
/// Headers:
/// - `Authorization: Bearer <artifact-token>` (short-lived, scoped)
/// - `X-SHA256: <hex>` (expected digest)
/// - `X-Path-Or-Ref: <path>` (logical path or git ref)
pub async fn upload_artifact(
    AxumState(state): AxumState<Arc<State>>,
    AxumPath((task_id, run_id, kind)): AxumPath<(String, String, String)>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    // Verify the artifact upload token.
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));

    let Some(token) = token else {
        return StatusCode::UNAUTHORIZED.into_response();
    };

    // For v1, artifact tokens are worker tokens. A future version will use
    // short-lived scoped tokens issued per-lease.
    let worker_name = match db::verify_worker_token(&state.db, token).await {
        Ok(Some(name)) => name,
        Ok(None) => return StatusCode::UNAUTHORIZED.into_response(),
        Err(e) => {
            warn!(error = %e, "artifact token verification failed");
            return StatusCode::INTERNAL_SERVER_ERROR.into_response();
        }
    };

    // Parse IDs.
    let Ok(task_uuid) = Uuid::parse_str(&task_id) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Ok(run_uuid) = Uuid::parse_str(&run_id) else {
        return StatusCode::BAD_REQUEST.into_response();
    };

    // Verify SHA-256 if provided.
    let sha256 = headers
        .get("x-sha256")
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());

    if let Some(ref expected) = sha256 {
        use sha2::{Digest, Sha256};
        let actual = hex::encode(Sha256::digest(&body));
        if &actual != expected {
            warn!(expected = %expected, actual = %actual, "artifact SHA-256 mismatch");
            return StatusCode::BAD_REQUEST.into_response();
        }
    }

    // Enforce size cap.
    let max_bytes = 256 * 1024 * 1024; // 256 MiB default cap
    if body.len() as u64 > max_bytes {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }

    // Sanitize the path-or-ref to prevent traversal.
    let path_or_ref = headers
        .get("x-path-or-ref")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("artifact")
        .to_string();

    if path_or_ref.contains("..") || path_or_ref.starts_with('/') {
        return StatusCode::BAD_REQUEST.into_response();
    }

    // Store the artifact.
    let artifact_dir = state.config.distributed.artifact_dir.clone();
    let expanded_dir = crate::paths::expand_tilde(artifact_dir);
    let store_dir = expanded_dir.join(&task_id).join(&run_id);

    if let Err(e) = std::fs::create_dir_all(&store_dir) {
        warn!(error = %e, "failed to create artifact directory");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }

    let file_name = format!("{}-{}", kind, sanitize_filename(&path_or_ref));
    let file_path = store_dir.join(&file_name);

    if let Err(e) = std::fs::write(&file_path, &body) {
        warn!(error = %e, "failed to write artifact");
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    }

    // Record metadata in SQLite.
    let manifest = favetto_core::worker::ArtifactManifest {
        kind: kind.clone(),
        path_or_ref: file_path.display().to_string(),
        sha256,
        size_bytes: Some(body.len() as u64),
    };

    match db::insert_artifact(&state.db, task_uuid, run_uuid, &manifest).await {
        Ok(info) => {
            info!(
                artifact_id = %info.id,
                task_id = %task_id,
                run_id = %run_id,
                kind = %kind,
                size = body.len(),
                worker = %worker_name,
                "artifact uploaded"
            );
            (
                StatusCode::CREATED,
                axum::Json(serde_json::json!({
                    "id": info.id,
                    "kind": info.kind,
                    "size_bytes": info.size_bytes,
                })),
            )
                .into_response()
        }
        Err(e) => {
            warn!(error = %e, "failed to record artifact metadata");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    }
}

/// GET /artifacts/:task_id/:run_id/:artifact_id — download an artifact.
pub async fn download_artifact(
    AxumState(state): AxumState<Arc<State>>,
    AxumPath((task_id, _run_id, artifact_id)): AxumPath<(String, String, String)>,
    headers: HeaderMap,
) -> impl IntoResponse {
    // Verify the token (client bearer token or worker token).
    let token = headers
        .get("authorization")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Bearer "));

    let Some(token) = token else {
        return StatusCode::UNAUTHORIZED.into_response();
    };

    // Accept either a client bearer token or a worker token.
    let client_ok = state.token.verify(token);
    let worker_ok = matches!(db::verify_worker_token(&state.db, token).await, Ok(Some(_)));

    if !client_ok && !worker_ok {
        return StatusCode::UNAUTHORIZED.into_response();
    }

    let Ok(artifact_uuid) = Uuid::parse_str(&artifact_id) else {
        return StatusCode::BAD_REQUEST.into_response();
    };

    // Look up the artifact metadata.
    let artifacts =
        match db::list_artifacts_for_task(&state.db, Uuid::parse_str(&task_id).unwrap_or_default())
            .await
        {
            Ok(a) => a,
            Err(e) => {
                warn!(error = %e, "failed to list artifacts");
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            }
        };

    let Some(artifact) = artifacts.iter().find(|a| a.id == artifact_uuid) else {
        return StatusCode::NOT_FOUND.into_response();
    };

    let Some(ref path) = artifact.path_or_ref else {
        return StatusCode::NOT_FOUND.into_response();
    };

    match std::fs::read(path) {
        Ok(bytes) => {
            let mut response = (StatusCode::OK, bytes).into_response();
            response.headers_mut().insert(
                axum::http::header::CONTENT_TYPE,
                "application/octet-stream".parse().unwrap_or_else(|_| {
                    axum::http::header::HeaderValue::from_static("application/octet-stream")
                }),
            );
            response
        }
        Err(_) => StatusCode::NOT_FOUND.into_response(),
    }
}

/// Sanitize a filename component: strip path separators and dangerous chars.
fn sanitize_filename(name: &str) -> String {
    name.chars()
        .map(|c| match c {
            '/' | '\\' => '_',
            c if c.is_alphanumeric() || c == '-' || c == '_' || c == '.' => c,
            _ => '_',
        })
        .collect::<String>()
        .chars()
        .take(128)
        .collect()
}
