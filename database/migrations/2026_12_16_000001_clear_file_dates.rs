use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // The date trigger refreshes the gallery and clears plans, but file dates
    // never influenced selection. Keep the existing picks and manual dates.
    for sql in [
        "CREATE TEMP TABLE saved_plans AS SELECT * FROM plans",
        "UPDATE photos SET captured_at=NULL, date_source=NULL WHERE date_source='file'",
        "INSERT OR IGNORE INTO plans SELECT * FROM saved_plans",
        "DROP TABLE saved_plans",
    ] {
        tx.query(sql).statement().await?;
    }
    Ok(())
}
