use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    if tx
        .query("SELECT 1 FROM pragma_table_info('regions') WHERE name='cluster_id'")
        .scalar::<i64>()
        .await?
        .is_none()
    {
        tx.query("ALTER TABLE regions ADD COLUMN cluster_id TEXT")
            .statement()
            .await?;
    }
    Ok(())
}
