use crate::{disk_review::DiskReview as Review, review::Action};
use anyhow::Result;
use axum::{
    extract::{DefaultBodyLimit, Query, State},
    http::{HeaderMap, StatusCode},
    middleware::{self, Next},
    response::{Html, IntoResponse, Response},
    routing::{get, post},
    Json, Router,
};
use serde::Deserialize;
use serde_json::{json, Value};
use std::{
    io::{Read, Write},
    sync::{Arc, Mutex},
};
#[derive(Clone)]
struct App {
    review: Arc<Mutex<Review>>,
    token: String,
    origin: String,
    host: String,
}
#[derive(Default, Deserialize)]
struct Page {
    #[serde(default)]
    offset: usize,
    topic: Option<String>,
    message: Option<String>,
    kind: Option<String>,
}
#[derive(Deserialize)]
struct Edit {
    revision: u64,
    action: Action,
}
type ApiResult = std::result::Result<Json<Value>, (StatusCode, String)>;
fn failure(error: impl std::fmt::Display) -> (StatusCode, String) {
    (StatusCode::BAD_REQUEST, error.to_string())
}
async fn guard(State(app): State<App>, request: axum::extract::Request, next: Next) -> Response {
    let headers = request.headers();
    if headers.get("host").and_then(|s| s.to_str().ok()) != Some(&app.host) {
        return StatusCode::FORBIDDEN.into_response();
    }
    if request.uri().path().starts_with("/api/") {
        if headers.get("authorization").and_then(|s| s.to_str().ok())
            != Some(&format!("Bearer {}", app.token))
        {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        if request.method() != axum::http::Method::GET
            && headers.get("origin").and_then(|s| s.to_str().ok()) != Some(&app.origin)
        {
            return StatusCode::FORBIDDEN.into_response();
        }
    }
    let mut response = next.run(request).await;
    for (key,value) in [("cache-control","no-store"),("x-content-type-options","nosniff"),("referrer-policy","no-referrer"),("content-security-policy","default-src 'self'; script-src 'self'; style-src 'self'; connect-src 'self'; img-src 'none'; frame-ancestors 'none'; base-uri 'none'; form-action 'none'")] {response.headers_mut().insert(key,value.parse().unwrap());}
    response
}
async fn state(State(app): State<App>, Query(page): Query<Page>) -> ApiResult {
    let r = app.review.lock().map_err(failure)?;
    Ok(Json(r.state(page.offset).map_err(failure)?))
}
async fn messages(State(app): State<App>, Query(page): Query<Page>) -> ApiResult {
    let r = app.review.lock().map_err(failure)?;
    Ok(Json(
        r.messages(
            page.topic
                .as_deref()
                .ok_or_else(|| failure("missing topic"))?,
            page.offset,
        )
        .map_err(failure)?,
    ))
}
async fn mappings(State(app): State<App>, Query(page): Query<Page>) -> ApiResult {
    let r = app.review.lock().map_err(failure)?;
    Ok(Json(r.mappings(page.offset).map_err(failure)?))
}
async fn details(State(app): State<App>, Query(page): Query<Page>) -> ApiResult {
    let r = app.review.lock().map_err(failure)?;
    Ok(Json(
        r.details(
            page.message
                .as_deref()
                .ok_or_else(|| failure("missing message"))?,
            page.kind
                .as_deref()
                .ok_or_else(|| failure("missing kind"))?,
            page.offset,
        )
        .map_err(failure)?,
    ))
}
async fn edit(State(app): State<App>, Json(edit): Json<Edit>) -> ApiResult {
    let mut r = app.review.lock().map_err(failure)?;
    if edit.revision != r.plan.header.revision {
        return Err((
            StatusCode::CONFLICT,
            "stale revision; reload before editing".into(),
        ));
    }
    r.apply(edit.revision, edit.action).map_err(failure)?;
    Ok(Json(json!({"revision":r.plan.header.revision})))
}
async fn export(State(app): State<App>, headers: HeaderMap) -> ApiResult {
    let r = app.review.lock().map_err(failure)?;
    let expected = headers
        .get("x-plan-revision")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok());
    if expected != Some(r.plan.header.revision) {
        return Err((StatusCode::CONFLICT, "stale revision".into()));
    }
    Ok(Json(json!({"path":r.export().map_err(failure)?})))
}
pub fn serve(review: Review, port: u16) -> Result<()> {
    let mut entropy = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut entropy)?;
    let token = entropy
        .iter()
        .map(|v| format!("{v:02x}"))
        .collect::<String>();
    let runtime = tokio::runtime::Runtime::new()?;
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, port)).await?;
        let host = listener.local_addr()?.to_string();
        let origin = format!("http://{host}");
        let app = App {
            review: Arc::new(Mutex::new(review)),
            token: token.clone(),
            origin: origin.clone(),
            host,
        };
        let router = Router::new()
            .route(
                "/",
                get(|| async { Html(include_str!("../web/index.html")) }),
            )
            .route(
                "/app.js",
                get(|| async {
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/javascript")],
                        include_str!("../web/app.js"),
                    )
                }),
            )
            .route(
                "/style.css",
                get(|| async {
                    (
                        [(axum::http::header::CONTENT_TYPE, "text/css")],
                        include_str!("../web/style.css"),
                    )
                }),
            )
            .route("/api/state", get(state))
            .route("/api/messages", get(messages))
            .route("/api/mappings", get(mappings))
            .route("/api/details", get(details))
            .route("/api/action", post(edit))
            .route("/api/export", post(export))
            .layer(DefaultBodyLimit::max(1024 * 1024))
            .layer(middleware::from_fn_with_state(app.clone(), guard))
            .with_state(app);
        println!("{origin}/#token={token}");
        std::io::stdout().flush()?;
        axum::serve(listener, router).await?;
        Ok(())
    })
}
