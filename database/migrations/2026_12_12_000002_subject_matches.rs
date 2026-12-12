use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for sql in [
        "CREATE TABLE IF NOT EXISTS subject_separations (
            region_id TEXT REFERENCES regions(id) ON DELETE CASCADE NOT NULL,
            decision TEXT NOT NULL, side INTEGER NOT NULL, PRIMARY KEY (region_id,decision)
        )",
        "CREATE TABLE IF NOT EXISTS subject_matches (
            region_id TEXT PRIMARY KEY REFERENCES regions(id) ON DELETE CASCADE,
            pair INTEGER NOT NULL, group_size INTEGER NOT NULL
        )",
    ] {
        tx.query(sql).statement().await?;
    }
    Ok(())
}
