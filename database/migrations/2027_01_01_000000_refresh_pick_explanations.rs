use laravel::db::Connection;

pub async fn migrate(_: &Connection) -> laravel::Result<()> {
    laravel::task::spawn_blocking(|| crate::engine::refresh_explanations(&crate::database_path()))
        .await?
        .map_err(std::io::Error::other)?;
    Ok(())
}
