#![forbid(unsafe_code)]

use anyhow::{Result, ensure};
use image::{GenericImageView, RgbaImage};
use std::time::Duration;

pub fn default_preview() -> slint::Image {
    preview(include_bytes!("../assets/steve.png"), false)
        .map(|p| slint::Image::from_rgba8(p))
        .unwrap_or_default()
}

pub fn head(
    buffer: &slint::SharedPixelBuffer<slint::Rgba8Pixel>,
) -> slint::SharedPixelBuffer<slint::Rgba8Pixel> {
    let scale = buffer.width() / 16;
    let image = RgbaImage::from_raw(buffer.width(), buffer.height(), buffer.as_bytes().to_vec())
        .expect("owned RGBA buffer dimensions");
    let head = image.view(4 * scale, 0, 8 * scale, 8 * scale).to_image();
    slint::SharedPixelBuffer::clone_from_slice(head.as_raw(), head.width(), head.height())
}

pub fn default_head() -> slint::Image {
    preview(include_bytes!("../assets/steve.png"), false)
        .map(|p| slint::Image::from_rgba8(head(&p)))
        .unwrap_or_default()
}

pub fn preview(bytes: &[u8], slim: bool) -> Result<slint::SharedPixelBuffer<slint::Rgba8Pixel>> {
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
    let scale = width / 64;
    let modern = height == width;
    let arm = if slim && modern { 3 } else { 4 };
    let mut out = RgbaImage::new(16 * scale, 32 * scale);
    let mut region = |sx: u32, sy: u32, w: u32, h: u32, x: u32, y: u32, flip: bool| {
        let mut part = skin
            .view(sx * scale, sy * scale, w * scale, h * scale)
            .to_image();
        if flip {
            part = image::imageops::flip_horizontal(&part);
        }
        image::imageops::overlay(&mut out, &part, (x * scale) as i64, (y * scale) as i64);
    };
    region(8, 8, 8, 8, 4, 0, false);
    region(20, 20, 8, 12, 4, 8, false);
    region(44, 20, arm, 12, 4 - arm, 8, false);
    region(4, 20, 4, 12, 4, 20, false);
    if modern {
        region(36, 52, arm, 12, 12, 8, false);
        region(20, 52, 4, 12, 8, 20, false);
    } else {
        region(44, 20, 4, 12, 12, 8, true);
        region(4, 20, 4, 12, 8, 20, true);
    }
    region(40, 8, 8, 8, 4, 0, false);
    if modern {
        region(20, 36, 8, 12, 4, 8, false);
        region(44, 36, arm, 12, 4 - arm, 8, false);
        region(52, 52, arm, 12, 12, 8, false);
        region(4, 36, 4, 12, 4, 20, false);
        region(4, 52, 4, 12, 8, 20, false);
    }
    Ok(slint::SharedPixelBuffer::clone_from_slice(
        out.as_raw(),
        out.width(),
        out.height(),
    ))
}

pub async fn fetch(url: &str, slim: bool) -> Result<slint::SharedPixelBuffer<slint::Rgba8Pixel>> {
    let url = reqwest::Url::parse(url)?;
    ensure!(
        ["http", "https"].contains(&url.scheme()),
        "Unsupported skin URL"
    );
    let client = reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(5))
        .timeout(Duration::from_secs(12))
        .build()?;
    let mut response = client.get(url).send().await?.error_for_status()?;
    ensure!(
        response.content_length().unwrap_or(0) <= 4 * 1024 * 1024,
        "Skin image too large"
    );
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        ensure!(
            bytes.len() + chunk.len() <= 4 * 1024 * 1024,
            "Skin image too large"
        );
        bytes.extend_from_slice(&chunk);
    }
    tokio::task::spawn_blocking(move || preview(&bytes, slim)).await?
}
