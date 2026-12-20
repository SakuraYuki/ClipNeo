use super::api::{Api, Profile, Record};
use anyhow::{Context, Result, bail, ensure};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use tokio::{
    net::TcpStream,
    time::{Duration, Instant, timeout},
};
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream,
    tungstenite::{Message, client::IntoClientRequest},
};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

pub enum Event {
    Current(Profile),
    History(Record),
    Format(String, bool),
    Organizer(crate::organizer::Organizer),
}

pub struct Hub {
    socket: Socket,
    buffer: String,
    last: Instant,
    ping: Instant,
}

impl Hub {
    pub async fn connect(api: &Api) -> Result<Self> {
        timeout(Duration::from_secs(10), async {
            let mut url = api.base.join("SyncClipboardHub")?;
            url.set_scheme(if api.base.scheme() == "https" {
                "wss"
            } else {
                "ws"
            })
            .map_err(|_| anyhow::anyhow!("地址无效"))?;
            let mut request = url.as_str().into_client_request()?;
            request
                .headers_mut()
                .insert("authorization", api.auth.clone());
            let (mut socket, _) = tokio_tungstenite::connect_async(request).await?;
            socket
                .send(Message::Text(
                    "{\"protocol\":\"json\",\"version\":1}\x1e".into(),
                ))
                .await?;
            let mut hub = Self {
                socket,
                buffer: String::new(),
                last: Instant::now(),
                ping: Instant::now(),
            };
            let ack = hub.frame().await?;
            ensure!(
                ack.is_object() && ack.get("error").is_none(),
                "SignalR 握手失败"
            );
            Ok(hub)
        })
        .await?
    }

    async fn frame(&mut self) -> Result<Value> {
        loop {
            if let Some(end) = self.buffer.find('\x1e') {
                let frame = serde_json::from_str(&self.buffer[..end])?;
                self.buffer.drain(..=end);
                return Ok(frame);
            }
            ensure!(self.buffer.len() < 2 * 1024 * 1024, "SignalR 消息过大");
            ensure!(
                self.last.elapsed() < Duration::from_secs(45),
                "SignalR 心跳超时"
            );
            if self.ping.elapsed() >= Duration::from_secs(12) {
                self.socket
                    .send(Message::Text("{\"type\":6}\x1e".into()))
                    .await?;
                self.ping = Instant::now();
            }
            let Ok(msg) = timeout(Duration::from_secs(5), self.socket.next()).await else {
                continue;
            };
            self.last = Instant::now();
            match msg.context("SignalR 连接已断开")?? {
                Message::Text(t) => self.buffer.push_str(&t),
                Message::Close(_) => bail!("SignalR 已关闭"),
                Message::Ping(data) => self.socket.send(Message::Pong(data)).await?,
                _ => {}
            }
        }
    }

    pub async fn next(&mut self) -> Result<Event> {
        loop {
            let mut frame = self.frame().await?;
            match frame["type"].as_u64() {
                Some(1) => {
                    let payload = frame["arguments"][0].take();
                    match frame["target"].as_str() {
                        Some("ClipNeoFormat") => {
                            return Ok(Event::Format(
                                serde_json::from_value(payload)?,
                                frame["arguments"][1].as_bool().context("缺少格式标志")?,
                            ));
                        }
                        Some("ClipNeoChanged") => {
                            return Ok(Event::Organizer(serde_json::from_value(payload)?));
                        }
                        Some("RemoteProfileChanged") => {
                            return Ok(Event::Current(serde_json::from_value(payload)?));
                        }
                        Some("RemoteHistoryChanged") => {
                            return Ok(Event::History(serde_json::from_value(payload)?));
                        }
                        _ => {}
                    }
                }
                Some(7) => bail!("SignalR 已断开"),
                _ => {}
            }
        }
    }
}
