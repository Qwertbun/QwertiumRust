use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    thread,
};

use atomicwrites::{AllowOverwrite, AtomicFile};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use slint::ComponentHandle;
use sysinfo::{MemoryRefreshKind, RefreshKind, System};

mod storage;

slint::include_modules!();

#[derive(Debug, Deserialize, Serialize)]
struct Settings {
    game_directory: Option<PathBuf>,
    #[serde(default = "default_memory")]
    memory: u32,
    #[serde(default)]
    auto_connect: bool,
}

enum SettingsUpdate {
    Memory(u32),
    AutoConnect(bool),
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            game_directory: None,
            memory: default_memory(),
            auto_connect: false,
        }
    }
}

fn default_memory() -> u32 {
    if total_memory_mb().is_some_and(|total| total >= 4096) {
        4096
    } else {
        1024
    }
}

fn total_memory_mb() -> Option<u64> {
    static TOTAL_MEMORY_MB: OnceLock<Option<u64>> = OnceLock::new();
    *TOTAL_MEMORY_MB.get_or_init(|| {
        let refresh = RefreshKind::nothing().with_memory(MemoryRefreshKind::nothing().with_ram());
        System::new_with_specifics(refresh)
            .ok()
            .map(|system| system.total_memory() / (1024 * 1024))
    })
}

fn memory_limit() -> u32 {
    let default = default_memory();
    let Some(total_mb) = total_memory_mb() else {
        return default;
    };
    let rounded_half_gb = ((total_mb / 2 + 1023) / 1024) * 1024;
    rounded_half_gb.max(u64::from(default)) as u32
}

impl Settings {
    fn load() -> Self {
        settings_path()
            .and_then(|path| fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default()
    }

    fn save(&self) -> Result<(), String> {
        let path =
            settings_path().ok_or_else(|| "Could not find the app config directory".to_owned())?;
        let parent = path
            .parent()
            .ok_or_else(|| "Could not find the app config directory".to_owned())?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;

        let bytes = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        AtomicFile::new(path, AllowOverwrite)
            .write(|file| std::io::Write::write_all(file, &bytes))
            .map_err(|error| error.to_string())
    }
}

fn settings_path() -> Option<PathBuf> {
    ProjectDirs::from("com", "Qwertium", "Qwertium")
        .map(|directories| directories.config_dir().join("settings.json"))
}

fn default_game_directory() -> Option<PathBuf> {
    ProjectDirs::from("com", "Qwertium", "Qwertium")
        .map(|directories| directories.data_local_dir().join("game"))
}

fn main() -> Result<(), slint::PlatformError> {
    let window = AppWindow::new()?;
    let settings = Arc::new(Mutex::new(Settings::load()));
    let max_memory = memory_limit();
    let initial_memory = settings
        .lock()
        .ok()
        .map(|settings| settings.memory.clamp(1024, max_memory))
        .unwrap_or_else(default_memory);
    window.set_memory_limit(max_memory as i32);
    window.set_memory(initial_memory as i32);
    let initial_auto_connect = settings
        .lock()
        .ok()
        .is_some_and(|settings| settings.auto_connect);
    window.set_auto_connect(initial_auto_connect);
    let selected = settings
        .lock()
        .ok()
        .and_then(|settings| settings.game_directory.clone())
        .or_else(default_game_directory)
        .unwrap_or_default();
    window.set_game_directory(selected.to_string_lossy().into_owned().into());

    let weak_window = window.as_weak();
    let startup_path = selected;
    let startup_window = weak_window.clone();
    thread::spawn(move || {
        let result = storage::ensure_layout(&startup_path);
        let _ = slint::invoke_from_event_loop(move || {
            if let Some(window) = startup_window.upgrade() {
                match result {
                    Ok(root) => {
                        window.set_game_directory(root.to_string_lossy().into_owned().into());
                        window.set_status("Game storage ready".into());
                    }
                    Err(error) => window.set_status(format!("Storage unavailable: {error}").into()),
                }
            }
        });
    });

    let settings_for_picker = Arc::clone(&settings);
    let settings_for_memory = Arc::clone(&settings);
    let weak_for_memory = window.as_weak();
    let (settings_tx, settings_rx) = std::sync::mpsc::channel();
    let settings_for_memory_worker = Arc::clone(&settings_for_memory);
    thread::spawn(move || {
        for update in settings_rx {
            let status = match settings_for_memory_worker.lock() {
                Ok(mut current) => {
                    match update {
                        SettingsUpdate::Memory(memory) => current.memory = memory,
                        SettingsUpdate::AutoConnect(enabled) => current.auto_connect = enabled,
                    }
                    current
                        .save()
                        .map(|()| "Setting saved".to_owned())
                        .unwrap_or_else(|error| format!("Could not save setting: {error}"))
                }
                Err(_) => "Settings are unavailable".to_owned(),
            };
            let weak = weak_for_memory.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(window) = weak.upgrade() {
                    window.set_status(status.into());
                }
            });
        }
    });
    let settings_tx_for_memory = settings_tx.clone();
    window.on_memory_changed(move |value| {
        let memory = (value as u32).clamp(1024, max_memory);
        let _ = settings_tx_for_memory.send(SettingsUpdate::Memory(memory));
    });

    let settings_tx_for_auto_connect = settings_tx.clone();
    window.on_auto_connect_changed(move |enabled| {
        let _ = settings_tx_for_auto_connect.send(SettingsUpdate::AutoConnect(enabled));
    });

    window.on_choose_game_directory(move || {
        let weak_window = weak_window.clone();
        let settings = Arc::clone(&settings_for_picker);
        thread::spawn(move || {
            let initial_directory = settings
                .lock()
                .ok()
                .and_then(|current| current.game_directory.clone())
                .or_else(default_game_directory);
            let Some(directory) = rfd::FileDialog::new()
                .set_title("Choose game directory")
                .set_directory(initial_directory.unwrap_or_default())
                .pick_folder()
            else {
                return;
            };

            let result = storage::ensure_layout(&directory)
                .map_err(|error| error.to_string())
                .and_then(|root| {
                    settings
                        .lock()
                        .map_err(|_| "Settings are unavailable".to_owned())
                        .and_then(|mut current| {
                            current.game_directory = Some(root.clone());
                            current.save().map(|()| root)
                        })
                });

            let _ = slint::invoke_from_event_loop(move || {
                if let Some(window) = weak_window.upgrade() {
                    match result {
                        Ok(root) => {
                            window.set_game_directory(root.to_string_lossy().into_owned().into());
                            window.set_status("Game storage ready and saved".into());
                        }
                        Err(error) => {
                            window.set_status(format!("Could not prepare storage: {error}").into())
                        }
                    }
                }
            });
        });
    });

    window.run()
}
