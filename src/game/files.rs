use anyhow::{Context, Result, bail, ensure};
use sha1::{Digest, Sha1};
use sha2::Sha256;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

/// Resolve a manifest path without following links or accepting platform-specific escapes.
pub fn within(root: &Path, name: &str) -> Result<PathBuf> {
    let normalized = name.replace('\\', "/");
    ensure!(
        !normalized.is_empty() && !normalized.starts_with('/'),
        "Invalid relative path"
    );
    let mut path = root.to_path_buf();
    for part in normalized.split('/') {
        ensure!(
            !part.is_empty() && part != "." && part != "..",
            "Invalid path component"
        );
        ensure!(
            !part.ends_with(['.', ' '])
                && !part
                    .chars()
                    .any(|c| c.is_control() || "<>:\"|?*".contains(c)),
            "Invalid filename"
        );
        let stem = part.split('.').next().unwrap_or("").to_ascii_uppercase();
        ensure!(
            ![
                "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7",
                "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4", "LPT5", "LPT6", "LPT7", "LPT8",
                "LPT9"
            ]
            .contains(&stem.as_str()),
            "Reserved filename"
        );
        path.push(part);
        match fs::symlink_metadata(&path) {
            Ok(m) => ensure!(
                !m.file_type().is_symlink(),
                "Linked game path is not allowed"
            ),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(path)
}

pub fn hash(path: &Path, algorithm: &str) -> Result<String> {
    hash_cancellable(path, algorithm, None)
}

pub fn hash_cancellable(
    path: &Path,
    algorithm: &str,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<String> {
    let mut file = fs::File::open(path)?;
    let mut buffer = [0u8; 128 * 1024];
    let mut sha1 = Sha1::new();
    let mut sha256 = Sha256::new();
    let mut md5 = md5::Md5::new();
    loop {
        ensure!(
            !cancel.is_some_and(|c| c.load(std::sync::atomic::Ordering::Relaxed)),
            "Operation cancelled"
        );
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        match algorithm {
            "sha1" => sha1.update(&buffer[..n]),
            "sha256" => sha256.update(&buffer[..n]),
            "md5" => md5.update(&buffer[..n]),
            _ => bail!("Unsupported checksum"),
        }
    }
    Ok(match algorithm {
        "sha1" => hex::encode(sha1.finalize()),
        "sha256" => hex::encode(sha256.finalize()),
        "md5" => hex::encode(md5.finalize()),
        _ => bail!("Unsupported checksum"),
    })
}

pub fn valid_hash(value: &str, algorithm: &str) -> Result<()> {
    let length = match algorithm {
        "sha1" => 40,
        "sha256" => 64,
        "md5" => 32,
        _ => 0,
    };
    ensure!(
        length > 0 && value.len() == length && value.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid checksum"
    );
    Ok(())
}

pub fn atomic_write(path: &Path, bytes: &[u8]) -> Result<()> {
    fs::create_dir_all(path.parent().context("Missing parent directory")?)?;
    atomicwrites::AtomicFile::new(path, atomicwrites::AllowOverwrite).write(|f| {
        use std::io::Write;
        f.write_all(bytes)?;
        f.sync_all()
    })?;
    Ok(())
}

pub fn matches(path: &str, entry: &str) -> bool {
    let path = path.replace('\\', "/");
    let entry = entry.replace('\\', "/");
    let entry = entry.trim_matches('/');
    !entry.is_empty()
        && (path == entry || path.strip_prefix(entry).is_some_and(|s| s.starts_with('/')))
}

/// Keep replaced game data in the selected storage root's backup directory.
pub fn backup(root: &Path, path: &Path) -> Result<()> {
    if !path.exists() {
        return Ok(());
    }
    let relative = path.strip_prefix(root).context("Backup outside storage")?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let target = within(
        root,
        &format!(
            "backup/{stamp}/{}",
            relative.to_string_lossy().replace('\\', "/")
        ),
    )?;
    fs::create_dir_all(target.parent().context("Backup parent")?)?;
    fs::copy(path, target)?;
    Ok(())
}
