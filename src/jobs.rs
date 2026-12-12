use std::process::Stdio;

use laravel::prelude::ToSpan;
use laravel::queue::{Queueable, job};
use tokio::process::Command;

pub const QUEUE: &str = "scans";

/// Only an index request crosses the queue; paths and model settings come from the worker role.
#[derive(Queueable)]
struct Reconcile;

/// Collapse manual, startup and interval requests while a scan is pending, reserved or retrying.
pub async fn enqueue() -> laravel::Result<()> {
    ensure_scan(false).await
}

/// An in-flight job may already have read the old themes. Keep one unclaimed pass after changes.
pub async fn enqueue_after_change() -> laravel::Result<()> {
    ensure_scan(true).await
}

async fn ensure_scan(needs_unclaimed: bool) -> laravel::Result<()> {
    laravel::cache::lock("stillroom:enqueue-scan", 30.seconds())?
        .block(5.seconds())
        .get(async || {
            let mut candidates =
                laravel::db::table("jobs").filter(laravel::db::col("queue").eq(QUEUE));
            if needs_unclaimed {
                candidates = candidates.filter(laravel::db::col("reserved_at").is_null());
            }
            if !candidates.exists().await? {
                Reconcile.dispatch().await?;
            }
            Ok(())
        })
        .await
}

#[job(name = "library.reconcile", tries = 3, backoff = [30.seconds(), 5.minutes()], timeout = 12.hours())]
impl Reconcile {
    async fn handle(self) -> laravel::Result<()> {
        crate::diagnostics::start();
        let result = Command::new("python3")
            .args(["-m", "worker.index"])
            .stdin(Stdio::null())
            .kill_on_drop(true)
            .status()
            .await;
        crate::diagnostics::finish(&result);
        let status = result?;
        if !status.success() {
            return Err(
                std::io::Error::other(format!("photo indexer exited with {status}")).into(),
            );
        }
        Ok(())
    }
}
