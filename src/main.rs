#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]

use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex, OnceLock},
    thread,
};

use atomicwrites::{AllowOverwrite, AtomicFile, DisallowOverwrite};
use directories::{BaseDirs, ProjectDirs};
use serde::{Deserialize, Serialize};
use slint::ComponentHandle;
use sysinfo::{MemoryRefreshKind, RefreshKind, System};

mod auth;
mod background;
mod branding;
mod device;
mod game;
mod interface;
mod legacy;
mod logging;
pub mod profile;
mod route;
mod rpc;
mod server_status;
mod servers;
mod session_store;
mod skin;
mod storage;
mod updates;

slint::include_modules!();

#[derive(Clone, Debug, Deserialize, Serialize)]
struct Settings {
    #[serde(default)]
    remember_login: bool,
    #[serde(default)]
    full_screen: bool,
    #[serde(default)]
    start_debug: bool,
    #[serde(default)]
    turbo_mode: bool,
    game_directory: Option<PathBuf>,
    #[serde(default = "default_memory")]
    memory: u32,
    #[serde(default)]
    auto_connect: bool,
    #[serde(default)]
    alternative_connection: bool,
    #[serde(default = "default_language")]
    language: String,
}

enum SettingsUpdate {
    RememberLogin(bool),
    Memory(u32),
    AutoConnect(bool),
    AlternativeConnection(bool),
    Language(String),
    Import(PathBuf, bool),
    GamePreferences(bool, bool, bool),
}

const LANGUAGES: [(&str, &str); 7] = [
    ("Русский", "ru"),
    ("English", "en"),
    ("Қазақша", "kk"),
    ("Українська", "uk"),
    ("Беларуская", "be"),
    ("Древнерусский", "orv"),
    ("Wingdings", "wd"),
];

const STATUS_STORAGE_READY: i32 = 1;
const STATUS_STORAGE_UNAVAILABLE: i32 = 2;
const STATUS_STORAGE_SAVED: i32 = 3;
const STATUS_STORAGE_SAVE_FAILED: i32 = 4;
const STATUS_SETTING_SAVED: i32 = 5;
const STATUS_SETTING_SAVE_FAILED: i32 = 6;
const STATUS_SETTINGS_UNAVAILABLE: i32 = 7;
const STATUS_LANGUAGE_UNAVAILABLE: i32 = 8;

impl Default for Settings {
    fn default() -> Self {
        Self {
            remember_login: false,
            full_screen: false,
            start_debug: false,
            turbo_mode: false,
            game_directory: None,
            memory: default_memory(),
            auto_connect: false,
            alternative_connection: false,
            language: default_language(),
        }
    }
}

fn default_language() -> String {
    "ru".to_owned()
}

fn language_index(language: &str) -> usize {
    LANGUAGES
        .iter()
        .position(|(_, code)| *code == language)
        .unwrap_or(0)
}

fn language_code(label: &str) -> Option<&'static str> {
    LANGUAGES
        .iter()
        .find_map(|(name, code)| (*name == label).then_some(*code))
}

fn folder_dialog_title(language: &str) -> &'static str {
    match language {
        "ru" => "Выберите папку игры",
        "kk" => "Ойын қалтасын таңдаңыз",
        "uk" => "Виберіть папку гри",
        "be" => "Абярыце папку гульні",
        "orv" => "Избери папку игры",
        "wd" => "📁",
        _ => "Choose game directory",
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
    fn import(
        &self,
        imported: legacy::ImportedSettings,
        memory_limit: u32,
        use_directory: bool,
    ) -> Result<Self, ()> {
        let mut next = self.clone();
        if use_directory {
            let directory = imported.dir.as_ref().ok_or(())?;
            next.game_directory = Some(storage::existing_layout(directory).map_err(|_| ())?);
        }
        if let Some(value) = imported.full_screen {
            next.full_screen = value;
        }
        if let Some(value) = imported.start_debug {
            next.start_debug = value;
        }
        if let Some(value) = imported.turbo_mode {
            next.turbo_mode = value;
        }
        if let Some(memory) = imported.memory {
            next.memory = memory.clamp(1024, memory_limit);
        }
        if let Some(enabled) = imported.auto_connect {
            next.auto_connect = enabled;
        }
        if let Some(language) = imported.language {
            next.language = language;
        }
        let backup_root = settings_path()
            .and_then(|p| p.parent().map(|p| p.join("backup")))
            .ok_or(())?;
        fs::create_dir_all(&backup_root).map_err(|_| ())?;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| ())?
            .as_nanos();
        let backup = backup_root.join(format!("settings-before-import-{stamp}.json"));
        let bytes = serde_json::to_vec_pretty(self).map_err(|_| ())?;
        AtomicFile::new(backup, DisallowOverwrite)
            .write(|file| std::io::Write::write_all(file, &bytes))
            .map_err(|_| ())?;
        next.save().map_err(|_| ())?;
        Ok(next)
    }

    fn load() -> Self {
        let current = settings_path();
        let legacy = ProjectDirs::from("com", "Qwertium", "Qwertium")
            .map(|dirs| dirs.config_dir().join("settings.json"));
        let migrate = current.as_ref().is_some_and(|p| !p.exists());
        let source = if migrate {
            legacy.as_ref()
        } else {
            current.as_ref()
        };
        let loaded = source
            .and_then(|path| fs::read(path).ok())
            .and_then(|bytes| serde_json::from_slice(&bytes).ok());
        let imported = loaded.is_some();
        tracing::debug!(path = ?source, loaded = imported, migrating = migrate && imported,
            "Loading launcher settings; stored values omitted");
        let mut settings: Self = loaded.unwrap_or_default();
        if !LANGUAGES.iter().any(|(_, code)| *code == settings.language) {
            settings.language = default_language();
        }
        if migrate && imported {
            if settings.save().is_err() {
                tracing::warn!("Could not migrate launcher settings; original retained");
            } else if settings.game_directory.as_ref().is_none_or(|path| {
                !ProjectDirs::from("com", "Qwertium", "Qwertium")
                    .is_some_and(|old| path.starts_with(old.data_local_dir()))
            }) {
                if let Err(error) = branding::archive_legacy_data() {
                    tracing::warn!("Some previous launcher data could not be archived: {error}");
                }
            }
        }
        settings
    }

    fn save(&self) -> Result<(), String> {
        let path =
            settings_path().ok_or_else(|| "Could not find the app config directory".to_owned())?;
        let parent = path
            .parent()
            .ok_or_else(|| "Could not find the app config directory".to_owned())?;
        fs::create_dir_all(parent).map_err(|error| error.to_string())?;

        let bytes = serde_json::to_vec_pretty(self).map_err(|error| error.to_string())?;
        AtomicFile::new(&path, AllowOverwrite)
            .write(|file| std::io::Write::write_all(file, &bytes))
            .map_err(|error| error.to_string())?;
        tracing::debug!(path = %path.display(), "Launcher settings saved");
        Ok(())
    }
}

fn settings_path() -> Option<PathBuf> {
    ProjectDirs::from_path(PathBuf::from("MSRP-Launcher"))
        .map(|directories| directories.config_dir().join("settings.json"))
}

fn default_game_directory() -> Option<PathBuf> {
    let directories = BaseDirs::new()?;
    let home = directories.home_dir();
    if cfg!(target_os = "macos") {
        Some(home.join("Library/Application Support/.MSRp-launcher"))
    } else {
        Some(home.join(".MSRp-launcher"))
    }
}

fn main() -> Result<(), slint::PlatformError> {
    logging::attach_parent_console();
    velopack::VelopackApp::build().run();
    let _log_guards = logging::init();
    let initial = Settings::load();
    route::set(initial.alternative_connection);
    let settings = Arc::new(Mutex::new(initial));
    let (wake_updates, pending_update) = updates::start();
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        "Application starting"
    );
    let window = AppWindow::new().map_err(|error| {
        tracing::error!(%error, "Could not create launcher window");
        error
    })?;
    window.set_launcher_version(env!("CARGO_PKG_VERSION").into());
    let _background = background::attach(&window);
    crate::skin::reset(&window);

    interface::attach(&window);
    let _servers = servers::attach(&window);

    if let Ok(current) = settings.lock() {
        window.set_game_full_screen(current.full_screen);
        window.set_start_debug(current.start_debug);
        window.set_turbo_mode(current.turbo_mode);
        window.set_alternative_connection(current.alternative_connection);
        window.set_remember_login(current.remember_login);
    }
    let initial_language = settings
        .lock()
        .ok()
        .map(|settings| settings.language.clone())
        .unwrap_or_else(default_language);
    if slint::select_bundled_translation(&initial_language).is_err() {
        tracing::warn!("Could not select the saved language");
    }
    window.set_language_index(language_index(&initial_language) as i32);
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
                        tracing::info!("Game storage is ready");
                        window.set_game_directory(root.to_string_lossy().into_owned().into());
                        window.set_status_code(STATUS_STORAGE_READY);
                        window.set_status_detail("".into());
                    }
                    Err(error) => {
                        tracing::warn!(error_kind = ?error.kind(), "Game storage is unavailable");
                        window.set_status_code(STATUS_STORAGE_UNAVAILABLE);
                        window.set_status_detail(error.to_string().into());
                    }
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
            if let SettingsUpdate::Import(path, use_directory) = &update {
                let result = legacy::read(path).and_then(|imported| {
                    let mut current = settings_for_memory_worker.lock().map_err(|_| ())?;
                    let next = current.import(imported, max_memory, *use_directory)?;
                    *current = next.clone();
                    Ok(next)
                });
                if result.is_err() {
                    tracing::warn!("Could not import legacy settings");
                }
                let weak = weak_for_memory.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(window) = weak.upgrade() {
                        window.set_import_busy(false);
                        match result {
                            Ok(settings) => {
                                window.set_game_full_screen(settings.full_screen);
                                window.set_start_debug(settings.start_debug);
                                window.set_turbo_mode(settings.turbo_mode);
                                if let Some(path) = settings.game_directory {
                                    window.set_game_directory(
                                        path.to_string_lossy().into_owned().into(),
                                    );
                                }
                                window.set_memory(settings.memory as i32);
                                window.set_auto_connect(settings.auto_connect);
                                window
                                    .set_language_index(language_index(&settings.language) as i32);
                                if slint::select_bundled_translation(&settings.language).is_ok() {
                                    window.set_status_code(9);
                                } else {
                                    window.set_status_code(STATUS_LANGUAGE_UNAVAILABLE);
                                }
                            }
                            Err(()) => window.set_status_code(10),
                        }
                        window.set_status_detail("".into());
                    }
                });
                continue;
            }
            let (status_code, status_detail, failed) = match settings_for_memory_worker.lock() {
                Ok(mut current) => {
                    match update {
                        SettingsUpdate::RememberLogin(value) => current.remember_login = value,
                        SettingsUpdate::Memory(memory) => current.memory = memory,
                        SettingsUpdate::AutoConnect(enabled) => current.auto_connect = enabled,
                        SettingsUpdate::AlternativeConnection(enabled) => {
                            current.alternative_connection = enabled
                        }
                        SettingsUpdate::Language(language) => current.language = language,
                        SettingsUpdate::Import(..) => unreachable!(),
                        SettingsUpdate::GamePreferences(full_screen, start_debug, turbo_mode) => {
                            current.full_screen = full_screen;
                            current.start_debug = start_debug;
                            current.turbo_mode = turbo_mode;
                        }
                    }
                    match current.save() {
                        Ok(()) => (STATUS_SETTING_SAVED, String::new(), false),
                        Err(error) => (STATUS_SETTING_SAVE_FAILED, error, true),
                    }
                }
                Err(_) => (STATUS_SETTINGS_UNAVAILABLE, String::new(), true),
            };
            if failed {
                tracing::warn!("Could not save launcher settings");
            }
            let weak = weak_for_memory.clone();
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(window) = weak.upgrade() {
                    window.set_status_code(status_code);
                    window.set_status_detail(status_detail.into());
                }
            });
        }
    });
    let tx = settings_tx.clone();
    let weak = window.as_weak();
    window.on_import_legacy_settings(move || {
        let Some(window) = weak.upgrade() else {
            return;
        };
        if window.get_import_busy() {
            return;
        }
        window.set_import_busy(true);
        let use_directory = window.get_import_directory();
        let weak = window.as_weak();
        let tx = tx.clone();
        thread::spawn(move || {
            if let Some(path) = rfd::FileDialog::new()
                .set_title("Import legacy launcher settings")
                .add_filter("JSON", &["json"])
                .set_file_name("config.json")
                .pick_file()
            {
                if tx.send(SettingsUpdate::Import(path, use_directory)).is_ok() {
                    return;
                }
            }
            let _ = slint::invoke_from_event_loop(move || {
                if let Some(window) = weak.upgrade() {
                    window.set_import_busy(false);
                }
            });
        });
    });
    let tx = settings_tx.clone();
    let weak = window.as_weak();
    window.on_game_preferences_changed(move || {
        if let Some(w) = weak.upgrade() {
            let _ = tx.send(SettingsUpdate::GamePreferences(
                w.get_game_full_screen(),
                w.get_start_debug(),
                w.get_turbo_mode(),
            ));
        }
    });
    let settings_tx_for_memory = settings_tx.clone();
    let tx = settings_tx.clone();
    window.on_remember_login_changed(move |value| {
        let _ = tx.send(SettingsUpdate::RememberLogin(value));
    });
    window.on_memory_changed(move |value| {
        let memory = (value as u32).clamp(1024, max_memory);
        let _ = settings_tx_for_memory.send(SettingsUpdate::Memory(memory));
    });

    let route_tx = settings_tx.clone();
    let weak = window.as_weak();
    window.on_alternative_connection_changed(move |enabled| {
        route::set(enabled);
        let _ = route_tx.send(SettingsUpdate::AlternativeConnection(enabled));
        let _ = wake_updates.try_send(());
        if let Some(w) = weak.upgrade() {
            w.invoke_route_changed();
        }
    });
    let settings_tx_for_auto_connect = settings_tx.clone();
    window.on_auto_connect_changed(move |enabled| {
        let _ = settings_tx_for_auto_connect.send(SettingsUpdate::AutoConnect(enabled));
    });

    let settings_tx_for_language = settings_tx.clone();
    let weak_for_language = window.as_weak();
    window.on_language_changed(move |label| {
        let Some(language) = language_code(label.as_str()) else {
            return;
        };
        if slint::select_bundled_translation(language).is_err() {
            tracing::warn!("Could not select the requested language");
            if let Some(window) = weak_for_language.upgrade() {
                window.set_status_code(STATUS_LANGUAGE_UNAVAILABLE);
                window.set_status_detail("Language is unavailable".into());
            }
            return;
        }
        if let Some(window) = weak_for_language.upgrade() {
            window.set_language_index(language_index(language) as i32);
        }
        let _ = settings_tx_for_language.send(SettingsUpdate::Language(language.to_owned()));
    });

    window.on_choose_game_directory(move || {
        let weak_window = weak_window.clone();
        let settings = Arc::clone(&settings_for_picker);
        thread::spawn(move || {
            let (initial_directory, language) = settings
                .lock()
                .ok()
                .map(|current| (current.game_directory.clone(), current.language.clone()))
                .unwrap_or((None, default_language()));
            let initial_directory = initial_directory.or_else(default_game_directory);
            let Some(directory) = rfd::FileDialog::new()
                .set_title(folder_dialog_title(&language))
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
            if result.is_err() {
                tracing::warn!("Could not prepare or save the selected game directory");
            } else {
                tracing::info!("Selected game storage is ready");
            }

            let _ = slint::invoke_from_event_loop(move || {
                if let Some(window) = weak_window.upgrade() {
                    match result {
                        Ok(root) => {
                            window.set_game_directory(root.to_string_lossy().into_owned().into());
                            window.set_status_code(STATUS_STORAGE_SAVED);
                            window.set_status_detail("".into());
                        }
                        Err(error) => {
                            window.set_status_code(STATUS_STORAGE_SAVE_FAILED);
                            window.set_status_detail(error.into());
                        }
                    }
                }
            });
        });
    });

    let result = window.run();
    if let Err(error) = &result {
        tracing::error!(%error, "Launcher event loop failed");
    }
    updates::apply_on_exit(pending_update);
    tracing::info!("Application stopped");
    result
}
