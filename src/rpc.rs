#![forbid(unsafe_code)]

use futures_util::{SinkExt, StreamExt};
use rsa::{BoxedUint, Pkcs1v15Sign, PublicKey, pkcs8::DecodePublicKey, traits::PublicKeyParts};
use serde::{Deserialize, de::DeserializeOwned};
use tokio::net::TcpStream;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, client_async_tls_with_config,
    tungstenite::{Message, client::IntoClientRequest, protocol::WebSocketConfig},
};

pub const ENDPOINT: &str = "wss://owa.mine-souls.ru:1370/ws";

#[derive(Debug, Clone, Copy)]
pub enum Failure {
    Connection,
    Timeout,
    Response,
    Rejected,
    Cancelled,
    Verification,
    Credentials,
    Storage,
}

impl Failure {
    pub fn status(self) -> i32 {
        match self {
            Self::Connection => 4,
            Self::Timeout => 5,
            Self::Response => 6,
            Self::Rejected => 7,
            Self::Cancelled => 8,
            Self::Verification => 14,
            Self::Credentials => 15,
            Self::Storage => 17,
        }
    }
}

#[derive(Deserialize)]
struct Response {
    id: Option<serde_json::Value>,
    result: Option<serde_json::Value>,
    error: Option<serde_json::Value>,
}

#[derive(Default)]
pub struct Client {
    socket: Option<WebSocketStream<MaybeTlsStream<TcpStream>>>,
    next_id: u64,
}

impl Client {
    pub fn disconnect(&mut self) {
        if self.socket.is_some() {
            tracing::debug!("Closing WebSocket transport");
        }
        self.socket = None;
    }

    /// Service control frames while the UI is idle, without issuing extra RPCs.
    pub async fn keep_alive(&mut self) -> Result<(), Failure> {
        let Some(socket) = self.socket.as_mut() else {
            return std::future::pending().await;
        };
        while let Some(message) = socket.next().await {
            match message.map_err(|error| {
                tracing::warn!(%error, "Idle WebSocket receive failed");
                Failure::Connection
            })? {
                Message::Ping(_) => socket.flush().await.map_err(|_| Failure::Connection)?,
                Message::Close(frame) => {
                    tracing::warn!(code = ?frame.as_ref().map(|f| f.code), "Server closed idle WebSocket");
                    return Err(Failure::Connection);
                }
                _ => {}
            }
        }
        tracing::warn!("Idle WebSocket stream ended");
        Err(Failure::Connection)
    }

    pub async fn request<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<T, Failure> {
        if self.socket.is_none() {
            tracing::info!("Opening API WebSocket connection");
            let request = ENDPOINT
                .into_client_request()
                .map_err(|_| Failure::Connection)?;
            let addresses: Vec<_> = tokio::net::lookup_host((
                crate::route::destination(request.uri().host().ok_or(Failure::Connection)?),
                request.uri().port_u16().unwrap_or(443),
            ))
            .await
            .map_err(|error| {
                tracing::warn!(%error, "API DNS lookup failed");
                Failure::Connection
            })?
            .collect();
            let stream = TcpStream::connect(addresses.as_slice())
                .await
                .map_err(|error| {
                    tracing::warn!(%error, "API TCP connection failed");
                    Failure::Connection
                })?;
            let config = WebSocketConfig::default()
                .max_message_size(Some(1024 * 1024))
                .max_frame_size(Some(1024 * 1024));
            self.socket = Some(
                client_async_tls_with_config(request, stream, Some(config), None)
                    .await
                    .map_err(|error| {
                        tracing::warn!(%error, "API TLS or WebSocket handshake failed");
                        Failure::Connection
                    })?
                    .0,
            );
            #[derive(Deserialize)]
            struct Challenge {
                token: String,
            }
            let challenge: Challenge = self
                .send("verify", Some(serde_json::json!({"stage":1})))
                .await?;
            let token = respond_to_challenge(&challenge.token)?;
            let _: serde_json::Value = self
                .send("verify", Some(serde_json::json!({"stage":2,"token":token})))
                .await?;
            tracing::info!("API connection verified");
        }
        self.send(method, params).await
    }

    async fn send<T: DeserializeOwned>(
        &mut self,
        method: &str,
        params: Option<serde_json::Value>,
    ) -> Result<T, Failure> {
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id.to_string();
        let started = std::time::Instant::now();
        tracing::debug!(method, request_id = %id, "Sending API request; payload omitted");
        let mut payload = serde_json::json!({"id":id,"method":method});
        if let Some(params) = params {
            payload["params"] = params;
        }
        let socket = self.socket.as_mut().ok_or(Failure::Connection)?;
        socket
            .send(Message::Text(payload.to_string().into()))
            .await
            .map_err(|error| {
                tracing::warn!(method, %error, "WebSocket send failed");
                Failure::Connection
            })?;
        while let Some(message) = socket.next().await {
            match message.map_err(|error| {
                tracing::warn!(method, %error, "WebSocket receive failed");
                Failure::Connection
            })? {
                Message::Text(text) => {
                    let response: Response = serde_json::from_str(&text).map_err(|error| {
                        tracing::warn!(
                            method,
                            line = error.line(),
                            column = error.column(),
                            "Malformed API response; contents omitted"
                        );
                        Failure::Response
                    })?;
                    if response.id.as_ref().and_then(|v| v.as_str()) != Some(&id) {
                        continue;
                    }
                    if response.error.is_some() {
                        tracing::warn!(method, request_id = %id, "API rejected request; response payload omitted");
                        return Err(Failure::Rejected);
                    }
                    tracing::debug!(method, request_id = %id, elapsed_ms = started.elapsed().as_millis() as u64,
                        "API response received");
                    return serde_json::from_value(response.result.ok_or(Failure::Response)?)
                        .map_err(|_| {
                            tracing::warn!(
                                method,
                                "API result does not match expected schema; contents omitted"
                            );
                            Failure::Response
                        });
                }
                Message::Ping(_) => socket.flush().await.map_err(|_| Failure::Connection)?,
                Message::Close(frame) => {
                    tracing::warn!(method, code = ?frame.as_ref().map(|f| f.code), "Server closed WebSocket during request");
                    return Err(Failure::Connection);
                }
                _ => {}
            }
        }
        tracing::warn!(method, "WebSocket stream ended while awaiting response");
        Err(Failure::Connection)
    }
}

fn respond_to_challenge(token: &str) -> Result<String, Failure> {
    let key = PublicKey::from_public_key_pem(include_str!("../public.pem"))
        .map_err(|_| Failure::Verification)?;
    let signature = hex::decode(token).map_err(|_| Failure::Verification)?;
    if signature.len() != key.size() {
        return Err(Failure::Verification);
    }
    let representative = BoxedUint::from_be_slice(&signature, key.n().as_ref().bits_precision())
        .map_err(|_| Failure::Verification)?;
    if &representative >= key.n().as_ref() {
        return Err(Failure::Verification);
    }
    // Node publicDecrypt recovers an unprefixed PKCS#1 v1.5 message. The
    // library verifies the complete padding before we use the recovered data.
    let encoded = rsa::hazmat::rsa_encrypt(&key, &representative)
        .map_err(|_| Failure::Verification)?
        .to_be_bytes();
    let separator = encoded
        .iter()
        .skip(2)
        .position(|b| *b == 0)
        .map(|i| i + 2)
        .ok_or(Failure::Verification)?;
    let data = &encoded[separator + 1..];
    key.verify(Pkcs1v15Sign::new_unprefixed(), data, &signature)
        .map_err(|_| Failure::Verification)?;
    let encrypted = key
        .oaep_encrypt::<sha1::Sha1>(data)
        .map_err(|_| Failure::Verification)?;
    Ok(hex::encode(encrypted))
}
