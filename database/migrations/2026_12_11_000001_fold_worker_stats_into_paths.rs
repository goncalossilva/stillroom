use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // The initial catalog migration loads the current schema on fresh databases.
    if tx
        .query("SELECT 1 FROM pragma_table_info('paths') WHERE name='inode'")
        .scalar::<i64>()
        .await?
        .is_none()
    {
        for sql in [
            "ALTER TABLE paths ADD COLUMN size INTEGER",
            "ALTER TABLE paths ADD COLUMN mtime_ns INTEGER",
            "ALTER TABLE paths ADD COLUMN ctime_ns INTEGER",
            "ALTER TABLE paths ADD COLUMN inode INTEGER",
        ] {
            tx.query(sql).statement().await?;
        }
    }

    // An existing catalog may not have run the old worker yet. Paths without
    // fingerprints are kept and will be checked on the next authoritative scan.
    if tx
        .query("SELECT 1 FROM sqlite_schema WHERE type='table' AND name='worker_stats'")
        .scalar::<i64>()
        .await?
        .is_some()
    {
        tx.query(
            "UPDATE paths AS p SET (size, mtime_ns, ctime_ns, inode) = (s.size, s.mtime, s.ctime, s.inode)
             FROM worker_stats AS s WHERE s.path = p.path",
        )
        .statement()
        .await?;
        tx.query("DROP TABLE worker_stats").statement().await?;
    }
    Ok(())
}
