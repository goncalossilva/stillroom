use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // New installations already have these columns from schema.sql.
    if tx
        .query("SELECT 1 FROM pragma_table_info('frames') WHERE name='snapshot'")
        .scalar::<i64>()
        .await?
        .is_none()
    {
        for sql in [
            "ALTER TABLE frames ADD COLUMN version TEXT",
            "ALTER TABLE frames ADD COLUMN snapshot BLOB",
            "ALTER TABLE deliveries ADD COLUMN crop TEXT",
            "ALTER TABLE deliveries ADD COLUMN immediate INTEGER NOT NULL DEFAULT 0",
        ] {
            tx.query(sql).statement().await?;
        }
    }
    // Refresh cached explanations without disturbing any outstanding offers.
    tx.query("DELETE FROM plans").statement().await?;
    Ok(())
}
