use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    if tx
        .query("SELECT 1 FROM pragma_table_info('regions') WHERE name='manual_model'")
        .scalar::<i64>()
        .await?
        .is_none()
    {
        tx.query("ALTER TABLE regions ADD COLUMN manual_model TEXT")
            .statement()
            .await?;
        tx.query("ALTER TABLE regions ADD COLUMN manual_conflict INTEGER NOT NULL DEFAULT 0")
            .statement()
            .await?;
    }
    Ok(())
}
