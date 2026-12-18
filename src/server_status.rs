#![forbid(unsafe_code)]

use crate::{AppWindow, ServerCard, profile::Server};
use futures_util::{StreamExt, stream};
use slint::{ModelRc, VecModel};
use std::{
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
    thread,
    time::Duration,
};

enum Command {
    Refresh(Vec<Server>, u64),
    Stop,
}
pub struct Worker {
    tx: tokio::sync::mpsc::UnboundedSender<Command>,
    generation: Arc<AtomicU64>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub fn new(weak: slint::Weak<AppWindow>) -> Self {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let generation = Arc::new(AtomicU64::new(0));
        let current = generation.clone();
        let thread = thread::spawn(move || {
            let Ok(rt) = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
            else {
                return;
            };
            rt.block_on(async{
                let mut pending=None;
                loop{
                    let command=match pending.take(){Some(c)=>c,None=>match rx.recv().await{Some(c)=>c,None=>break}};
                    let Command::Refresh(servers,version)=command else{break;};
                    let result=tokio::select!{
                        rows=load(&servers)=>rows,
                        command=rx.recv()=>{if matches!(command,None|Some(Command::Stop)){break;}pending=command;continue;}
                    };
                    let weak=weak.clone();let current=current.clone();
                    let _=slint::invoke_from_event_loop(move||if current.load(Ordering::Relaxed)==version{if let Some(w)=weak.upgrade(){
                        let rows:Vec<ServerCard>=servers.iter().zip(result).map(|(server,status)|ServerCard{title:server.title().into(),address:address(server).into(),players:status.0.into(),occupancy:status.1}).collect();
                        let index=w.get_selected_index();if let Some(row)=rows.get(index.max(0)as usize).filter(|_|index>=0){apply_selected(&w,row.players.as_str());}
                        w.set_server_cards(ModelRc::new(VecModel::from(rows)));
                    }});
                }
            });
            rt.shutdown_timeout(Duration::from_secs(1));
        });
        Self {
            tx,
            generation,
            thread: Some(thread),
        }
    }
    pub fn refresh(&self, servers: Vec<Server>) {
        let version = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let _ = self.tx.send(Command::Refresh(servers, version));
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        let _ = self.tx.send(Command::Stop);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

pub fn address(server: &Server) -> String {
    match server {
        Server::Hostname { hostname, .. } => hostname.clone(),
        Server::Address { ip, port, .. } => format!("{ip}:{port}"),
    }
}

async fn load(servers: &[Server]) -> Vec<(String, f32)> {
    let mut result = vec![("—".to_owned(), 0.0); servers.len()];
    let replies = stream::iter(
        servers
            .iter()
            .enumerate()
            .map(|(index, server)| async move {
                (
                    index,
                    tokio::time::timeout(Duration::from_secs(4), ping(server)).await,
                )
            }),
    )
    .buffer_unordered(4)
    .collect::<Vec<_>>()
    .await;
    for (index, reply) in replies {
        if let Ok(Ok((online, max))) = reply {
            result[index] = (
                format!("{online} / {max}"),
                if max > 0 {
                    (online as f32 / max as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                },
            );
        }
    }
    result
}

async fn ping(server: &Server) -> anyhow::Result<(usize, usize)> {
    let (host, port) = match server {
        Server::Address { ip, port, .. } => (ip.clone(), u16::try_from(*port)?),
        Server::Hostname { hostname, .. } => {
            let url = reqwest::Url::parse(&format!("minecraft://{hostname}"))?;
            (
                url.host_str()
                    .ok_or_else(|| anyhow::anyhow!("Missing host"))?
                    .to_owned(),
                url.port().unwrap_or(25565),
            )
        }
    };
    let mut socket =
        tokio::net::TcpStream::connect((crate::route::destination(&host), port)).await?;
    let status = craftping::tokio::ping(
        &mut socket,
        &host,
        port,
        craftping::PROTOCOL_VERSION_NOT_SET,
    )
    .await?;
    Ok((status.online_players, status.max_players))
}

pub fn apply_selected(window: &AppWindow, text: &str) {
    window.set_selected_online(text.into());
    if let Some((online, max)) = text.split_once('/') {
        window.set_selected_players(online.trim().into());
        window.set_selected_capacity(max.trim().into());
    } else {
        window.set_selected_players("—".into());
        window.set_selected_capacity("—".into());
    }
}
