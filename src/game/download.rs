use super::{Progress, files};
use anyhow::{Context, Result, ensure};
use futures_util::StreamExt;
use reqwest::{Client, Url};
use serde::de::DeserializeOwned;
use std::{path::Path, sync::Arc, time::Duration};
use tokio::io::AsyncWriteExt;

pub const ORIGIN: &str = "https://owa.mine-souls.ru:1370/";

#[derive(Clone)]
pub struct Http {
    pub client: Client,
    pub origin: Url,
    pub progress: Arc<Progress>,
}

impl Http {
    async fn matches(&self, path: &Path, algorithm: &str, expected: &str) -> Result<bool> {
        let path = path.to_owned();
        let algorithm = algorithm.to_owned();
        let expected = expected.to_owned();
        let progress = self.progress.clone();
        tokio::task::spawn_blocking(move || {
            Ok(
                files::hash_cancellable(&path, &algorithm, Some(&progress.cancel))?
                    .eq_ignore_ascii_case(&expected),
            )
        })
        .await?
    }
    pub fn new(progress: Arc<Progress>) -> Result<Self> {
        Ok(Self {
            client: crate::route::http(Client::builder())
                .connect_timeout(Duration::from_secs(15))
                .read_timeout(Duration::from_secs(30))
                .user_agent("MSRP-Launcher/0.1")
                .redirect(reqwest::redirect::Policy::limited(8))
                .build()?,
            origin: Url::parse(ORIGIN)?,
            progress,
        })
    }

    pub fn url(&self, relative: &str) -> Result<Url> {
        let mut url = self.origin.clone();
        // Validate before URL encoding so path traversal cannot be normalized away.
        files::within(Path::new("."), relative)?;
        {
            let mut segments = url
                .path_segments_mut()
                .map_err(|_| anyhow::anyhow!("Invalid origin"))?;
            segments.pop_if_empty();
            for part in relative.replace('\\', "/").split('/') {
                segments.push(part);
            }
        }
        Ok(url)
    }

    pub async fn bytes(&self, url: Url, limit: usize) -> Result<Vec<u8>> {
        tracing::debug!(
            host = url.host_str().unwrap_or(""),
            path = url.path(),
            limit,
            "Fetching metadata or bounded resource"
        );
        let mut response = self
            .client
            .get(url)
            .timeout(Duration::from_secs(30))
            .send()
            .await
            .map_err(reqwest::Error::without_url)?
            .error_for_status()
            .map_err(reqwest::Error::without_url)?;
        ensure!(
            response.content_length().unwrap_or(0) <= limit as u64,
            "Response exceeds limit"
        );
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(reqwest::Error::without_url)?
        {
            ensure!(
                bytes.len().saturating_add(chunk.len()) <= limit,
                "Response exceeds limit"
            );
            bytes.extend_from_slice(&chunk);
        }
        tracing::debug!(bytes = bytes.len(), "Bounded resource received");
        Ok(bytes)
    }

    pub async fn json<T: DeserializeOwned>(&self, url: Url) -> Result<T> {
        Ok(serde_json::from_slice(
            &self.bytes(url, 64 * 1024 * 1024).await?,
        )?)
    }

    pub async fn file(
        &self,
        url: Url,
        target: &Path,
        checksum: (&str, &str),
        size: Option<u64>,
        root: &Path,
    ) -> Result<()> {
        files::valid_hash(checksum.1, checksum.0)?;
        tracing::debug!(path = %target.display(), algorithm = checksum.0, "Checking cached file");
        if target.is_file() && self.matches(target, checksum.0, checksum.1).await? {
            tracing::debug!(path = %target.display(), "Cached file checksum valid; download not needed");
            return Ok(());
        }
        let parent = target.parent().context("Missing download directory")?;
        std::fs::create_dir_all(parent)?;
        // Content-addressed partials can be resumed across cancellation/restarts.
        use sha2::Digest;
        let identity = hex::encode(sha2::Sha256::digest(
            format!("{}:{}:{}", target.to_string_lossy(), url, checksum.1).as_bytes(),
        ));
        let partial = files::within(parent, &format!(".MSRP-Launcher-{identity}.part"))?;
        let mut last = None;
        tracing::info!(host = url.host_str().unwrap_or(""), path = %target.display(), expected_bytes = ?size,
            "Downloading missing or changed file");
        for attempt in 0..3 {
            self.progress.check()?;
            let result = self.transfer(url.clone(), &partial, checksum, size).await;
            match result {
                Ok(()) => {
                    files::backup(root, target)?;
                    let source = partial.clone();
                    let destination = target.to_path_buf();
                    let progress = self.progress.clone();
                    // AtomicFile uses an adjacent temporary and a platform atomic replace.
                    tokio::task::spawn_blocking(move || -> Result<()> {
                        progress.check()?;
                        atomicwrites::AtomicFile::new(destination, atomicwrites::AllowOverwrite)
                            .write(|out| {
                                let mut input = std::fs::File::open(source)?;
                                std::io::copy(&mut input, out)?;
                                if progress.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                                    return Err(std::io::Error::other("Download cancelled"));
                                }
                                out.sync_all()
                            })?;
                        Ok(())
                    })
                    .await??;
                    tokio::fs::remove_file(&partial).await?;
                    tracing::info!(path = %target.display(), "File checksum verified and file installed atomically");
                    return Ok(());
                }
                Err(error) => {
                    tracing::warn!(attempt = attempt + 1, path = %target.display(), error = %error,
                        "File transfer failed");
                    last = Some(error);
                }
            }
            if attempt < 2 {
                tokio::time::sleep(Duration::from_millis(500 * (attempt + 1))).await;
            }
        }
        Err(last.context("Download failed")?)
    }

    async fn transfer(
        &self,
        url: Url,
        partial: &Path,
        checksum: (&str, &str),
        size: Option<u64>,
    ) -> Result<()> {
        let offset = tokio::fs::metadata(partial)
            .await
            .map(|m| m.len())
            .unwrap_or(0);
        tracing::debug!(resume_bytes = offset, "Starting HTTP transfer");
        let mut request = self.client.get(url);
        if offset > 0 {
            request = request.header(reqwest::header::RANGE, format!("bytes={offset}-"));
        }
        let response = request.send().await.map_err(reqwest::Error::without_url)?;
        if response.status() == reqwest::StatusCode::RANGE_NOT_SATISFIABLE {
            if self.matches(partial, checksum.0, checksum.1).await? {
                return Ok(());
            }
            tokio::fs::remove_file(partial).await?;
            anyhow::bail!("Invalid partial download");
        }
        let response = response
            .error_for_status()
            .map_err(reqwest::Error::without_url)?;
        let append = offset > 0 && response.status() == reqwest::StatusCode::PARTIAL_CONTENT;
        if append {
            let range = response
                .headers()
                .get(reqwest::header::CONTENT_RANGE)
                .and_then(|h| h.to_str().ok())
                .unwrap_or("");
            ensure!(
                range.starts_with(&format!("bytes {offset}-")),
                "Invalid range response"
            );
        }
        let mut output = tokio::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .append(append)
            .truncate(!append)
            .open(partial)
            .await?;
        let mut loaded = if append { offset } else { 0 };
        let mut stream = response.bytes_stream();
        let mut window = std::time::Instant::now();
        let mut window_bytes = 0u64;
        while let Some(chunk) = stream.next().await {
            self.progress.check()?;
            let chunk = chunk.map_err(reqwest::Error::without_url)?;
            loaded += chunk.len() as u64;
            window_bytes += chunk.len() as u64;
            ensure!(
                loaded <= size.unwrap_or(8 * 1024 * 1024 * 1024),
                "Download exceeds expected size"
            );
            output.write_all(&chunk).await?;
            self.progress.bytes(chunk.len() as u64);
            if window.elapsed().as_secs() >= 8 {
                tracing::debug!(
                    loaded_bytes = loaded,
                    bytes_per_second =
                        (window_bytes as f64 / window.elapsed().as_secs_f64()) as u64,
                    "HTTP transfer progress"
                );
                ensure!(
                    window_bytes as f64 / window.elapsed().as_secs_f64() >= 32_000.0,
                    "Download too slow"
                );
                window = std::time::Instant::now();
                window_bytes = 0;
            }
        }
        output.sync_all().await?;
        drop(output);
        if size.is_some_and(|n| n != loaded) {
            anyhow::bail!("Incomplete download");
        }
        if !self.matches(partial, checksum.0, checksum.1).await? {
            tokio::fs::remove_file(partial).await?;
            anyhow::bail!("Checksum mismatch");
        }
        Ok(())
    }
}
