use std::net::IpAddr;
use std::path::PathBuf;

use axum::body::Body;
use axum::extract::Query;
use axum::http::HeaderMap;
use laravel::http::middleware::{LimitBody, Timeout};
use laravel::http::sse::EventStream;
use laravel::http::{File, Next, middleware};
use laravel::prelude::{IntoResponse, Json, Params, Request, Response, Router, StatusCode, ToSpan};
use laravel::stream::StreamExt;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio::process::Command;
use tokio::sync::{Mutex, RwLock};

use crate::{catalog, database_path, engine, jobs};

// Keep photo file writes/deletion from racing readers, including frame renditions.
static PHOTO_FILES: RwLock<Mutex<engine::PortraitCache>> =
    RwLock::const_new(Mutex::const_new(engine::PortraitCache::new()));
// Allow one portrait decode at a time without blocking more threads for a grid.
static PORTRAIT_RENDER: Mutex<()> = Mutex::const_new(());

pub fn public_routes(router: &mut Router) {
    router.get("/", index);
    router.get("/logs", logs);
    router.get("/static/{asset}", asset);
    router.get("/eink_pull", pull);
    router.get("/eink_signal", signal);
    router.get("/eink_images/{filename}", image);
}

pub fn dashboard_routes(api: &mut Router) {
    api.get("/state", state);
    api.get("/updates", updates);
    api.get("/thumb/{id}", thumb);
    api.get("/portrait/{id}", portrait);
    api.get("/frames/{id}/snapshot", snapshot);
    api.get("/photo-ids", photo_ids);
    api.get("/photos", photos);
    api.get("/photos/{id}", photo);
    api.get("/themes/{id}", theme);
    api.get("/subjects", subjects);
    api.get("/subjects/{id}", subject);
    api.get("/unnamed-subjects", unnamed_subjects);
    api.get("/subject-matches", subject_matches);
    api.post("/subjects", edit_subject)
        .middleware(dashboard_origin)
        .middleware(LimitBody::megabytes(2));
    api.post("/photos", upload)
        .middleware(dashboard_origin)
        .middleware(LimitBody::megabytes(256))
        .middleware(Timeout::after(3.minutes()));
    api.post("/action", action)
        .middleware(dashboard_origin)
        .middleware(LimitBody::bytes(64 * 1024))
        .middleware(Timeout::after(1.minutes()));
}

#[middleware]
pub async fn household_lan(request: Request, next: Next) -> Response {
    if !local_peer(request.ip()) {
        return failure(StatusCode::FORBIDDEN, "Trusted LAN access only");
    }
    // GET routes normally accept HEAD too. Even a header-only pull would
    // otherwise consume a scheduled offer without returning it to the frame.
    if request.path().starts_with("/eink_") && request.method() != "GET" {
        return failure(
            StatusCode::METHOD_NOT_ALLOWED,
            "Canvas requests require GET",
        )
        .with_header("allow", "GET");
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
    let expected = if request.path() == "/api/photos" {
        "application/octet-stream"
    } else {
        "application/json"
    };
    if !request.header("content-type").is_some_and(|value| {
        value
            .split(';')
            .next()
            .is_some_and(|mime| mime.trim().eq_ignore_ascii_case(expected))
    }) {
        return failure(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            &format!("Expected {expected}"),
        );
    }
    next.run(request).await
}

#[derive(Deserialize)]
struct Page {
    #[serde(default)]
    offset: usize,
    known_total: Option<i64>,
    known_revision: Option<i64>,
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

async fn updates() -> EventStream {
    EventStream::channel(async |events| {
        let db = laravel::db::default_connection()?;
        let mut last = None;
        loop {
            // Avoid the planner and photo catalog while idle. Send a baseline on
            // every connection so a tab can catch up after sleeping or reconnecting.
            let current = db
                .query(
                    "SELECT library_revision, frame_revision,
                    CASE WHEN EXISTS(SELECT 1 FROM jobs WHERE queue='analysis') THEN
                        (SELECT count(*) FROM photos WHERE available AND embedding IS NULL)
                    END FROM config WHERE id=1",
                )
                .select_one_as::<(i64, i64, Option<i64>)>()
                .await?;
            if let Some((library, frames, pending)) = current
                && current != last
            {
                events
                    .send(Json(
                        json!({"library":library,"frames":frames,"pending":pending}),
                    ))
                    .await?;
                last = current;
            }
            laravel::task::sleep(2.seconds()).await;
        }
    })
}

async fn photos(Query(page): Query<Page>) -> laravel::Result<Response> {
    library(move |c| catalog::photos(c, page.offset, page.known_total, page.known_revision)).await
}

async fn photo(Params(id): Params<String>) -> laravel::Result<Response> {
    library(move |c| catalog::photo(c, &id)).await
}

async fn theme(Params(id): Params<i64>) -> laravel::Result<Response> {
    library(move |c| catalog::themes::detail(c, id)).await
}

async fn subjects() -> laravel::Result<Response> {
    library(catalog::subjects::list).await
}

async fn subject(Params(id): Params<String>) -> laravel::Result<Response> {
    library(move |c| catalog::subjects::detail(c, &id)).await
}

async fn unnamed_subjects() -> laravel::Result<Response> {
    library(catalog::subjects::unnamed).await
}

async fn subject_matches() -> laravel::Result<Response> {
    library(catalog::subjects::recommendations).await
}

async fn edit_subject(axum::Json(command): axum::Json<Value>) -> laravel::Result<Response> {
    let result =
        laravel::task::spawn_blocking(move || engine::edit_subject(&database_path(), &command))
            .await?;
    if let Err(message) = result {
        let status = if message == catalog::subjects::CHANGED {
            StatusCode::CONFLICT
        } else {
            StatusCode::UNPROCESSABLE_ENTITY
        };
        return Ok(failure(status, &message));
    }
    jobs::enqueue().await?;
    Ok(Json(json!({"ok":true})).into_response())
}

async fn library(
    read: impl FnOnce(&rusqlite::Connection) -> Result<Value, String> + Send + 'static,
) -> laravel::Result<Response> {
    let result =
        laravel::task::spawn_blocking(move || engine::read_library(&database_path(), read)).await?;
    Ok(match result {
        Ok(data) => Json(data).into_response(),
        Err(message)
            if matches!(
                message.as_str(),
                catalog::PHOTO_NOT_FOUND
                    | catalog::subjects::NOT_FOUND
                    | catalog::themes::NOT_FOUND
            ) =>
        {
            failure(StatusCode::NOT_FOUND, &message)
        }
        Err(_) => failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not read the library",
        ),
    })
}

async fn photo_ids() -> laravel::Result<Response> {
    let ids = laravel::task::spawn_blocking(|| engine::photo_ids(&database_path())).await?;
    Ok(match ids {
        Ok(ids) => Json(ids).into_response(),
        Err(_) => failure(StatusCode::INTERNAL_SERVER_ERROR, "Could not list photos"),
    })
}

async fn upload(headers: HeaderMap, body: Body) -> laravel::Result<Response> {
    // Use a seekable anonymous file on the data volume, not the small /tmp or a RAM buffer.
    let file = tempfile::tempfile_in(crate::data_dir())?;
    let mut file = tokio::fs::File::from_std(file);
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        let Ok(chunk) = chunk else {
            return Ok(failure(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Couldn’t read file (256 MiB max).",
            ));
        };
        file.write_all(&chunk).await?;
    }
    file.rewind().await?;
    let name = headers
        .get("x-photo-name")
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default();
    let _guard = PHOTO_FILES.write().await;
    let output = Command::new("python3")
        .args(["-m", "worker.library"])
        .env("PHOTO_NAME", name)
        .stdin(file.into_std().await)
        .kill_on_drop(true)
        .output()
        .await?;
    if output.status.code() == Some(2) {
        return Ok(failure(
            StatusCode::UNPROCESSABLE_ENTITY,
            "Use JPEG, PNG, HEIC or HEIF up to 64 MP.",
        ));
    }
    if !output.status.success() {
        return Ok(failure(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Could not import photo",
        ));
    }
    let result: Value = serde_json::from_slice(&output.stdout).map_err(std::io::Error::other)?;
    if result["status"] == "added" {
        jobs::enqueue().await?;
    }
    Ok(Json(result).into_response())
}

async fn action(axum::Json(command): axum::Json<Value>) -> laravel::Result<Response> {
    let op = command["op"].as_str();
    let refresh = matches!(
        op,
        Some(
            "theme_save"
                | "photo_delete"
                | "region_add"
                | "label"
                | "unlabel"
                | "confirm"
                | "reject"
                | "exclude"
        )
    );
    // A blocking task outlives a timed-out request. Never queue an immediate
    // display behind a long-running import, then upload after reporting failure.
    let show = if op == Some("frame_show") {
        let Ok(guard) = PHOTO_FILES.try_read() else {
            return Ok(failure(
                StatusCode::LOCKED,
                "The library is busy. Try again shortly.",
            ));
        };
        Some(guard)
    } else {
        None
    };
    let origin = laravel::config().app.url.clone();
    let result = laravel::task::spawn_blocking(move || {
        let _show = show;
        let delete = (command["op"] == "photo_delete").then(|| PHOTO_FILES.blocking_write());
        let result = engine::action(&database_path(), &origin, &command);
        if let Some(mut files) = delete {
            files.get_mut().clear();
        }
        result
    })
    .await?;
    Ok(match result {
        Ok(data) => {
            if refresh {
                jobs::enqueue().await?;
            }
            Json(data).into_response()
        }
        Err(message)
            if matches!(
                message.as_str(),
                engine::PREVIEW_CHANGED
                    | catalog::RULE_CHANGED
                    | catalog::DATE_CHANGED
                    | catalog::themes::CHANGED
            ) =>
        {
            failure(StatusCode::CONFLICT, &message)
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
        Err(message) if message == engine::UNKNOWN_FRAME || message == engine::UNKNOWN_RECEIPT => {
            no_frame()
        }
        Err(message) if message == engine::INVALID_REQUEST => {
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
    let path = laravel::task::spawn_blocking(move || {
        let _guard = PHOTO_FILES.blocking_read();
        engine::image(&database_path(), &name)
    })
    .await?;
    Ok(jpeg(path))
}

async fn snapshot(Params(id): Params<String>) -> laravel::Result<Response> {
    let image =
        laravel::task::spawn_blocking(move || engine::snapshot(&database_path(), &id)).await?;
    Ok(jpeg_bytes(image))
}

#[derive(Deserialize)]
struct Thumbnail {
    #[serde(default)]
    smart_enhance: bool,
}

async fn thumb(
    Params(id): Params<String>,
    Query(options): Query<Thumbnail>,
) -> laravel::Result<Response> {
    Ok(laravel::task::spawn_blocking(move || {
        let path = engine::thumb(&database_path(), &id);
        if options.smart_enhance {
            jpeg_bytes(path.and_then(|path| crate::device::enhanced_thumbnail(&path)))
        } else {
            jpeg(path)
        }
    })
    .await?)
}

async fn portrait(Params(id): Params<String>) -> laravel::Result<Response> {
    // Queue outside the file lock so a pending delete/import does not need to
    // wait for a whole grid. Keep both guards through any cancelled request.
    let render = PORTRAIT_RENDER.lock().await;
    let files = PHOTO_FILES.read().await;
    let image = laravel::task::spawn_blocking(move || {
        let _render = render;
        files.blocking_lock().get(&database_path(), &id)
    })
    .await?;
    Ok(jpeg_bytes(image))
}

fn jpeg_bytes(image: Result<Vec<u8>, String>) -> Response {
    match image {
        Ok(bytes) => bytes.with_header("content-type", "image/jpeg"),
        Err(_) => failure(StatusCode::NOT_FOUND, "Image not available"),
    }
}

fn jpeg(path: Result<PathBuf, String>) -> Response {
    match path {
        // Laravel's file responder streams with Content-Length and never compresses the JPEG.
        Ok(path) => File::new(path).content_type("image/jpeg").into_response(),
        Err(_) => failure(StatusCode::NOT_FOUND, "Image not available"),
    }
}

// Only the anonymous worker report, never raw logs. Consume the transfer file
// once and keep the result in memory until this process exits.
async fn logs() -> Response {
    static REPORT: Mutex<Option<Value>> = Mutex::const_new(None);
    let mut report = REPORT.lock().await;
    let path = database_path().with_file_name("cat-face-report.json");
    if let Ok(bytes) = tokio::fs::read(&path).await
        && let Ok(data) = serde_json::from_slice(&bytes)
        && tokio::fs::remove_file(path).await.is_ok()
    {
        *report = Some(data);
    }
    match report.as_ref() {
        Some(data) => Json(data).into_response(),
        None => failure(StatusCode::SERVICE_UNAVAILABLE, "Report not available"),
    }
}

async fn index() -> Response {
    include_str!("../static/index.html").with_header("content-type", "text/html; charset=utf-8")
        .with_header("content-security-policy", "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'")
}

async fn asset(Params(name): Params<String>) -> Response {
    let (mime, contents): (&str, &'static [u8]) = match name.as_str() {
        "style.css" => ("text/css", include_bytes!("../static/style.css")),
        "subjects.css" => ("text/css", include_bytes!("../static/subjects.css")),
        "app.js" => ("text/javascript", include_bytes!("../dist/app.js")),
        "api.js" => ("text/javascript", include_bytes!("../dist/api.js")),
        "calendar.js" => ("text/javascript", include_bytes!("../dist/calendar.js")),
        "contracts.js" => ("text/javascript", include_bytes!("../dist/contracts.js")),
        "dialogs.js" => ("text/javascript", include_bytes!("../dist/dialogs.js")),
        "dom.js" => ("text/javascript", include_bytes!("../dist/dom.js")),
        "frames.js" => ("text/javascript", include_bytes!("../dist/frames.js")),
        "grid.js" => ("text/javascript", include_bytes!("../dist/grid.js")),
        "ink.js" => ("text/javascript", include_bytes!("../dist/ink.js")),
        "photo-browser.js" => (
            "text/javascript",
            include_bytes!("../dist/photo-browser.js"),
        ),
        "photos.js" => ("text/javascript", include_bytes!("../dist/photos.js")),
        "portraits.js" => ("text/javascript", include_bytes!("../dist/portraits.js")),
        "routing.js" => ("text/javascript", include_bytes!("../dist/routing.js")),
        "schedule.js" => ("text/javascript", include_bytes!("../dist/schedule.js")),
        "subjects.js" => ("text/javascript", include_bytes!("../dist/subjects.js")),
        "themes.js" => ("text/javascript", include_bytes!("../dist/themes.js")),
        "uploads.js" => ("text/javascript", include_bytes!("../dist/uploads.js")),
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
