use super::{Options, Progress, files, update::Tracked};
use crate::{
    auth::Session,
    profile::{LibraryKind, Profile, ProfileLibrary, Server},
};
use anyhow::{Context, Result, ensure};
use notify::{RecursiveMode, Watcher};
use std::{collections::HashMap, path::Path, process::Stdio, sync::Arc};
use tokio::io::AsyncReadExt;

pub struct Arguments {
    pub jvm: Vec<String>,
    pub game: Vec<String>,
}

pub fn arguments(
    root: &Path,
    client: &Path,
    natives: &Path,
    profile: &Profile,
    libraries: &[ProfileLibrary],
    server: &Server,
    session: &Session,
    options: &Options,
) -> Result<Arguments> {
    ensure!(session.valid(), "Sign in before launching");
    let parts: Vec<u32> = profile
        .version
        .split('.')
        .take(3)
        .map(|n| n.parse::<u32>().unwrap_or(0))
        .collect();
    let version = (
        parts.first().copied().unwrap_or(0),
        parts.get(1).copied().unwrap_or(0),
        parts.get(2).copied().unwrap_or(0),
    );
    ensure!(version.0 > 0, "Invalid Minecraft version");
    let display = |p: &Path| p.to_string_lossy().into_owned();
    let memory = if options.turbo {
        super::turbo::parameters().0
    } else {
        options.memory
    };
    let injector = files::within(root, "authlib.jar")?;
    let mut jvm = vec![
        format!(
            "-javaagent:{}={}",
            display(&injector),
            super::download::ORIGIN.trim_end_matches('/')
        ),
        format!("-Xmx{memory}M"),
        format!("-Djava.library.path={}", display(natives)),
    ];
    if version >= (1, 20, 0) {
        for key in [
            "jna.tmpdir",
            "org.lwjgl.system.SharedLibraryExtractPath",
            "io.netty.native.workdir",
        ] {
            jvm.push(format!("-D{key}={}", display(natives)));
        }
    }
    let libroot = root.join("libraries");
    let separator = if cfg!(windows) { ";" } else { ":" };
    for argument in &profile.jvm_args {
        jvm.push(
            argument
                .replace("${library_directory}", &display(&libroot))
                .replace("${classpath_separator}", separator)
                .replace("${version_name}", &profile.game_jar.replace(".jar", "")),
        );
    }
    if cfg!(target_os = "macos") {
        jvm.push("-XstartOnFirstThread".into());
    }
    let mut classpath = libraries
        .iter()
        .filter(|l| matches!(l.kind, LibraryKind::Library) && !l.ignore_class_path.unwrap_or(false))
        .map(|l| files::within(&libroot, &l.path))
        .collect::<Result<Vec<_>>>()?;
    classpath.push(files::within(client, &profile.game_jar)?);
    ensure!(!profile.main_class.is_empty(), "Missing game main class");
    jvm.extend([
        "-cp".into(),
        std::env::join_paths(classpath)?
            .to_string_lossy()
            .into_owned(),
        profile.main_class.clone(),
    ]);
    let mut game = vec![
        "--version".into(),
        profile.version.clone(),
        "--gameDir".into(),
        display(client),
        "--assetsDir".into(),
        display(&root.join("assets")),
    ];
    if version >= (1, 6, 0) {
        game.extend(["--username".into(), session.username.clone()]);
        if version >= (1, 7, 2) {
            game.extend([
                "--uuid".into(),
                session.user_uuid.clone(),
                "--accessToken".into(),
                session.access_token.clone(),
            ]);
            if options.fullscreen {
                game.extend(["--fullscreen".into(), "true".into()]);
            }
            if options.auto_connect {
                let (host, port) = match server {
                    Server::Hostname { hostname, .. } => (hostname.clone(), None),
                    Server::Address { ip, port, .. } => (ip.clone(), Some(*port)),
                };
                if version >= (1, 20, 0) {
                    let address = if let Some(port) = port {
                        if host.contains(':') && !host.starts_with('[') {
                            format!("[{host}]:{port}")
                        } else {
                            format!("{host}:{port}")
                        }
                    } else {
                        host
                    };
                    game.extend(["--quickPlayMultiplayer".into(), address]);
                } else {
                    game.extend(["--server".into(), host]);
                    if let Some(port) = port {
                        game.extend(["--port".into(), port.to_string()]);
                    }
                }
            }
            if version >= (1, 7, 3) {
                game.extend(["--assetIndex".into(), profile.asset_index.clone()]);
                if version <= (1, 9, 0) {
                    game.extend(["--userProperties".into(), "{}".into()]);
                }
            }
            if version >= (1, 7, 4) {
                game.extend(["--userType".into(), "mojang".into()]);
            }
            if version >= (1, 9, 0) {
                game.extend([
                    "--versionType".into(),
                    format!("MSRP Launcher v{}", env!("CARGO_PKG_VERSION")),
                ]);
            }
        } else {
            game.extend(["--session".into(), session.access_token.clone()]);
        }
    } else {
        game.extend([session.username.clone(), session.access_token.clone()]);
    }
    game.extend(profile.client_args.clone());
    Ok(Arguments { jvm, game })
}

pub async fn run(
    java: &Path,
    client: &Path,
    natives: &Path,
    root: &Path,
    profile: &Profile,
    libraries: &[ProfileLibrary],
    server: &Server,
    session: &Session,
    options: &Options,
    tracked: Vec<Tracked>,
    progress: Arc<Progress>,
) -> Result<()> {
    let mut args = arguments(
        root, client, natives, profile, libraries, server, session, options,
    )?;
    // Install before authlib so its first HTTPS request uses the same route.
    let agent = crate::route::enabled()
        .then(|| crate::route::java_agent(root))
        .transpose()?;
    if let Some(jar) = &agent {
        ensure!(
            profile.java_version >= 17,
            "Alternative connection requires Java 17+"
        );
        args.jvm.insert(0, crate::route::agent_arg(jar.path()));
    }
    let (events, mut receiver) = tokio::sync::mpsc::unbounded_channel();
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        let _ = events.send(event);
    })?;
    watcher.watch(client, RecursiveMode::Recursive)?;
    watcher.watch(&root.join("libraries"), RecursiveMode::Recursive)?;
    let expected: HashMap<_, _> = tracked.into_iter().map(|t| (t.path, t.sha1)).collect();
    // Watch first, then establish the baseline before starting Java.
    for (path, sha1) in &expected {
        ensure!(
            files::hash(path, "sha1")?.eq_ignore_ascii_case(sha1),
            "Protected file changed before launch"
        );
        tokio::task::yield_now().await;
    }
    let mut command = tokio::process::Command::new(java);
    command
        .current_dir(client)
        .kill_on_drop(true)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    command.creation_flags(0x08000000);
    // Long Windows classpaths use Java's argument file, which contains no credentials.
    let mut argfile = None;
    if profile.java_version >= 9 {
        use std::io::Write;
        let mut temporary = tempfile::Builder::new()
            .prefix(".MSRP-Launcher-jvm-")
            .suffix(".args")
            .tempfile_in(client)?;
        for argument in &args.jvm {
            ensure!(
                !argument.contains(['\n', '\r', '\0']),
                "Invalid JVM argument"
            );
            writeln!(
                temporary,
                "\"{}\"",
                argument.replace('\\', "\\\\").replace('"', "\\\"")
            )?;
        }
        temporary.as_file().sync_all()?;
        command.arg(format!("@{}", temporary.path().to_string_lossy()));
        argfile = Some(temporary);
    } else {
        command.args(&args.jvm);
    }
    command.args(&args.game);
    tracing::info!(java = %java.display(), working_directory = %client.display(),
        "Starting Minecraft; command arguments omitted to protect session secrets");
    let started = std::time::SystemTime::now();
    let mut child = command.spawn().context("Could not start Java")?;
    tracing::info!(pid = ?child.id(), "Minecraft process started");
    let stdout = child.stdout.take().context("Missing game output")?;
    let stderr = child.stderr.take().context("Missing game error output")?;
    let out = tokio::spawn(drain(
        stdout,
        progress.clone(),
        session.access_token.clone(),
        options.debug,
        "stdout",
    ));
    let err = tokio::spawn(drain(
        stderr,
        progress.clone(),
        session.access_token.clone(),
        options.debug,
        "stderr",
    ));
    progress.phase(8);
    let result = loop {
        tokio::select! {
            status = child.wait() => {
                let status = status?;
                if status.success() { break Ok(()); }
                if let Some(code) = status.code() {
                    super::crash::report(client, started, session, &profile.version);
                    break Err(anyhow::anyhow!("Game exited with code {code}"));
                }
                break Err(anyhow::anyhow!("Game exited with code signal"));
            }
            event=receiver.recv()=>{
                let event=event.context("File monitor stopped")??;
                if event.kind.is_access(){continue;}
                for path in event.paths{
                    if path.to_string_lossy().ends_with(".disable"){continue;}
                    let relative=path.strip_prefix(client).ok().map(|p|p.to_string_lossy().replace('\\',"/"));
                    let included=expected.contains_key(&path)||relative.as_ref().is_some_and(|p|profile.update_verify.iter().any(|e|files::matches(p,e)));
                    let excluded=relative.as_ref().is_some_and(|p|super::update::excluded(profile,p));
                    if !included||excluded||path.is_dir(){continue;}
                    let valid=expected.get(&path).is_some_and(|sha1|files::hash(&path,"sha1").is_ok_and(|actual|actual.eq_ignore_ascii_case(sha1)));
                    if !valid{child.kill().await?;anyhow::bail!("Protected game file changed; game stopped");}
                }
            }
        }
    };
    let _ = out.await;
    let _ = err.await;
    drop(argfile);
    match &result {
        Ok(()) => tracing::info!("Minecraft process exited normally"),
        Err(error) => tracing::error!(%error, "Minecraft process failed"),
    }
    result
}

async fn drain<R: tokio::io::AsyncRead + Unpin>(
    mut reader: R,
    progress: Arc<Progress>,
    token: String,
    debug: bool,
    stream: &'static str,
) {
    let token = zeroize::Zeroizing::new(token);
    let mut buffer = [0u8; 4096];
    let mut pending = String::new();
    loop {
        let n = match reader.read(&mut buffer).await {
            Ok(n) => n,
            Err(error) => {
                tracing::warn!(stream, %error, "Game output stream failed");
                break;
            }
        };
        if n == 0 {
            break;
        }
        pending.push_str(&String::from_utf8_lossy(&buffer[..n]));
        // Keep incomplete lines so secrets split across read boundaries are redacted too.
        while let Some(end) = pending.find('\n') {
            let line: String = pending.drain(..=end).collect();
            output_line(&line, &progress, &token, debug, stream);
        }
        if pending.len() > 64 * 1024 {
            // Retain a possible split token; never split a complete token at the cut.
            let mut cut = pending.len().saturating_sub(token.len().saturating_sub(1));
            while !pending.is_char_boundary(cut) {
                cut -= 1;
            }
            if !token.is_empty() {
                for (start, _) in pending.match_indices(token.as_str()) {
                    if start < cut && start + token.len() > cut {
                        cut = start;
                        break;
                    }
                }
            }
            let chunk: String = pending.drain(..cut).collect();
            if !chunk.is_empty() {
                output_line(&chunk, &progress, &token, debug, stream);
            }
        }
    }
    if !pending.is_empty() {
        output_line(&pending, &progress, &token, debug, stream);
    }
}

fn output_line(line: &str, progress: &Arc<Progress>, token: &str, debug: bool, stream: &str) {
    let safe = if token.is_empty() {
        line.to_owned()
    } else {
        line.replace(token, "[redacted]")
    };
    let text = safe.trim_end();
    if text.contains("[ERROR]") || text.contains("/ERROR]") || text.contains("[FATAL]") {
        tracing::error!(stream, output = text, "Minecraft output");
    } else if text.contains("[WARN]") || text.contains("/WARN]") {
        tracing::warn!(stream, output = text, "Minecraft output");
    } else {
        tracing::info!(stream, output = text, "Minecraft output");
    }
    if debug {
        progress.log(&safe);
    }
}
