use std::path::PathBuf;

use tracing_appender::non_blocking::{NonBlockingBuilder, WorkerGuard};
use tracing_subscriber::{EnvFilter, fmt, prelude::*};

/// A GUI binary can reuse its invoking terminal without opening a new console.
pub fn attach_parent_console() {
    #[cfg(windows)]
    {
        use windows_sys::Win32::{
            Foundation::INVALID_HANDLE_VALUE,
            Storage::FileSystem::{FILE_TYPE_DISK, FILE_TYPE_PIPE, GetFileType},
            System::Console::{
                ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE,
            },
        };
        // These pointer-free OS calls inspect the inherited stderr handle and attach
        // only to an existing parent console. Preserve redirected files and pipes.
        unsafe {
            let handle = GetStdHandle(STD_ERROR_HANDLE);
            if !handle.is_null()
                && handle != INVALID_HANDLE_VALUE
                && matches!(GetFileType(handle), FILE_TYPE_PIPE | FILE_TYPE_DISK)
            {
                return;
            }
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}

pub fn init() -> Vec<WorkerGuard> {
    let (console, console_guard) = NonBlockingBuilder::default()
        .lossy(false)
        .finish(std::io::stderr());
    let mut guards = vec![console_guard];
    let file = (|| -> std::io::Result<_> {
        let directory = directories::ProjectDirs::from_path(PathBuf::from("MSRP-Launcher"))
            .ok_or_else(|| std::io::Error::other("Missing log directory"))?
            .cache_dir()
            .join("logs");
        std::fs::create_dir_all(&directory)?;
        let appender = tracing_appender::rolling::Builder::new()
            .rotation(tracing_appender::rolling::Rotation::DAILY)
            .filename_prefix("MSRP-Launcher.log")
            .build(directory)
            .map_err(std::io::Error::other)?;
        Ok(NonBlockingBuilder::default().lossy(false).finish(appender))
    })();
    let file_error = file.as_ref().err().map(ToString::to_string);
    let file_layer = file.ok().map(|(writer, guard)| {
        guards.push(guard);
        fmt::layer().with_ansi(false).with_writer(writer)
    });
    // Trace our own operations, but do not enable wire/payload tracing in network
    // dependencies: WebSocket frames and HTTP headers may contain credentials.
    let filter = EnvFilter::new("warn,velopack=info").add_directive(
        format!("{}=trace", env!("CARGO_CRATE_NAME"))
            .parse()
            .expect("valid application log target"),
    );
    if tracing_subscriber::registry()
        .with(filter)
        .with(fmt::layer().with_ansi(false).with_writer(console))
        .with(file_layer)
        .try_init()
        .is_err()
    {
        eprintln!("Could not initialize application logging");
    }
    if let Some(error) = file_error {
        tracing::error!(%error, "File logging unavailable; continuing with console logging");
    }
    guards
}
