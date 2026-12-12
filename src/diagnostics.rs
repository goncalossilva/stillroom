//! Temporary scan diagnostics. Never forward process output, queue payloads or error text.
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::process::ExitStatus;

use jiff::Timestamp;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

use crate::{database_path, jobs};

pub fn enabled() -> bool {
    std::env::var("STILLROOM_DIAGNOSTICS").as_deref() == Ok("1")
}

pub fn start() {
    if enabled() {
        let log = database_path().with_file_name("scan.jsonl");
        let _ = fs::rename(&log, log.with_file_name("scan.previous.jsonl"));
        #[cfg(target_arch = "x86_64")]
        let avx2 = Some(std::is_x86_feature_detected!("avx2"));
        #[cfg(not(target_arch = "x86_64"))]
        let avx2 = None::<bool>;
        let start =
            json!({"at": now(), "event": "start", "arch": std::env::consts::ARCH, "avx2": avx2});
        let _ = fs::write(log, format!("{start}\n"));
    }
}

pub fn finish(result: &io::Result<ExitStatus>) {
    if enabled()
        && let Ok(mut log) = OpenOptions::new()
            .append(true)
            .open(database_path().with_file_name("scan.jsonl"))
    {
        let status = match result {
            Ok(status) => status.to_string(), // Includes the signal for a native model crash.
            Err(error) => format!("process error: {:?}", error.kind()),
        };
        let oom_kills = fs::read_to_string("/sys/fs/cgroup/memory.events")
            .ok()
            .and_then(|events| {
                events
                    .lines()
                    .find_map(|line| line.strip_prefix("oom_kill ")?.parse::<u64>().ok())
            });
        let _ = writeln!(
            log,
            "{}",
            json!({"at": now(), "event": "exit", "status": status, "container_oom_kills": oom_kills})
        );
    }
}

pub fn snapshot() -> rusqlite::Result<Value> {
    let db = Connection::open_with_flags(database_path(), OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let catalog = db.query_row(
        "SELECT count(*), count(embedding),
            (SELECT count(*) FROM regions r JOIN photos p ON p.id=r.photo_id WHERE p.available AND r.model!='manual'),
            (SELECT count(*) FROM theme_scores s JOIN photos p ON p.id=s.photo_id WHERE p.available)
         FROM photos WHERE available",
        [],
        |row| Ok(json!({
            "photos": row.get::<_, i64>(0)?, "embeddings": row.get::<_, i64>(1)?,
            "detections": row.get::<_, i64>(2)?, "theme_scores": row.get::<_, i64>(3)?,
        })),
    )?;
    let mut pending = db.prepare(
        "SELECT attempts,datetime(reserved_at),datetime(available_at) FROM jobs WHERE queue=? ORDER BY id LIMIT 3",
    )?;
    let queue = pending
        .query_map([jobs::QUEUE], |row| {
            Ok(json!({
                "attempts": row.get::<_, i64>(0)?, "reserved_at": row.get::<_, Option<String>>(1)?,
                "available_at": row.get::<_, Option<String>>(2)?,
            }))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let failed = db.query_row(
        "SELECT count(*),datetime(max(failed_at)),
            CASE WHEN error LIKE '%SIGILL%' THEN 'SIGILL'
                 WHEN error LIKE '%SIGKILL%' THEN 'SIGKILL'
                 WHEN error LIKE '%SIGSEGV%' THEN 'SIGSEGV'
                 WHEN error LIKE '%SIGABRT%' THEN 'SIGABRT'
                 WHEN error LIKE '%photo indexer exited%' THEN 'indexer exit' END
         FROM failed_jobs WHERE queue=?",
        [jobs::QUEUE],
        |row| {
            Ok(json!({
                "count": row.get::<_, i64>(0)?, "last_at": row.get::<_, Option<String>>(1)?,
                "last_failure": row.get::<_, Option<String>>(2)?,
            }))
        },
    )?;
    Ok(json!({
        "now": now(), "catalog": catalog, "queue": queue, "failed_jobs": failed,
        "latest": events("scan.jsonl"), "previous": events("scan.previous.jsonl"),
    }))
}

fn now() -> String {
    crate::timestamps::stamp(Timestamp::now())
}

fn events(name: &str) -> Vec<Value> {
    let mut text = String::new();
    if let Ok(file) = File::open(database_path().with_file_name(name)) {
        let _ = file.take(8192).read_to_string(&mut text);
    }
    text.lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect()
}
