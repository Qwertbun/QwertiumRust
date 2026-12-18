#![forbid(unsafe_code)]

use crate::{
    AppWindow,
    auth::{Credentials, SavedLogins, Session},
    profile::{Profile, Server},
    rpc::{Client, ENDPOINT, Failure},
};
use slint::{ComponentHandle, Model, ModelRc, VecModel};
use std::{thread, time::Duration};
use tokio::sync::mpsc;

enum Command {
    Load,
    Profile(usize),
    Login(Credentials, bool),
    Restore(usize),
    RetryLogin(bool),
    Forget(usize),
    Logout,
    Cancel,
    Start(crate::game::Options),
    Mods(crate::game::Options),
    ToggleMod(crate::game::Options, usize),
    RefreshStatus,
    RouteChanged,
    Shutdown,
}

enum Loaded {
    Servers(Vec<Server>),
    Profile(Server, Box<Profile>),
    Login(Session, bool),
    LoginStatus(bool, bool),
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
    if !remember {
        if let Ok(saved) = saved.as_mut() {
            let _ = saved.touch(&credentials.login);
        }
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
            publish(weak, Err(Failure::Connection), false);
            return;
        };
        runtime.block_on(async {
            let mut client = Client::default();
            let mut saved = SavedLogins::load(ENDPOINT);
            if saved.is_err() { tracing::warn!("Saved account storage is unavailable"); }
            publish_account(weak.clone(), &saved, "", if saved.is_ok() { 0 } else { 17 });
            let status_worker=crate::server_status::Worker::new(weak.clone());
            let mut skin_task:Option<tokio::task::JoinHandle<()>>=None;
            let mut session: Option<Session> = None;
            let mut servers = Vec::new();
            let mut _selection: Option<(Server, Box<Profile>)> = None;
            let mut client_mods = Vec::new();
            let mut mods_context: Option<(std::path::PathBuf,String)> = None;
            let mut pending_login = None;
            loop {
                let command=tokio::select!{command=receiver.recv()=>match command{Some(command)=>command,None=>break},result=client.keep_alive()=>{if let Err(failure)=result{tracing::warn!(?failure,"API connection interrupted while idle");}client.disconnect();continue;}};
                let command = match command {
                    Command::RetryLogin(retry) => match pending_login.take() {
                        Some(previous) if retry => previous,
                        _ => continue,
                    },
                    other => other,
                };
                let operation = match &command {
                    Command::RetryLogin(_) => unreachable!(),
                    Command::Load => "server list", Command::Profile(_) => "server profile",
                    Command::Login(..) => "sign in", Command::Restore(_) => "restore saved sign-in",
                    Command::Forget(_) => "forget saved sign-in", Command::Logout => "sign out",
                    Command::Cancel => "cancel", Command::Start(_) => "start game",
                    Command::Mods(_) => "list mods", Command::ToggleMod(..) => "toggle mod",
                    Command::RouteChanged => "change connection", Command::RefreshStatus => "refresh server status", Command::Shutdown => "shutdown",
                };
                tracing::info!(operation, "Launcher operation started");
                let command = match command {
                    Command::RouteChanged => {
                        client.disconnect();
                        if let Some(task) = skin_task.take() {task.abort();}
                        status_worker.refresh(servers.clone());
                        continue;
                    }
                    Command::RefreshStatus => {status_worker.refresh(servers.clone());continue;}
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
                        let (phase,error) = match result {Some(Ok(()))=>{tracing::info!("Game launch scenario completed");(9,String::new())},None=>{tracing::info!("Game preparation cancelled");(11,String::new())},Some(Err(error))=>{tracing::error!(error=%error,"Game preparation or launch failed");(10,error.to_string())}};
                        let w=weak.clone();let _=slint::invoke_from_event_loop(move||if let Some(w)=w.upgrade(){w.set_game_busy(false);w.set_servers_busy(false);w.set_game_phase(phase);w.set_game_error(error.clone().into());if phase==9{w.invoke_load_mods();}if !error.is_empty(){crate::interface::error(&w,"Error",&error);}});
                        continue;
                    }
                    Command::Mods(ref options)|Command::ToggleMod(ref options,_) => {
                        let toggle = match &command {Command::ToggleMod(_,index)=>Some(*index),_=>None};
                        let operation=async {
                            let (_,profile)=_selection.as_ref().ok_or_else(||anyhow::anyhow!("Select a server"))?;
                            let root=crate::storage::existing_layout(&options.root)?;
                            if toggle.is_none() && crate::game::mods::first_install(&root,&profile.client_dir)? {
                                return Ok((Vec::new(),true));
                            }
                            let http=crate::game::download::Http::new(crate::game::Progress::new(weak.clone()))?;
                            if let Some(index)=toggle {anyhow::ensure!(mods_context.as_ref()==Some(&(options.root.clone(),profile.uuid.clone())),"Refresh client mods after changing the game directory");let modification=client_mods.get(index).ok_or_else(||anyhow::anyhow!("Select a mod"))?;crate::game::mods::toggle(&root,&profile.client_dir,modification)?;}
                            crate::game::mods::list(&http,&root,&profile.client_dir).await.map(|mods|(mods,false))
                        };
                        let result=tokio::select!{result=operation=>result, command=receiver.recv()=>{if matches!(command,None|Some(Command::Shutdown)){break;}Err(anyhow::anyhow!("Mod operation cancelled"))}};
                        let first_install=matches!(&result, Ok((_,true)));
                        let (rows,error)=match result {Ok((mods,_))=>{let rows=mods.iter().map(|m|format!("{} · {}",if m.enabled{"✓"}else{"○"},m.name).into()).collect::<Vec<slint::SharedString>>();client_mods=mods;mods_context=_selection.as_ref().map(|(_,p)|(options.root.clone(),p.uuid.clone()));(rows,String::new())},Err(e)=>{client_mods.clear();mods_context=None;(Vec::new(),e.to_string())}};
                        let client_mod_cards:Vec<crate::ModCard>=client_mods.iter().map(|m|crate::ModCard{name:m.name.as_str().into(),description:m.description.as_str().into(),filename:m.file.as_str().into(),enabled:m.enabled}).collect();
                        let w=weak.clone();let _=slint::invoke_from_event_loop(move||if let Some(w)=w.upgrade(){w.set_servers_busy(false);w.set_mods_first_install(first_install);w.set_mod_cards(ModelRc::new(VecModel::from(client_mod_cards)));w.set_client_mods(ModelRc::new(VecModel::from(rows)));w.set_game_error(error.clone().into());if !error.is_empty(){crate::interface::error(&w,"Error",&error);}});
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
                if matches!(command, Command::Login(..) | Command::Restore(_) | Command::Logout) { session = None;if let Some(task)=skin_task.take(){task.abort();} }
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
                    Ok(Loaded::Servers(loaded)) => {servers = loaded.clone();status_worker.refresh(servers.clone());},
                    Ok(Loaded::Profile(server, profile)) => {
                        _selection = Some((server.clone(), profile.clone()))
                    }
                    _ => {}
                }
                let result = match result {
                    Ok(Loaded::Login(active, stored)) => {
                        tracing::info!(stored, "Sign-in succeeded");
                        if !stored { tracing::warn!("Could not save account after sign-in"); }
                        if let Some(url)=active.skin_url.clone(){let weak=weak.clone();let username=active.username.clone();let slim=active.slim;skin_task=Some(tokio::spawn(async move{if let Ok(buffer)=crate::skin::fetch(&url,slim).await{let _=slint::invoke_from_event_loop(move||if let Some(w)=weak.upgrade(){if w.get_username().as_str()==username{buffer.install(&w);}});}}));}
                        session = Some(active); Ok(Loaded::LoginStatus(stored,matches!(command,Command::Restore(_)))) },
                    Err(failure) => { client.disconnect(); session = None; Err(failure) },
                    other => other,
                };
                if matches!(result, Ok(Loaded::Logout)) { servers.clear(); }
                publish_account(weak.clone(), &saved, session.as_ref().map(|s|s.username.as_str()).unwrap_or(""), -1);
                pending_login = match (&result, command) {
                    (Err(Failure::Connection | Failure::Timeout), login @ (Command::Login(..) | Command::Restore(_))) => Some(login),
                    _ => None,
                };
                publish(weak.clone(), result, pending_login.is_some());
            }
        });
        runtime.shutdown_timeout(Duration::from_secs(1));
    });
    let tx = sender.clone();
    let weak = window.as_weak();
    let route_tx = sender.clone();
    window.on_route_changed(move || {
        let _ = route_tx.send(Command::RouteChanged);
    });
    let retry_tx = sender.clone();
    let retry_window = window.as_weak();
    window.on_retry_login(move |retry| {
        if retry {
            if let Some(w) = ready(&retry_window, 11) {
                send(&retry_tx, Command::RetryLogin(true), &w);
            }
        } else {
            let _ = retry_tx.send(Command::RetryLogin(false));
        }
    });
    window.on_sign_in(move || {
        if let Some(w) = ready(&weak, 11) {
            let credentials =
                Credentials::new(w.get_login().as_str(), w.get_password().to_string());
            w.set_password("".into());

            crate::skin::reset(&w);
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
                crate::skin::reset(&w);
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
        if window.get_servers_busy() || window.get_cache_busy() {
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
        if window.get_servers_busy() || window.get_cache_busy() || index < 0 {
            return;
        }
        clear_selection(&window);
        window.set_servers_busy(true);
        window.set_selected_index(index);
        if let Some(row) = window.get_server_cards().row_data(index as usize) {
            crate::server_status::apply_selected(&window, row.players.as_str());
        }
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
    let tx = sender.clone();
    window.on_refresh_status(move || {
        let _ = tx.send(Command::RefreshStatus);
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
    window.set_selected_index(-1);
    window.set_mod_cards(ModelRc::new(VecModel::default()));
    window.set_mods_first_install(false);
    window.set_client_mods(ModelRc::new(VecModel::default()));
}

fn ready(weak: &slint::Weak<AppWindow>, status: i32) -> Option<AppWindow> {
    let w = weak.upgrade()?;
    if w.get_servers_busy() || w.get_cache_busy() {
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
    let cards: Vec<crate::SessionCard> = saved
        .as_ref()
        .map(|s| {
            s.logins
                .iter()
                .map(|c| {
                    let date = c
                        .last_used
                        .and_then(|n| time::OffsetDateTime::from_unix_timestamp(n).ok())
                        .map(|d| {
                            let d = d.to_offset(
                                time::UtcOffset::current_local_offset()
                                    .unwrap_or(time::UtcOffset::UTC),
                            );
                            format!("{:02}.{:02}.{}", d.day(), u8::from(d.month()), d.year())
                        })
                        .unwrap_or_else(|| "—".to_owned());
                    crate::SessionCard {
                        name: c.login.as_str().into(),
                        last_used: date.into(),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let username = username.to_owned();
    let _ = slint::invoke_from_event_loop(move || {
        if let Some(w) = window.upgrade() {
            w.set_authenticated(!username.is_empty());
            w.set_username(username.into());
            w.set_saved_logins(ModelRc::new(VecModel::from(names)));
            w.set_saved_index(0);
            w.set_session_cards(ModelRc::new(VecModel::from(cards)));
            if status >= 0 {
                w.set_page(if w.get_saved_logins().row_count() > 0 {
                    1
                } else {
                    0
                });
                w.set_servers_status(status);
            }
        }
    });
}

fn publish(window: slint::Weak<AppWindow>, result: Result<Loaded, Failure>, retry_login: bool) {
    if let Err(failure) = &result {
        tracing::warn!(?failure, "Launcher request failed or was cancelled");
    }
    let _ = slint::invoke_from_event_loop(move || {
        let Some(window) = window.upgrade() else {
            return;
        };
        window.set_servers_busy(false);
        match result {
            Ok(Loaded::Servers(servers)) => {
                let cards: Vec<crate::ServerCard> = servers
                    .iter()
                    .map(|s| crate::ServerCard {
                        title: s.title().into(),
                        address: crate::server_status::address(s).into(),
                        players: "—".into(),
                        occupancy: 0.0,
                    })
                    .collect();
                window.set_server_cards(ModelRc::new(VecModel::from(cards)));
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
                window.set_game_phase(0);
                window.set_game_error("".into());
                window.set_page(3);
                window.invoke_load_mods();
            }
            Ok(Loaded::LoginStatus(stored, restored)) => {
                clear_selection(&window);
                window.set_servers_status(if stored { 12 } else { 18 });
                window.set_page(2);
                window.invoke_load_servers();
                if restored {
                    crate::interface::error(&window, "Success", "");
                }
            }
            Ok(Loaded::Saved) => {
                clear_selection(&window);
                window.set_servers_status(16);
                window.set_page(if window.get_saved_logins().row_count() > 0 {
                    1
                } else {
                    0
                });
            }
            Ok(Loaded::Logout) => {
                clear_selection(&window);
                window.set_servers(ModelRc::new(VecModel::default()));
                window.set_servers_status(13);

                crate::skin::reset(&window);
                window.set_page(if window.get_saved_logins().row_count() > 0 {
                    1
                } else {
                    0
                });
            }
            Ok(Loaded::Login(..)) => unreachable!(),
            Err(failure) => {
                clear_selection(&window);
                window.set_servers_status(failure.status());
                if !window.get_authenticated() {
                    window.set_page(if window.get_saved_logins().row_count() > 0 {
                        1
                    } else {
                        0
                    });
                }
                if !matches!(failure, Failure::Cancelled) {
                    crate::interface::error(
                        &window,
                        "Error",
                        window.get_request_message().as_str(),
                    );
                    if retry_login {
                        window.set_dialog_action(3);
                    }
                }
            }
        }
    });
}
