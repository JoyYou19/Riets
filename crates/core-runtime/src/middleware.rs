use std::{
    net::{IpAddr, SocketAddr},
    num::NonZeroU32,
    sync::Arc,
    time::Instant,
};
//Auth
use crate::{AppState, http_response::HttpError};

use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderValue, StatusCode, header},
    middleware::Next,
    response::{IntoResponse, Response},
};
use core_auth::{Principal, Token};
//use core_auth::{Principal, Token};
use core_protocol::{
    errors::CorelamoError::{self},
    format::Format,
};
use governor::{DefaultKeyedRateLimiter, Quota, RateLimiter};
use slog::{error, o, warn};
use uuid::Uuid;
/// Login attempts allowed per minute from one address.
const LOGINS_PER_MINUTE: NonZeroU32 = NonZeroU32::MIN.saturating_add(9);

/// Above this many remembered addresses, the idle ones are dropped.
const MAX_TRACKED_ADDRESSES: usize = 10_000;

#[derive(Clone)]
pub(crate) struct LoginLimits {
    pub(crate) limiter: LoginLimiter,
    pub(crate) trusted_proxies: Arc<Vec<IpAddr>>,
}

/// The address a login is counted for. The last `X-Forwarded-For` entry is the one our own
/// proxy added; earlier ones come from the client and can be faked.
fn login_address(connected: IpAddr, request: &Request, trusted_proxies: &[IpAddr]) -> IpAddr {
    if !trusted_proxies.contains(&connected) {
        return connected;
    }
    request
        .headers()
        .get_all("x-forwarded-for")
        .iter()
        .next_back()
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.rsplit(',').next())
        .and_then(|address| address.trim().parse::<IpAddr>().ok())
        .map_or(connected, |address| address.to_canonical())
}
//INFO: everything later will need these two to return
#[derive(Debug, Clone)]
pub(crate) struct RequestContext {
    pub format: Format,
    pub pretty: bool,
    pub request_id: Uuid,
    pub instance: String,
    pub time_start: Instant,
}

fn resolve_accept(state: &AppState, request: &Request) -> Result<(Format, Option<bool>), String> {
    let accept = request
        .headers()
        .get(header::ACCEPT)
        .and_then(|v| v.to_str().ok());

    let mut pretty: Option<bool> = None;
    if let Some(accept) = accept {
        for media_range in accept.split(',') {
            let mut parts = media_range.split(';');
            let media = parts.next().unwrap_or("").trim();
            if !media.eq_ignore_ascii_case("application/json")
                && media != "*/*"
                && media != "application/*"
            {
                continue;
            }
            for param in parts {
                let param = param.trim();
                let Some((key, value)) = param.split_once('=') else {
                    continue;
                };
                if key.trim().eq_ignore_ascii_case("pretty") {
                    let value = value.trim();
                    if value.eq_ignore_ascii_case("false") {
                        pretty = Some(false);
                    } else if value.eq_ignore_ascii_case("true") {
                        pretty = Some(true);
                    }
                }
            }
        }
    }

    //HARDCODES JSON
    Ok((state.default_format, pretty))
}

pub(crate) async fn request_context_middleware(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let request_id = Uuid::new_v4();
    let start = Instant::now();
    let instance = request.uri().path().to_owned();
    let log = slog_scope::logger().new(o!("component"=> "middleware"));
    let (format, pretty_override) = match resolve_accept(&state, &request) {
        Ok(v) => v,
        Err(subtype) => {
            let ctx = RequestContext {
                format: state.default_format,
                pretty: state.default_pretty,
                request_id,
                instance,
                time_start: start,
            };
            return {
                warn!(log, "The format is unsupported"; "format" => %subtype);
                HttpError::from_corelamo(
                    &CorelamoError::UnsupportedFormat(format!("unsupported format: '{subtype}'")),
                    &ctx,
                )
                .into_response()
            };
        }
    };
    let pretty = pretty_override.unwrap_or(state.default_pretty);
    request.extensions_mut().insert(RequestContext {
        format,
        pretty,
        request_id,
        instance,
        time_start: start,
    });

    next.run(request).await
}

pub(crate) type LoginLimiter = Arc<DefaultKeyedRateLimiter<IpAddr>>;

pub(crate) fn new_login_limiter() -> LoginLimiter {
    Arc::new(RateLimiter::keyed(Quota::per_minute(LOGINS_PER_MINUTE)))
}

pub(crate) async fn login_rate_limit_middleware(
    State(LoginLimits {
        limiter,
        trusted_proxies,
    }): State<LoginLimits>,
    ConnectInfo(client): ConnectInfo<SocketAddr>,
    request: Request,
    next: Next,
) -> Response {
    if limiter.len() > MAX_TRACKED_ADDRESSES {
        limiter.retain_recent();
    }
    let address = login_address(client.ip().to_canonical(), &request, &trusted_proxies);
    if limiter.check_key(&address).is_ok() {
        return next.run(request).await;
    }

    let log = slog_scope::logger().new(o!("component"=> "middleware"));
    warn!(log, "too many login attempts"; "address" => %address);
    let Some(ctx) = request.extensions().get::<RequestContext>() else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    let mut response = HttpError {
        code: "too_many_requests".to_owned(),
        title: "Too many requests".to_owned(),
        status: StatusCode::TOO_MANY_REQUESTS,
        detail: "too many login attempts, try again in a minute".to_owned(),
        instance: ctx.instance.clone(),
        request_id: ctx.request_id,
        format: ctx.format,
        time_taken_ms: crate::http_response::millis_precise(ctx.time_start.elapsed()),
    }
    .into_response();
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("60"));
    response
}
pub(crate) async fn auth_middleware(
    State(state): State<AppState>,
    mut request: Request,
    next: Next,
) -> Response {
    let log = slog_scope::logger().new(o!("component"=> "middleware"));
    let Some(ctx) = request.extensions().get::<RequestContext>().cloned() else {
        error!(log, "auth: request context missing; middleware order is wrong";
            "method" => %request.method(), "uri" => %request.uri());
        return StatusCode::INTERNAL_SERVER_ERROR.into_response();
    };
    let token: Option<String> = request
        .headers()
        .get("X-Corelamo-Key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let Some(token) = token else {
        warn!(log, "rejected request: missing auth token";
        "method" => %request.method(), "uri" => %request.uri(), "request_id" => %ctx.request_id);
        let mut response = HttpError::from_corelamo(
            &CorelamoError::Unauthorized("missing X-Corelamo-Key header".to_owned()),
            &ctx,
        )
        .into_response();
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Corelamo-Key"),
        );
        return response;
    };

    let principal = {
        let Ok(auth) = state.auth.read() else {
            error!(log, "auth service unavailable: lock poisoned";
                "method" => %request.method(), "uri" => %request.uri(), "request_id" => %ctx.request_id);
            return HttpError::from_corelamo(
                &CorelamoError::Internal("authentication is unavailable".to_owned()),
                &ctx,
            )
            .into_response();
        };
        auth.authenticate(&Token(token))
    }; // <- auth (the lock guard) is dropped here, before any .await

    if let Some(principal) = principal {
        request.extensions_mut().insert(principal);
        next.run(request).await
    } else {
        // never log the request itself: its headers hold the key
        warn!(log, "rejected request: invalid or expired token";
    "method" => %request.method(), "uri" => %request.uri(), "request_id" => %ctx.request_id);
        let mut response = HttpError::from_corelamo(
            &CorelamoError::Unauthorized("invalid or expired token".to_owned()),
            &ctx,
        )
        .into_response();
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            HeaderValue::from_static("Corelamo-Key"),
        );
        response
    }
}

pub(crate) async fn disabled_auth_middleware(mut request: Request, next: Next) -> Response {
    let principal = Principal::new("anonymous").with_role("admin");

    request.extensions_mut().insert(principal);

    next.run(request).await
}
/// Runs the request in its own task, so it finishes even if the client disconnects or the
/// request times out. For requests that change something and must not stop halfway.
pub(crate) async fn run_to_completion(request: Request, next: Next) -> Response {
    let context = request.extensions().get::<RequestContext>().cloned();
    match tokio::spawn(next.run(request)).await {
        Ok(response) => response,
        Err(join_error) => {
            error!(slog_scope::logger(), "request task panicked"; "error" => %join_error);
            let Some(context) = context else {
                return StatusCode::INTERNAL_SERVER_ERROR.into_response();
            };
            HttpError::from_corelamo(
                &CorelamoError::Internal(format!("request task panicked: {join_error}")),
                &context,
            )
            .into_response()
        }
    }
}
