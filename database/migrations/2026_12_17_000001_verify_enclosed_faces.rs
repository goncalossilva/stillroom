use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // The worker seeds this queue on first use. Revisit completed checks for
    // large or separated faces without discarding pending work. Only the worker
    // can check the source pixels and the latest review state.
    if tx
        .query("SELECT 1 FROM sqlite_schema WHERE name='worker_cat_faces'")
        .scalar::<i64>()
        .await?
        .is_some()
    {
        tx.query(
            "INSERT OR IGNORE INTO worker_cat_faces(photo_id)
             SELECT p.id FROM photos p JOIN regions c ON c.photo_id=p.id
             JOIN regions f ON f.photo_id=p.id
             WHERE p.available AND p.model<>''
               AND c.kind='cat' AND c.id GLOB 'worker:*' AND c.model='yolox22-pet-small-9dd4c91:v1'
               AND f.kind='person' AND f.id GLOB 'worker:*' AND f.model GLOB 'yunet*'
               AND f.x>=c.x AND f.y>=c.y AND f.x+f.w<=c.x+c.w AND f.y+f.h<=c.y+c.h",
        )
        .statement()
        .await?;
    }
    Ok(())
}
