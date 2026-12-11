//! Kick en la interfaz: la sesión (entidad `Kick`) y el bloque «Conectar con
//! Kick» de Ajustes → Emisión. La información del directo se edita en el panel
//! lateral (`stream_info`).

use super::chat::{self as combined, Badge, Chat, Line};
use super::main_view::MainView;
use super::twitch::{blocking, lucide, status_box};
use super::{AppIcon, palette};
use crate::config::{Destination, KickAccount, Platform, TwitchAlertEvent};
use crate::i18n::tr;
use crate::kick::chat::{self as kick_chat, Event, Status};
use crate::kick::{self, api};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

#[derive(Clone, Debug, PartialEq)]
pub enum Login {
    Idle,
    /// Esperando a que el usuario autorice en el navegador.
    Waiting { url: String },
    /// Autorizado: leyendo el canal.
    Finishing,
    Failed(String),
}

pub struct Kick {
    main: WeakEntity<MainView>,
    window: Option<AnyWindowHandle>,
    client: Option<Arc<api::Client>>,
    /// Nombre del canal (lo guardado hasta que llega el canal).
    pub slug: Option<String>,
    pub channel: Option<api::Channel>,
    /// Cambia cada vez que llega el canal: el formulario se rellena de nuevo.
    pub revision: u64,
    pub busy: bool,
    pub error: Option<String>,
    /// Cambia al conectar o desconectar: descarta lo que llegue de sesiones anteriores.
    session: u64,
    pub login: Login,
    login_attempt: u64,
    cancel: Option<Arc<AtomicBool>>,
    pub expired: bool,
    chat: Entity<Chat>,
    /// Lector del chat (sólo lectura) y el canal que escucha.
    reader: Option<(kick_chat::ChatHandle, String)>,
    pub chat_status: Status,
    /// Cambia al abrir o cerrar el lector: descarta eventos de lectores anteriores.
    chat_session: u64,
}

impl Kick {
    pub fn new(main: WeakEntity<MainView>, chat: Entity<Chat>) -> Self {
        Self {
            main,
            window: None,
            client: None,
            slug: None,
            channel: None,
            revision: 0,
            busy: false,
            error: None,
            session: 0,
            login: Login::Idle,
            login_attempt: 0,
            cancel: None,
            expired: false,
            chat,
            reader: None,
            chat_status: Status::Connecting,
            chat_session: 0,
        }
    }

    pub fn connected(&self) -> bool {
        self.slug.is_some()
    }

    fn credentials(&self, cx: &App) -> Option<kick::Credentials> {
        kick::credentials(&self.main.upgrade()?.read(cx).config.kick_client)
    }

    /// Si Ajustes debe pedir la app de Kick. Con la sesión abierta no: sus
    /// tokens sólo valen con la app que los creó.
    pub fn asks_client(&self) -> bool {
        !kick::has_built_in() && (self.slug.is_none() || self.expired) && matches!(self.login, Login::Idle | Login::Failed(_))
    }

    pub fn client(&self) -> Option<Arc<api::Client>> {
        self.client.clone().filter(|_| !self.expired)
    }

    /// Al abrir la ventana: retoma la sesión guardada, si la hay.
    pub fn start(&mut self, account: Option<KickAccount>, window: AnyWindowHandle, cx: &mut Context<Self>) {
        self.window = Some(window);
        let Some(account) = account else { return };
        self.slug = Some(account.slug.clone());
        self.start_chat(cx);
        let Some(credentials) = self.credentials(cx) else {
            self.expired = true;
            self.error = Some(tr("Falta la app de Kick (Client ID y secreto).", "The Kick app (Client ID and secret) is missing.").into());
            cx.notify();
            return;
        };
        let client = Arc::new(api::Client::new(credentials.id, credentials.exchange, account.access_token, account.refresh_token));
        self.begin_session(client, cx);
        self.load_channel(cx);
    }

    /// Sesión ficticia para los tests de interfaz (sin red).
    #[cfg(test)]
    pub fn fake_session(&mut self, cx: &mut Context<Self>) {
        self.client = Some(Arc::new(api::Client::new("id".into(), api::Exchange::Own { secret: "secreto".into() }, "a".into(), "r".into())));
        self.expired = false;
        self.error = None;
        self.slug = Some("desi".into());
        self.channel = Some(api::Channel {
            user_id: 1,
            slug: "desi".into(),
            title: "Programando en Rust".into(),
            category: Some(api::Category { id: 15, name: "Just Chatting".into() }),
            tags: vec!["rust".into(), "español".into()],
            live: false,
            server: String::new(),
            key: String::new(),
        });
        self.revision += 1;
        cx.notify();
    }

    fn begin_session(&mut self, client: Arc<api::Client>, cx: &mut Context<Self>) {
        self.session += 1;
        let session = self.session;
        let (refresh_tx, refresh_rx) = async_channel::bounded::<(String, String)>(8);
        client.set_on_refresh(move |access, refresh| {
            let _ = refresh_tx.try_send((access, refresh));
        });
        cx.spawn(async move |this, cx| {
            while let Ok((access, refresh)) = refresh_rx.recv().await {
                let alive = this
                    .update(cx, |this, cx| {
                        if this.session != session {
                            return false;
                        }
                        this.store_tokens(access, refresh, cx);
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
            }
        })
        .detach();
        self.client = Some(client);
        self.expired = false;
        cx.notify();
    }

    fn store_tokens(&self, access: String, refresh: String, cx: &mut App) {
        self.update_main(cx, move |m| match m.config.kick.as_mut() {
            Some(acc) if acc.access_token != access || acc.refresh_token != refresh => {
                acc.access_token = access;
                acc.refresh_token = refresh;
                true
            }
            _ => false,
        });
    }

    pub(super) fn sync_tokens(&self, cx: &mut App) {
        if let Some(client) = &self.client {
            let (access, refresh) = client.tokens();
            self.store_tokens(access, refresh, cx);
        }
    }

    /// Lee el canal: título, categoría, etiquetas y la clave de emisión.
    pub fn load_channel(&mut self, cx: &mut Context<Self>) {
        let Some(client) = self.client() else { return };
        self.busy = true;
        self.error = None;
        cx.notify();
        let session = self.session;
        cx.spawn(async move |this, cx| {
            let result = blocking(move || client.channel()).await;
            this.update(cx, |this, cx| {
                if this.session != session {
                    return;
                }
                this.busy = false;
                match result {
                    Ok(channel) => this.set_channel(channel, false, cx),
                    Err(e) => this.api_error(e, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn set_channel(&mut self, channel: api::Channel, enable: bool, cx: &mut Context<Self>) {
        self.sync_tokens(cx);
        let ingest = (!channel.key.is_empty()).then(|| (channel.server.clone(), channel.key.clone()));
        let slug = channel.slug.clone();
        self.update_main(cx, move |m| {
            let mut changed = false;
            if let Some(acc) = m.config.kick.as_mut().filter(|acc| acc.slug != slug) {
                acc.slug = slug;
                changed = true;
            }
            if let Some(ingest) = ingest {
                changed |= apply_ingest(m, ingest, enable);
            }
            changed
        });
        self.slug = Some(channel.slug.clone());
        self.channel = Some(channel);
        self.revision += 1;
        self.start_chat(cx);
    }

    pub fn save(&mut self, info: api::StreamInfo, category: Option<api::Category>, cx: &mut Context<Self>) {
        let Some(client) = self.client() else { return };
        self.busy = true;
        self.error = None;
        cx.notify();
        let session = self.session;
        cx.spawn(async move |this, cx| {
            let sent = info.clone();
            let result = blocking(move || client.update(&sent)).await;
            this.update(cx, |this, cx| {
                if this.session != session {
                    return;
                }
                this.busy = false;
                match result {
                    Ok(()) => {
                        this.sync_tokens(cx);
                        if let Some(channel) = this.channel.as_mut() {
                            channel.title = info.title.trim().to_string();
                            channel.tags = info.tags;
                            if category.is_some() {
                                channel.category = category;
                            }
                        }
                        this.revision += 1;
                        this.toast(Notification::success(tr("Información del stream actualizada", "Stream info updated")).title("Kick"), cx);
                    }
                    Err(e) => this.api_error(e, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// Se puede escribir en el chat: hay sesión y ya se sabe el canal.
    pub fn can_write(&self) -> bool {
        self.client().is_some() && self.channel.is_some()
    }

    /// Escribe en el chat de Kick. Aparece cuando lo reparte el chat, como los demás.
    pub fn send_message(&mut self, text: &str, cx: &mut Context<Self>) -> bool {
        let text = text.trim().to_string();
        if text.is_empty() {
            return false;
        }
        let (Some(client), Some(channel)) = (self.client(), self.channel.as_ref()) else {
            let error = tr("Kick: conecta la cuenta para escribir en el chat", "Kick: connect the account to write in the chat");
            self.chat.update(cx, |c, cx| c.push(Line::Error(error.into()), cx));
            return false;
        };
        let user_id = channel.user_id;
        let session = self.session;
        cx.spawn(async move |this, cx| {
            let result = blocking(move || client.send_chat(user_id, &text)).await;
            this.update(cx, |this, cx| {
                if this.session != session {
                    return;
                }
                this.sync_tokens(cx);
                if let Err(e) = result {
                    log::warn!("Kick: no se pudo enviar al chat: {e:#}");
                    let line = Line::Error(format!("Kick: {e:#}"));
                    this.chat.update(cx, |c, cx| c.push(line, cx));
                    if api::needs_login(&e) {
                        this.api_error(e, cx);
                    }
                }
            })
            .ok();
        })
        .detach();
        true
    }

    pub fn search_categories(&self, query: String) -> Option<impl Future<Output = anyhow::Result<Vec<api::Category>>> + use<>> {
        let client = self.client()?;
        Some(blocking(move || client.search_categories(&query)))
    }

    // ----- inicio de sesión -----

    pub fn begin_login(&mut self, cx: &mut Context<Self>) {
        let Some(kick::Credentials { id: client_id, exchange }) = self.credentials(cx) else {
            self.login = Login::Failed(tr("Falta la app de Kick (Client ID y secreto).", "The Kick app (Client ID and secret) is missing.").into());
            cx.notify();
            return;
        };
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        let auth = match api::Authorization::start(&client_id) {
            Ok(auth) => auth,
            Err(e) => {
                self.login = Login::Failed(format!("{e:#}"));
                cx.notify();
                return;
            }
        };
        let cancel = Arc::new(AtomicBool::new(false));
        self.cancel = Some(cancel.clone());
        self.login_attempt += 1;
        let attempt = self.login_attempt;
        self.login = Login::Waiting { url: auth.url.clone() };
        cx.open_url(&auth.url);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let (id, ex, flag) = (client_id.clone(), exchange.clone(), cancel.clone());
            let tokens = match blocking(move || auth.finish(&id, &ex, &flag)).await {
                Ok(tokens) => tokens,
                Err(e) => {
                    this.update(cx, |this, cx| {
                        if this.login_attempt == attempt {
                            this.login = Login::Failed(format!("{e:#}"));
                            cx.notify();
                        }
                    })
                    .ok();
                    return;
                }
            };
            let active = this
                .update(cx, |this, cx| {
                    let active = this.login_attempt == attempt;
                    if active {
                        this.login = Login::Finishing;
                        cx.notify();
                    }
                    active
                })
                .unwrap_or(false);
            if !active {
                return;
            }
            let client = Arc::new(api::Client::new(client_id, exchange, tokens.access_token, tokens.refresh_token));
            let c = client.clone();
            let result = blocking(move || c.channel()).await;
            this.update(cx, |this, cx| {
                if this.login_attempt != attempt {
                    return;
                }
                match result {
                    Ok(channel) => this.finish_login(client, channel, cx),
                    Err(e) => {
                        this.login = Login::Failed(format!("{e:#}"));
                        cx.notify();
                    }
                }
            })
            .ok();
        })
        .detach();
    }

    pub fn cancel_login(&mut self, cx: &mut Context<Self>) {
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.login_attempt += 1;
        self.login = Login::Idle;
        cx.notify();
    }

    fn finish_login(&mut self, client: Arc<api::Client>, channel: api::Channel, cx: &mut Context<Self>) {
        let (access_token, refresh_token) = client.tokens();
        let account = KickAccount { user_id: channel.user_id, slug: channel.slug.clone(), access_token, refresh_token };
        self.login = Login::Idle;
        self.cancel = None;
        self.update_main(cx, move |m| {
            m.config.kick = Some(account);
            m.config.ui.twitch_panel = true;
            true
        });
        self.begin_session(client, cx);
        let key_ok = !channel.key.is_empty();
        let name = channel.slug.clone();
        self.set_channel(channel, true, cx);
        let notification = if key_ok {
            Notification::success(trf!(
                "Conectado como {name}. La información del directo está en el panel lateral.",
                "Connected as {name}. The stream info is in the side panel."
            ))
        } else {
            Notification::warning(trf!(
                "Conectado como {name}, pero Kick no dio la clave de emisión: pégala a mano.",
                "Connected as {name}, but Kick didn't give the stream key: paste it manually."
            ))
        };
        self.toast(notification.title("Kick"), cx);
        cx.notify();
    }

    pub fn logout(&mut self, cx: &mut Context<Self>) {
        self.session += 1;
        self.login_attempt += 1;
        if let Some(cancel) = self.cancel.take() {
            cancel.store(true, Ordering::Relaxed);
        }
        self.login = Login::Idle;
        if let Some(client) = self.client.take() {
            let (access, refresh) = client.tokens();
            ::platform::process::spawn_detached("kick-revoke", move || {
                api::revoke(if refresh.is_empty() { &access } else { &refresh });
            });
        }
        self.stop_chat(cx);
        self.slug = None;
        self.channel = None;
        self.revision += 1;
        self.busy = false;
        self.error = None;
        self.expired = false;
        self.update_main(cx, |m| m.config.kick.take().is_some());
        cx.notify();
    }

    // ----- chat -----

    /// Escucha el chat del canal conectado (si ya lo escucha, no hace nada).
    fn start_chat(&mut self, cx: &mut Context<Self>) {
        let Some(slug) = self.slug.clone() else { return };
        if self.reader.as_ref().is_some_and(|(_, current)| *current == slug) {
            return;
        }
        self.stop_chat(cx);
        // Los tests de interfaz no salen a la red.
        if cfg!(test) {
            return;
        }
        let (tx, rx) = combined::events();
        self.reader = Some((kick_chat::connect(slug, tx), self.slug.clone().unwrap_or_default()));
        self.chat_status = Status::Connecting;
        let session = self.chat_session;
        cx.spawn(async move |this, cx| {
            let mut batch = Vec::with_capacity(combined::EVENT_BATCH);
            while let Ok(first) = rx.recv().await {
                batch.push(first);
                batch.extend((1..combined::EVENT_BATCH).map_while(|_| rx.try_recv().ok()));
                let full = batch.len() == combined::EVENT_BATCH;
                let alive = this
                    .update(cx, |this, cx| {
                        if this.chat_session != session {
                            return false;
                        }
                        this.on_chat_events(batch.drain(..), cx);
                        cx.notify();
                        true
                    })
                    .unwrap_or(false);
                if !alive {
                    break;
                }
                if full {
                    cx.background_executor().timer(std::time::Duration::from_millis(16)).await;
                }
            }
        })
        .detach();
    }

    fn stop_chat(&mut self, cx: &mut Context<Self>) {
        self.chat_session += 1;
        if self.reader.take().is_some() {
            self.chat.update(cx, |c, cx| c.remove_platform(Platform::Kick, cx));
        }
        self.chat_status = Status::Connecting;
    }

    pub(super) fn on_chat_events(&mut self, events: impl IntoIterator<Item = Event>, cx: &mut Context<Self>) {
        let mut lines = Vec::new();
        let mut alerts = Vec::new();
        let flush = |chat: &Entity<Chat>, lines: &mut Vec<Line>, cx: &mut Context<Self>| {
            if !lines.is_empty() {
                let batch = std::mem::take(lines);
                chat.update(cx, |c, cx| c.push_batch(batch, cx));
            }
        };
        let delete = |chat: &Entity<Chat>, lines: &mut Vec<Line>, cx: &mut Context<Self>, matches: Box<dyn Fn(&combined::Message) -> bool>| {
            flush(chat, lines, cx);
            chat.update(cx, |c, cx| c.mark_deleted(|m| m.platform == Platform::Kick && matches(m), cx));
        };
        for event in events {
            match event {
                Event::Status(status) => {
                    if status == Status::Connected && self.chat_status != Status::Connected {
                        log::info!("Chat de Kick conectado");
                    }
                    self.chat_status = status;
                }
                Event::Message(message) => lines.push(Line::Message(to_message(message))),
                Event::Alert(alert) => {
                    let (event, message) = alert_message(alert);
                    lines.push(Line::Message(message.clone()));
                    alerts.push((event, message));
                }
                Event::Deleted(id) => delete(&self.chat, &mut lines, cx, Box::new(move |m| m.id == id)),
                Event::Banned(author) => delete(&self.chat, &mut lines, cx, Box::new(move |m| m.author == author)),
                Event::Cleared => delete(&self.chat, &mut lines, cx, Box::new(|_| true)),
            }
        }
        flush(&self.chat, &mut lines, cx);
        if !alerts.is_empty() {
            self.chat.update(cx, |c, cx| c.queue_twitch_alerts(alerts, cx));
        }
    }

    // ----- utilidades -----

    fn update_main(&self, cx: &mut App, f: impl FnOnce(&mut MainView) -> bool) {
        if let Some(main) = self.main.upgrade() {
            main.update(cx, |m, cx| {
                if f(m) {
                    m.settings_changed(cx);
                }
            });
        }
    }

    pub(super) fn api_error(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        self.sync_tokens(cx);
        if api::needs_login(&error) {
            if !self.expired {
                self.expired = true;
                self.toast(Notification::warning(api::NeedsLogin.to_string()).title("Kick"), cx);
            }
            self.error = Some(api::NeedsLogin.to_string());
        } else {
            log::warn!("Kick: {error:#}");
            self.error = Some(format!("{error:#}"));
        }
        cx.notify();
    }

    fn toast(&self, notification: Notification, cx: &mut App) {
        let Some(window) = self.window else { return };
        if window.update(cx, |_, window, cx| window.push_notification(notification, cx)).is_err() {
            log::warn!("No se pudo mostrar el aviso de Kick");
        }
    }
}

/// Pone servidor y clave en el destino Kick (lo crea si no existe) si aún no
/// tiene clave. Tras iniciar sesión, además lo activa. Una clave ya puesta no
/// se toca.
/// Mensaje de Kick en el formato del chat combinado.
/// Suscripción, regalo u host de Kick como mensaje del chat (con su etiqueta).
fn alert_message(alert: kick_chat::Alert) -> (TwitchAlertEvent, combined::Message) {
    let icon = match alert.event {
        TwitchAlertEvent::Gift => AppIcon::Gift,
        TwitchAlertEvent::Host => AppIcon::Users,
        _ => AppIcon::Star,
    };
    let message = combined::Message {
        platform: Platform::Kick,
        id: String::new(),
        author: alert.user.to_lowercase(),
        name: alert.user,
        color: Some(KICK_GREEN),
        text: String::new(),
        action: false,
        badges: Vec::new(),
        label: Some(combined::Label { icon, text: alert.title, color: KICK_GREEN }),
        super_chat: None,
        emotes: Vec::new(),
        avatar: None,
    };
    (alert.event, message)
}

/// Verde de Kick, para sus avisos.
const KICK_GREEN: u32 = 0x53FC18;

fn to_message(m: kick_chat::Message) -> combined::Message {
    let badges = m
        .badges
        .iter()
        .filter_map(|badge| match badge.as_str() {
            "broadcaster" => Some(Badge::Owner),
            "moderator" => Some(Badge::Moderator),
            "subscriber" | "founder" => Some(Badge::Member),
            "verified" => Some(Badge::Verified),
            _ => None,
        })
        .collect();
    combined::Message {
        platform: Platform::Kick,
        id: m.id,
        author: m.author,
        name: m.name,
        color: m.color,
        emotes: m.emotes.into_iter().map(|(range, id)| combined::Emote { range, url: kick_chat::emote_url(&id) }).collect(),
        text: m.text,
        action: false,
        badges,
        label: None,
        super_chat: None,
        avatar: None,
    }
}

fn apply_ingest(m: &mut MainView, (server, key): (String, String), enable: bool) -> bool {
    let primary = m.config.primary_destination(Platform::Kick).map(|d| d.id);
    let ix = match m.config.destinations.iter().position(|d| Some(d.id) == primary) {
        Some(ix) => ix,
        None => {
            m.config.destinations.push(Destination::new(Platform::Kick));
            m.config.destinations.len() - 1
        }
    };
    let dest = &mut m.config.destinations[ix];
    let fill = dest.key.trim().is_empty();
    let enable = enable && (fill || dest.is_configured());
    let changed = fill || (enable && !dest.enabled);
    if fill {
        if !server.is_empty() {
            dest.server = server;
        }
        dest.key = key;
    }
    if enable {
        dest.enabled = true;
    }
    changed
}

// =====================================================================
// Ajustes → Emisión: bloque «Conectar con Kick»
// =====================================================================

pub fn settings_block(kick: &Entity<Kick>, main: &Entity<MainView>, cx: &App) -> AnyElement {
    let k = kick.read(cx);
    let theme = cx.theme();
    let muted = theme.muted_foreground;
    let act = |f: fn(&mut Kick, &mut Context<Kick>)| {
        let kick = kick.clone();
        move |_: &ClickEvent, _: &mut Window, cx: &mut App| kick.update(cx, |k, cx| f(k, cx))
    };
    if k.credentials(cx).is_none() {
        return v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        Button::new("kick-developer")
                            .outline()
                            .small()
                            .icon(lucide("external-link"))
                            .label(tr("Abrir Kick", "Open Kick"))
                            .on_click(|_, _, cx| cx.open_url("https://kick.com/settings/developer")),
                    )
                    .child(div().flex_1().min_w_0().text_xs().text_color(muted).child(tr(
                        "Para cambiar el título y la categoría desde aquí, crea una app en kick.com → Ajustes → \
                         Desarrollador, marca los permisos de leer y escribir el canal y leer la clave, y pega \
                         arriba su Client ID y su secreto.",
                        "To change the title and category from here, create an app in kick.com → Settings → \
                         Developer, tick the permissions to read and write the channel and read the stream key, \
                         and paste its Client ID and secret above.",
                    ))),
            )
            .child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child(trf!("URL de redirección de la app: {}", "App redirect URL: {}", api::REDIRECT_URI)),
            )
            .into_any_element();
    }
    let relogging = k.expired && k.login != Login::Idle;
    if let Some(slug) = k.slug.as_ref().filter(|_| !relogging) {
        let (color, title, detail) = if k.expired {
            (
                palette::warn(),
                trf!("La sesión de {slug} ha caducado", "{slug}'s session has expired"),
                k.error.clone().unwrap_or_else(|| tr("Vuelve a conectar la cuenta.", "Reconnect the account.").into()),
            )
        } else {
            let detail = match (&k.channel, &k.error) {
                (_, Some(error)) => error.clone(),
                (Some(channel), None) if !channel.title.is_empty() => trf!("Título: {}", "Title: {}", channel.title),
                _ => tr("Edita el título y la categoría en el panel lateral.", "Edit the title and category in the side panel.").into(),
            };
            (palette::ok(), trf!("Conectado como {slug}", "Connected as {slug}"), detail)
        };
        return status_box(color, cx)
            .child(div().flex_none().size(px(8.)).rounded_full().bg(color))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().font_semibold().child(title))
                    .child(div().text_xs().text_color(muted).truncate().child(detail)),
            )
            .when(k.expired, |el| {
                el.child(Button::new("kick-relogin").primary().small().label(tr("Volver a conectar", "Reconnect")).on_click(act(Kick::begin_login)))
            })
            .when(!k.expired, |el| {
                let main = main.clone();
                el.child(
                    Button::new("kick-show-panel")
                        .ghost()
                        .small()
                        .icon(lucide("panel-right"))
                        .tooltip(tr("Mostrar la información del stream", "Show the stream info"))
                        .on_click(move |_, _, cx| {
                            main.update(cx, |m, cx| {
                                m.config.ui.twitch_panel = true;
                                m.settings_changed(cx);
                            })
                        }),
                )
            })
            .child(Button::new("kick-logout").ghost().small().label(tr("Desconectar", "Disconnect")).on_click(act(Kick::logout)))
            .into_any_element();
    }
    match &k.login {
        Login::Idle | Login::Failed(_) => v_flex()
            .gap_1p5()
            .child(
                h_flex()
                    .gap_3()
                    .child(
                        Button::new("kick-login")
                            .primary()
                            .small()
                            .icon(AppIcon::LogIn.icon())
                            .label(tr("Conectar con Kick", "Connect to Kick"))
                            .on_click(act(Kick::begin_login)),
                    )
                    .child(div().flex_1().text_xs().text_color(muted).child(tr(
                        "Pone la clave sola y deja cambiar el título, la categoría y las etiquetas desde el panel lateral. O pega la clave a mano:",
                        "Sets the stream key for you and lets you change the title, category and tags from the side panel. Or paste the key manually:",
                    ))),
            )
            .when_some(
                match &k.login {
                    Login::Failed(error) => Some(error.clone()),
                    _ => None,
                },
                |el, error| el.child(div().text_xs().text_color(palette::live()).child(error)),
            )
            .into_any_element(),
        Login::Waiting { .. } => {
            let reopen = {
                let kick = kick.clone();
                move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
                    if let Login::Waiting { url } = &kick.read(cx).login {
                        let url = url.clone();
                        cx.open_url(&url);
                    }
                }
            };
            v_flex()
                .gap_2()
                .px_3()
                .py_2p5()
                .rounded(theme.radius)
                .bg(palette::accent().opacity(0.1))
                .child(div().text_sm().child(tr("Autoriza KebiLive con tu cuenta de Kick en el navegador.", "Authorize KebiLive with your Kick account in the browser.")))
                .child(
                    h_flex()
                        .gap_2()
                        .child(Button::new("kick-open").outline().small().icon(lucide("external-link")).label(tr("Abrir de nuevo", "Open again")).on_click(reopen))
                        .child(div().flex_1())
                        .child(Button::new("kick-cancel").ghost().small().label(tr("Cancelar", "Cancel")).on_click(act(Kick::cancel_login))),
                )
                .into_any_element()
        }
        Login::Finishing => status_box(palette::accent(), cx)
            .child(div().text_sm().child(tr("Autorizado. Leyendo tu canal…", "Authorized. Reading your channel…")))
            .child(div().flex_1())
            .child(Button::new("kick-finishing").ghost().small().loading(true).disabled(true))
            .into_any_element(),
    }
}

#[cfg(test)]
mod tests {
    use super::{Badge, Platform, combined, kick_chat, to_message};

    #[test]
    fn kick_messages_keep_emotes_and_badges() {
        let m = to_message(kick_chat::Message {
            id: "1".into(),
            author: "genn".into(),
            name: "Genn".into(),
            color: Some(0xE9113C),
            text: "KEKW hola".into(),
            badges: vec!["broadcaster".into(), "vip".into(), "subscriber".into()],
            emotes: vec![(0..4, "37226".into())],
        });
        assert_eq!(m.platform, Platform::Kick);
        assert_eq!(m.emotes, vec![combined::Emote { range: 0..4, url: "https://files.kick.com/emotes/37226/fullsize".into() }]);
        assert_eq!(m.badges, vec![Badge::Owner, Badge::Member]);
    }
}
