use laravel::db::Connection;

// The engine owns its SQLite transaction. Laravel records this migration only after it commits.
pub async fn migrate(_: &Connection) -> laravel::Result<()> {
    laravel::task::spawn_blocking(|| crate::engine::init(&crate::database_path()))
        .await?
        .map_err(std::io::Error::other)?;
    Ok(())
}
