#![forbid(unsafe_code)]

use anyhow::{Result, ensure};
use rsa::{Pkcs1v15Sign, PublicKey, pkcs8::DecodePublicKey};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs::File,
    io::Read,
    path::Path,
    sync::mpsc::{self, Receiver, Sender},
    thread,
    time::Duration,
};
use velopack::{
    UpdateCheck, UpdateInfo, UpdateManager, VelopackAsset, VelopackAssetFeed,
    bundle::Manifest,
    locator::{LocationContext, VelopackLocator},
    sources::{HttpSource, UpdateSource},
};

const BASE: &str = match option_env!("MSRP_RELEASE_BASE") {
    Some(url) => url,
    None => "https://owa.mine-souls.ru:1370/files/release",
};
const KEY: Option<&str> = option_env!("MSRP_RELEASE_PUBLIC_KEY");

#[derive(Deserialize)]
struct Envelope {
    payload: String,
    signature: String,
}
#[derive(Deserialize)]
struct Release {
    channel: String,
    feed: VelopackAssetFeed,
}

struct SignedSource {
    inner: HttpSource,
    key: PublicKey,
}

impl SignedSource {
    fn feed(&self, channel: &str, app: &Manifest) -> Result<VelopackAssetFeed> {
        ensure!(
            channel.starts_with("msrp-launcher-")
                && channel
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
            "Invalid release channel"
        );
        let client = reqwest::blocking::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()?;
        let mut bytes = Vec::new();
        client
            .get(format!("{BASE}/signed-{channel}.json"))
            .send()?
            .error_for_status()?
            .take(1024 * 1024 + 1)
            .read_to_end(&mut bytes)?;
        ensure!(bytes.len() <= 1024 * 1024, "Release metadata too large");
        let envelope: Envelope = serde_json::from_slice(&bytes)?;
        let signature = hex::decode(envelope.signature)?;
        self.key.verify(
            Pkcs1v15Sign::new::<Sha256>(),
            &Sha256::digest(envelope.payload.as_bytes()),
            &signature,
        )?;
        let release: Release = serde_json::from_str(&envelope.payload)?;
        ensure!(release.channel == channel, "Release channel mismatch");
        for asset in &release.feed.Assets {
            ensure!(
                asset.PackageId == app.id
                    && asset.FileName.ends_with(".nupkg")
                    && asset
                        .FileName
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b".-_+".contains(&b))
                    && asset.SHA256.len() == 64
                    && asset.SHA256.bytes().all(|b| b.is_ascii_hexdigit()),
                "Invalid signed asset"
            );
        }
        Ok(release.feed)
    }
}

impl UpdateSource for SignedSource {
    fn get_release_feed(
        &self,
        channel: &str,
        app: &Manifest,
        _: &str,
    ) -> Result<VelopackAssetFeed, velopack::Error> {
        self.feed(channel, app)
            .map_err(|e| std::io::Error::other(e.to_string()).into())
    }
    fn download_release_entry(
        &self,
        asset: &VelopackAsset,
        path: &Path,
        progress: Option<Sender<i16>>,
    ) -> Result<(), velopack::Error> {
        self.inner.download_release_entry(asset, path, progress)
    }
}

fn stage(manager: &UpdateManager) -> Result<Option<UpdateInfo>> {
    tracing::info!("Checking signed launcher release feed");
    let UpdateCheck::UpdateAvailable(update) = manager.check_for_updates()? else {
        tracing::debug!("No newer launcher release available");
        return Ok(None);
    };
    tracing::info!(version = %update.TargetFullRelease.Version, "Downloading launcher update in background");
    manager.download_updates(&update, None)?;
    verify_download(&update.TargetFullRelease)?;
    tracing::info!(version = %update.TargetFullRelease.Version, "Launcher update verified; will apply on normal exit");
    Ok(Some(*update))
}

fn verify_download(asset: &VelopackAsset) -> Result<()> {
    let locator = VelopackLocator::try_from(LocationContext::FromCurrentExe)?;
    let path = locator.get_packages_dir().join(&asset.FileName);
    let mut file = File::open(path)?;
    ensure!(
        file.metadata()?.len() == asset.Size,
        "Release size mismatch"
    );
    let mut hash = Sha256::new();
    let mut chunk = [0; 64 * 1024];
    loop {
        let count = file.read(&mut chunk)?;
        if count == 0 {
            break;
        }
        hash.update(&chunk[..count]);
    }
    ensure!(
        hex::encode(hash.finalize()).eq_ignore_ascii_case(&asset.SHA256),
        "Release checksum mismatch"
    );
    Ok(())
}

pub fn start() -> Receiver<UpdateInfo> {
    let (sender, receiver) = mpsc::sync_channel(1);
    let Some(key) = KEY else {
        tracing::debug!("Automatic update checks disabled: build has no release verification key");
        return receiver;
    };
    thread::spawn(move || {
        let Ok(key) = PublicKey::from_public_key_pem(key) else {
            tracing::error!("Invalid release verification key");
            return;
        };
        let source = SignedSource {
            inner: HttpSource::new(BASE),
            key,
        };
        let Ok(manager) = UpdateManager::new(source, None, None) else {
            tracing::debug!("Automatic updater unavailable outside a packaged installation");
            return;
        };
        loop {
            match stage(&manager) {
                Ok(Some(update)) => {
                    let _ = sender.send(update);
                    return;
                }
                Ok(None) => {}
                Err(error) => tracing::warn!("Launcher update check or download failed: {error}"),
            }
            tracing::debug!(
                next_check_hours = 4,
                "Waiting for next launcher update check"
            );
            thread::sleep(Duration::from_secs(4 * 3600));
        }
    });
    receiver
}

pub fn apply_on_exit(receiver: Receiver<UpdateInfo>) {
    let Ok(update) = receiver.try_recv() else {
        tracing::debug!("No staged launcher update to apply on exit");
        return;
    };
    tracing::info!(version = %update.TargetFullRelease.Version, "Scheduling verified launcher update after process exit");
    let Ok(manager) = UpdateManager::new(HttpSource::new(BASE), None, None) else {
        tracing::warn!("Cannot locate installed launcher for update");
        return;
    };
    if let Err(error) =
        manager.wait_exit_then_apply_updates(&update, true, false, Vec::<String>::new())
    {
        tracing::warn!("Cannot apply staged launcher update: {error}");
    }
}
