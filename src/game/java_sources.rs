use super::{
    download::Http,
    java::{Resolution, resolve},
};
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::time::{Duration, Instant};

pub(super) struct Candidate {
    pub provider: &'static str,
    pub resolution: Resolution,
    pub latency: Duration,
}

/// Measure the actual archive route, including DNS, TLS and redirects, up to
/// its first response bytes. Dropping the response prevents a full test download.
pub(super) async fn probe(http: &Http, url: &reqwest::Url) -> Result<Duration> {
    let start = Instant::now();
    let mut response = http
        .client
        .get(url.clone())
        .header(reqwest::header::RANGE, "bytes=0-0")
        .timeout(Duration::from_secs(5))
        .send()
        .await
        .map_err(reqwest::Error::without_url)?
        .error_for_status()
        .map_err(reqwest::Error::without_url)?;
    let bytes = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?;
    ensure!(
        bytes.is_some_and(|b| !b.is_empty()),
        "Archive probe returned no data"
    );
    Ok(start.elapsed())
}

pub(super) async fn rank(http: &Http, major: u32) -> Result<Vec<Candidate>> {
    tracing::info!(major, "Measuring Java download sources in parallel");
    let pending = ["adoptium", "bellsoft", "azul", "minesouls"]
        .into_iter()
        .filter(|provider| {
            *provider != "minesouls"
                || (major == 17 && cfg!(windows) && std::env::consts::ARCH == "x86_64")
        })
        .map(|provider| async move {
            let result = async {
                http.progress.check()?;
                let resolution =
                    tokio::time::timeout(Duration::from_secs(15), resolve(http, major, provider))
                        .await
                        .context("Java source metadata timed out")??;
                http.progress.check()?;
                let url = reqwest::Url::parse(&resolution.url)?;
                let latency = probe(http, &url).await?;
                tracing::info!(
                    provider,
                    latency_ms = latency.as_millis() as u64,
                    host = url.host_str().unwrap_or(""),
                    "Java source latency measured"
                );
                Ok::<_, anyhow::Error>(Candidate {
                    provider,
                    resolution,
                    latency,
                })
            }
            .await;
            (provider, result)
        })
        .collect::<FuturesUnordered<_>>();
    futures_util::pin_mut!(pending);
    let mut candidates = Vec::new();
    while let Some((provider, result)) = pending.next().await {
        http.progress.check()?;
        match result {
            Ok(candidate) => candidates.push(candidate),
            Err(error) => tracing::warn!(provider, error = %error, "Java source unavailable"),
        }
    }
    candidates.sort_by_key(|candidate| (candidate.latency, candidate.provider));
    ensure!(
        !candidates.is_empty(),
        "No Java source passed the latency check"
    );
    Ok(candidates)
}
