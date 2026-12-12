use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // Fresh catalogs already have the new schema. Existing JPEGs and content IDs stay put.
    if tx
        .query("SELECT 1 FROM pragma_table_info('photos') WHERE name='filename'")
        .scalar::<i64>()
        .await?
        .is_none()
    {
        tx.query("ALTER TABLE photos ADD COLUMN filename TEXT")
            .statement()
            .await?;
        tx.query(
            "WITH RECURSIVE names(id, name) AS (
                SELECT photo_id, min(path) FROM paths GROUP BY photo_id
                UNION ALL
                SELECT id, substr(name, instr(name, '/') + 1) FROM names WHERE instr(name, '/')
             ) UPDATE photos SET filename=names.name FROM names
               WHERE photos.id=names.id AND NOT instr(names.name, '/')",
        )
        .statement()
        .await?;
    }
    for sql in [
        "DROP TABLE IF EXISTS worker_stats",
        "DROP TABLE IF EXISTS worker_mount",
        "DROP TABLE IF EXISTS paths",
        "DELETE FROM jobs WHERE queue='scans'",
    ] {
        tx.query(sql).statement().await?;
    }
    Ok(())
}
