#![forbid(unsafe_code)]

use serde::Deserialize;
use std::{fs::File, io::Read, path::Path};

#[derive(Deserialize)]
struct Config {
    client: ImportedSettings,
}

#[derive(Deserialize)]
pub struct ImportedSettings {
    pub dir: Option<std::path::PathBuf>,
    #[serde(rename = "fullScreen")]
    pub full_screen: Option<bool>,
    #[serde(rename = "startDebug")]
    pub start_debug: Option<bool>,
    #[serde(rename = "turboMode")]
    pub turbo_mode: Option<bool>,
    pub memory: Option<u32>,
    #[serde(rename = "autoConnect")]
    pub auto_connect: Option<bool>,
    pub language: Option<String>,
}

pub fn read(path: &Path) -> Result<ImportedSettings, ()> {
    const MAX_BYTES: u64 = 2 * 1024 * 1024;
    let mut bytes = Vec::new();
    File::open(path)
        .map_err(|_| ())?
        .take(MAX_BYTES + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| ())?;
    if bytes.len() as u64 > MAX_BYTES {
        return Err(());
    }
    let config: Config = serde_json::from_slice(&bytes).map_err(|_| ())?;
    let settings = config.client;
    if settings.memory.is_none()
        && settings.auto_connect.is_none()
        && settings.language.is_none()
        && settings.dir.is_none()
        && settings.full_screen.is_none()
        && settings.start_debug.is_none()
        && settings.turbo_mode.is_none()
    {
        return Err(());
    }
    if settings.language.as_ref().is_some_and(|language| {
        !["ru", "en", "kk", "uk", "be", "orv", "wd"].contains(&language.as_str())
    }) {
        return Err(());
    }
    Ok(settings)
}
