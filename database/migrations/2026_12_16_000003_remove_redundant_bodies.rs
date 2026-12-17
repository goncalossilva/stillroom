use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // Adding a missed face can leave its original body fallback in the crop.
    // The region-delete trigger invalidates plans, not outstanding offers.
    let removed = tx
        .query(include_str!("../../worker/remove_redundant_bodies.sql"))
        .bind(None::<&str>)
        .statement()
        .await?;
    if removed.rows_affected() > 0 {
        tx.query("UPDATE config SET library_revision=library_revision+1")
            .statement()
            .await?;
    }
    Ok(())
}
