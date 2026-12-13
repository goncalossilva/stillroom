use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    if tx
        .query("SELECT 1 FROM pragma_table_info('config') WHERE name='library_revision'")
        .scalar::<i64>()
        .await?
        .is_none()
    {
        tx.query("ALTER TABLE config ADD COLUMN library_revision INTEGER NOT NULL DEFAULT 0")
            .statement().await?;
        tx.query("ALTER TABLE config ADD COLUMN frame_revision INTEGER NOT NULL DEFAULT 0")
            .statement().await?;
    }
    // Queue acknowledgement follows the entire pass, including suggestions and grouping.
    for sql in [
        "CREATE TRIGGER IF NOT EXISTS notify_analysis AFTER DELETE ON jobs WHEN OLD.queue='analysis'
         BEGIN UPDATE config SET library_revision=library_revision+1; END",
        "CREATE TRIGGER IF NOT EXISTS notify_registration AFTER INSERT ON frames
         BEGIN UPDATE config SET frame_revision=frame_revision+1; END",
        "CREATE TRIGGER IF NOT EXISTS notify_wake AFTER UPDATE ON frames
         BEGIN UPDATE config SET frame_revision=frame_revision+1; END",
        "CREATE TRIGGER IF NOT EXISTS notify_display AFTER UPDATE OF confirmed ON deliveries
         WHEN NEW.confirmed IS NOT OLD.confirmed
         BEGIN UPDATE config SET frame_revision=frame_revision+1; END",
    ] {
        tx.query(sql).statement().await?;
    }
    Ok(())
}
