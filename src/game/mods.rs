use super::{download::Http, files};
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::path::Path;
use unicode_normalization::UnicodeNormalization;

#[derive(Clone)]
pub struct Mod {
    pub name: String,
    pub description: String,
    pub file: String,
    pub enabled: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Config {
    id: String,
    name: Option<String>,
    description: Option<String>,
    file_name: Option<String>,
    #[serde(default)]
    client_side: bool,
}

fn normalized(name: &str) -> String {
    name.nfkc()
        .flat_map(char::to_lowercase)
        .map(|c| match c {
            'а' => 'a',
            'е' => 'e',
            'о' => 'o',
            'р' => 'p',
            'с' => 'c',
            'у' => 'y',
            'х' => 'x',
            'к' => 'k',
            'м' => 'm',
            'т' => 't',
            'в' => 'b',
            'н' => 'h',
            'і' => 'i',
            'ј' => 'j',
            c => c,
        })
        .collect()
}

/// A downloaded client may legitimately have no optional mods.
pub fn first_install(root: &Path, client: &str) -> Result<bool> {
    let directory = files::within(&root.join("clients"), client)?;
    let mods = files::within(&directory, "mods")?;
    if files::within(&directory, "logs/latest.log")?.is_file() {
        return Ok(false);
    }
    if !mods.try_exists()? {
        return Ok(true);
    }
    for entry in std::fs::read_dir(mods)? {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().to_ascii_lowercase();
        if entry.file_type()?.is_file()
            && (name.ends_with(".jar") || name.ends_with(".jar.disable"))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub async fn list(http: &Http, root: &Path, client: &str) -> Result<Vec<Mod>> {
    let directory = files::within(&root.join("clients"), client)?;
    let remote = http.url(&format!("files/addmods/{client}/mods.json"))?;
    let remote = http
        .bytes(remote, 2 * 1024 * 1024)
        .await
        .and_then(|bytes| Ok(serde_json::from_slice::<serde_json::Value>(&bytes)?));
    let value = match remote {
        Ok(value) => value,
        Err(_) => {
            let local = files::within(&directory, "mods.json")?;
            if !local.exists() {
                return Ok(Vec::new());
            }
            ensure!(
                std::fs::metadata(&local)?.len() <= 2 * 1024 * 1024,
                "Mod configuration too large"
            );
            serde_json::from_slice(&std::fs::read(local)?)?
        }
    };
    let configs: Vec<Config> = serde_json::from_value(if value.is_array() {
        value
    } else {
        value.get("mods").cloned().unwrap_or(serde_json::json!([]))
    })?;
    let mods = files::within(&directory, "mods")?;
    let mut available = Vec::new();
    if mods.exists() {
        for entry in std::fs::read_dir(&mods)? {
            let entry = entry?;
            if entry.file_type()?.is_file() {
                available.push(entry.file_name().to_string_lossy().into_owned());
            }
        }
    }
    available.sort();
    let mut result = Vec::new();
    for config in configs.into_iter().filter(|c| c.client_side) {
        let configured = config
            .file_name
            .unwrap_or_else(|| format!("{}.jar", config.id));
        if configured.contains(['/', '\\']) || files::within(&mods, &configured).is_err() {
            continue;
        }
        let matched = available
            .iter()
            .find(|f| **f == configured)
            .or_else(|| {
                available
                    .iter()
                    .find(|f| **f == format!("{configured}.disable"))
            })
            .or_else(|| {
                available.iter().find(|f| {
                    normalized(f.strip_suffix(".disable").unwrap_or(f)) == normalized(&configured)
                })
            });
        if let Some(file) = matched {
            let file = file.strip_suffix(".disable").unwrap_or(file).to_owned();
            let enabled = available.contains(&file);
            result.push(Mod {
                description: config.description.unwrap_or_default(),
                name: config.name.unwrap_or(config.id),
                file,
                enabled,
            });
        }
    }
    Ok(result)
}

pub fn toggle(root: &Path, client: &str, modification: &Mod) -> Result<()> {
    let directory = files::within(&root.join("clients"), &format!("{client}/mods"))?;
    let on = files::within(&directory, &modification.file)?;
    let off = files::within(&directory, &format!("{}.disable", modification.file))?;
    let (from, to) = if modification.enabled {
        (on, off)
    } else {
        (off, on)
    };
    ensure!(!to.exists(), "Mod destination already exists");
    std::fs::rename(from, to).context("Could not switch mod")?;
    Ok(())
}
