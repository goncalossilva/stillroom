use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for &trigger in crate::engine::PLAN_TRIGGERS {
        tx.query(trigger).statement().await?;
    }
    // A cached pick may predate a rotation, crop change or failure already recorded.
    tx.query("DELETE FROM plans").statement().await?;
    Ok(())
}
