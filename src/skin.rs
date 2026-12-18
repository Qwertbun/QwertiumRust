#![forbid(unsafe_code)]

use anyhow::{Result, ensure};

use std::time::Duration;

mod orbit;
pub use orbit::Model;
pub fn reset(window: &crate::AppWindow) {
    if let Ok(model) = decode(include_bytes!("../assets/steve.png"), false) {
        model.install(window);
    }
}
fn decode(bytes: &[u8], slim: bool) -> Result<Model> {
    ensure!(bytes.len() <= 4 * 1024 * 1024, "Skin image too large");
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(2048);
    limits.max_image_height = Some(2048);
    limits.max_alloc = Some(32 * 1024 * 1024);
    reader.limits(limits);
    let skin = reader.decode()?.to_rgba8();
    let (width, height) = skin.dimensions();
    ensure!(
        width >= 64 && width % 64 == 0 && (height == width || height == width / 2),
        "Invalid Minecraft skin dimensions"
    );
    Model::new(&skin, slim)
}
pub async fn fetch(url: &str, slim: bool) -> Result<Model> {
    tracing::debug!(slim, "Downloading account skin");
    let result = fetch_inner(url, slim).await;
    match &result {
        Ok(_) => tracing::info!("Skin downloaded and model prepared"),
        Err(error) => {
            tracing::warn!(%error, "Skin download or decode failed; keeping existing preview")
        }
    }
    result
}

async fn fetch_inner(url: &str, slim: bool) -> Result<Model> {
    let url = reqwest::Url::parse(url)?;
    ensure!(
        ["http", "https"].contains(&url.scheme()),
        "Unsupported skin URL"
    );
    let client = crate::route::http(reqwest::Client::builder())
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(12))
        .build()?;
    let mut response = client
        .get(url)
        .send()
        .await
        .map_err(reqwest::Error::without_url)?
        .error_for_status()
        .map_err(reqwest::Error::without_url)?;
    ensure!(
        response.content_length().unwrap_or(0) <= 4 * 1024 * 1024,
        "Skin image too large"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(
            bytes.len() + chunk.len() <= 4 * 1024 * 1024,
            "Skin image too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    tokio::task::spawn_blocking(move || decode(&bytes, slim)).await?
}
