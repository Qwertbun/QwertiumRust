#![forbid(unsafe_code)]

use std::{thread, time::Duration};

use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, de::DeserializeOwned};
use slint::{ComponentHandle, ModelRc, VecModel};
use tokio::{net::TcpStream, sync::mpsc};
use tokio_tungstenite::{
    client_async_tls_with_config,
    tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig},
};

use crate::{
    AppWindow,
    profile::{Profile, Server},
};

const ENDPOINT: &str = "wss://owa.mine-souls.ru:1370/ws";
const REQUEST_ID: &str = "servers-1";
const REQUEST_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, Clone, Copy)]
enum Failure {
    Connection,
    Timeout,
    Response,
    Rejected,
    Cancelled,
}

impl Failure {
    fn status(self) -> i32 {
        match self {
            Self::Connection => 4,
            Self::Timeout => 5,
            Self::Response => 6,
            Self::Rejected => 7,
            Self::Cancelled => 8,
        }
    }
}

#[derive(Deserialize)]
struct Response {
    id: Option<serde_json::Value>,
    result: Option<serde_json::Value>,
    error: Option<serde_json::Value>,
}

async fn fetch<T: DeserializeOwned>(
    method: &str,
    params: Option<serde_json::Value>,
) -> Result<T, Failure> {
    tracing::info!("Connecting to launcher API");
    let config = WebSocketConfig::default()
        .max_message_size(Some(1024 * 1024))
        .max_frame_size(Some(1024 * 1024));
    let request = ENDPOINT
        .into_client_request()
        .map_err(|_| Failure::Connection)?;
    let host = request.uri().host().ok_or(Failure::Connection)?;
    let port = request.uri().port_u16().unwrap_or(443);
    let addresses: Vec<_> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|_| Failure::Connection)?
        .collect();
    tracing::info!("Launcher API name resolved");
    let stream = TcpStream::connect(addresses.as_slice())
        .await
        .map_err(|_| Failure::Connection)?;
    tracing::info!("Launcher API TCP connected");
    let (mut socket, _) = client_async_tls_with_config(request, stream, Some(config), None)
        .await
        .map_err(|_| Failure::Connection)?;
    tracing::info!("Launcher API connected");
    let mut payload = serde_json::json!({ "id": REQUEST_ID, "method": method });
    if let Some(params) = params {
        payload["params"] = params;
    }
    socket
        .send(Message::Text(payload.to_string().into()))
        .await
        .map_err(|_| Failure::Connection)?;
    while let Some(message) = socket.next().await {
        match message.map_err(|_| Failure::Connection)? {
            Message::Text(text) => {
                let response: Response =
                    serde_json::from_str(&text).map_err(|_| Failure::Response)?;
                if response.id.as_ref().and_then(|id| id.as_str()) != Some(REQUEST_ID) {
                    continue;
                }
                if response.error.is_some() {
                    return Err(Failure::Rejected);
                }
                return serde_json::from_value(response.result.ok_or(Failure::Response)?)
                    .map_err(|_| Failure::Response);
            }
            Message::Ping(_) => socket.flush().await.map_err(|_| Failure::Connection)?,
            Message::Close(_) => return Err(Failure::Connection),
            _ => {}
        }
    }
    Err(Failure::Connection)
}

enum Command {
    Load,
    Profile(usize),
    Cancel,
    Shutdown,
}

enum Loaded {
    Servers(Vec<Server>),
    Profile(Server, Box<Profile>),
}

async fn load(command: &Command, servers: &[Server]) -> Result<Loaded, Failure> {
    match command {
        Command::Load => fetch("servers", None).await.map(Loaded::Servers),
        Command::Profile(index) => {
            let server = servers.get(*index).ok_or(Failure::Response)?.clone();
            let profile: Profile = fetch(
                "profile",
                Some(serde_json::json!({"uuid": server.profile_uuid()})),
            )
            .await?;
            if profile.uuid != server.profile_uuid() {
                return Err(Failure::Response);
            }
            Ok(Loaded::Profile(server, Box::new(profile)))
        }
        _ => Err(Failure::Cancelled),
    }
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
            let mut servers = Vec::new();
            let mut _selection: Option<(Server, Box<Profile>)> = None;
            while let Some(command) = receiver.recv().await {
                match command {
                    Command::Shutdown => break,
                    Command::Cancel => continue,
                    Command::Load | Command::Profile(_) => {}
                }
                _selection = None;
                let result = tokio::select! {
                    result = tokio::time::timeout(REQUEST_TIMEOUT, load(&command, &servers)) => {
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
                publish(weak.clone(), result);
            }
        });
        runtime.shutdown_timeout(Duration::from_secs(1));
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
    Worker {
        sender,
        thread: Some(thread),
    }
}

fn clear_selection(window: &AppWindow) {
    window.set_selected_server("".into());
    window.set_profile_version("".into());
    window.set_profile_java(0);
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
            Err(failure) => window.set_servers_status(failure.status()),
        }
    });
}
