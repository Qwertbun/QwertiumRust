#![forbid(unsafe_code)]

use crate::{AppWindow, game::files};
use slint::ComponentHandle;
use std::{path::PathBuf, thread};

pub fn error(window: &AppWindow, title: &str, message: &str) {
    window.set_dialog_action(0);
    window.set_dialog_title(title.into());
    window.set_dialog_message(message.into());
    window.set_dialog_open(true);
}

pub fn attach(window: &AppWindow) {
    use slint::winit_030::WinitWindowAccessor;
    window.on_compact_path(|path| {
        let chars: Vec<_> = path.chars().collect();
        if chars.len() <= 44 {
            return path;
        }
        let prefix: String = chars[..14].iter().collect();
        let suffix: String = chars[chars.len() - 26..].iter().collect();
        format!("{prefix}…{suffix}").into()
    });
    let weak = window.as_weak();
    window.on_drag_window(move || {
        if let Some(w) = weak.upgrade() {
            let _ = w.window().with_winit_window(|native| native.drag_window());
        }
    });
    let weak = window.as_weak();
    window.on_minimize_window(move || {
        if let Some(w) = weak.upgrade() {
            w.window().set_minimized(true);
        }
    });
    window.on_close_window(|| {
        let _ = slint::quit_event_loop();
    });
    let weak = window.as_weak();
    window.on_open_directory(move || {
        if let Some(w) = weak.upgrade() {
            let path = PathBuf::from(w.get_game_directory().as_str());
            let weak = w.as_weak();
            thread::spawn(move || {
                if open::that_detached(path).is_err() {
                    let _ = slint::invoke_from_event_loop(move || {
                        if let Some(w) = weak.upgrade() {
                            error(&w, "Error", "Could not open game directory");
                        }
                    });
                }
            });
        }
    });
    let weak = window.as_weak();
    window.on_open_link(move |index| {
        let url = match index {
            0 => "https://www.youtube.com/@mine-souls",
            1 => "https://discord.gg/Gbn8MDYG6c",
            2 => "https://mine-souls.ru/",
            _ => return,
        };
        let weak = weak.clone();
        thread::spawn(move || {
            if open::that_detached(url).is_err() {
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(w) = weak.upgrade() {
                        error(&w, "Error", "Could not open link");
                    }
                });
            }
        });
    });
    let weak = window.as_weak();
    window.on_clear_cache(move||if let Some(w)=weak.upgrade(){
        if w.get_game_busy()||w.get_servers_busy()||w.get_import_busy()||w.get_cache_busy(){return;}
        w.set_cache_busy(true);let root=PathBuf::from(w.get_game_directory().as_str());let weak=w.as_weak();
        thread::spawn(move||{let result=clear_cache(&root);let _=slint::invoke_from_event_loop(move||if let Some(w)=weak.upgrade(){w.set_cache_busy(false);match result{Ok(())=>{w.set_mod_cards(slint::ModelRc::new(slint::VecModel::default()));w.set_client_mods(slint::ModelRc::new(slint::VecModel::default()));error(&w,"Cache","Game data moved to backup. Settings and saved accounts were kept.")},Err(e)=>error(&w,"Error",&e.to_string())}});});
    });
}

/// Quarantine the exact legacy cache roots, keeping user files recoverable.
pub fn clear_cache(root: &std::path::Path) -> anyhow::Result<()> {
    let root = crate::storage::existing_layout(root)?;
    let lock_path = files::within(&root, ".MSRP-Launcher.lock")?;
    let lock = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(lock_path)?;
    lock.try_lock()?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)?
        .as_nanos();
    let backup = files::within(&root, &format!("backup/cache-{stamp}"))?;
    std::fs::create_dir_all(&backup)?;
    let mut moved = Vec::new();
    let result = (|| -> anyhow::Result<()> {
        for name in ["assets", "clients", "libraries", "java", "delivery-cache"] {
            let source = files::within(&root, name)?;
            if !source.exists() {
                continue;
            }
            anyhow::ensure!(
                source.is_dir() && source.canonicalize()?.starts_with(root.canonicalize()?),
                "Cache path outside game storage"
            );
            let target = files::within(&backup, name)?;
            std::fs::rename(&source, &target)?;
            moved.push((source, target));
        }
        crate::storage::ensure_layout(&root)?;
        Ok(())
    })();
    if let Err(error) = result {
        for (source, target) in moved.into_iter().rev() {
            if source.is_dir() && std::fs::read_dir(&source)?.next().is_none() {
                std::fs::remove_dir(&source)?;
            }
            if !source.exists() {
                std::fs::rename(target, source)?;
            }
        }
        return Err(error);
    }
    Ok(())
}
