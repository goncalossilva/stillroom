use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    for sql in [
        include_str!("../../src/classified_regions.sql"),
        // Deleting a label normally invalidates all plans. Only photos losing a
        // confirmation can stop qualifying for a calendar rule in this upgrade.
        "CREATE TEMP TABLE unaffected_plans AS SELECT * FROM plans p WHERE NOT EXISTS (
            SELECT 1 FROM classified_regions r JOIN labels l ON l.region_id=r.id
            WHERE r.photo_id=p.photo_id AND r.background)",
        "DELETE FROM subject_matches WHERE pair IN (
            SELECT m.pair FROM subject_matches m JOIN classified_regions r ON r.id=m.region_id
            WHERE r.background)",
        // A previously supported suggestion must not survive on the strength of a
        // removed example. The worker will recompute it from the remaining gallery.
        "UPDATE regions SET suggested_name=NULL WHERE kind='person' AND suggested_name IS NOT NULL
         AND (id IN (SELECT id FROM classified_regions WHERE background) OR
              suggested_name COLLATE NOCASE IN (SELECT l.name FROM labels l
                  JOIN classified_regions r ON r.id=l.region_id WHERE r.background))",
        "DELETE FROM labels WHERE region_id IN (SELECT id FROM classified_regions WHERE background)",
        "INSERT OR IGNORE INTO plans SELECT * FROM unaffected_plans",
        "DROP TABLE unaffected_plans",
    ] {
        tx.query(sql).statement().await?;
    }
    Ok(())
}
