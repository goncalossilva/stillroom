use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // Existing intervals count days. No frame has to wake or replace its current offer.
    if tx
        .query("SELECT 1 FROM pragma_table_info('config') WHERE name='cadence_unit'")
        .scalar::<i64>()
        .await?
        .is_none()
    {
        for sql in [
            "ALTER TABLE config ADD COLUMN cadence_unit TEXT NOT NULL DEFAULT 'days'",
            "ALTER TABLE config ADD COLUMN hourly_anchor TEXT",
            "ALTER TABLE rules ADD COLUMN cadence_unit TEXT NOT NULL DEFAULT 'days'",
        ] {
            tx.query(sql).statement().await?;
        }
    }
    Ok(())
}
