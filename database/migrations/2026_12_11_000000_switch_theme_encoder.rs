use laravel::db::Transaction;

pub async fn migrate(tx: &mut Transaction<'_>) -> laravel::Result<()> {
    // SigLIP logits and EmbeddingGemma cosines aren't comparable. Stop serving old
    // automatic selections before the worker starts its resumable reindex.
    tx.query("DELETE FROM plans").statement().await?;
    tx.query("DELETE FROM theme_scores").statement().await?;
    tx.query("DROP TABLE IF EXISTS worker_theme_text")
        .statement()
        .await?;
    // Keep `model`: a nonempty value records a completed subject/face pass, even
    // for a landscape with no regions. Confirmations and delivery receipts stay intact.
    tx.query("UPDATE photos SET embedding=NULL WHERE embedding IS NOT NULL")
        .statement()
        .await?;
    Ok(())
}
