//! OAuth de Kick (código con PKCE, vuelta a `http://localhost`) y la parte de
//! su API pública que usa la app. Todo es bloqueante.
//!
//! Documentación: <https://docs.kick.com>.

use crate::i18n::tr;
use crate::twitch::http::{self, Body, Response, encode, form};
use crate::youtube::api::{PAGE, query_params};
use crate::youtube::pkce::{Pkce, random_state};
use anyhow::{Context, Result, anyhow, bail};
use parking_lot::Mutex;
use serde::Deserialize;
use serde_json::{Value, json};
use std::io::{ErrorKind, Read, Write};
use std::net::{Ipv4Addr, Ipv6Addr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const AUTHORIZE: &str = "https://id.kick.com/oauth/authorize";
const TOKEN: &str = "https://id.kick.com/oauth/token";
const REVOKE: &str = "https://id.kick.com/oauth/revoke";
const API: &str = "https://api.kick.com/public";
/// Leer la cuenta y el canal, cambiar la información del directo y leer la clave de emisión.
pub const SCOPES: &str = "user:read channel:read channel:write streamkey:read chat:write";
/// Kick exige que la URL de vuelta sea exactamente una de las de la app: el
/// puerto es fijo y hay que registrar `REDIRECT_URI` tal cual.
pub const REDIRECT_PORT: u16 = 47615;
pub const REDIRECT_URI: &str = "http://localhost:47615/callback";
/// Kick admite hasta 10 etiquetas.
pub const TAGS_MAX: usize = 10;

#[derive(Debug)]
pub struct NeedsLogin;

impl std::fmt::Display for NeedsLogin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(tr(
            "La sesión de Kick ha caducado: vuelve a conectar tu cuenta",
            "Your Kick session has expired: reconnect your account",
        ))
    }
}

impl std::error::Error for NeedsLogin {}

pub fn needs_login(error: &anyhow::Error) -> bool {
    error.downcast_ref::<NeedsLogin>().is_some()
}

fn api_error(resp: &Response) -> anyhow::Error {
    let message = resp.error_message();
    match resp.status {
        403 => anyhow!(trf!(
            "Kick no permite esta acción con la sesión actual ({message}). Vuelve a conectar la cuenta.",
            "Kick doesn't allow this with the current session ({message}). Reconnect the account."
        )),
        429 => anyhow!(tr("Demasiadas peticiones a Kick: espera un momento", "Too many requests to Kick: wait a moment")),
        status => anyhow!("Kick: {message} ({status})"),
    }
}

// ---------- OAuth ----------

#[derive(Clone, Debug, Deserialize)]
pub struct Tokens {
    pub access_token: String,
    #[serde(default)]
    pub refresh_token: String,
}

/// Quién canjea los códigos y las renovaciones, que en Kick piden el secreto de la app.
#[derive(Clone, Debug, PartialEq)]
pub enum Exchange {
    /// La app de KebiLive: el servidor de Kebi (`base`) guarda el secreto y canjea.
    /// `install` identifica esta instalación (para contar cuántas la usan).
    Server { base: String, install: String },
    /// Una app propia pegada en Ajustes: se canjea directamente con su secreto.
    Own { secret: String },
}

/// Pide tokens con `grant` (código o renovación), por el servidor o directo a Kick.
fn token_request(client_id: &str, exchange: &Exchange, grant: &[(&str, &str)]) -> Result<Tokens> {
    let resp = match exchange {
        Exchange::Own { secret } => {
            let mut fields = grant.to_vec();
            fields.extend([("client_id", client_id), ("client_secret", secret.as_str())]);
            http::request("POST", TOKEN, &[], Body::Form(form(&fields)))?
        }
        Exchange::Server { base, install } => {
            let route = if grant.iter().any(|(k, v)| *k == "grant_type" && *v == "refresh_token") { "refresh" } else { "token" };
            let mut body: serde_json::Map<String, Value> =
                grant.iter().filter(|(k, _)| *k != "grant_type").map(|(k, v)| (k.to_string(), json!(v))).collect();
            body.insert("install".into(), json!(install));
            body.insert("version".into(), json!(env!("CARGO_PKG_VERSION")));
            let url = format!("{}/kebilive/kick/{route}", base.trim_end_matches('/'));
            http::request("POST", &url, &[], Body::Json(&Value::Object(body))).with_context(|| {
                tr("No se pudo conectar con el servidor de KebiLive", "Could not reach the KebiLive server")
            })?
        }
    };
    if resp.ok() {
        return resp.json();
    }
    #[derive(Deserialize)]
    struct OAuthError {
        #[serde(default)]
        error: String,
        #[serde(default)]
        error_description: String,
    }
    match serde_json::from_slice::<OAuthError>(&resp.body) {
        Ok(e) if e.error == "invalid_grant" => Err(NeedsLogin.into()),
        Ok(e) if !e.error.is_empty() => bail!(
            "{}",
            trf!("Kick rechazó el inicio de sesión: {} {}", "Kick rejected the sign-in: {} {}", e.error, e.error_description)
        ),
        _ => bail!(
            "{}",
            trf!("Kick rechazó el inicio de sesión: {} ({})", "Kick rejected the sign-in: {} ({})", resp.error_message(), resp.status)
        ),
    }
}

/// Inicio de sesión en curso: el navegador vuelve a `REDIRECT_URI`.
pub struct Authorization {
    listeners: Vec<TcpListener>,
    pkce: Pkce,
    state: String,
    pub url: String,
}

impl Authorization {
    pub fn start(client_id: &str) -> Result<Self> {
        // `localhost` puede ser IPv4 o IPv6 según el navegador: se escucha en los dos.
        let v4 = TcpListener::bind((Ipv4Addr::LOCALHOST, REDIRECT_PORT)).with_context(|| {
            trf!(
                "El puerto {REDIRECT_PORT}, donde vuelve el navegador tras conectar Kick, está ocupado. Cierra lo que lo use y vuelve a intentarlo.",
                "Port {REDIRECT_PORT}, where the browser returns after connecting Kick, is in use. Close whatever uses it and try again."
            )
        })?;
        let mut listeners = vec![v4];
        listeners.extend(TcpListener::bind((Ipv6Addr::LOCALHOST, REDIRECT_PORT)).ok());
        for listener in &listeners {
            listener.set_nonblocking(true)?;
        }
        let (pkce, state) = (Pkce::new(), random_state());
        let url = format!(
            "{AUTHORIZE}?client_id={}&response_type=code&redirect_uri={}&scope={}&code_challenge={}\
             &code_challenge_method=S256&state={}",
            encode(client_id),
            encode(REDIRECT_URI),
            encode(SCOPES),
            pkce.challenge,
            state
        );
        Ok(Self { listeners, pkce, state, url })
    }

    /// Espera la vuelta del navegador (o `cancel`) y canjea el código por tokens.
    pub fn finish(self, client_id: &str, exchange: &Exchange, cancel: &AtomicBool) -> Result<Tokens> {
        let code = self.wait_code(cancel)?;
        token_request(
            client_id,
            exchange,
            &[
                ("grant_type", "authorization_code"),
                ("redirect_uri", REDIRECT_URI),
                ("code_verifier", self.pkce.verifier.as_str()),
                ("code", code.as_str()),
            ],
        )
    }

    fn wait_code(&self, cancel: &AtomicBool) -> Result<String> {
        let deadline = Instant::now() + Duration::from_secs(10 * 60);
        loop {
            if cancel.load(Ordering::Relaxed) {
                bail!("{}", tr("Cancelado", "Canceled"));
            }
            if Instant::now() > deadline {
                bail!("{}", tr("No se completó el inicio de sesión a tiempo. Vuelve a intentarlo.", "Sign-in was not completed in time. Try again."));
            }
            let mut idle = true;
            for listener in &self.listeners {
                match listener.accept() {
                    Ok((stream, _)) => {
                        idle = false;
                        if let Some(code) = handle_redirect(stream, &self.state)? {
                            return Ok(code);
                        }
                    }
                    Err(e) if e.kind() == ErrorKind::WouldBlock => {}
                    Err(e) => return Err(e.into()),
                }
            }
            if idle {
                std::thread::sleep(Duration::from_millis(100));
            }
        }
    }
}

/// Atiende una petición al puerto local. `Ok(Some(código))` si es la vuelta de Kick.
fn handle_redirect(mut stream: TcpStream, state: &str) -> Result<Option<String>> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(Duration::from_secs(5)))?;
    stream.set_write_timeout(Some(Duration::from_secs(5)))?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 16 * 1024 {
        match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(_) => break,
        }
    }
    let request = String::from_utf8_lossy(&buf);
    let mut parts = request.lines().next().unwrap_or_default().split_whitespace();
    let respond = |stream: &mut TcpStream, status: &str, title: &str, detail: &str| {
        let body = PAGE.replace("{title}", title).replace("{detail}", detail);
        let _ = write!(
            stream,
            "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    };
    let (method, target) = (parts.next(), parts.next().unwrap_or("/"));
    if method != Some("GET") || !target.starts_with("/callback") {
        respond(&mut stream, "404 Not Found", "KebiLive", "");
        return Ok(None);
    }
    let params = query_params(target);
    let param = |name: &str| params.iter().find(|(k, _)| k == name).map(|(_, v)| v.clone());
    if param("state").as_deref() != Some(state) {
        // Una pestaña antigua no debe abortar el inicio de sesión activo.
        respond(
            &mut stream,
            "400 Bad Request",
            tr("Petición no válida", "Invalid request"),
            tr("Vuelve a KebiLive e inténtalo de nuevo.", "Go back to KebiLive and try again."),
        );
        return Ok(None);
    }
    if let Some(error) = param("error") {
        respond(&mut stream, "200 OK", tr("No se ha conectado Kick", "Kick was not connected"), tr("Puedes cerrar esta pestaña.", "You can close this tab."));
        if error == "access_denied" {
            bail!("{}", tr("Has rechazado el acceso en Kick.", "You denied access on Kick."));
        }
        bail!("{}", trf!("Kick devolvió un error: {error}", "Kick returned an error: {error}"));
    }
    let Some(code) = param("code") else {
        respond(&mut stream, "400 Bad Request", "KebiLive", "");
        return Ok(None);
    };
    respond(
        &mut stream,
        "200 OK",
        tr("Kick conectado", "Kick connected"),
        tr("Ya puedes cerrar esta pestaña y volver a KebiLive.", "You can now close this tab and go back to KebiLive."),
    );
    Ok(Some(code))
}

pub fn revoke(token: &str) {
    let url = format!("{REVOKE}?token={}&token_hint_type=refresh_token", encode(token));
    if let Err(e) = http::request("POST", &url, &[], Body::Form(String::new())) {
        log::warn!("No se pudo revocar el token de Kick: {e:#}");
    }
}

// ---------- Cliente ----------

#[derive(Clone, Debug, PartialEq)]
pub struct Category {
    pub id: u64,
    pub name: String,
}

/// El canal de la cuenta conectada.
#[derive(Clone, Debug, PartialEq)]
pub struct Channel {
    pub user_id: u64,
    pub slug: String,
    pub title: String,
    pub category: Option<Category>,
    pub tags: Vec<String>,
    pub live: bool,
    /// Servidor y clave de emisión (vacíos si Kick no los da).
    pub server: String,
    pub key: String,
}

/// Lo que se cambia del directo. Sin categoría se deja la que tenga.
#[derive(Clone, Debug, PartialEq)]
pub struct StreamInfo {
    pub title: String,
    pub category_id: Option<u64>,
    pub tags: Vec<String>,
}

struct Session {
    access: String,
    refresh: String,
    generation: u64,
}

type RefreshCallback = Box<dyn Fn(String, String) + Send + Sync>;

pub struct Client {
    client_id: String,
    exchange: Exchange,
    session: Mutex<Session>,
    /// Un solo refresco a la vez, con la petición fuera del cerrojo de `session`.
    refreshing: Mutex<()>,
    on_refresh: Mutex<Option<RefreshCallback>>,
}

impl Client {
    pub fn new(client_id: String, exchange: Exchange, access: String, refresh: String) -> Self {
        Self {
            client_id,
            exchange,
            session: Mutex::new(Session { access, refresh, generation: 0 }),
            refreshing: Mutex::new(()),
            on_refresh: Mutex::new(None),
        }
    }

    pub fn set_on_refresh(&self, callback: impl Fn(String, String) + Send + Sync + 'static) {
        *self.on_refresh.lock() = Some(Box::new(callback));
    }

    pub fn tokens(&self) -> (String, String) {
        let s = self.session.lock();
        (s.access.clone(), s.refresh.clone())
    }

    fn refresh(&self, generation: u64) -> Result<()> {
        let _one = self.refreshing.lock();
        let refresh = {
            let s = self.session.lock();
            if s.generation != generation {
                return Ok(());
            }
            s.refresh.clone()
        };
        if refresh.is_empty() {
            return Err(NeedsLogin.into());
        }
        let tokens = token_request(
            &self.client_id,
            &self.exchange,
            &[("grant_type", "refresh_token"), ("refresh_token", refresh.as_str())],
        )?;
        let (access, refresh) = {
            let mut s = self.session.lock();
            s.access = tokens.access_token;
            if !tokens.refresh_token.is_empty() {
                s.refresh = tokens.refresh_token;
            }
            s.generation += 1;
            (s.access.clone(), s.refresh.clone())
        };
        if let Some(cb) = self.on_refresh.lock().as_ref() {
            cb(access, refresh);
        }
        Ok(())
    }

    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let url = format!("{API}{path}");
        let send = |token: &str| {
            let auth = format!("Bearer {token}");
            http::request(method, &url, &[("Authorization", &auth)], body.map_or(Body::None, Body::Json))
        };
        let (token, generation) = {
            let s = self.session.lock();
            (s.access.clone(), s.generation)
        };
        let mut resp = send(&token)?;
        if resp.status == 401 {
            self.refresh(generation)?;
            resp = send(&self.tokens().0)?;
            if resp.status == 401 {
                return Err(NeedsLogin.into());
            }
        }
        if !resp.ok() {
            return Err(api_error(&resp));
        }
        if resp.body.is_empty() { Ok(Value::Null) } else { resp.json() }
    }

    /// El canal de la cuenta, con su clave de emisión.
    pub fn channel(&self) -> Result<Channel> {
        let data = self.call("GET", "/v1/channels", None)?;
        parse_channel(&data).ok_or_else(|| anyhow!(tr("Kick no devolvió el canal de esta cuenta", "Kick didn't return this account's channel")))
    }

    pub fn update(&self, info: &StreamInfo) -> Result<()> {
        if let Err(e) = validate(info) {
            bail!("{e}");
        }
        self.call("PATCH", "/v1/channels", Some(&update_body(info)))?;
        Ok(())
    }

    /// Escribe en el chat del canal como la cuenta conectada. El mensaje llega
    /// después por el lector del chat, como los demás.
    pub fn send_chat(&self, broadcaster_user_id: u64, text: &str) -> Result<()> {
        let body = chat_body(broadcaster_user_id, text);
        let data = self.call("POST", "/v1/chat", Some(&body))?;
        if data["data"]["is_sent"].as_bool() == Some(false) {
            bail!("{}", tr("Kick no ha publicado el mensaje", "Kick didn't post the message"));
        }
        Ok(())
    }

    /// Categorías cuyo nombre contiene `query`.
    pub fn search_categories(&self, query: &str) -> Result<Vec<Category>> {
        let query = query.trim();
        if query.is_empty() {
            return Ok(Vec::new());
        }
        match self.call("GET", &format!("/v1/categories?q={}", encode(query)), None) {
            Ok(data) => Ok(parse_categories(&data)),
            // La búsqueda v1 está marcada como obsoleta: si desaparece, la v2 filtra por nombre.
            Err(e) if !needs_login(&e) => {
                log::info!("Kick: búsqueda de categorías v1 falló ({e:#}); se usa la v2");
                let data = self.call("GET", &format!("/v2/categories?name={}&limit=25", encode(query)), None)?;
                Ok(parse_categories(&data))
            }
            Err(e) => Err(e),
        }
    }
}

/// Kick corta en 500 caracteres.
pub const CHAT_MAX: usize = 500;

fn chat_body(broadcaster_user_id: u64, text: &str) -> Value {
    let content: String = text.trim().chars().take(CHAT_MAX).collect();
    json!({ "broadcaster_user_id": broadcaster_user_id, "content": content, "type": "user" })
}

fn parse_channel(data: &Value) -> Option<Channel> {
    let item = data["data"].get(0)?;
    let text = |v: &Value| v.as_str().unwrap_or_default().trim().to_string();
    let stream = &item["stream"];
    Some(Channel {
        user_id: item["broadcaster_user_id"].as_u64()?,
        slug: text(&item["slug"]),
        title: text(&item["stream_title"]),
        category: parse_category(&item["category"]),
        tags: stream["custom_tags"].as_array().into_iter().flatten().filter_map(|t| t.as_str().map(str::to_string)).collect(),
        live: stream["is_live"].as_bool().unwrap_or(false),
        server: text(&stream["url"]),
        key: text(&stream["key"]),
    })
}

fn parse_category(value: &Value) -> Option<Category> {
    let id = value["id"].as_u64().filter(|id| *id > 0)?;
    Some(Category { id, name: value["name"].as_str().unwrap_or_default().to_string() })
}

fn parse_categories(data: &Value) -> Vec<Category> {
    data["data"].as_array().into_iter().flatten().filter_map(parse_category).take(25).collect()
}

pub fn validate(info: &StreamInfo) -> Result<(), String> {
    if info.title.trim().is_empty() {
        return Err(tr("El título no puede estar vacío", "The title can't be empty").into());
    }
    if info.tags.len() > TAGS_MAX {
        return Err(trf!("Kick admite como máximo {TAGS_MAX} etiquetas", "Kick allows at most {TAGS_MAX} tags"));
    }
    Ok(())
}

/// Etiquetas escritas separadas por comas, sin vacías ni repetidas.
pub fn parse_tags(text: &str) -> Vec<String> {
    crate::youtube::info::parse_tags(text)
}

fn update_body(info: &StreamInfo) -> Value {
    let mut body = json!({ "stream_title": info.title.trim(), "custom_tags": info.tags });
    if let Some(id) = info.category_id {
        body["category_id"] = json!(id);
    }
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chat_body_is_trimmed_and_capped() {
        let body = chat_body(7, &format!("  {}  ", "a".repeat(600)));
        assert_eq!(body["broadcaster_user_id"], 7);
        assert_eq!(body["type"], "user");
        assert_eq!(body["content"].as_str().unwrap().len(), CHAT_MAX);
        assert!(SCOPES.split(' ').any(|s| s == "chat:write"));
    }

    #[test]
    fn lee_el_canal() {
        let data = json!({"data": [{
            "broadcaster_user_id": 123, "slug": "desi", "stream_title": " Programando ",
            "category": {"id": 15, "name": "Just Chatting", "thumbnail": ""},
            "stream": {"custom_tags": ["rust", "es"], "is_live": false, "key": "sk_abc", "url": "rtmps://x.live-video.net"}
        }], "message": "OK"});
        let channel = parse_channel(&data).unwrap();
        assert_eq!(channel.user_id, 123);
        assert_eq!(channel.title, "Programando");
        assert_eq!(channel.category, Some(Category { id: 15, name: "Just Chatting".into() }));
        assert_eq!(channel.tags, ["rust", "es"]);
        assert_eq!((channel.server.as_str(), channel.key.as_str()), ("rtmps://x.live-video.net", "sk_abc"));
        // Sin categoría.
        let data = json!({"data": [{"broadcaster_user_id": 1, "category": {"id": 0, "name": ""}, "stream": {}}]});
        assert_eq!(parse_channel(&data).unwrap().category, None);
        assert!(parse_channel(&json!({"data": []})).is_none());
    }

    #[test]
    fn cambia_solo_lo_que_se_pide() {
        let info = StreamInfo { title: " Hola ".into(), category_id: None, tags: vec!["rust".into()] };
        assert_eq!(update_body(&info), json!({"stream_title": "Hola", "custom_tags": ["rust"]}));
        let info = StreamInfo { category_id: Some(15), ..info };
        assert_eq!(update_body(&info)["category_id"], 15);
    }

    #[test]
    fn valida_como_kick() {
        let info = |title: &str, tags: usize| StreamInfo { title: title.into(), category_id: None, tags: vec!["t".into(); tags] };
        assert!(validate(&info("Hola", 10)).is_ok());
        assert!(validate(&info("Hola", 11)).is_err());
        assert!(validate(&info("  ", 0)).is_err());
    }

    #[test]
    fn categorias_de_las_dos_versiones() {
        let v1 = json!({"data": [{"id": 15, "name": "Just Chatting", "thumbnail": ""}, {"id": 0, "name": "x"}]});
        assert_eq!(parse_categories(&v1), [Category { id: 15, name: "Just Chatting".into() }]);
        let v2 = json!({"data": [{"id": 8, "name": "Software", "tags": [], "thumbnail": ""}], "pagination": {"next_cursor": ""}});
        assert_eq!(parse_categories(&v2)[0].id, 8);
    }

    #[test]
    fn la_url_de_autorizacion_lleva_pkce_y_la_vuelta_fija() {
        // Puede fallar si el puerto está ocupado: entonces no hay nada que comprobar.
        let Ok(auth) = Authorization::start("abc") else { return };
        assert!(auth.url.starts_with("https://id.kick.com/oauth/authorize?client_id=abc&response_type=code"));
        assert!(auth.url.contains("redirect_uri=http%3A%2F%2Flocalhost%3A47615%2Fcallback"));
        assert!(auth.url.contains("code_challenge_method=S256"));
        assert!(auth.url.contains(&format!("state={}", auth.state)));
    }
}
