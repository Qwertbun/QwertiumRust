use super::{download::Http, files};
use crate::{
    profile::{Profile, ProfileLibrary},
    rpc::{Client, Failure},
};
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Clone, Deserialize, Serialize)]
pub struct Entry {
    pub path: String,
    pub sha1: String,
    pub size: u64,
}

#[derive(Clone)]
pub struct Tracked {
    pub path: PathBuf,
    pub sha1: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Plan {
    revision: String,
    root: String,
    delta: Delta,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Delta {
    file_manifest_path: String,
}
#[derive(Deserialize)]
struct Response {
    protocol: u32,
    categories: HashMap<String, Plan>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Manifest {
    schema_version: u32,
    client_dir: String,
    category: String,
    root: String,
    revision: String,
    files: Vec<Entry>,
}

async fn rpc<T: serde::de::DeserializeOwned>(
    client: &mut Client,
    method: &str,
    params: serde_json::Value,
) -> Result<T> {
    // Both update methods are read-only: retry a lost idle transport once,
    // without retrying authentication refusals or malformed responses.
    for attempt in 0..2 {
        match tokio::time::timeout(
            Duration::from_secs(30),
            client.request(method, Some(params.clone())),
        )
        .await
        {
            Ok(Ok(value)) => return Ok(value),
            Ok(Err(Failure::Connection)) if attempt == 0 => {
                client.disconnect();
                tracing::info!(method, "Reconnecting idle update transport");
            }
            Ok(Err(failure)) => {
                tracing::warn!(method, ?failure, "Update API request failed");
                anyhow::bail!("Update API request failed: {failure:?}");
            }
            Err(_) => {
                client.disconnect();
                anyhow::bail!("Update API timeout");
            }
        }
    }
    anyhow::bail!("Update API connection unavailable")
}

pub async fn prepare(
    http: &Http,
    client: &mut Client,
    root: &Path,
    profile: &Profile,
    libraries: &[ProfileLibrary],
) -> Result<Vec<Tracked>> {
    files::within(root, &profile.client_dir)?;
    http.progress.phase(1);
    // Fetch control-plane metadata while the verified WSS connection is active.
    // Large HTTP transfers must not leave the next RPC waiting on an idle socket.
    let mut legacy: Vec<Entry> = rpc(
        client,
        "updates",
        serde_json::json!({"dir":profile.client_dir}),
    )
    .await?;
    for entry in &mut legacy {
        entry.path = entry
            .path
            .replace('\\', "/")
            .trim_start_matches('/')
            .to_owned();
    }
    let response = async {
        let response: Response = rpc(client, "updates2", serde_json::json!({"dir": profile.client_dir, "platform": platform(), "launcherVersion": env!("CARGO_PKG_VERSION")})).await?;
        let mut game = Vec::new();
        let mut v2_paths = HashSet::new();
        ensure!(response.protocol == 2, "Unsupported update protocol");
        for (category, expected_root) in [
            ("assets", "assets"),
            ("libraries", "libraries"),
            ("gamefiles", "clients"),
        ] {
            http.progress.phase(match category {"assets"=>2,"libraries"=>3,_=>4});
            let plan = response
                .categories
                .get(category)
                .context("Incomplete update plan")?;
            ensure!(plan.root == expected_root, "Incorrect update root");
            let manifest: Manifest = http
                .json(http.url(&format!("files/{}", plan.delta.file_manifest_path))?)
                .await?;
            ensure!(
                manifest.schema_version == 2
                    && manifest.client_dir == profile.client_dir
                    && manifest.category == category
                    && manifest.root == expected_root
                    && manifest.revision == plan.revision,
                "Update manifest mismatch"
            );
            // Delta manifests also support first installs; all files are individually verified.
            sync(http, root, expected_root, &manifest.files, profile, true).await?;
            if category == "gamefiles" {
                v2_paths.extend(manifest.files.iter().map(|f| f.path.replace('\\', "/")));
                game.extend(manifest.files);
            }
        }

        Ok::<_, anyhow::Error>((game,v2_paths))
    }.await;
    let (mut game, v2_paths) = response.unwrap_or_else(|_| {
        tracing::warn!("V2 update unavailable; using legacy update flow");
        (Vec::new(), HashSet::new())
    });
    if v2_paths.is_empty() {
        http.progress.check()?;
        http.progress.phase(2);
        let index_path = format!("indexes/{}.json", profile.asset_index);
        let bytes = http
            .bytes(
                http.url(&format!("files/assets/{index_path}"))?,
                64 * 1024 * 1024,
            )
            .await?;
        #[derive(Deserialize)]
        struct Asset {
            hash: String,
            size: u64,
        }
        #[derive(Deserialize)]
        struct Index {
            objects: HashMap<String, Asset>,
        }
        let index: Index = serde_json::from_slice(&bytes)?;
        let mut assets = HashMap::new();
        for asset in index.objects.into_values() {
            files::valid_hash(&asset.hash, "sha1")?;
            assets.insert(
                asset.hash.clone(),
                Entry {
                    path: format!("objects/{}/{}", &asset.hash[..2], asset.hash),
                    sha1: asset.hash,
                    size: asset.size,
                },
            );
        }
        let assets: Vec<_> = assets.into_values().collect();
        sync(http, root, "assets", &assets, profile, true).await?;
        let path = files::within(&root.join("assets"), &index_path)?;
        files::backup(root, &path)?;
        files::atomic_write(&path, &bytes)?;
    }
    // The profile is authoritative for platform libraries even with a v2 delivery plan.
    http.progress.phase(3);
    let entries: Vec<_> = libraries
        .iter()
        .map(|l| Entry {
            path: l.path.clone(),
            sha1: l.sha1.clone(),
            size: 0,
        })
        .collect();
    sync(http, root, "libraries", &entries, profile, true).await?;
    http.progress.phase(4);
    let missing: Vec<_> = legacy
        .iter()
        .filter(|f| !v2_paths.contains(&f.path.replace('\\', "/")))
        .cloned()
        .collect();
    sync(http, root, "clients", &missing, profile, false).await?;
    game.extend(missing);
    let mut expected = HashSet::new();
    let mut tracked = Vec::new();
    let client_root = files::within(&root.join("clients"), &profile.client_dir)?;
    for file in &game {
        let path = client_path(root, profile, &file.path)?;
        expected.insert(path.clone());
        if !path.exists() && disabled(&path) {
            expected.insert(path.with_file_name(format!(
                "{}.disable",
                path.file_name().unwrap_or_default().to_string_lossy()
            )));
            continue;
        }
        let rel = path
            .strip_prefix(&client_root)?
            .to_string_lossy()
            .replace('\\', "/");
        if verify(profile, &rel, true) {
            tracked.push(Tracked {
                path,
                sha1: file.sha1.clone(),
            });
        }
    }
    quarantine_unknown(root, &client_root, profile, &expected)?;
    tracked.extend(
        libraries
            .iter()
            .filter(|l| matches!(l.kind, crate::profile::LibraryKind::Library))
            .map(|l| {
                Ok(Tracked {
                    path: files::within(&root.join("libraries"), &l.path)?,
                    sha1: l.sha1.clone(),
                })
            })
            .collect::<Result<Vec<_>>>()?,
    );
    Ok(tracked)
}

fn platform() -> &'static str {
    if cfg!(windows) {
        "windows"
    } else if cfg!(target_os = "macos") {
        "macos"
    } else {
        "linux"
    }
}

pub fn client_path(root: &Path, profile: &Profile, path: &str) -> Result<PathBuf> {
    let path = path.replace('\\', "/");
    let prefix = format!("{}/", profile.client_dir.replace('\\', "/"));
    ensure!(
        path.starts_with(&prefix),
        "Client manifest escapes selected profile"
    );
    files::within(&root.join("clients"), &path)
}

fn verify(profile: &Profile, path: &str, watch: bool) -> bool {
    let included = profile
        .update_verify
        .iter()
        .any(|e| files::matches(path, e))
        || (!watch
            && (files::matches(path, "mods")
                || profile.update.iter().any(|e| files::matches(path, e))));
    included && !excluded(profile, path)
}

pub fn disabled(path: &Path) -> bool {
    path.with_file_name(format!(
        "{}.disable",
        path.file_name().unwrap_or_default().to_string_lossy()
    ))
    .is_file()
        && !path.exists()
}

async fn sync(
    http: &Http,
    root: &Path,
    category: &str,
    entries: &[Entry],
    profile: &Profile,
    all: bool,
) -> Result<()> {
    let mut seen = HashSet::new();
    let mut entries: Vec<_> = entries
        .iter()
        .filter(|e| seen.insert(e.path.to_lowercase()))
        .collect();
    entries.sort_by_key(|e| std::cmp::Reverse(e.size));
    http.progress.total(entries.len() as u64);
    stream::iter(entries.into_iter().map(|entry| async move {
        http.progress.check()?;
        files::valid_hash(&entry.sha1, "sha1")?;
        let target = if category == "clients" {
            client_path(root, profile, &entry.path)?
        } else {
            files::within(&root.join(category), &entry.path)?
        };
        if category != "assets" && disabled(&target) {
            http.progress.done();
            return Ok(());
        }
        let rel = entry.path.replace('\\', "/");
        let rel = rel
            .strip_prefix(&format!("{}/", profile.client_dir))
            .unwrap_or(&rel);
        if all || verify(profile, rel, false) || !target.is_file() {
            http.file(
                http.url(&format!("files/{category}/{}", entry.path))?,
                &target,
                ("sha1", &entry.sha1),
                if entry.size > 0 {
                    Some(entry.size)
                } else {
                    None
                },
                root,
            )
            .await?;
        }
        http.progress.done();
        Ok::<_, anyhow::Error>(())
    }))
    .buffer_unordered(4)
    .collect::<Vec<_>>()
    .await
    .into_iter()
    .collect::<Result<Vec<_>>>()?;
    Ok(())
}

pub(super) fn excluded(profile: &Profile, path: &str) -> bool {
    // Figura avatars are user projects even when the profile manages all of figura.
    files::matches(path, "figura/avatars")
        || profile
            .update_exclusions
            .iter()
            .any(|e| files::matches(path, e))
}

fn quarantine_unknown(
    root: &Path,
    client: &Path,
    profile: &Profile,
    expected: &HashSet<PathBuf>,
) -> Result<()> {
    let mut directories = Vec::new();
    for entry in profile
        .update
        .iter()
        .chain(profile.update_verify.iter())
        .chain(std::iter::once(&"mods".to_owned()))
    {
        if Path::new(entry).extension().is_none() {
            let dir = files::within(client, entry.trim_end_matches('/'))?;
            if dir.is_dir() {
                directories.push(dir);
            }
        }
    }
    let mut seen = HashSet::new();
    while let Some(dir) = directories.pop() {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            let rel = path
                .strip_prefix(client)?
                .to_string_lossy()
                .replace('\\', "/");
            let path = files::within(client, &rel)?;
            if !seen.insert(path.clone()) || excluded(profile, &rel) {
                continue;
            }
            if path.is_dir() {
                directories.push(path);
            } else if !expected.contains(&path)
                && !rel.ends_with(".disable")
                && !rel
                    .split('/')
                    .any(|p| p.starts_with(".MSRP-Launcher-") || p.starts_with(".qwertium-"))
            {
                // Quarantine instead of destroying existing local files.
                files::backup(root, &path)?;
                let stamp = std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_nanos();
                let destination = files::within(
                    root,
                    &format!(
                        "backup/quarantine-{stamp}/clients/{}/{}",
                        profile.client_dir, rel
                    ),
                )?;
                std::fs::create_dir_all(destination.parent().context("Quarantine parent")?)?;
                std::fs::rename(path, destination)?;
            }
        }
    }
    Ok(())
}
