//! Login, logout and user management.

use std::sync::Arc;

use axum::Extension;
use axum::extract::{Path, State};
use axum::response::{IntoResponse, Response};
use core_auth::{Permission, Principal, Token, hash_password};
use core_protocol::command_response_definitions::LoginResponse;
use core_protocol::errors::CorelamoError;
use hyper::HeaderMap;
use serde::Deserialize;
use simd_json::json;
use slog::{o, warn};

use crate::AppState;
use crate::http_response::{HttpError, HttpOk};
use crate::middleware::RequestContext;
use super::{auth_unavailable, check_permission, require_body};

#[derive(Deserialize)]
struct LoginRequest {
    username: String,
    password: String,
}

#[derive(Deserialize)]
struct CreateUserRequest {
    username: String,
    password: String,
    roles: Vec<String>,
}

#[derive(Deserialize)]
struct UpdatePasswordRequest {
    password: String,
}

#[derive(Deserialize)]
struct UpdateRolesRequest {
    roles: Vec<String>,
}

pub(crate) async fn login_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    body: String,
) -> Response {
    let body = match require_body(body) {
        Ok(b) => b,
        Err(e) => {
            return HttpError::from_corelamo(&&e, &ctx).into_response();
        }
    };
    let mut buf = body.as_bytes().to_vec();
    let req: LoginRequest = match simd_json::from_slice(&mut buf) {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::InvalidData(format!("invalid login request:{e}")),
                &ctx,
            )
            .into_response();
        }
    };
    let auth = Arc::clone(&state.auth);
    let username = req.username.clone();
    let password = req.password.clone();
    // Argon2 is slow on purpose: off the async threads, under the read lock, so other
    // requests (which also only read) are not held up
    let token = match tokio::task::spawn_blocking(move || {
        let auth = auth.read().map_err(|_| ())?;
        Ok::<_, ()>(auth.login(&username, &password))
    })
    .await
    {
        Ok(Ok(token)) => token,
        _ => {
            return HttpError::from_corelamo(
                &CorelamoError::Internal("auth service unavailable".to_owned()),
                &ctx,
            )
            .into_response();
        }
    };

    match token {
        Ok(Some(token)) => {
            let resp = LoginResponse { token: token.0 };
            HttpOk::with_response("Login successful".to_owned(), resp, &ctx).into_response()
        }
        Ok(None) => HttpError::from_corelamo(
            &&&CorelamoError::Unauthorized("invalid username or password".to_owned()),
            &ctx,
        )
        .into_response(),
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}

pub(crate) async fn logout_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    headers: HeaderMap,
) -> Response {
    let Some(token) = headers.get("X-Corelamo-Key").and_then(|v| v.to_str().ok()) else {
        return HttpError::from_corelamo(
            &CorelamoError::Unauthorized("missing X-Corelamo-Key header".into()),
            &ctx,
        )
        .into_response();
    };
    let auth = match state.auth.read().map_err(auth_unavailable) {
        Ok(auth) => auth,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    auth.logout(&Token(token.to_owned()));
    HttpOk::new("logged out", &ctx).into_response()
}

pub(crate) async fn list_users_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, Permission::ListUsers) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let auth = Arc::clone(&state.auth);
    let listed = tokio::task::spawn_blocking(move || {
        let auth = auth.read().map_err(auth_unavailable)?;
        auth.list_users()
    })
    .await;
    let users = match listed {
        Ok(Ok(users)) => users,
        Ok(Err(e)) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
        Err(_) => {
            return HttpError::from_corelamo(
                &CorelamoError::Internal("auth service unavailable".to_owned()),
                &ctx,
            )
            .into_response();
        }
    };
    let log = slog_scope::logger().new(o!("component" => "handlers"));
    let data: Vec<_> = users
        .into_iter()
        .map(|(username, roles)| {
            match roles {
                Ok(roles) => json!({ "username": username, "roles": roles }),
                Err(reason) => {
                    warn!(log, "user record cannot be read"; "username" => &username, "error" => &reason);
                    json!({ "username": username, "roles": [], "error": reason })
                }
            }
        })
        .collect();
    HttpOk::with_data(
        format!("{} user(s)", data.len()),
        json!({ "users": data }),
        &ctx,
    )
    .into_response()
}

pub(crate) async fn create_user_handler(
    State(state): State<AppState>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, Permission::CreateUser) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let body = match require_body(body) {
        Ok(b) => b,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };
    let mut buf = body.as_bytes().to_vec();
    let req: CreateUserRequest = match simd_json::from_slice(&mut buf) {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::InvalidData(format!("invalid create-user request: {e}")),
                &ctx,
            )
            .into_response();
        }
    };
    let auth = Arc::clone(&state.auth);
    let username = req.username.clone();
    let created = tokio::task::spawn_blocking(move || {
        let hash = hash_password(&req.password)?;

        let mut auth = auth.write().map_err(auth_unavailable)?;
        auth.create_user(&principal, &req.username, &hash, &req.roles)
    })
    .await;

    match created {
        Ok(Ok(())) => HttpOk::new(format!("user '{username}' created"), &ctx).into_response(),
        Ok(Err(e)) => HttpError::from_corelamo(&e, &ctx).into_response(),
        Err(_) => HttpError::from_corelamo(
            &&CorelamoError::Internal("auth service unavailable".to_owned()),
            &ctx,
        )
        .into_response(),
    }
}

pub(crate) async fn delete_user_handler(
    State(state): State<AppState>,
    Path(username): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, Permission::DeleteUser) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let mut auth = match state.auth.write().map_err(auth_unavailable) {
        Ok(auth) => auth,
        Err(e) => return HttpError::from_corelamo(&&e, &ctx).into_response(),
    };
    match auth.delete_user(&principal, &username) {
        Ok(()) => HttpOk::new(format!("user '{username}' deleted"), &ctx).into_response(),
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}

pub(crate) async fn update_user_password_handler(
    State(state): State<AppState>,
    Path(username): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    let body = match require_body(body) {
        Ok(b) => b,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };
    if principal.id.0 != username
        && let Err(e) = check_permission(&state, &principal, Permission::UpdatePwd)
    {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }
    let mut buf = body.as_bytes().to_vec();
    let req: UpdatePasswordRequest = match simd_json::from_slice(&mut buf) {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::InvalidData(format!("invalid update-password request: {e}")),
                &ctx,
            )
            .into_response();
        }
    };

    let auth = Arc::clone(&state.auth);
    let target = username.clone();
    let updated = tokio::task::spawn_blocking(move || {
        // slow (Argon2), no lock held
        let hash = hash_password(&req.password)?;
        // short: the write lock only covers the store update; update_user_password checks
        // the permission again, since it may have changed while hashing
        let mut auth = auth.write().map_err(auth_unavailable)?;
        auth.update_user_password(&principal, &target, &hash)
    })
    .await;

    match updated {
        Ok(Ok(())) => {
            HttpOk::new(format!("password updated for '{username}'"), &ctx).into_response()
        }
        Ok(Err(e)) => HttpError::from_corelamo(&e, &ctx).into_response(),
        Err(_) => HttpError::from_corelamo(
            &CorelamoError::Internal("auth service unavailable".to_owned()),
            &ctx,
        )
        .into_response(),
    }
}

pub(crate) async fn update_user_roles_handler(
    State(state): State<AppState>,
    Path(username): Path<String>,
    Extension(ctx): Extension<RequestContext>,
    Extension(principal): Extension<Principal>,
    body: String,
) -> Response {
    if let Err(e) = check_permission(&state, &principal, Permission::UpdateRole) {
        return HttpError::from_corelamo(&e, &ctx).into_response();
    }

    let body = match require_body(body) {
        Ok(b) => b,
        Err(e) => {
            return HttpError::from_corelamo(&e, &ctx).into_response();
        }
    };
    let mut buf = body.as_bytes().to_vec();
    let req: UpdateRolesRequest = match simd_json::from_slice(&mut buf) {
        Ok(r) => r,
        Err(e) => {
            return HttpError::from_corelamo(
                &CorelamoError::InvalidData(format!("invalid update-roles request: {e}")),
                &ctx,
            )
            .into_response();
        }
    };

    let mut auth = match state.auth.write().map_err(auth_unavailable) {
        Ok(auth) => auth,
        Err(e) => return HttpError::from_corelamo(&e, &ctx).into_response(),
    };
    match auth.update_user_roles(&principal, &username, &req.roles) {
        Ok(()) => HttpOk::new(format!("roles updated for '{username}'"), &ctx).into_response(),
        Err(e) => HttpError::from_corelamo(&e, &ctx).into_response(),
    }
}
