use std::net::IpAddr;
use std::path::PathBuf;

use axum::extract::Query;
use axum::http::HeaderMap;
use laravel::http::middleware::LimitBody;
use laravel::http::{File, Next, middleware};
use laravel::prelude::{IntoResponse, Json, Params, Request, Response, Router, StatusCode};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{database_path, diagnostics, engine, jobs};

pub fn public_routes(router: &mut Router) {
    router.get("/", index);
    if diagnostics::enabled() {
        router.get("/logs", logs);
    }
    router.get("/static/{asset}", asset);
    router.get("/eink_pull", pull);
    router.get("/eink_signal", signal);
    router.get("/images/{filename}", image);
}

pub fn dashboard_routes(api: &mut Router) {
    api.get("/state", state);
    api.get("/thumb/{id}", thumb);
    api.post("/action", action)
        .middleware(dashboard_origin)
        .middleware(LimitBody::bytes(64 * 1024));
}

#[middleware]
pub async fn household_lan(request: Request, next: Next) -> Response {
    if !local_peer(request.ip()) {
        return failure(StatusCode::FORBIDDEN, "Trusted LAN access only");
    }
    next.run(request)
        .await
        .with_header("cross-origin-resource-policy", "same-origin")
        .with_header("referrer-policy", "no-referrer")
        .with_header("cache-control", "private, no-store")
}

fn local_peer(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => ip.is_loopback() || ip.is_private() || ip.is_link_local(),
        IpAddr::V6(ip) => ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local(),
    }
}

#[middleware]
async fn dashboard_origin(request: Request, next: Next) -> Response {
    // A browser on the LAN may also be visiting an unrelated site.
    if request.header("origin") != Some(laravel::config().app.url.as_str()) {
        return failure(StatusCode::FORBIDDEN, "Use the configured dashboard origin");
    }
    if !request.header("content-type").is_some_and(|value| {
        value
            .split(';')
            .next()
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case("application/json"))
    }) {
        return failure(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "Expected application/json",
        );
    }
    next.run(request).await
}

async fn logs() -> laravel::Result<Response> {
    Ok(
        match laravel::task::spawn_blocking(diagnostics::snapshot).await? {
            Ok(data) => Json(data).into_response(),
            Err(_) => failure(
                StatusCode::SERVICE_UNAVAILABLE,
                "Cannot read scan diagnostics",
            ),
        },
    )
}

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    offset: usize,
}

async fn state(Query(page): Query<Page>) -> laravel::Result<Response> {
    let result =
        laravel::task::spawn_blocking(move || engine::state_page(&database_path(), page.offset))
            .await?;
    Ok(match result {
        Ok(data) => Json(data).into_response(),
        Err(_) => failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read the catalog",
        ),
    })
}

async fn action(axum::Json(command): axum::Json<Value>) -> laravel::Result<Response> {
    if command["op"] == "scan" {
        jobs::enqueue().await?;
        return Ok(Json(json!({"ok":true})).with_status(StatusCode::ACCEPTED));
    }
    let rescore = command["op"] == "theme_save";
    let origin = laravel::config().app.url.clone();
    let result =
        laravel::task::spawn_blocking(move || engine::action(&database_path(), &origin, &command))
            .await?;
    Ok(match result {
        Ok(data) => {
            if rescore {
                jobs::enqueue_after_change().await?;
            }
            Json(data).into_response()
        }
        Err(message) => failure(StatusCode::UNPROCESSABLE_ENTITY, &message),
    })
}

#[derive(Deserialize)]
struct Pull {
    device_id: String,
    pull_id: String,
    cron_time: Option<String>,
    battery: Option<u8>,
}

async fn pull(headers: HeaderMap, Query(query): Query<Pull>) -> laravel::Result<Response> {
    let Some(token) = frame_token(&headers) else {
        return Ok(no_frame());
    };
    let origin = laravel::config().app.url.clone();
    let result = laravel::task::spawn_blocking(move || {
        engine::pull(
            &database_path(),
            &origin,
            &token,
            &query.device_id,
            &query.pull_id,
            query.cron_time.as_deref(),
            query.battery,
        )
    })
    .await?;
    Ok(frame_response(result))
}

#[derive(Deserialize)]
struct Signal {
    pull_id: String,
    success: u8,
}

async fn signal(headers: HeaderMap, Query(query): Query<Signal>) -> laravel::Result<Response> {
    let Some(token) = frame_token(&headers) else {
        return Ok(no_frame());
    };
    if query.success > 1 {
        return Ok(failure(StatusCode::BAD_REQUEST, "success must be 0 or 1"));
    }
    let result = laravel::task::spawn_blocking(move || {
        engine::signal(&database_path(), &token, &query.pull_id, query.success == 1)
    })
    .await?;
    Ok(frame_response(result))
}

fn frame_token(headers: &HeaderMap) -> Option<String> {
    let token = headers.get("x-access-token")?.to_str().ok()?;
    (!token.is_empty() && token.len() <= 512).then(|| token.to_owned())
}

fn frame_response(result: Result<Value, String>) -> Response {
    match result {
        Ok(data) => Json(data).into_response(),
        Err(message) if matches!(message.as_str(), "Unknown frame" | "Unknown receipt") => {
            no_frame()
        }
        Err(message) if message == "Invalid device request" => {
            failure(StatusCode::BAD_REQUEST, &message)
        }
        Err(_) => failure(
            StatusCode::SERVICE_UNAVAILABLE,
            "Frame service temporarily unavailable",
        ),
    }
}

fn no_frame() -> Response {
    failure(StatusCode::UNAUTHORIZED, "Frame request not accepted")
}

async fn image(Params(name): Params<String>) -> laravel::Result<Response> {
    let path =
        laravel::task::spawn_blocking(move || engine::image(&database_path(), &name)).await?;
    Ok(jpeg(path))
}

async fn thumb(Params(id): Params<String>) -> laravel::Result<Response> {
    let path = laravel::task::spawn_blocking(move || engine::thumb(&database_path(), &id)).await?;
    Ok(jpeg(path))
}

fn jpeg(path: Result<PathBuf, String>) -> Response {
    match path {
        // Laravel's file responder streams with Content-Length and never compresses the JPEG.
        Ok(path) => File::new(path).content_type("image/jpeg").into_response(),
        Err(_) => failure(StatusCode::NOT_FOUND, "Image not available"),
    }
}

async fn index() -> Response {
    include_str!("../static/index.html").with_header("content-type", "text/html; charset=utf-8")
        .with_header("content-security-policy", "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'")
}

async fn asset(Params(name): Params<String>) -> Response {
    let (mime, contents): (&str, &'static [u8]) = match name.as_str() {
        "style.css" => ("text/css", include_bytes!("../static/style.css")),
        "app.js" => ("text/javascript", include_bytes!("../static/app.js")),
        "stillroom.svg" => ("image/svg+xml", include_bytes!("../static/stillroom.svg")),
        "frame-study.svg" => ("image/svg+xml", include_bytes!("../static/frame-study.svg")),
        "spacegrotesk.woff2" => (
            "font/woff2",
            include_bytes!("../static/fonts/spacegrotesk.woff2"),
        ),
        "ibmplexsans.woff2" => (
            "font/woff2",
            include_bytes!("../static/fonts/ibmplexsans.woff2"),
        ),
        "ibmplexmono.woff2" => (
            "font/woff2",
            include_bytes!("../static/fonts/ibmplexmono.woff2"),
        ),
        "OFL.txt" => (
            "text/plain; charset=utf-8",
            include_bytes!("../static/fonts/OFL.txt"),
        ),
        _ => return failure(StatusCode::NOT_FOUND, "Asset not found"),
    };
    contents.with_header("content-type", mime)
}

fn failure(status: StatusCode, message: &str) -> Response {
    Json(json!({"error":message})).with_status(status)
}

#[cfg(test)]
mod tests {
    use super::local_peer;

    #[test]
    fn lan_policy_handles_dual_stack_listeners() -> Result<(), std::net::AddrParseError> {
        for host in [
            "127.0.0.1",
            "::1",
            "::ffff:192.168.10.3",
            "fd01::5",
            "fe80::a",
        ] {
            assert!(local_peer(host.parse()?), "expected LAN address: {host}");
        }
        for host in ["0.0.0.0", "::ffff:203.0.113.8", "2001:db8::8", "ff02::1"] {
            assert!(!local_peer(host.parse()?), "unexpected LAN address: {host}");
        }
        Ok(())
    }
}
