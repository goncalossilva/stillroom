use laravel::db::Connection;

pub async fn migrate(_: &Connection) -> laravel::Result<()> {
    // As with the initial catalog migration, SQLite commits the SQL batch before
    // Laravel records it. The batch is idempotent on a fresh install or retry.
    laravel::task::spawn_blocking(|| {
        crate::engine::init_subject_preferences(&crate::database_path())
    })
    .await?
    .map_err(std::io::Error::other)?;
    Ok(())
}
