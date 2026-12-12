use std::process::Stdio;

use laravel::queue::{Queueable, job};
use tokio::process::Command;

pub const QUEUE: &str = "analysis";

#[derive(Queueable)]
struct Analyze;

/// The web process coalesces uploads and edits. An active pass may have missed the change.
pub async fn enqueue() -> laravel::Result<()> {
    static DISPATCH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = DISPATCH.lock().await;
    if !laravel::db::table("jobs")
        .filter(laravel::db::col("queue").eq(QUEUE))
        .filter(laravel::db::col("reserved_at").is_null())
        .exists()
        .await?
    {
        Analyze.dispatch().await?;
    }
    Ok(())
}

#[job(name = "library.analyze", tries = 3, backoff = [30.seconds(), 5.minutes()], timeout = 12.hours())]
impl Analyze {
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
