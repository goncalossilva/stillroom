use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    tx.query("DROP TABLE IF EXISTS sessions").statement().await?;
    Ok(())
}
