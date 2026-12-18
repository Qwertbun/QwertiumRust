#![forbid(unsafe_code)]

pub mod archive;
mod crash;
pub mod download;
pub mod files;
pub mod java;
mod java_sources;
pub mod launch;
pub mod libraries;
pub mod mods;
pub(crate) mod turbo;
pub mod update;

use crate::{
    AppWindow,
    auth::Session,
    profile::{LibraryKind, Profile, Server},
    rpc::Client,
};
use anyhow::{Context, Result};
use std::{
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    time::Instant,
};

pub struct Options {
    pub root: PathBuf,
    pub memory: u32,
    pub fullscreen: bool,
    pub auto_connect: bool,
    pub turbo: bool,
    pub debug: bool,
}

impl Options {
    pub fn from_window(w: &AppWindow) -> Self {
        Self {
            root: PathBuf::from(w.get_game_directory().as_str()),
            memory: w.get_memory().max(1024) as u32,
            fullscreen: w.get_game_full_screen(),
            auto_connect: w.get_auto_connect(),
            turbo: w.get_turbo_mode(),
            debug: w.get_start_debug(),
        }
    }
}

pub struct Progress {
    pub cancel: AtomicBool,
    weak: slint::Weak<AppWindow>,
    total: AtomicU64,
    done: AtomicU64,
    transferred: AtomicU64,
    last: Mutex<Instant>,
    lock: Mutex<Option<std::fs::File>>,
    output: Mutex<String>,
    log_pending: AtomicBool,
}

impl Progress {
    pub fn new(weak: slint::Weak<AppWindow>) -> Arc<Self> {
        Arc::new(Self {
            cancel: AtomicBool::new(false),
            weak,
            total: AtomicU64::new(0),
            done: AtomicU64::new(0),
            transferred: AtomicU64::new(0),
            last: Mutex::new(Instant::now()),
            lock: Mutex::new(None),
            output: Mutex::new(String::new()),
            log_pending: AtomicBool::new(false),
        })
    }
    pub fn check(&self) -> Result<()> {
        anyhow::ensure!(!self.cancel.load(Ordering::Relaxed), "Operation cancelled");
        Ok(())
    }
    pub fn phase(&self, code: i32) {
        let stage = match code {
            1 => "profile",
            2 => "assets",
            3 => "libraries",
            4 => "client",
            5 => "java",
            6 => "authentication agent",
            7 => "prepare process",
            8 => "game running",
            9 => "game closed",
            10 => "failed",
            11 => "cancelled",
            _ => "prepare",
        };
        tracing::info!(stage, phase = code, "Game preparation phase changed");
        self.done.store(0, Ordering::Relaxed);
        let weak = self.weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                w.set_game_phase(code);
                w.set_game_fraction(0.0);
            }
        });
    }
    pub fn total(&self, total: u64) {
        self.total.store(total, Ordering::Relaxed);
        self.done.store(0, Ordering::Relaxed);
        self.emit(true);
    }
    pub fn done(&self) {
        self.done.fetch_add(1, Ordering::Relaxed);
        self.emit(self.done.load(Ordering::Relaxed) == self.total.load(Ordering::Relaxed));
    }
    pub fn bytes(&self, n: u64) {
        self.transferred.fetch_add(n, Ordering::Relaxed);
        self.emit(false);
    }
    fn emit(&self, force: bool) {
        let Ok(mut last) = self.last.lock() else {
            return;
        };
        if !force && last.elapsed().as_millis() < 100 {
            return;
        }
        *last = Instant::now();
        let text = format!(
            "{} / {} · {} MiB",
            self.done.load(Ordering::Relaxed),
            self.total.load(Ordering::Relaxed),
            self.transferred.load(Ordering::Relaxed) / (1024 * 1024)
        );
        let weak = self.weak.clone();
        let total = self.total.load(Ordering::Relaxed);
        let fraction = if total > 0 {
            (self.done.load(Ordering::Relaxed) as f32 / total as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(w) = weak.upgrade() {
                w.set_game_progress(text.into());
                w.set_game_fraction(fraction);
            }
        });
    }
    pub fn log(self: &Arc<Self>, line: &str) {
        let Ok(mut output) = self.output.lock() else {
            return;
        };
        output.push_str(line);
        if output.len() > 12000 {
            let mut cut = output.len() - 12000;
            while !output.is_char_boundary(cut) {
                cut += 1;
            }
            output.drain(..cut);
        }
        drop(output);
        if self.log_pending.swap(true, Ordering::Relaxed) {
            return;
        }
        let progress = self.clone();
        let weak = self.weak.clone();
        let _ = slint::invoke_from_event_loop(move || {
            progress.log_pending.store(false, Ordering::Relaxed);
            if let Some(w) = weak.upgrade() {
                if let Ok(text) = progress.output.lock() {
                    w.set_game_log(text.clone().into());
                }
            }
        });
    }
}

pub async fn run(
    client: &mut Client,
    profile: &Profile,
    server: &Server,
    session: &Session,
    options: Options,
    progress: Arc<Progress>,
) -> Result<()> {
    tracing::info!(profile = %profile.uuid, root = %options.root.display(), java_major = profile.java_version,
        memory_mb = options.memory, "Preparing game launch");
    let root = crate::storage::ensure_layout(&options.root)?;
    let lock_path = files::within(&root, ".MSRP-Launcher.lock")?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path)?;
    lock.try_lock()
        .context("This game directory is already in use")?;
    *progress
        .lock
        .lock()
        .map_err(|_| anyhow::anyhow!("Game directory lock unavailable"))? = Some(lock);
    let http = download::Http::new(progress.clone())?;
    let libraries: Vec<_> = profile
        .libraries
        .iter()
        .filter(|l| libraries::matches(l))
        .cloned()
        .collect();
    let mut tracked = update::prepare(&http, client, &root, profile, &libraries).await?;
    let client_root = files::within(&root.join("clients"), &profile.client_dir)?;
    std::fs::create_dir_all(&client_root)?;
    progress.phase(6);
    let checksum = http
        .bytes(http.url("files/release/authlib-injector.jar.sha256")?, 4096)
        .await?;
    let checksum = String::from_utf8(checksum)?;
    let checksum = checksum
        .split_whitespace()
        .next()
        .context("Missing authlib checksum")?;
    let injector = files::within(&root, "authlib.jar")?;
    http.file(
        http.url("files/release/authlib-injector.jar")?,
        &injector,
        ("sha256", checksum),
        None,
        &root,
    )
    .await?;
    let java = java::ensure(&http, &root, profile.java_version).await?;
    progress.check()?;
    progress.phase(7);
    let natives = Arc::new(
        tempfile::Builder::new()
            .prefix(".MSRP-Launcher-natives-")
            .tempdir_in(&client_root)?,
    );
    for library in libraries
        .iter()
        .filter(|l| matches!(l.kind, LibraryKind::Native))
    {
        let source = files::within(&root.join("libraries"), &library.path)?;
        let destination = natives.path().to_owned();
        let progress = progress.clone();
        let guard = natives.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = guard;
            archive::zip(&source, &destination, true, &progress)
        })
        .await??;
    }
    for file in walk(natives.path())? {
        tracked.push(update::Tracked {
            sha1: files::hash(&file, "sha1")?,
            path: file,
        });
    }
    for path in turbo::apply(&root, &client_root, options.turbo)? {
        let watch = tracked.iter().any(|t| t.path == path);
        tracked.retain(|t| t.path != path);
        if watch && path.exists() {
            tracked.push(update::Tracked {
                sha1: files::hash(&path, "sha1")?,
                path,
            });
        }
    }
    launch::run(
        &java,
        &client_root,
        natives.path(),
        &root,
        profile,
        &libraries,
        server,
        session,
        &options,
        tracked,
        progress,
    )
    .await
}

pub fn walk(root: &std::path::Path) -> Result<Vec<PathBuf>> {
    let mut dirs = vec![root.to_path_buf()];
    let mut files_out = Vec::new();
    while let Some(dir) = dirs.pop() {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let kind = entry.file_type()?;
            anyhow::ensure!(!kind.is_symlink(), "Linked protected file");
            if kind.is_dir() {
                dirs.push(entry.path());
            } else if kind.is_file() {
                files_out.push(entry.path());
            }
        }
    }
    Ok(files_out)
}
