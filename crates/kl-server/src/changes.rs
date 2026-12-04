//! The Changes API: what the agent changed in a session's repository, the diff of one file, and (for a phone
//! allowed to) commit and push. Same sign-in, Origin and CSRF rules as the rest of the API.

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::api::{err, AppState, Authed};
use crate::git::{self, Fail, Repo};

pub fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/sessions/{id}/changes", get(summary))
        .route("/api/sessions/{id}/changes/file", get(file))
        .route("/api/sessions/{id}/commit", post(commit))
        .route("/api/sessions/{id}/push", post(push))
        .route("/api/device/permissions", put(permissions))
}

fn fail(f: Fail) -> Response {
    let status = StatusCode::from_u16(f.status).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR);
    let mut body = json!({ "error": f.message, "code": f.code });
    if !f.output.is_empty() {
        body["output"] = json!(f.output);
    }
    (status, Json(body)).into_response()
}

/// Run blocking git work for a session's repository. `write`: use the agent's login environment.
/// The outer error is a ready response (no such session); the inner one is git's.
async fn with_repo<T: Send + 'static>(
    app: &AppState,
    id: &str,
    write: bool,
    f: impl FnOnce(Repo) -> Result<T, Fail> + Send + 'static,
) -> Result<Result<T, Fail>, Response> {
    let Some(s) = app.session(id) else { return Err(err(StatusCode::NOT_FOUND, "no such session")) };
    tokio::task::spawn_blocking(move || {
        let env = if write { git::env_for(s.pid, s.pid_start) } else { git::env_for(None, None) };
        Repo::open(&s.cwd, env).and_then(f)
    })
    .await
    .map_err(|_| err(StatusCode::INTERNAL_SERVER_ERROR, "git task failed"))
}

fn reply<T: serde::Serialize>(r: Result<Result<T, Fail>, Response>) -> Response {
    match r {
        Ok(Ok(v)) => Json(v).into_response(),
        Ok(Err(f)) => fail(f),
        Err(res) => res,
    }
}

/// `{repo: true, folder, branch, detached, initial, upstream, ahead, behind, files, moreFiles, mayCommit}`, or
/// `{repo: false, message, code, mayCommit}` when the session's folder is not in a repository (or is gone).
pub async fn summary(State(app): State<AppState>, Authed(me): Authed, Path(id): Path<String>) -> Response {
    let r = with_repo(&app, &id, false, |repo| {
        let folder = repo.root.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        repo.summary().map(|s| (folder, s))
    })
    .await;
    match r {
        Ok(Ok((folder, s))) => {
            let mut v = serde_json::to_value(s).unwrap_or(Value::Null);
            v["repo"] = json!(true);
            v["folder"] = json!(folder);
            v["mayCommit"] = json!(me.may_commit);
            Json(v).into_response()
        }
        Ok(Err(f)) if matches!(f.code, "not_repo" | "no_folder") => {
            Json(json!({ "repo": false, "message": f.message, "code": f.code, "mayCommit": me.may_commit })).into_response()
        }
        other => reply(other),
    }
}

#[derive(Deserialize)]
pub struct FileQuery {
    path: String,
}

pub async fn file(State(app): State<AppState>, Authed(_): Authed, Path(id): Path<String>, Query(q): Query<FileQuery>) -> Response {
    reply(with_repo(&app, &id, false, move |repo| repo.file_diff(&q.path)).await)
}

fn not_allowed() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({
            "error": "This phone may not commit or push. Turn on \u{201c}May commit and push\u{201d} in Settings.",
            "code": "not_allowed",
        })),
    )
        .into_response()
}

fn unconfirmed() -> Response {
    (StatusCode::BAD_REQUEST, Json(json!({ "error": "Confirm on the phone first.", "code": "confirm" }))).into_response()
}

#[derive(Deserialize)]
pub struct CommitBody {
    message: String,
    paths: Vec<String>,
    #[serde(default)]
    confirm: bool,
}

/// Stage exactly the chosen files and commit them. Hooks run; on failure their output comes back.
pub async fn commit(State(app): State<AppState>, Authed(me): Authed, Path(id): Path<String>, Json(body): Json<CommitBody>) -> Response {
    if !me.may_commit {
        return not_allowed();
    }
    if !body.confirm {
        return unconfirmed();
    }
    if body.paths.len() > git::MAX_FILES {
        return err(StatusCode::BAD_REQUEST, "too many files");
    }
    tracing::info!(device = %me.id, session = %id, files = body.paths.len(), "commit from phone");
    reply(with_repo(&app, &id, true, move |repo| repo.commit(&body.paths, &body.message)).await)
}

#[derive(Deserialize)]
pub struct PushBody {
    #[serde(default)]
    confirm: bool,
}

/// Push the current branch to its upstream (never forced).
pub async fn push(State(app): State<AppState>, Authed(me): Authed, Path(id): Path<String>, Json(body): Json<PushBody>) -> Response {
    if !me.may_commit {
        return not_allowed();
    }
    if !body.confirm {
        return unconfirmed();
    }
    tracing::info!(device = %me.id, session = %id, "push from phone");
    reply(with_repo(&app, &id, true, |repo| repo.push()).await)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionsBody {
    may_commit: bool,
}

/// This phone's own permissions (a phone can change only its own).
pub async fn permissions(State(app): State<AppState>, Authed(me): Authed, Json(body): Json<PermissionsBody>) -> Response {
    let ok = app.auth.lock().unwrap().update_device(&me.id, |d| d.may_commit = body.may_commit);
    if !ok {
        return err(StatusCode::UNAUTHORIZED, "sign in first");
    }
    tracing::info!(device = %me.id, may_commit = body.may_commit, "device permission changed from the phone");
    Json(json!({ "mayCommit": body.may_commit })).into_response()
}
