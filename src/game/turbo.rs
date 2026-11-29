use super::files;
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::path::{Path, PathBuf};

#[derive(Serialize, Deserialize)]
struct Backup {
    active: bool,
    files: Vec<(String, Option<String>)>,
}

pub fn parameters() -> (u32, u32) {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(1) as u32;
    let memory = crate::total_memory_mb().unwrap_or(2048).max(2048);
    (
        (memory / 2048 * 1024).min(12288) as u32,
        (cores * 2 / 3).clamp(1, 12),
    )
}

pub fn apply(root: &Path, client: &Path, enabled: bool) -> Result<Vec<PathBuf>> {
    let key = hex::encode(Sha256::digest(client.to_string_lossy().as_bytes()));
    let record = files::within(root, &format!("backup/turbo/{key}.json"))?;
    let previous: Option<Backup> = if record.exists() {
        Some(serde_json::from_slice(&std::fs::read(&record)?)?)
    } else {
        None
    };
    let names = ["config/smoothboot.json", "config/watermedia.toml"];
    let mut changed = Vec::new();
    if !enabled {
        if let Some(mut backup) = previous.filter(|b| b.active) {
            for (name, original) in &backup.files {
                let path = files::within(client, name)?;
                files::backup(root, &path)?;
                if let Some(text) = original {
                    files::atomic_write(&path, text.as_bytes())?;
                } else if path.exists() {
                    // Only the generated turbo configuration had no original file.
                    let target = files::within(
                        root,
                        &format!(
                            "backup/turbo/{}-generated.toml",
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)?
                                .as_nanos()
                        ),
                    )?;
                    std::fs::rename(&path, target)?;
                }
                changed.push(path);
            }
            backup.active = false;
            files::atomic_write(&record, &serde_json::to_vec(&backup)?)?;
        }
        return Ok(changed);
    }
    if previous.as_ref().is_none_or(|b| !b.active) {
        let originals = names
            .iter()
            .map(|name| {
                let path = files::within(client, name)?;
                let text = if path.exists() {
                    Some(std::fs::read_to_string(path)?)
                } else {
                    None
                };
                Ok((name.to_string(), text))
            })
            .collect::<Result<Vec<_>>>()?;
        files::atomic_write(
            &record,
            &serde_json::to_vec(&Backup {
                active: true,
                files: originals,
            })?,
        )?;
    }
    let smooth = files::within(client, names[0])?;
    if smooth.exists() {
        let mut config: serde_json::Value = serde_json::from_slice(&std::fs::read(&smooth)?)?;
        let (_, workers) = parameters();
        for group in ["threadCount", "threadPriority"] {
            if !config[group].is_object() {
                config[group] = serde_json::json!({});
            }
        }
        config["threadCount"]["bootstrap"] = workers.into();
        config["threadCount"]["main"] = workers.into();
        for (name, priority) in [("bootstrap", 5), ("main", 5), ("io", 4), ("modLoading", 5)] {
            config["threadPriority"][name] = priority.into();
        }
        files::backup(root, &smooth)?;
        files::atomic_write(&smooth, &serde_json::to_vec_pretty(&config)?)?;
        changed.push(smooth);
    }
    let water = files::within(client, names[1])?;
    let source = if water.exists() {
        std::fs::read_to_string(&water)?
    } else {
        String::new()
    };
    let field = regex::Regex::new(r"(?m)^\s*disableFFMPEG\s*=.*$")?;
    let section = regex::Regex::new(r"(?m)^\[media\]\s*$")?;
    let text = if field.is_match(&source) {
        field
            .replace_all(&source, "  disableFFMPEG = true")
            .into_owned()
    } else if section.is_match(&source) {
        section
            .replace(&source, "[media]\n  disableFFMPEG = true")
            .into_owned()
    } else {
        format!("{}\n\n[media]\n  disableFFMPEG = true\n", source.trim_end())
    };
    files::backup(root, &water)?;
    files::atomic_write(&water, text.as_bytes()).context("Could not apply turbo mode")?;
    changed.push(water);
    Ok(changed)
}
