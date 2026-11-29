use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    thread,
};

use atomicwrites::{AllowOverwrite, AtomicFile};
use directories::ProjectDirs;
use serde::{Deserialize, Serialize};
use slint::ComponentHandle;

mod storage;

slint::include_modules!();

#[derive(Debug, Default, Deserialize, Serialize)]
struct Settings {
    game_directory: Option<PathBuf>,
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
