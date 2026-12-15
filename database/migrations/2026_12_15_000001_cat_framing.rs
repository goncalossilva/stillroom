use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    if tx
        .query("SELECT 1 FROM pragma_table_info('regions') WHERE name='cat_head'")
        .scalar::<i64>()
        .await?
        .is_none()
    {
        tx.query("ALTER TABLE regions ADD COLUMN cat_head TEXT")
            .statement()
            .await?;
    }
    Ok(())
}
