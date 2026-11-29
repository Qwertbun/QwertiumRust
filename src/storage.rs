use std::{
    env, fs, io,
    path::{Component, Path, PathBuf},
};

const STORAGE_DIRECTORIES: [&str; 4] = ["assets", "clients", "libraries", "java"];

pub fn existing_layout(root: &Path) -> io::Result<PathBuf> {
    let root = resolve_path(root)?.canonicalize()?;
    validate_storage_path(&root)?;
    for name in STORAGE_DIRECTORIES {
        let directory = root.join(name);
        let metadata = fs::symlink_metadata(&directory)?;
        if metadata.file_type().is_symlink()
            || !metadata.is_dir()
            || !directory.canonicalize()?.starts_with(&root)
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "Invalid existing game storage",
            ));
        }
    }
    Ok(remove_verbatim_prefix(&root))
}

pub fn ensure_layout(root: &Path) -> io::Result<PathBuf> {
    let canonical_root = resolve_path(root)?;
    validate_storage_path(&canonical_root)?;
    fs::create_dir_all(&canonical_root)?;
    let canonical_root = canonical_root.canonicalize()?;
    validate_storage_path(&canonical_root)?;

    for name in STORAGE_DIRECTORIES {
        let directory = canonical_root.join(name);
        match fs::symlink_metadata(&directory) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("Storage directory cannot be a symlink: {name}"),
                ));
            }
            Ok(metadata) if !metadata.is_dir() => {
                return Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    format!("Storage path is not a directory: {name}"),
                ));
            }
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                fs::create_dir(&directory)?;
            }
            Err(error) => return Err(error),
        }

        let canonical_directory = directory.canonicalize()?;
        if !canonical_directory.starts_with(&canonical_root) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Storage directory escapes the selected root: {name}"),
            ));
        }
    }

    Ok(remove_verbatim_prefix(&canonical_root))
}

#[cfg(windows)]
fn remove_verbatim_prefix(path: &Path) -> PathBuf {
    let text = path.to_string_lossy();
    if let Some(unc_path) = text.strip_prefix(r"\\?\UNC\") {
        PathBuf::from(format!(r"\\{unc_path}"))
    } else if let Some(disk_path) = text.strip_prefix(r"\\?\") {
        PathBuf::from(disk_path)
    } else {
        path.to_path_buf()
    }
}

#[cfg(not(windows))]
fn remove_verbatim_prefix(path: &Path) -> PathBuf {
    path.to_path_buf()
}

fn resolve_path(path: &Path) -> io::Result<PathBuf> {
    if !path.is_absolute()
        || path.file_name().is_none()
        || path
            .components()
            .any(|component| matches!(component, Component::ParentDir))
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "Choose an absolute, non-root storage directory",
        ));
    }

    let mut missing = Vec::new();
    let mut ancestor = path;
    while !ancestor.exists() {
        let Some(name) = ancestor.file_name() else {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                "No existing parent directory was found",
            ));
        };
        missing.push(name.to_owned());
        ancestor = ancestor.parent().ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::NotFound,
                "No existing parent directory was found",
            )
        })?;
    }

    let mut resolved = ancestor.canonicalize()?;
    for part in missing.iter().rev() {
        resolved.push(part);
    }
    Ok(resolved)
}

fn validate_storage_path(path: &Path) -> io::Result<()> {
    let normalized = normalize_for_comparison(path);
    let mut forbidden = vec![
        "/system".to_owned(),
        "/usr/bin".to_owned(),
        "/usr/sbin".to_owned(),
        "/bin".to_owned(),
        "/sbin".to_owned(),
        "/etc".to_owned(),
    ];

    if let Some(windows_dir) = env::var_os("WINDIR") {
        forbidden.push(normalize_for_comparison(Path::new(&windows_dir)));
    }
    if cfg!(windows) {
        forbidden.extend([
            "c:/program files".to_owned(),
            "c:/program files (x86)".to_owned(),
        ]);
    }

    let is_root = path.file_name().is_none();
    let is_forbidden = forbidden.iter().any(|prefix| {
        normalized == *prefix
            || normalized
                .strip_prefix(prefix)
                .is_some_and(|suffix| suffix.starts_with('/'))
    });
    if is_root || is_forbidden {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "This system directory cannot be used for game storage",
        ));
    }

    Ok(())
}

fn normalize_for_comparison(path: &Path) -> String {
    let normalized = path
        .to_string_lossy()
        .replace('\\', "/")
        .trim_end_matches('/')
        .to_lowercase();

    if let Some(unc_path) = normalized.strip_prefix("//?/unc/") {
        format!("//{unc_path}")
    } else if let Some(path) = normalized.strip_prefix("//?/") {
        path.to_owned()
    } else {
        normalized
    }
}
