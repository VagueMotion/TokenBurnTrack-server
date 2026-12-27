use std::sync::{Arc, Mutex, Once};
use std::time::Duration;

use axum::extract::rejection::{JsonRejection, PathRejection, QueryRejection};
use axum::extract::{DefaultBodyLimit, FromRequest, FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::uri::Authority;
use axum::http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{delete, get, post};
use axum::{Json, Router, middleware};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::Semaphore;
use tower_http::compression::CompressionLayer;
use tower_http::decompression::RequestDecompressionLayer;

use crate::auth::{self, AttemptLimit};
use crate::db::{Changes, Db, Identity, Pushed, Status};
use crate::model::Push;

pub const PROTOCOL: u32 = 2;
/// Applies to the decompressed body.
pub const MAX_BODY: usize = 16 * 1024 * 1024;
pub const MAX_PUSH_RECORDS: usize = 5000;
const DEFAULT_PAGE: usize = 1000;
const MAX_PAGE: usize = 5000;
const MAX_NAME_CHARS: usize = 64;
/// Each password hash needs 19 MiB of memory.
const PARALLEL_HASHES: usize = 2;

#[derive(Clone)]
pub struct App {
    db: Arc<Mutex<Db>>,
    attempts: Arc<AttemptLimit>,
    hashing: Arc<Semaphore>,
    setup_code_hash: String,
}

impl App {
    pub fn new(db: Db, setup_code: &str) -> App {
        App {
            db: Arc::new(Mutex::new(db)),
            attempts: Arc::default(),
            hashing: Arc::new(Semaphore::new(PARALLEL_HASHES)),
            setup_code_hash: auth::hash_secret(setup_code),
        }
    }

    async fn db<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Db) -> anyhow::Result<T> + Send + 'static,
    ) -> Result<T, ApiError> {
        let db = self.db.clone();
        blocking(move || f(&mut db.lock().unwrap_or_else(|e| e.into_inner()))).await
    }

    async fn hash<T: Send + 'static>(
        &self,
        f: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
    ) -> Result<T, ApiError> {
        let _permit = self
            .hashing
            .acquire()
            .await
            .map_err(|e| ApiError::from(anyhow::Error::from(e)))?;
        blocking(f).await
    }

    /// Checks a password and returns the account's stored hash.
    async fn verify(&self, username: Option<String>, password: String) -> Result<String, ApiError> {
        let account = self.db(|db| db.account()).await?;
        let Some((stored_name, hash)) = account else {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "setup_required",
                "create the login first",
            ));
        };
        self.begin_attempt()?;
        let checked = hash.clone();
        let password_ok = self
            .hash(move || Ok(auth::verify_password(&password, &checked)))
            .await?;
        if !password_ok || username.is_some_and(|u| u.trim() != stored_name) {
            return Err(ApiError::new(
                StatusCode::UNAUTHORIZED,
                "bad_credentials",
                "wrong username or password",
            ));
        }
        self.attempts.succeeded();
        Ok(hash)
    }

    fn begin_attempt(&self) -> Result<(), ApiError> {
        self.attempts.begin().map_err(|wait| ApiError {
            retry_after: Some(wait),
            ..ApiError::new(
                StatusCode::TOO_MANY_REQUESTS,
                "too_many_attempts",
                "too many failed attempts, try again in a minute",
            )
        })
    }
}

async fn blocking<T: Send + 'static>(
    f: impl FnOnce() -> anyhow::Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    Ok(tokio::task::spawn_blocking(f)
        .await
        .map_err(anyhow::Error::from)??)
}

#[derive(Debug)]
pub struct ApiError {
    status: StatusCode,
    code: &'static str,
    message: String,
    retry_after: Option<Duration>,
}

impl ApiError {
    fn new(status: StatusCode, code: &'static str, message: impl Into<String>) -> ApiError {
        ApiError {
            status,
            code,
            message: message.into(),
            retry_after: None,
        }
    }

    fn invalid(message: impl Into<String>) -> ApiError {
        ApiError::new(StatusCode::UNPROCESSABLE_ENTITY, "invalid", message)
    }
}

impl From<anyhow::Error> for ApiError {
    fn from(e: anyhow::Error) -> ApiError {
        eprintln!("error: {e:#}");
        ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "internal",
            "internal error, see the server log",
        )
    }
}

macro_rules! from_rejection {
    ($($rejection:ty),*) => {$(
        impl From<$rejection> for ApiError {
            fn from(e: $rejection) -> ApiError {
                ApiError::new(e.status(), "bad_request", e.body_text())
            }
        }
    )*};
}
from_rejection!(JsonRejection, QueryRejection, PathRejection);

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        let body = Json(json!({"error": {"code": self.code, "message": self.message}}));
        let mut response = (self.status, body).into_response();
        if let Some(wait) = self.retry_after {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, (wait.as_secs() + 1).into());
        }
        response
    }
}

#[derive(FromRequest)]
#[from_request(via(Json), rejection(ApiError))]
struct Body<T>(T);

impl FromRequestParts<App> for Identity {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, app: &App) -> Result<Identity, ApiError> {
        let token = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.split_once(' '))
            .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("bearer"))
            .map(|(_, token)| token.trim().to_owned());
        let identity = match token {
            Some(token) => app.db(move |db| db.authenticate(&token)).await?,
            None => None,
        };
        identity.ok_or_else(|| {
            ApiError::new(
                StatusCode::UNAUTHORIZED,
                "unauthorized",
                "missing, expired or revoked token",
            )
        })
    }
}

fn check_password(password: &str) -> Result<(), ApiError> {
    if password.chars().count() < auth::MIN_PASSWORD_CHARS {
        return Err(ApiError::invalid(format!(
            "the password needs at least {} characters",
            auth::MIN_PASSWORD_CHARS
        )));
    }
    if password.len() > auth::MAX_PASSWORD_BYTES {
        return Err(ApiError::invalid("the password is too long"));
    }
    Ok(())
}

fn check_name(what: &str, name: &str) -> Result<String, ApiError> {
    let name = name.trim();
    if name.is_empty()
        || name.chars().count() > MAX_NAME_CHARS
        || name.chars().any(char::is_control)
    {
        return Err(ApiError::invalid(format!(
            "the {what} must have 1 to {MAX_NAME_CHARS} characters"
        )));
    }
    Ok(name.to_owned())
}

async fn healthz(State(app): State<App>) -> Result<&'static str, ApiError> {
    app.db(|db| db.ping()).await?;
    Ok("ok")
}

#[derive(Serialize)]
struct Info {
    protocol: u32,
    version: &'static str,
    setup_required: bool,
}

async fn info(State(app): State<App>) -> Result<Json<Info>, ApiError> {
    let account = app.db(|db| db.account()).await?;
    Ok(Json(Info {
        protocol: PROTOCOL,
        version: env!("CARGO_PKG_VERSION"),
        setup_required: account.is_none(),
    }))
}

#[derive(Deserialize)]
struct SetupRequest {
    setup_code: String,
    username: String,
    password: String,
}

async fn setup(
    State(app): State<App>,
    Body(req): Body<SetupRequest>,
) -> Result<StatusCode, ApiError> {
    let exists = || {
        ApiError::new(
            StatusCode::CONFLICT,
            "already_set_up",
            "a login already exists",
        )
    };
    let username = check_name("username", &req.username)?;
    check_password(&req.password)?;
    if app.db(|db| db.account()).await?.is_some() {
        return Err(exists());
    }
    app.begin_attempt()?;
    if auth::hash_secret(req.setup_code.trim()) != app.setup_code_hash {
        return Err(ApiError::new(
            StatusCode::UNAUTHORIZED,
            "bad_setup_code",
            "wrong setup code, it must match SETUP_CODE on the server",
        ));
    }
    app.attempts.succeeded();
    let hash = app.hash(move || auth::hash_password(&req.password)).await?;
    if !app
        .db(move |db| db.create_account(&username, &hash))
        .await?
    {
        return Err(exists());
    }
    Ok(StatusCode::CREATED)
}

#[derive(Deserialize)]
struct LoginRequest {
    username: String,
    password: String,
    /// Name of the PC. Without it the token is a short browser session that cannot push.
    device: Option<String>,
}

#[derive(Serialize)]
struct LoginResponse {
    token: String,
}

async fn login(
    State(app): State<App>,
    Body(req): Body<LoginRequest>,
) -> Result<Json<LoginResponse>, ApiError> {
    let device = req
        .device
        .map(|d| check_name("device name", &d))
        .transpose()?;
    let hash = app.verify(Some(req.username), req.password).await?;
    let token = app
        .db(move |db| db.issue_token(device.as_deref(), &hash))
        .await?
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::UNAUTHORIZED,
                "bad_credentials",
                "the password was just changed",
            )
        })?;
    Ok(Json(LoginResponse { token }))
}

async fn logout(State(app): State<App>, id: Identity) -> Result<StatusCode, ApiError> {
    app.db(move |db| db.delete_token(&id.token_hash)).await?;
    Ok(StatusCode::NO_CONTENT)
}

#[derive(Deserialize)]
struct PasswordRequest {
    current: String,
    new: String,
}

async fn change_password(
    State(app): State<App>,
    id: Identity,
    Body(req): Body<PasswordRequest>,
) -> Result<StatusCode, ApiError> {
    check_password(&req.new)?;
    app.verify(None, req.current).await?;
    let hash = app.hash(move || auth::hash_password(&req.new)).await?;
    app.db(move |db| db.set_password(&hash, &id.token_hash))
        .await?;
    Ok(StatusCode::NO_CONTENT)
}

async fn status(State(app): State<App>, _: Identity) -> Result<Json<Status>, ApiError> {
    Ok(Json(app.db(|db| db.status()).await?))
}

async fn revoke_device(
    State(app): State<App>,
    _: Identity,
    id: Result<Path<i64>, PathRejection>,
) -> Result<StatusCode, ApiError> {
    let Path(device) = id?;
    if !app.db(move |db| db.revoke_device(device)).await? {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "not_found",
            "no such device",
        ));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn push(
    State(app): State<App>,
    id: Identity,
    Body(push): Body<Push>,
) -> Result<Json<Pushed>, ApiError> {
    let Some(device) = id.device else {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "device_required",
            "log in with a device name to push",
        ));
    };
    if push.len() > MAX_PUSH_RECORDS {
        return Err(ApiError::new(
            StatusCode::PAYLOAD_TOO_LARGE,
            "too_many_records",
            format!("at most {MAX_PUSH_RECORDS} records per request"),
        ));
    }
    push.validate().map_err(ApiError::invalid)?;
    Ok(Json(app.db(move |db| db.push(device, push)).await?))
}

#[derive(Deserialize)]
struct ChangesQuery {
    #[serde(default)]
    since: i64,
    limit: Option<usize>,
}

async fn changes(
    State(app): State<App>,
    _: Identity,
    query: Result<Query<ChangesQuery>, QueryRejection>,
) -> Result<Json<Changes>, ApiError> {
    let Query(q) = query?;
    let limit = q.limit.unwrap_or(DEFAULT_PAGE).clamp(1, MAX_PAGE);
    let changes = app.db(move |db| db.changes(q.since.max(0), limit)).await?;
    changes.map(Json).ok_or_else(|| {
        ApiError::new(
            StatusCode::CONFLICT,
            "cursor_ahead",
            "the cursor is newer than this server's data; start again from 0",
        )
    })
}

fn asset(content_type: &'static str, body: &'static str) -> impl IntoResponse + Clone {
    ([(header::CONTENT_TYPE, content_type)], body)
}

async fn security_headers(mut response: Response) -> Response {
    const HEADERS: [(HeaderName, &str); 5] = [
        (
            header::CONTENT_SECURITY_POLICY,
            "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self'; \
             base-uri 'none'; form-action 'none'; frame-ancestors 'none'",
        ),
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::REFERRER_POLICY, "no-referrer"),
        (header::CACHE_CONTROL, "no-store"),
        (header::X_FRAME_OPTIONS, "DENY"),
    ];
    for (name, value) in HEADERS {
        response
            .headers_mut()
            .insert(name, HeaderValue::from_static(value));
    }
    response
}

pub fn router(app: App) -> Router {
    let html = asset(
        "text/html; charset=utf-8",
        include_str!("../web/index.html"),
    );
    let js = asset(
        "text/javascript; charset=utf-8",
        include_str!("../web/app.js"),
    );
    let css = asset("text/css; charset=utf-8", include_str!("../web/style.css"));
    Router::new()
        .route("/", get(move || async move { html }))
        .route("/app.js", get(move || async move { js }))
        .route("/style.css", get(move || async move { css }))
        .route("/healthz", get(healthz))
        .route("/api/v1/info", get(info))
        .route("/api/v1/setup", post(setup))
        .route("/api/v1/login", post(login))
        .route("/api/v1/logout", post(logout))
        .route("/api/v1/password", post(change_password))
        .route("/api/v1/status", get(status))
        .route("/api/v1/devices/{id}", delete(revoke_device))
        .route("/api/v1/push", post(push))
        .route("/api/v1/changes", get(changes))
        .layer(DefaultBodyLimit::max(MAX_BODY))
        .layer(RequestDecompressionLayer::new())
        .layer(CompressionLayer::new())
        .layer(middleware::map_response(security_headers))
        .with_state(app)
}

const PROXY_HEADERS: [&str; 3] = ["x-forwarded-for", "x-forwarded-proto", "forwarded"];

async fn redirect(uri: Uri, headers: HeaderMap) -> Result<Response, ApiError> {
    static LOGGED: Once = Once::new();
    if PROXY_HEADERS.iter().any(|name| headers.contains_key(*name)) {
        let message = "a reverse proxy forwards plain HTTP to this server, \
                       set TBT_SYNC_TLS=off on the server";
        LOGGED.call_once(|| eprintln!("error: {message}"));
        return Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "proxy_needs_tls_off",
            message,
        ));
    }
    let host = headers
        .get(header::HOST)
        .and_then(|v| Authority::try_from(v.as_bytes()).ok())
        .filter(|host| !host.host().is_empty() && !host.as_str().contains('@'))
        .ok_or_else(|| {
            ApiError::new(
                StatusCode::BAD_REQUEST,
                "bad_request",
                "missing or invalid Host header",
            )
        })?;
    let path = uri.path_and_query().map_or("/", |p| p.as_str());
    let location = format!("https://{host}{path}");
    Ok((
        StatusCode::TEMPORARY_REDIRECT,
        [(header::LOCATION, location)],
    )
        .into_response())
}

pub fn redirect_router(app: App) -> Router {
    Router::new()
        .route("/healthz", get(healthz))
        .fallback(redirect)
        .layer(middleware::map_response(security_headers))
        .with_state(app)
}
