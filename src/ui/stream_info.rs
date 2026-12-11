//! Formularios de la información del directo de YouTube y Kick, en la pestaña
//! «Información del stream» del panel lateral (el de Twitch está en
//! `live_panel`). Cada plataforma pide cosas distintas: YouTube título,
//! descripción, categoría, etiquetas y privacidad; Kick título, categoría y
//! etiquetas.

use super::kick::Kick;
use super::palette;
use super::twitch::{blocking, lucide};
use super::youtube::YouTube;
use crate::i18n::tr;
use crate::kick::api as kick_api;
use crate::youtube::info::{self, BroadcastInfo, BroadcastSummary, Category, Privacy};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState, Textarea, TextareaState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;
use std::time::Duration;

fn label(text: &'static str, cx: &App) -> Div {
    div().text_xs().font_semibold().text_color(cx.theme().muted_foreground).child(text)
}

fn counter(len: usize, max: usize, cx: &App) -> Div {
    let color = if len > max { palette::live() } else { cx.theme().muted_foreground };
    div().text_xs().text_color(color).child(format!("{len}/{max}"))
}

fn error_box(error: String, cx: &App) -> Div {
    div()
        .px_3()
        .py_2()
        .rounded(cx.theme().radius)
        .bg(palette::live().opacity(0.12))
        .text_color(palette::live())
        .text_xs()
        .child(error)
}

/// Barra inferior: recargar a la izquierda, «Actualizar» a la derecha.
fn footer(id: &'static str, busy: bool, can_save: bool, reload: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static, save: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static, cx: &App) -> Div {
    h_flex()
        .flex_none()
        .gap_2()
        .p_2()
        .border_t_1()
        .border_color(cx.theme().border)
        .child(
            Button::new(SharedString::from(format!("{id}-reload")))
                .ghost()
                .small()
                .icon(lucide("refresh-cw"))
                .tooltip(tr("Volver a cargar", "Reload"))
                .disabled(busy)
                .on_click(reload),
        )
        .child(div().flex_1())
        .child(
            Button::new(SharedString::from(format!("{id}-save")))
                .primary()
                .small()
                .label(tr("Actualizar", "Update"))
                .loading(busy)
                .disabled(busy || !can_save)
                .on_click(save),
        )
}

fn scrolling(body: Div, footer: Div) -> Div {
    v_flex()
        .flex_1()
        .min_h_0()
        .child(div().flex_1().min_h_0().child(v_flex().size_full().overflow_y_scrollbar().child(body)))
        .child(footer)
}

fn notice(text: &'static str, cx: &App) -> Div {
    div().p_3().text_sm().text_color(cx.theme().muted_foreground).child(text)
}

// =====================================================================
// YouTube
// =====================================================================

pub struct YouTubeInfo {
    youtube: Entity<YouTube>,
    broadcasts: Vec<BroadcastSummary>,
    /// Lo leído del directo elegido (para saber qué ha cambiado).
    loaded: Option<BroadcastInfo>,
    categories: Vec<Category>,
    category_id: String,
    privacy: Privacy,
    title: Entity<InputState>,
    description: Entity<TextareaState>,
    tags: Entity<InputState>,
    busy: bool,
    error: Option<String>,
    /// Ya se intentó cargar con la sesión actual.
    tried: bool,
    seq: u64,
    _subs: Vec<Subscription>,
}

impl YouTubeInfo {
    pub fn new(youtube: Entity<YouTube>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let title = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Título del directo", "Stream title")));
        let description = cx.new(|cx| TextareaState::new(window, cx).rows(4).placeholder(tr("Descripción", "Description")));
        let tags = cx.new(|cx| InputState::new(window, cx).placeholder(tr("rust, programación, en vivo", "rust, coding, live")));
        let notify = |_: &mut Self, _, ev: &InputEvent, cx: &mut Context<Self>| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        };
        let _subs = vec![
            cx.subscribe(&title, notify),
            cx.subscribe(&tags, notify),
            cx.subscribe(&description, |_: &mut Self, _, ev: &InputEvent, cx: &mut Context<Self>| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
            // Al conectar o desconectar YouTube se vuelve a empezar.
            cx.observe(&youtube, |this: &mut Self, youtube, cx| {
                if youtube.read(cx).client().is_none() && (this.tried || this.loaded.is_some()) {
                    this.tried = false;
                    this.loaded = None;
                    this.broadcasts.clear();
                    cx.notify();
                }
            }),
        ];
        Self {
            youtube,
            broadcasts: Vec::new(),
            loaded: None,
            categories: Vec::new(),
            category_id: String::new(),
            privacy: Privacy::Public,
            title,
            description,
            tags,
            busy: false,
            error: None,
            tried: false,
            seq: 0,
            _subs,
        }
    }

    /// Carga la primera vez que se muestra.
    pub fn ensure_loaded(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.tried && !self.busy && self.youtube.read(cx).client().is_some() {
            self.reload(None, window, cx);
        }
    }

    /// Lee los directos y la información de `pick` (o del primero).
    fn reload(&mut self, pick: Option<String>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(client) = self.youtube.read(cx).client() else { return };
        self.tried = true;
        self.busy = true;
        self.error = None;
        self.seq += 1;
        let seq = self.seq;
        let need_categories = self.categories.is_empty();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = blocking(move || {
                let broadcasts = info::broadcasts(&client)?;
                let id = pick.filter(|id| broadcasts.iter().any(|b| &b.id == id)).or_else(|| broadcasts.first().map(|b| b.id.clone()));
                let loaded = id.map(|id| info::broadcast_info(&client, &id)).transpose()?;
                let categories = if need_categories { info::categories(&client)? } else { Vec::new() };
                Ok((broadcasts, loaded, categories))
            })
            .await;
            this.update_in(cx, |this, window, cx| {
                if this.seq != seq {
                    return;
                }
                this.busy = false;
                match result {
                    Ok((broadcasts, loaded, categories)) => {
                        this.broadcasts = broadcasts;
                        if !categories.is_empty() {
                            this.categories = categories;
                        }
                        this.youtube.update(cx, |y, cx| y.sync_tokens(cx));
                        this.fill(loaded, window, cx);
                    }
                    Err(e) => this.fail(e, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn fill(&mut self, loaded: Option<BroadcastInfo>, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(info) = &loaded {
            self.title.update(cx, |s, cx| s.set_value(info.title.clone(), window, cx));
            self.description.update(cx, |s, cx| s.set_value(info.description.clone(), window, cx));
            self.tags.update(cx, |s, cx| s.set_value(info.tags.join(", "), window, cx));
            self.category_id = info.category_id.clone();
            self.privacy = info.privacy;
        }
        self.loaded = loaded;
    }

    fn fail(&mut self, error: anyhow::Error, cx: &mut Context<Self>) {
        self.error = Some(format!("{error:#}"));
        self.youtube.update(cx, |y, cx| y.api_error(error, cx));
    }

    fn edited(&self, cx: &App) -> Option<BroadcastInfo> {
        let mut info = self.loaded.clone()?;
        info.title = self.title.read(cx).value().trim().to_string();
        info.description = self.description.read(cx).value().to_string();
        info.tags = info::parse_tags(&self.tags.read(cx).value());
        info.category_id = self.category_id.clone();
        info.privacy = self.privacy;
        Some(info)
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(before), Some(after)) = (self.loaded.clone(), self.edited(cx)) else { return };
        if let Err(error) = info::validate(&after) {
            self.error = Some(error);
            cx.notify();
            return;
        }
        let Some(client) = self.youtube.read(cx).client() else { return };
        self.busy = true;
        self.error = None;
        self.seq += 1;
        let seq = self.seq;
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let id = after.id.clone();
            let result = blocking(move || {
                info::update(&client, &before, &after)?;
                info::broadcast_info(&client, &after.id)
            })
            .await;
            this.update_in(cx, |this, window, cx| {
                if this.seq != seq {
                    return;
                }
                this.busy = false;
                match result {
                    Ok(saved) => {
                        if let Some(b) = this.broadcasts.iter_mut().find(|b| b.id == id) {
                            b.title = saved.title.clone();
                        }
                        this.fill(Some(saved), window, cx);
                        this.youtube.update(cx, |y, cx| {
                            y.sync_tokens(cx);
                            y.notify_saved(cx);
                        });
                    }
                    Err(e) => this.fail(e, cx),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn body(&self, cx: &mut Context<Self>) -> Div {
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let weak = cx.entity().downgrade();
        let Some(loaded) = &self.loaded else {
            let text = if self.busy {
                tr("Buscando tus directos…", "Looking for your live streams…")
            } else {
                tr(
                    "No hay ningún directo en vivo ni programado. Crea uno en YouTube Studio (Emitir en directo) y vuelve a cargar.",
                    "There's no live or scheduled stream. Create one in YouTube Studio (Go live) and reload.",
                )
            };
            return v_flex().gap_3().p_3().child(div().text_sm().text_color(muted).child(text)).when(!self.busy, |el| {
                el.child(
                    h_flex().child(
                        Button::new("yt-info-studio")
                            .outline()
                            .small()
                            .icon(lucide("external-link"))
                            .label(tr("Abrir YouTube Studio", "Open YouTube Studio"))
                            .on_click(|_, _, cx| cx.open_url("https://studio.youtube.com/")),
                    ),
                )
            });
        };
        // Qué directo se edita.
        let current = self.broadcasts.iter().find(|b| b.id == loaded.id);
        let current_label = current.map_or_else(|| loaded.title.clone(), |b| format!("{} · {}", b.state.label(), b.title));
        let broadcasts = self.broadcasts.clone();
        let selected = loaded.id.clone();
        let pick_weak = weak.clone();
        let picker = Button::new("yt-info-broadcast")
            .outline()
            .small()
            .label(current_label)
            .dropdown_caret(broadcasts.len() > 1)
            .disabled(broadcasts.len() < 2 || self.busy)
            .dropdown_menu(move |mut menu, _, _| {
                for b in broadcasts.iter() {
                    let (weak, id) = (pick_weak.clone(), b.id.clone());
                    menu = menu.item(PopupMenuItem::new(format!("{} · {}", b.state.label(), b.title)).checked(b.id == selected).on_click(
                        move |_, window, cx| {
                            weak.update(cx, |this, cx| this.reload(Some(id.clone()), window, cx)).ok();
                        },
                    ));
                }
                menu
            });
        let category_name = self
            .categories
            .iter()
            .find(|c| c.id == self.category_id)
            .map_or_else(|| tr("Sin categoría", "No category").to_string(), |c| c.title.clone());
        let categories = self.categories.clone();
        let current_category = self.category_id.clone();
        let cat_weak = weak.clone();
        let category = Button::new("yt-info-category").outline().small().label(category_name).dropdown_caret(true).dropdown_menu(
            move |mut menu, _, _| {
                for c in categories.iter() {
                    let (weak, id) = (cat_weak.clone(), c.id.clone());
                    menu = menu.item(PopupMenuItem::new(c.title.clone()).checked(c.id == current_category).on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| {
                            this.category_id = id.clone();
                            cx.notify();
                        })
                        .ok();
                    }));
                }
                menu
            },
        );
        let privacy_now = self.privacy;
        let privacy_weak = weak.clone();
        let privacy = Button::new("yt-info-privacy").outline().small().label(privacy_now.label()).dropdown_caret(true).dropdown_menu(
            move |mut menu, _, _| {
                for p in Privacy::ALL {
                    let weak = privacy_weak.clone();
                    menu = menu.item(PopupMenuItem::new(p.label()).checked(p == privacy_now).on_click(move |_, _, cx| {
                        weak.update(cx, |this, cx| {
                            this.privacy = p;
                            cx.notify();
                        })
                        .ok();
                    }));
                }
                menu
            },
        );
        let title_len = self.title.read(cx).value().trim().chars().count();
        let tags_len = info::tags_length(&info::parse_tags(&self.tags.read(cx).value()));
        v_flex()
            .gap_4()
            .p_3()
            .child(v_flex().gap_1p5().child(label(tr("DIRECTO", "LIVE STREAM"), cx)).child(h_flex().child(picker)))
            .child(
                v_flex()
                    .gap_1p5()
                    .child(h_flex().justify_between().child(label(tr("TÍTULO", "TITLE"), cx)).child(counter(title_len, info::TITLE_MAX, cx)))
                    .child(Input::new(&self.title).small()),
            )
            .child(v_flex().gap_1p5().child(label(tr("DESCRIPCIÓN", "DESCRIPTION"), cx)).child(Textarea::new(&self.description).small()))
            .child(v_flex().gap_1p5().child(label(tr("CATEGORÍA", "CATEGORY"), cx)).child(h_flex().child(category)))
            .child(
                v_flex()
                    .gap_1p5()
                    .child(h_flex().justify_between().child(label(tr("ETIQUETAS", "TAGS"), cx)).child(counter(tags_len, info::TAGS_MAX, cx)))
                    .child(Input::new(&self.tags).small())
                    .child(div().text_xs().text_color(muted).child(tr("Separadas por comas.", "Comma-separated."))),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(label(tr("PRIVACIDAD", "PRIVACY"), cx))
                    .child(h_flex().child(privacy))
                    .child(div().text_xs().text_color(muted).child(tr(
                        "La miniatura, la audiencia y la monetización se cambian en YouTube Studio.",
                        "The thumbnail, audience and monetization are changed in YouTube Studio.",
                    ))),
            )
    }
}

impl Render for YouTubeInfo {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.youtube.read(cx).client().is_none() {
            return notice(tr("La sesión de YouTube ha caducado: vuelve a conectarla en Ajustes → Emisión.", "The YouTube session has expired: reconnect it in Settings → Stream."), cx);
        }
        self.ensure_loaded(window, cx);
        let body = self.body(cx).when_some(self.error.clone(), |el, e| el.child(error_box(e, cx)));
        let weak = cx.entity().downgrade();
        let reload_weak = weak.clone();
        let picked = self.loaded.as_ref().map(|l| l.id.clone());
        let footer = footer(
            "yt-info",
            self.busy,
            self.loaded.is_some(),
            move |_, window, cx| {
                let picked = picked.clone();
                reload_weak.update(cx, |this, cx| this.reload(picked, window, cx)).ok();
            },
            move |_, window, cx| {
                weak.update(cx, |this, cx| this.save(window, cx)).ok();
            },
            cx,
        );
        scrolling(body, footer)
    }
}

// =====================================================================
// Kick
// =====================================================================

pub struct KickInfo {
    kick: Entity<Kick>,
    title: Entity<InputState>,
    category: Entity<InputState>,
    tags: Entity<InputState>,
    /// Categoría elegida de los resultados (la del canal al cargar).
    category_pick: Option<kick_api::Category>,
    results: Vec<kick_api::Category>,
    searching: bool,
    search_seq: u64,
    loaded_revision: u64,
    form_error: Option<String>,
    _subs: Vec<Subscription>,
}

impl KickInfo {
    pub fn new(kick: Entity<Kick>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let title = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Título del directo", "Stream title")));
        let category = cx.new(|cx| InputState::new(window, cx).placeholder(tr("Busca una categoría", "Search for a category")));
        let tags = cx.new(|cx| InputState::new(window, cx).placeholder(tr("rust, español", "rust, english")));
        let _subs = vec![
            cx.subscribe(&title, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&tags, |_, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&category, window, |this: &mut Self, _, ev: &InputEvent, window, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.category_changed(window, cx);
                }
            }),
            cx.observe_in(&kick, window, |this: &mut Self, _, window, cx| {
                this.sync(window, cx);
                cx.notify();
            }),
        ];
        let mut this = Self {
            kick,
            title,
            category,
            tags,
            category_pick: None,
            results: Vec::new(),
            searching: false,
            search_seq: 0,
            loaded_revision: 0,
            form_error: None,
            _subs,
        };
        this.sync(window, cx);
        this
    }

    /// Rellena el formulario cuando llega el canal.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let k = self.kick.read(cx);
        if k.revision == self.loaded_revision {
            return;
        }
        self.loaded_revision = k.revision;
        let Some(channel) = k.channel.clone() else { return };
        self.category_pick = channel.category.clone();
        let category = channel.category.map(|c| c.name).unwrap_or_default();
        self.title.update(cx, |s, cx| s.set_value(channel.title, window, cx));
        self.category.update(cx, |s, cx| s.set_value(category, window, cx));
        self.tags.update(cx, |s, cx| s.set_value(channel.tags.join(", "), window, cx));
        self.results.clear();
        self.searching = false;
        self.form_error = None;
    }

    fn category_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let query = self.category.read(cx).value().trim().to_string();
        if self.category_pick.as_ref().is_some_and(|c| c.name == query) {
            return;
        }
        self.category_pick = None;
        self.search_seq += 1;
        let seq = self.search_seq;
        self.searching = query.chars().count() >= 2;
        if !self.searching {
            self.results.clear();
            cx.notify();
            return;
        }
        let kick = self.kick.clone();
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(300)).await;
            let search = this
                .update(cx, |this, cx| if this.search_seq == seq { kick.read(cx).search_categories(query) } else { None })
                .ok()
                .flatten();
            let Some(search) = search else { return };
            let result = search.await;
            this.update(cx, |this, cx| {
                if this.search_seq != seq {
                    return;
                }
                this.searching = false;
                this.results = result.unwrap_or_else(|e| {
                    log::warn!("Kick: búsqueda de categorías: {e:#}");
                    Vec::new()
                });
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn pick(&mut self, category: kick_api::Category, window: &mut Window, cx: &mut Context<Self>) {
        self.search_seq += 1;
        self.searching = false;
        self.results.clear();
        let name = category.name.clone();
        self.category_pick = Some(category);
        self.category.update(cx, |s, cx| s.set_value(name, window, cx));
        cx.notify();
    }

    fn form(&self, cx: &App) -> Result<(kick_api::StreamInfo, Option<kick_api::Category>), String> {
        let category_text = self.category.read(cx).value().trim().to_string();
        let current = self.kick.read(cx).channel.as_ref().and_then(|c| c.category.clone());
        let category_id = match &self.category_pick {
            // Sólo se manda si cambia.
            Some(c) if current.as_ref().map(|k| k.id) != Some(c.id) => Some(c.id),
            Some(_) => None,
            None if category_text.is_empty() => None,
            None => return Err(tr("Elige la categoría de la lista de resultados", "Choose the category from the results list").into()),
        };
        let info = kick_api::StreamInfo {
            title: self.title.read(cx).value().trim().to_string(),
            category_id,
            tags: kick_api::parse_tags(&self.tags.read(cx).value()),
        };
        kick_api::validate(&info)?;
        Ok((info, self.category_pick.clone().filter(|_| category_id.is_some())))
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        match self.form(cx) {
            Ok((info, category)) => {
                self.form_error = None;
                self.kick.update(cx, |k, cx| k.save(info, category, cx));
            }
            Err(e) => self.form_error = Some(e),
        }
        cx.notify();
    }
}

impl Render for KickInfo {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let k = self.kick.read(cx);
        if k.client().is_none() {
            return notice(tr("La sesión de Kick ha caducado: vuelve a conectarla en Ajustes → Emisión.", "The Kick session has expired: reconnect it in Settings → Stream."), cx);
        }
        let (busy, loaded, live) = (k.busy, k.channel.is_some(), k.channel.as_ref().is_some_and(|c| c.live));
        let error = self.form_error.clone().or_else(|| k.error.clone());
        let theme = cx.theme().clone();
        let muted = theme.muted_foreground;
        let tags_count = kick_api::parse_tags(&self.tags.read(cx).value()).len();
        let results = self.results.iter().enumerate().map(|(ix, category)| {
            let category = category.clone();
            div()
                .id(("kick-category", ix))
                .px_2()
                .py_1p5()
                .rounded(theme.radius)
                .text_sm()
                .cursor_pointer()
                .hover(|s| s.bg(palette::row_hover()))
                .child(category.name.clone())
                .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| this.pick(category.clone(), window, cx)))
        });
        let no_results =
            !self.searching && self.results.is_empty() && self.category_pick.is_none() && self.category.read(cx).value().trim().chars().count() >= 2;
        let body = v_flex()
            .gap_4()
            .p_3()
            .when(!loaded && busy, |el| el.child(div().text_sm().text_color(muted).child(tr("Leyendo tu canal…", "Reading your channel…"))))
            .when(live, |el| {
                el.child(div().text_xs().text_color(muted).child(tr("Estás en directo: los cambios se ven al momento.", "You're live: changes show right away.")))
            })
            .child(v_flex().gap_1p5().child(label(tr("TÍTULO", "TITLE"), cx)).child(Input::new(&self.title).small()))
            .child(
                v_flex()
                    .gap_1p5()
                    .child(label(tr("CATEGORÍA", "CATEGORY"), cx))
                    .child(Input::new(&self.category).small().prefix(lucide("search").small().text_color(muted)))
                    .when(self.searching, |el| el.child(div().text_xs().text_color(muted).child(tr("Buscando…", "Searching…"))))
                    .when(no_results, |el| el.child(div().text_xs().text_color(muted).child(tr("Sin resultados", "No results"))))
                    .when(!self.results.is_empty(), |el| {
                        el.child(v_flex().p_1().rounded(theme.radius).border_1().border_color(theme.border).bg(theme.popover).children(results))
                    }),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(h_flex().justify_between().child(label(tr("ETIQUETAS", "TAGS"), cx)).child(counter(tags_count, kick_api::TAGS_MAX, cx)))
                    .child(Input::new(&self.tags).small())
                    .child(div().text_xs().text_color(muted).child(tr("Separadas por comas, hasta 10.", "Comma-separated, up to 10."))),
            )
            .child(
                v_flex()
                    .gap_1p5()
                    .child(label(tr("IDIOMA Y CONTENIDO PARA ADULTOS", "LANGUAGE AND MATURE CONTENT"), cx))
                    .child(div().text_xs().text_color(muted).child(tr(
                        "Kick no deja cambiarlos desde aplicaciones externas: se editan en su panel.",
                        "Kick doesn't let external apps change them: edit them in its dashboard.",
                    )))
                    .child(
                        h_flex().child(
                            Button::new("kick-dashboard")
                                .outline()
                                .small()
                                .icon(lucide("external-link"))
                                .label(tr("Abrir el panel de Kick", "Open the Kick dashboard"))
                                .on_click(|_, _, cx| cx.open_url("https://dashboard.kick.com/stream")),
                        ),
                    ),
            )
            .when_some(error, |el, e| el.child(error_box(e, cx)));
        let kick = self.kick.clone();
        let footer = footer(
            "kick-info",
            busy,
            loaded,
            move |_, _, cx| kick.update(cx, |k, cx| k.load_channel(cx)),
            cx.listener(|this, _: &ClickEvent, _, cx| this.save(cx)),
            cx,
        );
        scrolling(body, footer)
    }
}

#[cfg(test)]
impl KickInfo {
    pub(super) fn title_input(&self) -> Entity<InputState> {
        self.title.clone()
    }

    pub(super) fn form_for_test(&self, cx: &App) -> Result<(kick_api::StreamInfo, Option<kick_api::Category>), String> {
        self.form(cx)
    }
}
