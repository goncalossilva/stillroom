mod calendar;
mod catalog;
mod device;
mod engine;
mod jobs;
mod selection;
mod timestamps;
mod web;

use std::env;
use std::path::PathBuf;
use std::process::ExitCode;

use laravel::http::middleware::HandleCors;
use laravel::prelude::Application;

laravel::db::migrations!(fn migrations = "database/migrations");

fn data_dir() -> PathBuf {
    PathBuf::from(env::var_os("DATA_DIR").unwrap_or_else(|| "/data".into()))
}

fn database_path() -> PathBuf {
    data_dir().join("stillroom.sqlite3")
}

fn main() -> ExitCode {
    match run() {
        Ok(status) => status,
        Err(error) => {
            eprintln!("{}: {error}", env!("CARGO_PKG_NAME"));
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<ExitCode, Box<dyn std::error::Error>> {
    let db = std::path::absolute(database_path())?;
    if let Some(dir) = db.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file_url = url::Url::from_file_path(&db).map_err(|()| "invalid database path")?;
    let path = file_url.path();
    let command = env::args_os().nth(1);
    let serving = command.as_ref().is_none_or(|name| name == "serve");
    let working = command.is_some_and(|name| name == "queue:work");
    let mut app = Application::configure()
        .with_env("APP_DEBUG", "false")
        .with_env("DB_CONNECTION", "sqlite")
        .with_env(
            "DATABASE_URL",
            format!(
                "sqlite://{path}?mode=rwc&journal_mode=wal&synchronous=normal&busy_timeout=5000"
            ),
        )
        .with_env("QUEUE_CONNECTION", "database")
        .with_env("DB_QUEUE", jobs::QUEUE)
        .with_env("CACHE_STORE", "database")
        .with_migrations(migrations())
        .booted(move |_| async move {
            if serving {
                // Resume any unfinished analysis, including libraries imported before uploads.
                jobs::enqueue().await?;
            } else if working {
                laravel::db::table("jobs").exists().await?;
                // Temporary read-only report. Never fail the queue on a diagnostic error.
                let mut report = tokio::process::Command::new("python3");
                report
                    .args(["-m", "worker.diagnostics"])
                    .stdin(std::process::Stdio::null())
                    .stderr(std::process::Stdio::null())
                    .kill_on_drop(true);
                let _ =
                    tokio::time::timeout(std::time::Duration::from_secs(30), report.status()).await;
            }
            Ok(())
        });
    if serving {
        let (origin, host) = app_origin(
            &env::var("APP_URL").map_err(|_| "set APP_URL to the dashboard and frame origin")?,
        )?;
        app = app
            .with_env("APP_URL", origin)
            .with_middleware(move |middleware, _| {
                // The dashboard is same-origin only; Laravel otherwise enables CORS on /api/*.
                middleware
                    .trust_hosts([host])
                    .remove::<HandleCors>()
                    .prepend(web::household_lan);
            })
            .with_routing(|routes, _| {
                routes
                    .api(web::dashboard_routes)
                    .routes(web::public_routes)
                    .health("/up");
            });
    }
    Ok(app.run())
}

fn app_origin(value: &str) -> Result<(String, String), &'static str> {
    const INVALID: &str = "APP_URL must be an HTTP(S) origin, e.g. https://stillroom.example.com";
    let url = url::Url::parse(value).map_err(|_| INVALID)?;
    let origin = url.origin().ascii_serialization();
    let host = url.host().ok_or(INVALID)?;
    let wildcard = match host {
        url::Host::Domain(name) => name.contains('*'),
        url::Host::Ipv4(ip) => ip.is_unspecified(),
        url::Host::Ipv6(ip) => ip.is_unspecified(),
    };
    if wildcard || !matches!(url.scheme(), "http" | "https") || url.as_str() != format!("{origin}/")
    {
        return Err(INVALID);
    }
    Ok((origin, host.to_string()))
}

#[cfg(test)]
mod tests {
    use super::app_origin;

    #[test]
    fn app_url_is_a_dashboard_and_frame_origin() -> Result<(), &'static str> {
        assert_eq!(
            app_origin("https://Stillroom.Example:443/")?,
            (
                "https://stillroom.example".into(),
                "stillroom.example".into()
            )
        );
        assert_eq!(
            app_origin("http://frame-sim:13536")?.0,
            "http://frame-sim:13536"
        );
        for invalid in [
            "frame",
            "ftp://frame",
            "http://*",
            "http://0.0.0.0",
            "http://[::]",
            "https://user@frame",
            "https://frame/app",
            "https://frame/?x",
            "https://frame/#x",
        ] {
            assert!(app_origin(invalid).is_err(), "accepted {invalid}");
        }
        Ok(())
    }
}
