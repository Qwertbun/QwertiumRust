use std::{fs, io, path::PathBuf};

use directories::ProjectDirs;

/// Preserve previous launcher data under branded backup paths after importing settings.
pub fn archive_legacy_data() -> io::Result<()> {
    let old = ProjectDirs::from("com", "Qwertium", "Qwertium")
        .ok_or_else(|| io::Error::other("Missing legacy directories"))?;
    let new = ProjectDirs::from_path(PathBuf::from("MSRP-Launcher"))
        .ok_or_else(|| io::Error::other("Missing launcher directories"))?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_nanos();
    let backup = new
        .config_dir()
        .join("backup")
        .join(format!("legacy-{stamp}"));
    let pairs = [
        (old.config_dir(), "config"),
        (old.cache_dir(), "cache"),
        (old.data_local_dir(), "data"),
    ];
    let mut moved = Vec::new();
    for (source, name) in pairs {
        // macOS uses the same directory for config and data.
        if !source.exists() || moved.contains(&source.to_path_buf()) {
            continue;
        }
        fs::create_dir_all(&backup)?;
        fs::rename(source, backup.join(name))?;
        moved.push(source.to_path_buf());
        // Remove only empty organization containers left by the old Windows layout.
        let mut parent = source.parent();
        while let Some(path) = parent {
            if !path.file_name().is_some_and(|n| n == "Qwertium") || fs::remove_dir(path).is_err() {
                break;
            }
            parent = path.parent();
        }
    }
    Ok(())
}
