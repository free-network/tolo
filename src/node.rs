//! A client for rtc-node's WebSocket protocol, version 3 (libp2p-rtc PROTOCOL.md): `hello` with
//! the `fs` cookie challenge (or a token, or the user's approval), `register`, `open`, and
//! channels with credit-based flow control.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use anyhow::{anyhow, bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{json, Value};
use sha2::Sha256;
use tokio::sync::{mpsc, oneshot, Semaphore};
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::Message;

/// How many received messages may wait for the app before we stop reading the WebSocket, which
/// pushes back on the peers.
const RECV_BUFFER: usize = 64;

/// An error rtc-node answered with: `code` as in PROTOCOL.md, *Errors*.
#[derive(Debug)]
pub struct RtcError {
    pub code: String,
    pub message: String,
}

impl std::fmt::Display for RtcError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "rtc-node: {} ({})", self.message, self.code)
    }
}

impl std::error::Error for RtcError {}

#[derive(Debug)]
pub enum ChanEvent {
    Data(Vec<u8>),
    Eof,
    /// Finished; `None` when cleanly.
    Closed(Option<String>),
}

type Reply = std::result::Result<(Value, Option<Channel>), RtcError>;

struct Pending {
    reply: oneshot::Sender<Reply>,
    /// For requests that open a channel: the peer it goes to.
    peer: Option<String>,
}

struct ChanState {
    events: mpsc::Sender<ChanEvent>,
    credit: Arc<Semaphore>,
}

#[derive(Default)]
struct Shared {
    pending: HashMap<u64, Pending>,
    channels: HashMap<u32, ChanState>,
    auth: Option<oneshot::Sender<Value>>,
    lost: bool,
}

struct Inner {
    ws: mpsc::UnboundedSender<Message>,
    shared: Mutex<Shared>,
    next_id: AtomicU64,
}

#[derive(Clone)]
pub struct Node {
    inner: Arc<Inner>,
}

/// The identity a session uses: the node's own, or the session's onion-only one.
#[derive(Debug, Clone)]
pub struct Identity {
    pub peer_id: String,
    pub hint: String,
    /// `"regular"` or `"onion"`, for `open`'s `as`.
    pub name: &'static str,
}

pub struct Channel {
    pub id: u32,
    pub peer: String,
    events: mpsc::Receiver<ChanEvent>,
    credit: Arc<Semaphore>,
    node: Node,
}

impl Node {
    /// Connects to rtc-node at `url` (e.g. `ws://127.0.0.1:7700`) and authorizes. Returns the
    /// node, the identity to use and the channels peers open on registered protocols.
    pub async fn connect(url: &str, token: Option<&str>, onion: bool) -> Result<(Node, Identity, mpsc::UnboundedReceiver<Channel>)> {
        let endpoint = format!("{}/v3", url.trim_end_matches('/'));
        let mut request = endpoint.as_str().into_client_request().context("bad --node URL")?;
        request.headers_mut().insert("Sec-WebSocket-Protocol", "libp2p-rtc.v3".parse().expect("valid header"));
        let (ws, _) = tokio_tungstenite::connect_async(request).await.map_err(|e| {
            anyhow!("no rtc-node at {url} ({e}). Start one with `rtc-node`: https://github.com/free-network/libp2p-rtc")
        })?;
        let (mut sink, mut stream) = ws.split();

        let (ws_tx, mut ws_rx) = mpsc::unbounded_channel::<Message>();
        tokio::spawn(async move {
            while let Some(message) = ws_rx.recv().await {
                if sink.send(message).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });

        let node = Node { inner: Arc::new(Inner { ws: ws_tx, shared: Mutex::default(), next_id: AtomicU64::new(1) }) };
        let (incoming_tx, incoming) = mpsc::unbounded_channel();
        let reader = node.clone();
        tokio::spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                match message {
                    Message::Text(text) => match serde_json::from_str::<Value>(&text) {
                        Ok(value) => reader.on_json(value, &incoming_tx),
                        Err(e) => eprintln!("tolo: rtc-node sent malformed JSON: {e}"),
                    },
                    Message::Binary(bytes) => reader.on_binary(&bytes).await,
                    Message::Close(_) => break,
                    _ => {}
                }
            }
            reader.on_lost();
        });

        let identity = node.hello(token, onion).await?;
        Ok((node, identity, incoming))
    }

    async fn hello(&self, token: Option<&str>, onion: bool) -> Result<Identity> {
        let mut nonce = [0u8; 32];
        getrandom::fill(&mut nonce).map_err(|e| anyhow!("no OS randomness: {e}"))?;
        let auth = match token {
            Some(t) => json!({ "token": t }),
            None => json!({ "fsNonce": hex(&nonce) }),
        };
        let regular = if onion { Value::Bool(false) } else { json!({ "tor": true }) };
        let mut reply = self
            .request("hello", json!({
                "version": 3, "app": "tolo", "scopes": { "protocols": ["/tolo/"], "status": false },
                "regular": regular, "onionOnly": onion, "auth": auth,
            }))
            .await?;

        if let Some(challenge) = reply.get("challenge").cloned() {
            let (auth_tx, auth_rx) = oneshot::channel();
            self.inner.shared.lock().unwrap().auth = Some(auth_tx);
            if let (Some(fs), None) = (challenge.get("fs"), token) {
                reply = self.answer_fs(fs, &nonce).await?;
            } else if let Some(ui) = challenge.get("ui").and_then(Value::as_str) {
                if let Some(why) = reply.get("rejected").and_then(Value::as_str) {
                    eprintln!("tolo: rtc-node refused the token: {why}");
                }
                eprintln!("tolo: approve tolo on rtc-node: {ui}");
                let event = auth_rx.await.map_err(|_| anyhow!("rtc-node closed the connection"))?;
                if event.get("granted") != Some(&Value::Bool(true)) {
                    bail!("rtc-node: the user denied tolo");
                }
                if let Some(t) = event.get("token").and_then(Value::as_str) {
                    eprintln!("tolo: approved; next time pass --token {t}");
                }
                reply = event.get("hello").cloned().context("rtc-node's auth event has no hello")?;
            } else {
                bail!("rtc-node offered no way to authorize");
            }
        }

        let key = if onion { "onion" } else { "regular" };
        let id = reply.get(key).filter(|v| !v.is_null()).with_context(|| format!("rtc-node gave no {key} identity"))?;
        let text = |k: &str| id.get(k).and_then(Value::as_str).map(str::to_owned).with_context(|| format!("hello reply without {k}"));
        Ok(Identity { peer_id: text("peerId")?, hint: text("hint")?, name: key })
    }

    /// Proves we can read the node's auth cookie, after the node proved it can (PROTOCOL.md,
    /// *Challenge: `fs`*).
    async fn answer_fs(&self, fs: &Value, client_nonce: &[u8]) -> Result<Value> {
        let path = fs.get("path").and_then(Value::as_str).context("fs challenge without path")?;
        let cookie = std::fs::read(path).with_context(|| format!("reading rtc-node's auth cookie {path}"))?;
        let node_nonce = fs.get("nonce").and_then(Value::as_str).and_then(unhex).context("fs challenge without nonce")?;
        let proof = |label: &str| {
            let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(&cookie).expect("HMAC takes any key");
            mac.update(label.as_bytes());
            mac.update(&node_nonce);
            mac.update(client_nonce);
            mac.finalize().into_bytes().to_vec()
        };
        let node_proof = fs.get("proof").and_then(Value::as_str).and_then(unhex).context("fs challenge without proof")?;
        if node_proof != proof("libp2p-rtc node") {
            bail!("the node at --node doesn't know the cookie in {path}: not the node it claims to be");
        }
        self.request("auth", json!({ "fs": { "proof": hex(&proof("libp2p-rtc client")) } })).await
    }

    pub async fn register(&self, protocol: &str) -> Result<()> {
        self.request("register", json!({ "protocol": protocol, "purpose": "tolo" })).await.map(drop)
    }

    pub async fn open(&self, peer: &str, protocol: &str, hint: Option<&str>, identity: &Identity) -> Result<Channel> {
        let mut params = json!({ "peer": peer, "protocol": protocol, "purpose": "tolo", "as": identity.name });
        if let Some(hint) = hint {
            params["hint"] = hint.into();
        }
        let (_, channel) = self.call("open", params, Some(peer.to_owned())).await?;
        channel.context("rtc-node's open reply has no channel")
    }

    pub async fn request(&self, op: &str, params: Value) -> Result<Value> {
        Ok(self.call(op, params, None).await?.0)
    }

    async fn call(&self, op: &str, mut params: Value, peer: Option<String>) -> Result<(Value, Option<Channel>)> {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        params["id"] = id.into();
        params["op"] = op.into();
        let (reply, rx) = oneshot::channel();
        {
            let mut shared = self.inner.shared.lock().unwrap();
            if shared.lost {
                bail!("lost the connection to rtc-node");
            }
            shared.pending.insert(id, Pending { reply, peer });
        }
        let _ = self.inner.ws.send(Message::text(params.to_string()));
        Ok(rx.await.map_err(|_| anyhow!("lost the connection to rtc-node"))??)
    }

    fn on_json(&self, value: Value, incoming: &mpsc::UnboundedSender<Channel>) {
        if let Some(id) = value.get("id").and_then(Value::as_u64) {
            let Some(pending) = self.inner.shared.lock().unwrap().pending.remove(&id) else { return };
            let reply = match (value.get("ok"), value.get("err")) {
                (Some(ok), _) => {
                    // Registered here, before the next frame is read, so none of its data is missed.
                    let channel = (pending.peer.clone())
                        .and_then(|peer| Some(self.add_channel(ok.get("ch")?.as_u64()? as u32, peer)));
                    Ok((ok.clone(), channel))
                }
                (None, err) => {
                    let text = |k| err.and_then(|e| e.get(k)).and_then(Value::as_str).unwrap_or_default().to_owned();
                    Err(RtcError { code: text("code"), message: text("message") })
                }
            };
            let _ = pending.reply.send(reply);
            return;
        }
        let ch = value.get("ch").and_then(Value::as_u64).map(|c| c as u32);
        let mut shared = self.inner.shared.lock().unwrap();
        match (value.get("ev").and_then(Value::as_str), ch) {
            (Some("incoming"), Some(ch)) => {
                drop(shared);
                let peer = value.get("peer").and_then(Value::as_str).unwrap_or_default().to_owned();
                let _ = incoming.send(self.add_channel(ch, peer));
            }
            (Some("credit"), Some(ch)) => {
                if let Some(state) = shared.channels.get(&ch) {
                    state.credit.add_permits(value.get("messages").and_then(Value::as_u64).unwrap_or(0) as usize);
                }
            }
            (Some("eof"), Some(ch)) => {
                if let Some(state) = shared.channels.get(&ch) {
                    let _ = state.events.try_send(ChanEvent::Eof);
                }
            }
            (Some("closed"), Some(ch)) => {
                if let Some(state) = shared.channels.remove(&ch) {
                    state.credit.close();
                    let error = value.get("error").filter(|e| !e.is_null()).map(|e| e.to_string());
                    tokio::spawn(async move { state.events.send(ChanEvent::Closed(error)).await });
                }
            }
            (Some("auth"), _) => {
                if let Some(tx) = shared.auth.take() {
                    let _ = tx.send(value);
                }
            }
            // ponytail: `hint` events ignored; a stale hint only costs the receiver a discovery lookup.
            _ => {}
        }
    }

    async fn on_binary(&self, frame: &[u8]) {
        let Some((id, payload)) = frame.split_first_chunk::<4>() else { return };
        let events = self.inner.shared.lock().unwrap().channels.get(&u32::from_be_bytes(*id)).map(|s| s.events.clone());
        if let Some(events) = events {
            let _ = events.send(ChanEvent::Data(payload.to_vec())).await;
        }
    }

    fn on_lost(&self) {
        let mut shared = self.inner.shared.lock().unwrap();
        shared.lost = true;
        shared.pending.clear(); // dropping the senders fails the waiting requests
        shared.auth = None;
        for (_, state) in shared.channels.drain() {
            state.credit.close();
            tokio::spawn(async move { state.events.send(ChanEvent::Closed(Some("lost the connection to rtc-node".into()))).await });
        }
    }

    fn add_channel(&self, id: u32, peer: String) -> Channel {
        let (tx, events) = mpsc::channel(RECV_BUFFER);
        let credit = Arc::new(Semaphore::new(0));
        self.inner.shared.lock().unwrap().channels.insert(id, ChanState { events: tx, credit: credit.clone() });
        Channel { id, peer, events, credit, node: self.clone() }
    }
}

impl Channel {
    /// Sends one message once credit allows.
    pub async fn send(&self, payload: &[u8]) -> Result<()> {
        self.credit.acquire().await.map_err(|_| anyhow!("channel {} is closed", self.id))?.forget();
        let mut frame = Vec::with_capacity(4 + payload.len());
        frame.extend_from_slice(&self.id.to_be_bytes());
        frame.extend_from_slice(payload);
        self.node.inner.ws.send(Message::binary(frame)).map_err(|_| anyhow!("lost the connection to rtc-node"))
    }

    pub async fn recv(&mut self) -> Option<ChanEvent> {
        self.events.recv().await
    }

    /// Half-closes: we send nothing more.
    pub async fn close(&self) {
        let _ = self.node.request("close", json!({ "ch": self.id })).await;
    }
}

fn hex(bytes: &[u8]) -> String {
    data_encoding::HEXLOWER.encode(bytes)
}

fn unhex(text: &str) -> Option<Vec<u8>> {
    data_encoding::HEXLOWER_PERMISSIVE.decode(text.as_bytes()).ok()
}
