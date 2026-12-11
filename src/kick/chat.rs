//! Chat de Kick, sólo lectura. Kick lo reparte por Pusher (WebSocket): se pide
//! la clave pública vigente a Kick (la cambia de vez en cuando), se busca el
//! chatroom del canal y se escucha `chatrooms.{id}.v2`. Un hilo por conexión;
//! se reconecta solo con espera creciente.

use crate::config::TwitchAlertEvent;
use crate::i18n::tr;
use crate::twitch::http::{self, Body, encode};
use anyhow::{Context, Result, anyhow, bail};
use serde_json::{Value, json};
use std::io::{ErrorKind, Read, Write};
use std::ops::Range;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Dónde da Kick la clave de Pusher del momento.
const REALTIME: &str = "https://web.kick.com/api/v1/realtime/connection";
const CHANNELS: &str = "https://kick.com/api/v2/channels";
/// La de diciembre de 2026, por si la consulta falla.
const FALLBACK_KEY: &str = "34bf7a0ff419a2a775b9";
const FALLBACK_CLUSTER: &str = "us2";
/// Plazo de cada lectura: cada cuánto se mira la orden de parar.
const POLL: Duration = Duration::from_millis(150);
/// Pusher pide actividad cada 120 s; sin datos en ese tiempo se le hace ping.
const PING_AFTER: Duration = Duration::from_secs(110);
const PONG_WAIT: Duration = Duration::from_secs(30);
/// Ningún evento del chat se acerca a esto.
const MAX_FRAME: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum Status {
    Connecting,
    Connected,
    Disconnected(String),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Message {
    pub id: String,
    /// En minúsculas: identifica al autor para borrar sus mensajes.
    pub author: String,
    pub name: String,
    pub color: Option<u32>,
    /// Con cada `[emote:id:nombre]` cambiado por su nombre.
    pub text: String,
    /// `broadcaster`, `moderator`, `subscriber`, `vip`, `og`, `verified`…
    pub badges: Vec<String>,
    /// Qué parte de `text` ocupa cada emote (en bytes) y su id.
    pub emotes: Vec<(Range<usize>, String)>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Status(Status),
    Message(Message),
    /// Un mensaje borrado.
    Deleted(String),
    /// Mensajes de un usuario (en minúsculas) borrados por baneo o timeout.
    Banned(String),
    /// Chat vaciado por un moderador.
    Cleared,
    /// Suscripciones, regalos y hosts: van al chat y a las fuentes «Alertas».
    Alert(Alert),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Alert {
    pub event: TwitchAlertEvent,
    pub user: String,
    /// «Suscripción en Kick · 3 meses», «Regala 5 suscripciones»…
    pub title: String,
}

/// Imagen de un emote de Kick.
pub fn emote_url(id: &str) -> String {
    format!("https://files.kick.com/emotes/{id}/fullsize")
}

/// Conexión activa. Al soltarla se cierra.
pub struct ChatHandle {
    stop: Arc<AtomicBool>,
}

impl Drop for ChatHandle {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

pub fn connect(slug: String, events: async_channel::Sender<Event>) -> ChatHandle {
    let stop = Arc::new(AtomicBool::new(false));
    let handle = ChatHandle { stop: stop.clone() };
    let report = events.clone();
    let spawned = std::thread::Builder::new().name("kick-chat".into()).spawn(move || {
        let mut backoff = Duration::from_secs(1);
        let mut chatroom = None;
        while !stop.load(Ordering::Relaxed) && !events.is_closed() {
            let _ = events.send_blocking(Event::Status(Status::Connecting));
            let started = Instant::now();
            let result = match chatroom {
                Some(id) => Ok(id),
                None => chatroom_id(&slug),
            }
            .and_then(|id| {
                chatroom = Some(id);
                session(id, &events, &stop)
            });
            if let Err(e) = result {
                if stop.load(Ordering::Relaxed) || events.is_closed() {
                    break;
                }
                log::warn!("Chat de Kick: {e:#}");
                let _ = events.send_blocking(Event::Status(Status::Disconnected(format!("{e:#}"))));
                if started.elapsed() > Duration::from_secs(60) {
                    backoff = Duration::from_secs(1);
                }
                let until = Instant::now() + backoff;
                while Instant::now() < until && !stop.load(Ordering::Relaxed) {
                    std::thread::sleep(POLL);
                }
                backoff = (backoff * 2).min(Duration::from_secs(60));
            }
        }
    });
    if let Err(e) = spawned {
        log::error!("Chat de Kick: no se pudo crear su hilo: {e}");
        let _ = report.try_send(Event::Status(Status::Disconnected(trf!(
            "sin hilo para el chat: {e}",
            "could not start the chat thread: {e}"
        ))));
    }
    handle
}

/// El chatroom del canal (no es el id del canal).
fn chatroom_id(slug: &str) -> Result<u64> {
    let resp = http::request("GET", &format!("{CHANNELS}/{}", encode(slug)), &[], Body::None)?;
    if !resp.ok() {
        bail!("{}", trf!("Kick no dio el chat de {slug} ({})", "Kick didn't give {slug}'s chat ({})", resp.status));
    }
    let channel: Value = resp.json()?;
    channel["chatroom"]["id"].as_u64().ok_or_else(|| anyhow!(trf!("El canal {slug} no tiene chat", "The channel {slug} has no chat")))
}

/// La clave y el clúster de Pusher que usa Kick ahora.
fn pusher_key() -> (String, String) {
    let body = json!({
        "client": { "id": client_id(), "type": "web" },
        // Sólo Pusher: si se ofrece también Centrifugo, Kick contesta con ese.
        "capabilities": { "accepted_providers": [{ "provider": "pusher" }] },
    });
    let found = http::request("POST", REALTIME, &[], Body::Json(&body))
        .and_then(|resp| if resp.ok() { resp.json::<Value>() } else { bail!("HTTP {}", resp.status) })
        .map(|resp| parse_key(&resp));
    match found {
        Ok(Some(found)) => found,
        Ok(None) | Err(_) => {
            log::warn!("Chat de Kick: no se pudo pedir la clave del chat; se usa la conocida");
            (FALLBACK_KEY.into(), FALLBACK_CLUSTER.into())
        }
    }
}

fn parse_key(resp: &Value) -> Option<(String, String)> {
    let valid = |text: &str, extra: &[u8]| {
        (2..=64).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || extra.contains(&b))
    };
    resp["data"]["connections"].as_array()?.iter().find(|c| c["provider"] == "pusher").and_then(|c| {
        let key = c["credentials"]["app_key"].as_str()?;
        let cluster = c["credentials"]["cluster"].as_str()?;
        (valid(key, b"") && valid(cluster, b"-")).then(|| (key.to_string(), cluster.to_lowercase()))
    })
}

/// UUID v4 aleatorio para presentarse ante Kick.
fn client_id() -> String {
    let mut b = crate::youtube::pkce::random_bytes::<16>();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    format!("{}-{}-{}-{}-{}", &hex[..8], &hex[8..12], &hex[12..16], &hex[16..20], &hex[20..])
}

type Stream = rustls::StreamOwned<rustls::ClientConnection, std::net::TcpStream>;

fn session(chatroom: u64, events: &async_channel::Sender<Event>, stop: &AtomicBool) -> Result<()> {
    let (key, cluster) = pusher_key();
    let host = format!("ws-{cluster}.pusher.com");
    let mut stream = http::tls_connect(&host, 443, Duration::from_secs(10))?;
    let mut pending = handshake(&mut stream, &host, &key)?;
    stream.sock.set_read_timeout(Some(POLL))?;

    let channel = format!("chatrooms.{chatroom}.v2");
    let mut buf = [0u8; 16 * 1024];
    let mut last_data = Instant::now();
    let mut ping_sent: Option<Instant> = None;
    loop {
        if stop.load(Ordering::Relaxed) || events.is_closed() {
            let _ = write_frame(&mut stream, 0x8, &[0x03, 0xE8]);
            return Ok(());
        }
        while let Some((opcode, payload, used)) = parse_frame(&pending)? {
            pending.drain(..used);
            match opcode {
                0x1 => {
                    let text = String::from_utf8_lossy(&payload);
                    for reply in on_pusher(&text, &channel, events)? {
                        write_frame(&mut stream, 0x1, reply.as_bytes())?;
                    }
                }
                0x8 => bail!("{}", tr("El servidor de chat cerró la conexión", "The chat server closed the connection")),
                0x9 => write_frame(&mut stream, 0xA, &payload)?,
                _ => {}
            }
        }
        match ping_sent {
            Some(at) if at.elapsed() >= PONG_WAIT => bail!("{}", tr("El chat dejó de responder", "The chat stopped responding")),
            Some(_) => {}
            None if last_data.elapsed() >= PING_AFTER => {
                write_frame(&mut stream, 0x1, br#"{"event":"pusher:ping","data":{}}"#)?;
                ping_sent = Some(Instant::now());
            }
            None => {}
        }
        match stream.read(&mut buf) {
            Ok(0) => bail!("{}", tr("El servidor de chat cerró la conexión", "The chat server closed the connection")),
            Ok(n) => {
                last_data = Instant::now();
                ping_sent = None;
                pending.extend_from_slice(&buf[..n]);
            }
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted) => {}
            Err(e) => return Err(anyhow!(e).context(tr("Conexión del chat perdida", "Chat connection lost"))),
        }
    }
}

/// Abre el WebSocket; devuelve lo que llegó detrás de la respuesta.
fn handshake(stream: &mut Stream, host: &str, key: &str) -> Result<Vec<u8>> {
    let nonce = base64(&crate::youtube::pkce::random_bytes::<16>());
    let request = format!(
        "GET /app/{key}?protocol=7&client=js&version=8.4.0&flash=false HTTP/1.1\r\nHost: {host}\r\n\
         Upgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: {nonce}\r\nSec-WebSocket-Version: 13\r\n\
         Origin: https://kick.com\r\nUser-Agent: KebiLive/{}\r\n\r\n",
        env!("CARGO_PKG_VERSION")
    );
    stream.write_all(request.as_bytes())?;
    stream.flush()?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let end = loop {
        if let Some(ix) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break ix + 4;
        }
        if buf.len() > 16 * 1024 {
            bail!("{}", tr("Respuesta del chat demasiado larga", "Chat response too long"));
        }
        let n = stream.read(&mut chunk).context(tr("El chat no respondió", "The chat didn't respond"))?;
        if n == 0 {
            bail!("{}", tr("El servidor de chat cerró la conexión", "The chat server closed the connection"));
        }
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..end]);
    let status = head.lines().next().unwrap_or_default();
    if !status.contains(" 101") {
        bail!("{}", trf!("El chat rechazó la conexión ({status})", "The chat refused the connection ({status})"));
    }
    Ok(buf[end..].to_vec())
}

/// Un marco completo al principio de `data`: (opcode, datos, bytes usados).
/// Los fragmentos (opcode 0) no se juntan: Pusher no los usa.
fn parse_frame(data: &[u8]) -> Result<Option<(u8, Vec<u8>, usize)>> {
    let [first, second, ..] = *data else { return Ok(None) };
    let opcode = first & 0x0F;
    let masked = second & 0x80 != 0;
    let (len, mut at) = match second & 0x7F {
        126 if data.len() >= 4 => (u16::from_be_bytes([data[2], data[3]]) as usize, 4),
        127 if data.len() >= 10 => (u64::from_be_bytes(data[2..10].try_into().unwrap_or_default()) as usize, 10),
        126 | 127 => return Ok(None),
        n => (n as usize, 2),
    };
    if len > MAX_FRAME {
        bail!("{}", tr("Mensaje del chat demasiado grande", "Chat message too large"));
    }
    let mask = if masked {
        let Some(mask) = data.get(at..at + 4) else { return Ok(None) };
        at += 4;
        Some([mask[0], mask[1], mask[2], mask[3]])
    } else {
        None
    };
    let Some(payload) = data.get(at..at + len) else { return Ok(None) };
    let mut payload = payload.to_vec();
    if let Some(mask) = mask {
        payload.iter_mut().enumerate().for_each(|(i, b)| *b ^= mask[i % 4]);
    }
    Ok(Some((opcode, payload, at + len)))
}

/// Marco del cliente: siempre enmascarado.
fn frame(opcode: u8, payload: &[u8], mask: [u8; 4]) -> Vec<u8> {
    let mut out = vec![0x80 | opcode];
    match payload.len() {
        n if n < 126 => out.push(0x80 | n as u8),
        n if n <= u16::MAX as usize => {
            out.push(0x80 | 126);
            out.extend_from_slice(&(n as u16).to_be_bytes());
        }
        n => {
            out.push(0x80 | 127);
            out.extend_from_slice(&(n as u64).to_be_bytes());
        }
    }
    out.extend_from_slice(&mask);
    out.extend(payload.iter().enumerate().map(|(i, b)| b ^ mask[i % 4]));
    out
}

fn write_frame(stream: &mut Stream, opcode: u8, payload: &[u8]) -> Result<()> {
    stream.write_all(&frame(opcode, payload, crate::youtube::pkce::random_bytes::<4>()))?;
    stream.flush()?;
    Ok(())
}

/// Atiende un mensaje de Pusher; devuelve lo que hay que contestar.
fn on_pusher(text: &str, channel: &str, events: &async_channel::Sender<Event>) -> Result<Vec<String>> {
    let Ok(msg) = serde_json::from_str::<Value>(text) else { return Ok(Vec::new()) };
    let name = msg["event"].as_str().unwrap_or_default();
    // `data` llega como texto JSON dentro del JSON.
    let data = match &msg["data"] {
        Value::String(inner) => serde_json::from_str(inner).unwrap_or(Value::Null),
        other => other.clone(),
    };
    match name {
        "pusher:connection_established" => {
            return Ok(vec![json!({ "event": "pusher:subscribe", "data": { "auth": "", "channel": channel } }).to_string()]);
        }
        "pusher_internal:subscription_succeeded" => {
            let _ = events.send_blocking(Event::Status(Status::Connected));
        }
        "pusher:ping" => return Ok(vec![r#"{"event":"pusher:pong","data":{}}"#.into()]),
        "pusher:error" => {
            let code = data["code"].as_u64().unwrap_or(0);
            let message = data["message"].as_str().unwrap_or_default();
            bail!("Pusher {code}: {message}");
        }
        _ => {
            if let Some(event) = to_event(name, &data) {
                let _ = events.send_blocking(event);
            }
        }
    }
    Ok(Vec::new())
}

fn to_event(name: &str, data: &Value) -> Option<Event> {
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    Some(match name.strip_prefix("App\\Events\\")? {
        "ChatMessageEvent" => Event::Message(parse_message(data)?),
        "MessageDeletedEvent" => Event::Deleted(text(&data["message"]["id"])).filter_empty()?,
        "UserBannedEvent" => Event::Banned(text(&data["user"]["username"]).to_lowercase()).filter_empty()?,
        "ChatroomClearEvent" => Event::Cleared,
        "SubscriptionEvent" => {
            let user = text(&data["username"]);
            match data["months"].as_u64() {
                Some(months) if months > 1 => alert(
                    TwitchAlertEvent::Resubscription,
                    user,
                    trf!("Suscripción en Kick · {months} meses", "Kick subscription · {months} months"),
                ),
                _ => alert(TwitchAlertEvent::Subscription, user, tr("Suscripción en Kick", "Kick subscription").into()),
            }
        }
        "GiftedSubscriptionsEvent" => {
            let gifter = text(&data["gifter_username"]);
            let count = data["gifted_usernames"].as_array().map_or(1, Vec::len);
            let title = if count == 1 {
                tr("Regala una suscripción", "Gifted a sub").into()
            } else {
                trf!("Regala {count} suscripciones", "Gifted {count} subs")
            };
            alert(TwitchAlertEvent::Gift, gifter, title)
        }
        "StreamHostEvent" => {
            let host = text(&data["host_username"]);
            let viewers = data["number_viewers"].as_u64().unwrap_or(0);
            alert(TwitchAlertEvent::Host, host, trf!("Te hostea con {viewers} espectadores", "Hosting you with {viewers} viewers"))
        }
        _ => return None,
    })
}

fn alert(event: TwitchAlertEvent, user: String, title: String) -> Event {
    Event::Alert(Alert { event, user, title })
}

trait FilterEmpty: Sized {
    fn filter_empty(self) -> Option<Self>;
}

impl FilterEmpty for Event {
    /// `None` si el evento no dice a quién o a qué afecta.
    fn filter_empty(self) -> Option<Self> {
        match &self {
            Event::Deleted(id) | Event::Banned(id) if id.is_empty() => None,
            _ => Some(self),
        }
    }
}

fn parse_message(data: &Value) -> Option<Message> {
    let sender = &data["sender"];
    let name = sender["username"].as_str()?.to_string();
    let (text, emotes) = parse_emotes(data["content"].as_str()?);
    let color = sender["identity"]["color"]
        .as_str()
        .and_then(|c| c.strip_prefix('#'))
        .filter(|c| c.len() == 6)
        .and_then(|c| u32::from_str_radix(c, 16).ok());
    let badges = sender["identity"]["badges"]
        .as_array()
        .map(|badges| badges.iter().filter_map(|b| b["type"].as_str().map(str::to_string)).collect())
        .unwrap_or_default();
    Some(Message { id: data["id"].as_str().unwrap_or_default().to_string(), author: name.to_lowercase(), name, color, text, badges, emotes })
}

/// `hola [emote:37226:KEKW]` → ("hola KEKW", [(5..9, "37226")]).
fn parse_emotes(content: &str) -> (String, Vec<(Range<usize>, String)>) {
    let mut text = String::with_capacity(content.len());
    let mut emotes = Vec::new();
    let mut rest = content;
    while let Some(start) = rest.find("[emote:") {
        let after = &rest[start + 7..];
        let parsed = after.find(']').and_then(|end| {
            let (id, name) = after[..end].split_once(':')?;
            (!id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) && !name.is_empty()).then_some((id, name, end))
        });
        match parsed {
            Some((id, name, end)) => {
                text.push_str(&rest[..start]);
                let at = text.len();
                text.push_str(name);
                emotes.push((at..text.len(), id.to_string()));
                rest = &after[end + 1..];
            }
            None => {
                text.push_str(&rest[..start + 7]);
                rest = after;
            }
        }
    }
    text.push_str(rest);
    (text, emotes)
}

/// Base64 estándar (con relleno), para la cabecera del WebSocket.
fn base64(data: &[u8]) -> String {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::new();
    for chunk in data.chunks(3) {
        let n = chunk.iter().enumerate().fold(0u32, |n, (i, b)| n | (*b as u32) << (16 - 8 * i));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i) & 0x3F) as usize] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emotes_become_their_names() {
        let (text, emotes) = parse_emotes("hola [emote:37226:KEKW] y [emote:1:a]");
        assert_eq!(text, "hola KEKW y a");
        assert_eq!(emotes, vec![(5..9, "37226".to_string()), (12..13, "1".to_string())]);
        assert_eq!(parse_emotes("[emote:x:no] [emote:2:"), ("[emote:x:no] [emote:2:".to_string(), vec![]));
    }

    #[test]
    fn reads_a_chat_message() {
        let data = json!({
            "id": "6a00", "content": "[emote:37226:KEKW] buena",
            "sender": { "username": "Genn", "identity": { "color": "#E9113C", "badges": [{ "type": "subscriber" }] } },
        });
        let Some(Event::Message(m)) = to_event("App\\Events\\ChatMessageEvent", &data) else { panic!() };
        assert_eq!((m.id.as_str(), m.author.as_str(), m.name.as_str()), ("6a00", "genn", "Genn"));
        assert_eq!((m.text.as_str(), m.color, m.badges), ("KEKW buena", Some(0xE9113C), vec!["subscriber".to_string()]));
        assert_eq!(to_event("App\\Events\\MessageDeletedEvent", &json!({ "message": { "id": "6a00" } })), Some(Event::Deleted("6a00".into())));
        assert_eq!(to_event("App\\Events\\UserBannedEvent", &json!({ "user": { "username": "Genn" } })), Some(Event::Banned("genn".into())));
        assert_eq!(to_event("App\\Events\\Otro", &json!({})), None);
    }

    #[test]
    fn subs_gifts_and_hosts_become_alerts() {
        let alert = |name: &str, data: Value| match to_event(&format!("App\\Events\\{name}"), &data) {
            Some(Event::Alert(a)) => (a.event, a.user, a.title),
            other => panic!("{other:?}"),
        };
        let (event, user, _) = alert("SubscriptionEvent", json!({ "username": "Ana", "months": 1 }));
        assert_eq!((event, user.as_str()), (TwitchAlertEvent::Subscription, "Ana"));
        let (event, _, title) = alert("SubscriptionEvent", json!({ "username": "Ana", "months": 3 }));
        assert_eq!(event, TwitchAlertEvent::Resubscription);
        assert!(title.contains('3'), "{title}");
        let gift = json!({ "gifter_username": "Luis", "gifted_usernames": ["a", "b"] });
        let (event, user, title) = alert("GiftedSubscriptionsEvent", gift);
        assert_eq!((event, user.as_str()), (TwitchAlertEvent::Gift, "Luis"));
        assert!(title.contains('2'), "{title}");
        let host = json!({ "host_username": "Eva", "number_viewers": 12 });
        assert_eq!(alert("StreamHostEvent", host).0, TwitchAlertEvent::Host);
    }

    #[test]
    fn subscribes_and_answers_pings() {
        let (tx, rx) = async_channel::unbounded();
        let replies = on_pusher(r#"{"event":"pusher:connection_established","data":"{\"socket_id\":\"1.2\"}"}"#, "chatrooms.7.v2", &tx).unwrap();
        assert_eq!(replies, vec![r#"{"event":"pusher:subscribe","data":{"auth":"","channel":"chatrooms.7.v2"}}"#.to_string()]);
        assert_eq!(on_pusher(r#"{"event":"pusher:ping","data":{}}"#, "c", &tx).unwrap().len(), 1);
        on_pusher(r#"{"event":"pusher_internal:subscription_succeeded","channel":"c","data":"{}"}"#, "c", &tx).unwrap();
        assert_eq!(rx.try_recv().unwrap(), Event::Status(Status::Connected));
        assert!(on_pusher(r#"{"event":"pusher:error","data":{"code":4001,"message":"no"}}"#, "c", &tx).is_err());
    }

    #[test]
    fn frames_round_trip() {
        let out = frame(0x1, b"hola", [1, 2, 3, 4]);
        assert_eq!(parse_frame(&out).unwrap(), Some((0x1, b"hola".to_vec(), out.len())));
        let long = vec![7u8; 300];
        let out = frame(0x2, &long, [9, 9, 9, 9]);
        assert_eq!(parse_frame(&out).unwrap(), Some((0x2, long, out.len())));
        assert_eq!(parse_frame(&out[..3]).unwrap(), None);
        // El servidor no enmascara.
        assert_eq!(parse_frame(&[0x81, 2, b'o', b'k', 0x81]).unwrap(), Some((0x1, b"ok".to_vec(), 4)));
    }

    #[test]
    fn reads_the_pusher_key() {
        let resp = json!({ "data": { "connections": [
            { "provider": "centrifugo", "credentials": {} },
            { "provider": "pusher", "credentials": { "app_key": "34bf7a0ff419a2a775b9", "cluster": "us2" } },
        ] } });
        assert_eq!(parse_key(&resp), Some(("34bf7a0ff419a2a775b9".into(), "us2".into())));
        let bad = json!({ "data": { "connections": [{ "provider": "pusher", "credentials": { "app_key": "a/b", "cluster": "us2" } }] } });
        assert_eq!(parse_key(&bad), None);
    }

    #[test]
    fn base64_and_uuid() {
        assert_eq!(base64(b"hola"), "aG9sYQ==");
        assert_eq!(base64(b"abc"), "YWJj");
        assert_eq!(base64(&[0u8; 16]).len(), 24);
        let id = client_id();
        assert_eq!((id.len(), &id[14..15]), (36, "4"));
    }

    /// Contra Kick de verdad: `cargo test live_kick_chat -- --ignored`.
    #[test]
    #[ignore = "usa la red"]
    fn live_kick_chat() {
        let (tx, rx) = async_channel::unbounded();
        let _handle = connect("trainwreckstv".into(), tx);
        let deadline = Instant::now() + Duration::from_secs(60);
        let mut connected = false;
        while Instant::now() < deadline {
            match rx.try_recv() {
                Ok(Event::Status(Status::Connected)) => connected = true,
                Ok(Event::Message(m)) => {
                    assert!(connected && !m.name.is_empty());
                    return;
                }
                Ok(Event::Status(Status::Disconnected(e))) => panic!("{e}"),
                _ => std::thread::sleep(Duration::from_millis(100)),
            }
        }
        panic!("sin mensajes en 60 s (conectado: {connected})");
    }
}
