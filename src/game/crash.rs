use crate::auth::Session;
use anyhow::{Result, ensure};
use std::{
    fs,
    io::Read,
    path::Path,
    time::{Duration, SystemTime},
};

const LIMIT: u64 = 5 * 1024 * 1024;
const ENDPOINT: &str = "https://owa.mine-souls.ru:36696/api/reports";

fn latest(client: &Path, started: SystemTime) -> Result<Option<(String, String)>> {
    let dir = super::files::within(client, "crash-reports")?;
    if !dir.try_exists()? {
        return Ok(None);
    }
    ensure!(
        dir.canonicalize()?.starts_with(client.canonicalize()?),
        "Unsafe crash directory"
    );
    let mut latest: Option<(SystemTime, String)> = None;
    for entry in fs::read_dir(&dir)? {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        let lower = name.to_ascii_lowercase();
        if !lower.starts_with("crash-")
            || !lower.ends_with("-client.txt")
            || !entry.file_type()?.is_file()
        {
            continue;
        }
        let modified = entry.metadata()?.modified()?;
        if modified >= started
            && latest
                .as_ref()
                .is_none_or(|old| (modified, &name) > (old.0, &old.1))
        {
            latest = Some((modified, name));
        }
    }
    let Some((_, name)) = latest else {
        return Ok(None);
    };
    let file = fs::File::open(super::files::within(&dir, &name)?)?;
    let info = file.metadata()?;
    ensure!(
        info.is_file() && info.modified()? >= started && info.len() <= LIMIT,
        "Invalid crash file"
    );
    let mut bytes = Vec::new();
    file.take(LIMIT + 1).read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 <= LIMIT, "Report too large");
    Ok(Some((name, String::from_utf8_lossy(&bytes).into_owned())))
}

fn redact(mut content: String, secrets: &[&str]) -> Result<String> {
    for secret in secrets {
        if !secret.is_empty() {
            content = content.replace(secret, "[redacted]");
        }
    }
    if let Some(base) = directories::BaseDirs::new() {
        let home = base.home_dir().to_string_lossy();
        if home.len() > 1 {
            content = content
                .replace(home.as_ref(), "[redacted]")
                .replace(&home.replace('\\', "/"), "[redacted]");
        }
    }
    let sensitive = regex::Regex::new(
        r#"(?i)((?:access[_-]?token|refresh[_-]?token|session[_-]?token|authorization|password|x-api-key|--session)["']?\s*(?:[:=]\s*|\s+)["']?(?:bearer\s+)?)[^\s,;"']+"#,
    )?;
    let clean = sensitive.replace_all(&content, "$1[redacted]").into_owned();
    ensure!(
        !clean.trim().is_empty() && clean.len() as u64 <= LIMIT && !clean.contains('\0'),
        "Invalid report"
    );
    Ok(clean)
}

pub fn report(client: &Path, started: SystemTime, session: &Session, version: &str) {
    let Some(key) = option_env!("MSRP_CRASH_DESK_INGEST_TOKEN").filter(|s| !s.is_empty()) else {
        tracing::debug!("CrashDesk not configured");
        return;
    };
    let client = client.to_owned();
    let access = zeroize::Zeroizing::new(session.access_token.clone());
    let refresh = zeroize::Zeroizing::new(session.refresh_token.clone());
    let player = session.username.clone();
    let uuid = session.user_uuid.clone();
    let version = version.to_owned();
    tokio::spawn(async move {
        let report = tokio::task::spawn_blocking(move || -> Result<_> {
            let Some((filename, raw)) = latest(&client, started)? else {
                return Ok(None);
            };
            let content = redact(raw, &[access.as_str(), refresh.as_str(), key])?;
            Ok(Some(
                serde_json::json!({"player":player,"uuid":uuid,"minecraftVersion":version,
                "type":"crash","submission":"automatic","filename":filename,"content":content}),
            ))
        })
        .await;
        let Ok(Ok(Some(body))) = report else {
            tracing::debug!("CrashDesk report skipped");
            return;
        };
        let result = async {
            let client = crate::route::http(reqwest::Client::builder())
                .timeout(Duration::from_secs(3))
                .redirect(reqwest::redirect::Policy::none())
                .build()?;
            client
                .post(ENDPOINT)
                .header("X-API-Key", key)
                .json(&body)
                .send()
                .await
        }
        .await;
        match result {
            Ok(r) if r.status() == reqwest::StatusCode::CREATED => {
                tracing::info!("CrashDesk report sent")
            }
            Ok(r) => tracing::warn!(status=%r.status(),"CrashDesk declined report"),
            Err(_) => tracing::warn!("CrashDesk upload failed"),
        }
    });
}
