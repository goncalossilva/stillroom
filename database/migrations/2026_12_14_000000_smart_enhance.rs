use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // Fresh catalogs already include both columns. Existing offers keep their original rendering.
    if tx
        .query("SELECT 1 FROM pragma_table_info('frames') WHERE name='smart_enhance'")
        .scalar::<i64>()
        .await?
        .is_none()
    {
        tx.query("ALTER TABLE frames ADD COLUMN smart_enhance INTEGER NOT NULL DEFAULT 0")
            .statement()
            .await?;
        tx.query("ALTER TABLE deliveries ADD COLUMN smart_enhance INTEGER NOT NULL DEFAULT 0")
            .statement()
            .await?;
    }
    Ok(())
}
