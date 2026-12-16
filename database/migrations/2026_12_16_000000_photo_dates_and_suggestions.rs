use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    if tx
        .query("SELECT 1 FROM pragma_table_info('photos') WHERE name='date_source'")
        .scalar::<i64>()
        .await?
        .is_none()
    {
        // Existing timestamps may be original or modification times. Leave provenance unknown.
        tx.query("ALTER TABLE photos ADD COLUMN date_source TEXT")
            .statement()
            .await?;
        tx.query("ALTER TABLE photos ADD COLUMN date_override TEXT")
            .statement()
            .await?;
    }
    for &trigger in crate::engine::PLAN_TRIGGERS {
        tx.query(trigger).statement().await?;
    }
    // A previously ineligible photo may now have a matching suggested name.
    tx.query(
        "DELETE FROM plans WHERE EXISTS (SELECT 1 FROM regions WHERE suggested_name IS NOT NULL)",
    )
    .statement()
    .await?;
    Ok(())
}
