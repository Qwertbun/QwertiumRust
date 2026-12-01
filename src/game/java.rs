use super::{archive, download::Http, files};
use anyhow::{Context, Result, bail, ensure};
use serde_json::Value;
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

pub struct Resolution {
    pub url: String,
    pub algorithm: &'static str,
    pub checksum: String,
}

pub async fn inspect(path: &Path, major: u32) -> Result<()> {
    tracing::trace!(path = %path.display(), expected_major = major, "Inspecting Java version and architecture");
    let mut command = tokio::process::Command::new(path);
    command
        .args(["-XshowSettings:properties", "-version"])
        .kill_on_drop(true);
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    let output = tokio::time::timeout(Duration::from_secs(10), command.output()).await??;
    ensure!(output.status.success(), "Java version check failed");
    let text = String::from_utf8_lossy(&output.stderr);
    let version = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("java.version = "))
        .context("Missing Java version")?;
    let parts: Vec<_> = version.split(['.', '-', '_', '+']).collect();
    let actual = if parts.first() == Some(&"1") {
        parts.get(1)
    } else {
        parts.first()
    }
    .and_then(|s| s.parse::<u32>().ok());
    ensure!(
        actual == Some(major),
        "Expected Java {major}, found {actual:?}"
    );
    let arch = text
        .lines()
        .find_map(|l| l.trim().strip_prefix("os.arch = "))
        .context("Missing Java architecture")?;
    let valid = match std::env::consts::ARCH {
        "x86_64" => ["amd64", "x86_64"].contains(&arch),
        "aarch64" => ["aarch64", "arm64"].contains(&arch),
        "x86" => ["x86", "i386"].contains(&arch),
        "arm" => arch.starts_with("arm"),
        _ => false,
    };
    ensure!(valid, "Incorrect Java architecture");
    Ok(())
}

fn executable() -> &'static str {
    if cfg!(windows) { "java.exe" } else { "java" }
}

pub fn find(root: &Path) -> Result<Vec<PathBuf>> {
    let mut queue = vec![(root.to_path_buf(), 0)];
    let mut found = Vec::new();
    while let Some((dir, depth)) = queue.pop() {
        if depth > 5 {
            continue;
        }
        let bin = dir.join("bin").join(executable());
        if bin.is_file() {
            found.push(bin);
        }
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries {
                let entry = entry?;
                if entry.file_type()?.is_dir() && entry.file_name() != "backup" {
                    queue.push((entry.path(), depth + 1));
                }
            }
        }
    }
    Ok(found)
}

pub async fn ensure(http: &Http, root: &Path, major: u32) -> Result<PathBuf> {
    ensure!((8..=99).contains(&major), "Unsupported Java version");
    http.progress.phase(5);
    let java_root = files::within(root, &format!("java/{major}"))?;
    tracing::info!(major, "Looking for a compatible installed Java runtime");
    for candidate in find(&java_root)? {
        match inspect(&candidate, major).await {
            Ok(()) => {
                tracing::info!(major, path = %candidate.display(), "Using launcher-managed Java");
                return Ok(candidate);
            }
            Err(error) => {
                tracing::warn!(path = %candidate.display(), %error, "Managed Java is not usable")
            }
        }
    }
    let mut candidates = Vec::new();
    for name in ["JAVA_HOME", "JDK_HOME"] {
        if let Some(home) = std::env::var_os(name) {
            candidates.push(PathBuf::from(home).join("bin").join(executable()));
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|p| p.join(executable())));
    }
    for candidate in candidates {
        if candidate.is_file() {
            match inspect(&candidate, major).await {
                Ok(()) => {
                    tracing::info!(major, path = %candidate.display(), "Using compatible system Java");
                    return Ok(candidate);
                }
                Err(error) => {
                    tracing::debug!(path = %candidate.display(), %error, "Skipping incompatible system Java")
                }
            }
        }
    }
    let mut failures = Vec::new();
    for candidate in super::java_sources::rank(http, major).await? {
        http.progress.check()?;
        let provider = candidate.provider;
        tracing::info!(
            provider,
            latency_ms = candidate.latency.as_millis() as u64,
            major,
            "Selected lowest-latency remaining Java source"
        );
        let result = install(
            http,
            root,
            major,
            provider,
            candidate.resolution,
            &java_root,
        )
        .await;
        match result {
            Ok(path) => return Ok(path),
            Err(error) => {
                http.progress.check()?;
                failures.push(provider);
                tracing::warn!(provider, error = %error, "Java installation failed; trying next measured source");
            }
        }
    }
    bail!("Java download failed ({})", failures.join(", "))
}

async fn install(
    http: &Http,
    root: &Path,
    major: u32,
    provider: &str,
    resolution: Resolution,
    destination: &Path,
) -> Result<PathBuf> {
    let url = reqwest::Url::parse(&resolution.url)?;
    let extension = if url.path().ends_with(".tar.gz") {
        "tar.gz"
    } else {
        "zip"
    };
    let archive = files::within(root, &format!("java/{major}-{provider}.{extension}"))?;
    tracing::info!(provider, path = %archive.display(), "Downloading Java archive with checksum verification");
    http.file(
        url,
        &archive,
        (resolution.algorithm, &resolution.checksum),
        None,
        root,
    )
    .await?;
    let temporary = std::sync::Arc::new(
        tempfile::Builder::new()
            .prefix(".MSRP-Launcher-extract-")
            .tempdir_in(root.join("java"))?,
    );
    let guard = temporary.clone();
    let source = archive.clone();
    let target = temporary.path().to_owned();
    let progress = http.progress.clone();
    tracing::info!(provider, "Extracting verified Java archive");
    tokio::task::spawn_blocking(move || {
        let _guard = guard;
        if extension == "zip" {
            archive::zip(&source, &target, false, &progress)
        } else {
            archive::tar_gz(&source, &target, &progress)
        }
    })
    .await??;
    let mut selected = None;
    for candidate in find(temporary.path())? {
        if inspect(&candidate, major).await.is_ok() {
            selected = Some(candidate);
            break;
        }
    }
    let candidate = selected.context("Java executable missing from archive")?;
    let relative = candidate.strip_prefix(temporary.path())?.to_owned();
    if destination.exists() {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos();
        let backup = files::within(root, &format!("backup/java-{major}-{stamp}"))?;
        ensure!(
            destination
                .canonicalize()?
                .starts_with(root.canonicalize()?),
            "Java directory outside storage"
        );
        std::fs::create_dir_all(backup.parent().context("Java backup parent")?)?;
        std::fs::rename(destination, backup)?;
    }
    std::fs::rename(temporary.path(), destination)?;
    let path = destination.join(relative);
    inspect(&path, major).await?;
    tracing::info!(provider, major, path = %path.display(), "Java installed and version verified");
    Ok(path)
}

pub async fn resolve(http: &Http, major: u32, provider: &str) -> Result<Resolution> {
    let os = if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    };
    let arch = match std::env::consts::ARCH {
        "x86_64" => "x64",
        "aarch64" => "aarch64",
        "x86" => "x86",
        "arm" => "arm",
        _ => bail!("Unsupported CPU"),
    };
    let json = |url: String| async move { http.json::<Value>(reqwest::Url::parse(&url)?).await };
    let string = |v: &Value, key: &str| -> Result<String> {
        Ok(v.get(key)
            .and_then(Value::as_str)
            .context("Java metadata field missing")?
            .to_owned())
    };
    let result = match provider {
        "adoptium" => {
            let os = if os == "macos" { "mac" } else { os };
            let v=json(format!("https://api.adoptium.net/v3/assets/feature_releases/{major}/ga?architecture={arch}&image_type=jre&jvm_impl=hotspot&os={os}&vendor=eclipse&heap_size=normal&page=0&page_size=1")).await?;
            let p = &v[0]["binaries"][0]["package"];
            Resolution {
                url: string(p, "link")?,
                algorithm: "sha256",
                checksum: string(p, "checksum")?,
            }
        }
        "bellsoft" => {
            let (a, b) = match arch {
                "x64" => ("x86", 64),
                "x86" => ("x86", 32),
                "aarch64" => ("arm", 64),
                _ => ("arm", 32),
            };
            let package = if os == "linux" { "tar.gz" } else { "zip" };
            let v=json(format!("https://api.bell-sw.com/v1/liberica/releases?version-feature={major}&os={os}&arch={a}&bitness={b}&package-type={package}&bundle-type=jre&installation-type=archive")).await?;
            Resolution {
                url: string(&v[0], "downloadUrl")?,
                algorithm: "sha1",
                checksum: string(&v[0], "sha1")?,
            }
        }
        "azul" => {
            let arch = match arch {
                "x86" => "i686",
                "arm" => "aarch32",
                a => a,
            };
            let package = if os == "linux" { "tar.gz" } else { "zip" };
            let v=json(format!("https://api.azul.com/metadata/v1/zulu/packages/?java_version={major}&os={os}&arch={arch}&archive_type={package}&java_package_type=jre&javafx_bundled=false&latest=true&release_status=ga&page=1&page_size=1")).await?;
            let uuid = string(&v[0], "package_uuid")?;
            ensure!(
                uuid.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'),
                "Invalid package ID"
            );
            let details = json(format!(
                "https://api.azul.com/metadata/v1/zulu/packages/{uuid}"
            ))
            .await?;
            Resolution {
                url: string(&v[0], "download_url")?,
                algorithm: "md5",
                checksum: string(&details, "md5_hash")?,
            }
        }
        "minesouls" => {
            ensure!(
                major == 17 && os == "windows" && arch == "x64",
                "Mirror does not support this Java platform"
            );
            Resolution {
                url: "http://mine-souls.ru/JavaL/java.zip".into(),
                algorithm: "sha256",
                checksum: "9983619544a15fbaefc6078a02d786ce766bb4c500788130e918211fcf099180".into(),
            }
        }
        _ => bail!("Unknown Java provider"),
    };
    files::valid_hash(&result.checksum, result.algorithm)?;
    Ok(result)
}
