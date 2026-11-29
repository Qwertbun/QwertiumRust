#![forbid(unsafe_code)]

use crate::{
    AppWindow,
    auth::{Credentials, SavedLogins, Session},
    profile::{Profile, Server},
    rpc::{Client, ENDPOINT, Failure},
};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::{thread, time::Duration};
use tokio::sync::mpsc;

enum Command {
    Load,
    Profile(usize),
    Login(Credentials, bool),
    Restore(usize),
    Forget(usize),
    Logout,
    Cancel,
    Start(crate::game::Options),
    Mods(crate::game::Options),
    ToggleMod(crate::game::Options, usize),
    Shutdown,
}

enum Loaded {
    Servers(Vec<Server>),
    Profile(Server, Box<Profile>),
    Login(Session, bool),
    LoginStatus(bool),
    Saved,
    Logout,
}

async fn load(
    command: &Command,
    servers: &[Server],
    client: &mut Client,
    saved: &mut Result<SavedLogins, ()>,
) -> Result<Loaded, Failure> {
    match command {
        Command::Load => client.request("servers", None).await.map(Loaded::Servers),
        Command::Profile(index) => {
            let server = servers.get(*index).ok_or(Failure::Response)?.clone();
            let profile: Profile = client
                .request(
                    "profile",
                    Some(serde_json::json!({"uuid": server.profile_uuid()})),
                )
                .await?;
            if profile.uuid != server.profile_uuid() {
                return Err(Failure::Response);
            }
            Ok(Loaded::Profile(server, Box::new(profile)))
        }
        Command::Login(credentials, remember) => login(client, saved, credentials, *remember).await,
        Command::Restore(index) => {
            let credentials = saved
                .as_ref()
                .ok()
                .and_then(|s| s.logins.get(*index))
                .cloned()
                .ok_or(Failure::Credentials)?;
            login(client, saved, &credentials, false).await
        }
        Command::Forget(index) => {
            saved
                .as_mut()
                .map_err(|_| Failure::Storage)?
                .forget(*index)
                .map_err(|_| Failure::Storage)?;
            Ok(Loaded::Saved)
        }
        Command::Logout => {
            client.disconnect();
            Ok(Loaded::Logout)
        }
        _ => Err(Failure::Cancelled),
    }
}

async fn login(
    client: &mut Client,
    saved: &mut Result<SavedLogins, ()>,
    credentials: &Credentials,
    remember: bool,
) -> Result<Loaded, Failure> {
    client.disconnect();
    let mut params = serde_json::json!({"login":credentials.login,"password":credentials.password});
    if let Some(hwid) = crate::device::fingerprint().await {
        params["hwid"] = hwid.into();
        params["hwidVersion"] = crate::device::VERSION.into();
        tracing::info!("Hardware fingerprint metadata attached");
    } else {
        tracing::warn!("Hardware fingerprint unavailable");
    }
    let session: Session = client.request("auth", Some(params)).await?;
    if !session.valid() {
        return Err(Failure::Response);
    }
    let stored = !remember
        || saved
            .as_mut()
            .map_err(|_| ())
            .and_then(|s| s.remember(credentials))
            .is_ok();
    Ok(Loaded::Login(session, stored))
}

pub struct Worker {
    sender: mpsc::UnboundedSender<Command>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.sender.send(Command::Shutdown);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

pub fn attach(window: &AppWindow) -> Worker {
    let (sender, mut receiver) = mpsc::unbounded_channel();
    let weak = window.as_weak();
    let thread = thread::spawn(move || {
        let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            publish(weak, Err(Failure::Connection));
            return;
        };
        runtime.block_on(async {
            let mut client = Client::default();
            let mut saved = SavedLogins::load(ENDPOINT);
            publish_account(weak.clone(), &saved, "", if saved.is_ok() { 0 } else { 17 });
            let mut session: Option<Session> = None;
            let mut servers = Vec::new();
            let mut _selection: Option<(Server, Box<Profile>)> = None;
            let mut client_mods = Vec::new();
            let mut mods_context: Option<(std::path::PathBuf,String)> = None;
            while let Some(command) = receiver.recv().await {
                let command = match command {
                    Command::Start(options) => {
                        let progress = crate::game::Progress::new(weak.clone());
                        let result = if let (Some((server, profile)), Some(session)) = (_selection.as_ref(), session.as_ref()) {
                            tokio::select! {
                                result = crate::game::run(&mut client, profile, server, session, options, progress.clone()) => Some(result),
                                command = receiver.recv() => {
                                    progress.cancel.store(true, std::sync::atomic::Ordering::Relaxed);
                                    if matches!(command,None|Some(Command::Shutdown)){break;}
                                    None
                                }
                            }
                        } else {Some(Err(anyhow::anyhow!("Select a server and sign in before launching")))};
                        let (phase,error) = match result {Some(Ok(()))=>(9,String::new()),None=>(11,String::new()),Some(Err(error))=>(10,error.to_string())};
                        let w=weak.clone();let _=slint::invoke_from_event_loop(move||if let Some(w)=w.upgrade(){w.set_game_busy(false);w.set_servers_busy(false);w.set_game_phase(phase);w.set_game_error(error.into());});
                        continue;
                    }
                    Command::Mods(ref options)|Command::ToggleMod(ref options,_) => {
                        let toggle = match &command {Command::ToggleMod(_,index)=>Some(*index),_=>None};
                        let operation=async {
                            let (_,profile)=_selection.as_ref().ok_or_else(||anyhow::anyhow!("Select a server"))?;
                            let root=crate::storage::existing_layout(&options.root)?;
                            let http=crate::game::download::Http::new(crate::game::Progress::new(weak.clone()))?;
                            if let Some(index)=toggle {anyhow::ensure!(mods_context.as_ref()==Some(&(options.root.clone(),profile.uuid.clone())),"Refresh client mods after changing the game directory");let modification=client_mods.get(index).ok_or_else(||anyhow::anyhow!("Select a mod"))?;crate::game::mods::toggle(&root,&profile.client_dir,modification)?;}
                            crate::game::mods::list(&http,&root,&profile.client_dir).await
                        };
                        let result=tokio::select!{result=operation=>result, command=receiver.recv()=>{if matches!(command,None|Some(Command::Shutdown)){break;}Err(anyhow::anyhow!("Mod operation cancelled"))}};
                        let (rows,error)=match result {Ok(mods)=>{let rows=mods.iter().map(|m|format!("{} · {}",if m.enabled{"✓"}else{"○"},m.name).into()).collect::<Vec<slint::SharedString>>();client_mods=mods;mods_context=_selection.as_ref().map(|(_,p)|(options.root.clone(),p.uuid.clone()));(rows,String::new())},Err(e)=>(Vec::new(),e.to_string())};
                        let w=weak.clone();let _=slint::invoke_from_event_loop(move||if let Some(w)=w.upgrade(){w.set_servers_busy(false);w.set_client_mods(ModelRc::new(VecModel::from(rows)));w.set_game_error(error.into());});
                        continue;
                    }
                    other=>other,
                };
                match command {
                    Command::Shutdown => break,
                    Command::Cancel => continue,
                    _ => {}
                }
                _selection = None;
                client_mods.clear(); mods_context=None;
                if matches!(command, Command::Login(..) | Command::Restore(_) | Command::Logout) { session = None; }
                let result = tokio::select! {
                    result = tokio::time::timeout(Duration::from_secs(30), load(&command, &servers, &mut client, &mut saved)) => {
                        result.unwrap_or(Err(Failure::Timeout))
                    }
                    command = receiver.recv() => {
                        if matches!(command, None | Some(Command::Shutdown)) { break; }
                        Err(Failure::Cancelled)
                    }
                };
                match &result {
                    Ok(Loaded::Servers(loaded)) => servers = loaded.clone(),
                    Ok(Loaded::Profile(server, profile)) => {
                        _selection = Some((server.clone(), profile.clone()))
                    }
                    _ => {}
                }
                let result = match result {
                    Ok(Loaded::Login(active, stored)) => { session = Some(active); Ok(Loaded::LoginStatus(stored)) },
                    Err(failure) => { client.disconnect(); session = None; Err(failure) },
                    other => other,
                };
                if matches!(result, Ok(Loaded::Logout)) { servers.clear(); }
                publish_account(weak.clone(), &saved, session.as_ref().map(|s|s.username.as_str()).unwrap_or(""), -1);
                publish(weak.clone(), result);
            }
        });
        runtime.shutdown_timeout(Duration::from_secs(1));
    });
    let tx = sender.clone();
    let weak = window.as_weak();
    window.on_sign_in(move || {
        if let Some(w) = ready(&weak, 11) {
            let credentials =
                Credentials::new(w.get_login().as_str(), w.get_password().to_string());
            w.set_password("".into());
            clear_selection(&w);
            if let Some(c) = credentials {
                send(&tx, Command::Login(c, w.get_remember_login()), &w);
            } else {
                w.set_servers_busy(false);
                w.set_servers_status(15);
            }
        }
    });
    let tx = sender.clone();
    let weak = window.as_weak();
    window.on_restore_session(move |index| {
        if index >= 0 {
            if let Some(w) = ready(&weak, 11) {
                clear_selection(&w);
                send(&tx, Command::Restore(index as usize), &w);
            }
        }
    });
    let tx = sender.clone();
    let weak = window.as_weak();
    window.on_forget_session(move |index| {
        if index >= 0 {
            if let Some(w) = ready(&weak, 0) {
                send(&tx, Command::Forget(index as usize), &w);
            }
        }
    });
    let tx = sender.clone();
    let weak = window.as_weak();
    window.on_sign_out(move || {
        if let Some(w) = ready(&weak, 0) {
            send(&tx, Command::Logout, &w);
        }
    });
    let load_sender = sender.clone();
    let load_window = window.as_weak();
    window.on_load_servers(move || {
        let Some(window) = load_window.upgrade() else {
            return;
        };
        if window.get_servers_busy() {
            return;
        }
        window.set_servers_busy(true);
        window.set_servers(ModelRc::new(VecModel::default()));
        window.set_servers_status(1);
        clear_selection(&window);
        if load_sender.send(Command::Load).is_err() {
            window.set_servers_busy(false);
            window.set_servers_status(4);
        }
    });
    let profile_sender = sender.clone();
    let profile_window = window.as_weak();
    window.on_select_server(move |index| {
        let Some(window) = profile_window.upgrade() else {
            return;
        };
        if window.get_servers_busy() || index < 0 {
            return;
        }
        clear_selection(&window);
        window.set_servers_busy(true);
        window.set_servers_status(9);
        if profile_sender
            .send(Command::Profile(index as usize))
            .is_err()
        {
            window.set_servers_busy(false);
            window.set_servers_status(4);
        }
    });
    let cancel_sender = sender.clone();
    window.on_cancel_servers(move || {
        let _ = cancel_sender.send(Command::Cancel);
    });
    let tx = sender.clone();
    let weak = window.as_weak();
    window.on_start_game(move || {
        if let Some(w) = ready(&weak, 10) {
            w.set_game_busy(true);
            w.set_game_error("".into());
            w.set_game_log("".into());
            w.set_game_phase(1);
            if tx
                .send(Command::Start(crate::game::Options::from_window(&w)))
                .is_err()
            {
                w.set_game_busy(false);
                w.set_servers_busy(false);
            }
        }
    });
    let tx = sender.clone();
    window.on_stop_game(move || {
        let _ = tx.send(Command::Cancel);
    });
    let tx = sender.clone();
    let weak = window.as_weak();
    window.on_load_mods(move || {
        if let Some(w) = ready(&weak, 10) {
            send(
                &tx,
                Command::Mods(crate::game::Options::from_window(&w)),
                &w,
            );
        }
    });
    let tx = sender.clone();
    let weak = window.as_weak();
    window.on_toggle_mod(move |index| {
        if index >= 0 {
            if let Some(w) = ready(&weak, 10) {
                send(
                    &tx,
                    Command::ToggleMod(crate::game::Options::from_window(&w), index as usize),
                    &w,
                );
            }
        }
    });
    Worker {
        sender,
        thread: Some(thread),
    }
}

fn clear_selection(window: &AppWindow) {
    window.set_selected_server("".into());
    window.set_profile_version("".into());
    window.set_profile_java(0);
    window.set_client_mods(ModelRc::new(VecModel::default()));
}

fn ready(weak: &slint::Weak<AppWindow>, status: i32) -> Option<AppWindow> {
    let w = weak.upgrade()?;
    if w.get_servers_busy() {
        return None;
    }
    w.set_servers_busy(true);
    w.set_servers_status(status);
    Some(w)
}

fn send(tx: &mpsc::UnboundedSender<Command>, command: Command, w: &AppWindow) {
    if tx.send(command).is_err() {
        w.set_servers_busy(false);
        w.set_servers_status(4);
    }
}

fn publish_account(
    window: slint::Weak<AppWindow>,
    saved: &Result<SavedLogins, ()>,
    username: &str,
    status: i32,
) {
    let names: Vec<slint::SharedString> = saved
        .as_ref()
        .map(|s| s.logins.iter().map(|c| c.login.as_str().into()).collect())
        .unwrap_or_default();
    let username = username.to_owned();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = window.upgrade() {
            w.set_authenticated(!username.is_empty());
            w.set_username(username.into());
            w.set_saved_logins(ModelRc::new(VecModel::from(names)));
            w.set_saved_index(0);
            if status >= 0 {
                w.set_servers_status(status);
            }
        }
    });
}

fn publish(window: slint::Weak<AppWindow>, result: Result<Loaded, Failure>) {
    if let Err(failure) = &result {
        tracing::info!(?failure, "Launcher request finished");
    }
    let _ = slint::invoke_from_event_loop(move || {
        let Some(window) = window.upgrade() else {
            return;
        };
        window.set_servers_busy(false);
        match result {
            Ok(Loaded::Servers(servers)) => {
                let rows: Vec<slint::SharedString> = servers
                    .into_iter()
                    .map(|server| match server {
                        Server::Hostname {
                            title, hostname, ..
                        } => format!("{title} — {hostname}").into(),
                        Server::Address {
                            title, ip, port, ..
                        } => format!("{title} — {ip}:{port}").into(),
                    })
                    .collect();
                window.set_servers_status(if rows.is_empty() { 3 } else { 2 });
                window.set_servers(ModelRc::new(VecModel::from(rows)));
            }
            Ok(Loaded::Profile(server, profile)) => {
                window.set_selected_server(server.title().into());
                window.set_profile_version(profile.version.into());
                window.set_profile_java(profile.java_version as i32);
                window.set_servers_status(10);
            }
            Ok(Loaded::LoginStatus(stored)) => {
                clear_selection(&window);
                window.set_servers_status(if stored { 12 } else { 18 });
            }
            Ok(Loaded::Saved) => {
                clear_selection(&window);
                window.set_servers_status(16);
            }
            Ok(Loaded::Logout) => {
                clear_selection(&window);
                window.set_servers(ModelRc::new(VecModel::default()));
                window.set_servers_status(13);
            }
            Ok(Loaded::Login(..)) => unreachable!(),
            Err(failure) => {
                clear_selection(&window);
                window.set_servers_status(failure.status());
            }
        }
    });
}
