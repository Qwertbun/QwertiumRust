use super::{Progress, files};
use anyhow::{Context, Result, ensure};
use std::{fs, io, path::Path};

pub fn zip(source: &Path, root: &Path, natives_only: bool, progress: &Progress) -> Result<()> {
    let mut archive = zip::ZipArchive::new(fs::File::open(source)?)?;
    ensure!(archive.len() <= 200_000, "Archive has too many entries");
    let mut total = 0u64;
    for i in 0..archive.len() {
        progress.check()?;
        let mut entry = archive.by_index(i)?;
        let relative = entry.enclosed_name().context("Unsafe archive entry")?;
        let name = relative.to_string_lossy().replace('\\', "/");
        if name.is_empty() {
            continue;
        }
        let path = files::within(root, name.trim_end_matches('/'))?;
        ensure!(!entry.is_symlink(), "Archive symlink is not supported");
        total = total
            .checked_add(entry.size())
            .context("Archive size overflow")?;
        ensure!(
            total <= 8 * 1024 * 1024 * 1024,
            "Archive exceeds extraction limit"
        );
        if entry.is_dir() {
            if !natives_only {
                fs::create_dir_all(&path)?;
            }
            continue;
        }
        if natives_only
            && !["dll", "so", "dylib", "jnilib"]
                .contains(&path.extension().and_then(|s| s.to_str()).unwrap_or(""))
        {
            continue;
        }
        fs::create_dir_all(path.parent().context("Archive parent")?)?;
        let mut output = fs::File::create(&path)?;
        io::copy(&mut entry, &mut output)?;
        output.sync_all()?;
        #[cfg(unix)]
        if let Some(mode) = entry.unix_mode() {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(mode & 0o777))?;
        }
    }
    Ok(())
}

pub fn tar_gz(source: &Path, root: &Path, progress: &Progress) -> Result<()> {
    let reader = flate2::read::GzDecoder::new(fs::File::open(source)?);
    let mut archive = tar::Archive::new(reader);
    let mut total = 0u64;
    for (i, entry) in archive.entries()?.enumerate() {
        progress.check()?;
        ensure!(i < 200_000, "Archive has too many entries");
        let mut entry = entry?;
        total = total
            .checked_add(entry.size())
            .context("Archive overflow")?;
        ensure!(
            total <= 8 * 1024 * 1024 * 1024,
            "Archive exceeds extraction limit"
        );
        ensure!(entry.unpack_in(root)?, "Unsafe tar entry");
    }
    Ok(())
}
