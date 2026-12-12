//! Ventana de ajustes: destinos de emisión, codificador, vídeo, audio y grabación.

use super::main_view::{MainView, on};
use super::twitch::lucide;
use super::{AppIcon, palette};
use crate::i18n::tr;
use crate::config::{
    AUDIO_BITRATES, Canvas, Destination, EncoderKind, FRAME_RATES, H264Profile, MouseAction, Platform, RESOLUTIONS,
    RateControl,
    KickClient, RecordCodec, RecordQuality, VERTICAL_RESOLUTIONS, YouTubeClient,
};
use crate::engine::devices::{self, DeviceInfo};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;

struct DestInputs {
    id: u64,
    name: Entity<InputState>,
    server: Entity<InputState>,
    key: Entity<InputState>,
}

pub struct SettingsView {
    main: Entity<MainView>,
    tab: usize,
    /// Destino desplegado en Emisión (sólo uno a la vez).
    expanded: Option<u64>,
    dests: Vec<DestInputs>,
    bitrate: Entity<InputState>,
    vertical_bitrate: Entity<InputState>,
    record_dir: Entity<InputState>,
    /// Las GPU del equipo, para elegir con cuál componer.
    gpus: Vec<String>,
    /// Moderadores de confianza para los avisos del chat, separados por comas.
    alert_moderators: Entity<InputState>,
    /// Cliente OAuth de YouTube: Client ID y secreto.
    youtube_client: [Entity<InputState>; 2],
    /// App de Kick: Client ID y secreto.
    kick_client: [Entity<InputState>; 2],
    /// Idioma de los textos de ejemplo de los campos (se puede cambiar con Ajustes abierto).
    english: bool,
    _subs: Vec<Subscription>,
}

pub fn open(m: &mut MainView, window: &mut Window, cx: &mut Context<MainView>) {
    open_tab(m, 0, window, cx);
}

pub fn open_tab(m: &mut MainView, tab: usize, window: &mut Window, cx: &mut Context<MainView>) {
    open_with(m, tab, None, window, cx);
}

/// Abre Ajustes → Emisión con el destino `id` desplegado (para ponerle la clave).
pub fn open_destination(m: &mut MainView, id: u64, window: &mut Window, cx: &mut Context<MainView>) {
    open_with(m, 0, Some(id), window, cx);
}

fn open_with(m: &mut MainView, tab: usize, expanded: Option<u64>, window: &mut Window, cx: &mut Context<MainView>) {
    if window.has_active_dialog(cx) {
        return;
    }
    let main = cx.entity();
    let config = m.config.clone();
    let twitch = m.twitch.clone();
    let youtube = m.youtube.clone();
    let kick = m.kick.clone();
    let live = m.live_signal.clone();
    let view = cx.new(|cx| {
        let mut view = SettingsView::new(main, twitch, youtube, kick, live, &config, window, cx);
        view.tab = tab.min(SECTIONS - 1);
        view.expanded = expanded;
        view
    });
    // La capa del diálogo se reconstruye con cada frame de la ventana (el preview
    // pinta 30-60 por segundo): barra lateral y cuerpo van cacheados y sólo se rehacen al cambiar.
    let nav = cx.new(|cx| SettingsNav { _sub: cx.observe(&view, |_, _, cx| cx.notify()), view: view.clone() });
    window.open_dialog(cx, move |dialog, window, _| {
        // Alto fijo (lo que no cabe se desplaza): al cambiar de sección el diálogo no salta.
        let height = (window.viewport_size().height - px(80.)).min(px(DIALOG_HEIGHT)).max(px(360.));
        dialog.w(px(DIALOG_WIDTH)).p_0().child(
            h_flex()
                .h(height)
                .child(AnyView::from(nav.clone()).cached(StyleRefinement::default().flex_none().w(px(NAV_WIDTH)).h_full()))
                .child(AnyView::from(view.clone()).cached(StyleRefinement::default().flex_1().min_w_0().h_full())),
        )
    });
}

const SECTIONS: usize = 6;
const DIALOG_WIDTH: f32 = 880.;
const DIALOG_HEIGHT: f32 = 640.;
const NAV_WIDTH: f32 = 208.;

/// Secciones de Ajustes, en el idioma actual y en el orden de la barra lateral
/// (`open_tab` recibe su índice).
fn tabs() -> [&'static str; SECTIONS] {
    [
        tr("Emisión", "Stream"),
        tr("Salida", "Output"),
        tr("Vídeo", "Video"),
        tr("Audio", "Audio"),
        tr("Grabación", "Recording"),
        tr("General", "General"),
    ]
}

/// Lo que se ajusta en cada sección, bajo su título.
fn section_lead(ix: usize) -> &'static str {
    match ix {
        0 => tr("Adónde va el directo y con qué clave.", "Where your stream goes, and with which key."),
        1 => tr("Cómo se codifican el vídeo y el audio de la emisión.", "How the stream's video and audio are encoded."),
        2 => tr("Resolución, fotogramas y lienzo vertical.", "Resolution, frame rate and the vertical canvas."),
        3 => tr("Micrófono y sonido del PC.", "Microphone and PC sound."),
        4 => tr("Dónde y con qué calidad se guardan las grabaciones.", "Where recordings go, and at what quality."),
        _ => tr(
            "Idioma, actualizaciones, escenas automáticas, atajos de teclado y botones del ratón.",
            "Language, updates, automatic scenes, keyboard shortcuts and mouse buttons.",
        ),
    }
}

fn section_icon(ix: usize) -> Icon {
    match ix {
        0 => AppIcon::Radio.icon(),
        1 => lucide("settings-2"),
        2 => AppIcon::Monitor.icon(),
        3 => AppIcon::Volume.icon(),
        4 => AppIcon::Record.icon(),
        _ => lucide("settings"),
    }
}

/// Barra lateral de Ajustes (cacheada aparte del cuerpo).
struct SettingsNav {
    view: Entity<SettingsView>,
    _sub: Subscription,
}

impl Render for SettingsNav {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = self.view.read(cx);
        let selected = view.tab;
        let active = view.main.read(cx).config.destinations.iter().filter(|d| d.enabled).count();
        let theme = cx.theme();
        // El diálogo tiene las esquinas redondeadas y un borde de 1 px: el fondo las sigue.
        let radius = theme.radius_lg - px(1.);
        v_flex()
            .size_full()
            .px_3()
            .pt_5()
            .pb_4()
            .gap_0p5()
            .bg(theme.title_bar)
            .border_r_1()
            .border_color(theme.border)
            .rounded_tl(radius)
            .rounded_bl(radius)
            .child(div().px_2().pb_4().text_lg().font_semibold().child(tr("Ajustes", "Settings")))
            .children((0..SECTIONS).map(|ix| {
                let on = ix == selected;
                let view = self.view.clone();
                h_flex()
                    .id(("settings-section", ix))
                    .debug_selector(move || format!("settings-section-{ix}"))
                    .h(px(34.))
                    .px_2p5()
                    .gap_2p5()
                    .rounded(theme.radius)
                    .text_sm()
                    .cursor_pointer()
                    .map(|el| {
                        if on {
                            el.bg(palette::row_selected()).text_color(theme.foreground).font_medium()
                        } else {
                            el.text_color(theme.muted_foreground).hover(|s| s.bg(palette::row_hover()).text_color(theme.foreground))
                        }
                    })
                    .child(section_icon(ix).size(px(16.)).text_color(if on { palette::accent() } else { theme.muted_foreground }))
                    .child(div().flex_1().child(tabs()[ix]))
                    // Destinos activos: se ve de un vistazo adónde saldría el directo.
                    .when(ix == 0 && active > 0, |el| {
                        el.child(
                            div()
                                .px_1p5()
                                .rounded_full()
                                .bg(palette::ok().opacity(0.14))
                                .text_xs()
                                .font_medium()
                                .text_color(palette::ok())
                                .child(active.to_string()),
                        )
                    })
                    .on_click(move |_, _, cx| view.update(cx, |this, cx| this.set_tab(ix, cx)))
            }))
            .child(div().flex_1())
            .child(div().px_2().text_xs().text_color(theme.muted_foreground).child(concat!("KebiLive ", env!("CARGO_PKG_VERSION"))))
    }
}

impl SettingsView {
    fn new(
        main: Entity<MainView>,
        twitch: Entity<super::twitch::Twitch>,
        youtube: Entity<super::youtube::YouTube>,
        kick: Entity<super::kick::Kick>,
        live: Entity<super::main_view::Ticker>,
        config: &crate::config::Config,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let mut subs = vec![
            // Al conectar Twitch la clave cambia fuera de este formulario: se refleja aquí.
            cx.observe_in(&main, window, |this: &mut Self, main, window, cx| {
                this.sync_dest_inputs(&main, window, cx);
                this.sync_placeholders(window, cx);
                cx.notify();
            }),
            cx.observe(&twitch, |_, _, cx| cx.notify()),
            cx.observe(&youtube, |_, _, cx| cx.notify()),
            cx.observe(&kick, |_, _, cx| cx.notify()),
            // Estado de Enhanced Broadcasting durante el directo.
            cx.observe(&live, |_, _, cx| cx.notify()),
            // Al cerrar Ajustes deja de esperar el botón del ratón o la
            // combinación de teclas que se iba a asignar.
            cx.on_release(|this: &mut Self, cx| {
                this.main.update(cx, |m, cx| {
                    if m.mouse_learning {
                        m.learn_mouse_button(false, cx);
                    }
                    if m.key_learning {
                        m.learn_key(false, cx);
                    }
                })
            }),
        ];
        let bitrate = cx.new(|cx| {
            InputState::new(window, cx).default_value(config.output.video_bitrate_kbps.to_string()).placeholder("6000")
        });
        subs.push(cx.subscribe(&bitrate, |this: &mut Self, state, ev: &InputEvent, cx| {
            if !matches!(ev, InputEvent::Change) {
                return;
            }
            if let Ok(kbps) = state.read(cx).value().trim().parse::<u32>() {
                if (200..=100_000).contains(&kbps) {
                    this.main.update(cx, |m, cx| {
                        m.config.output.video_bitrate_kbps = kbps;
                        m.settings_changed(cx);
                    });
                }
            }
        }));
        let vertical_bitrate = cx.new(|cx| {
            InputState::new(window, cx).default_value(config.vertical.bitrate_kbps.to_string()).placeholder("6000")
        });
        subs.push(cx.subscribe(&vertical_bitrate, |this: &mut Self, state, ev: &InputEvent, cx| {
            if !matches!(ev, InputEvent::Change) {
                return;
            }
            if let Ok(kbps) = state.read(cx).value().trim().parse::<u32>()
                && (200..=100_000).contains(&kbps)
            {
                this.main.update(cx, |m, cx| {
                    m.config.vertical.bitrate_kbps = kbps;
                    m.settings_changed(cx);
                });
            }
        }));
        let record_dir = cx.new(|cx| InputState::new(window, cx).default_value(config.output.record_dir.clone()));
        subs.push(cx.subscribe(&record_dir, |this: &mut Self, state, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let dir = state.read(cx).value().trim().to_string();
                if !dir.is_empty() {
                    this.main.update(cx, |m, cx| {
                        m.config.output.record_dir = dir;
                        m.settings_changed(cx);
                    });
                }
            }
        }));
        let alert_moderators = cx.new(|cx| {
            InputState::new(window, cx)
                .default_value(config.ui.alert_moderators.join(", "))
                .placeholder(tr("nombre1, nombre2", "name1, name2"))
        });
        subs.push(cx.subscribe(&alert_moderators, |this: &mut Self, state, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let names = parse_names(&state.read(cx).value());
                this.main.update(cx, |m, cx| {
                    if m.config.ui.alert_moderators != names {
                        m.config.ui.alert_moderators = names;
                        m.settings_changed(cx);
                    }
                });
            }
        }));
        let saved = &config.youtube_client;
        let set_id: fn(&mut YouTubeClient, String) = |c, v| c.id = v;
        let set_secret: fn(&mut YouTubeClient, String) = |c, v| c.secret = v;
        let [id_placeholder, secret_placeholder] = youtube_client_placeholders();
        let youtube_client = [
            (&saved.id, id_placeholder, false, set_id),
            (&saved.secret, secret_placeholder, true, set_secret),
        ]
        .map(|(value, placeholder, masked, set)| {
            let state =
                cx.new(|cx| InputState::new(window, cx).default_value(value.clone()).placeholder(placeholder).masked(masked));
            subs.push(cx.subscribe(&state, move |this: &mut Self, state, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let value = state.read(cx).value().trim().to_string();
                    this.main.update(cx, |m, cx| {
                        set(&mut m.config.youtube_client, value);
                        m.settings_changed(cx);
                    });
                }
            }));
            state
        });
        let saved = &config.kick_client;
        let set_id: fn(&mut KickClient, String) = |c, v| c.id = v;
        let set_secret: fn(&mut KickClient, String) = |c, v| c.secret = v;
        let [id_placeholder, secret_placeholder] = kick_client_placeholders();
        let kick_client = [
            (&saved.id, id_placeholder, false, set_id),
            (&saved.secret, secret_placeholder, true, set_secret),
        ]
        .map(|(value, placeholder, masked, set)| {
            let state =
                cx.new(|cx| InputState::new(window, cx).default_value(value.clone()).placeholder(placeholder).masked(masked));
            subs.push(cx.subscribe(&state, move |this: &mut Self, state, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    let value = state.read(cx).value().trim().to_string();
                    this.main.update(cx, |m, cx| {
                        set(&mut m.config.kick_client, value);
                        m.settings_changed(cx);
                    });
                }
            }));
            state
        });
        let mut this = Self {
            main,
            tab: 0,
            expanded: None,
            dests: Vec::new(),
            bitrate,
            vertical_bitrate,
            record_dir,
            alert_moderators,
            gpus: ::platform::d3d::adapters().into_iter().map(|a| a.name).collect(),
            youtube_client,
            kick_client,
            english: crate::i18n::is_english(),
            _subs: subs,
        };
        for dest in &config.destinations {
            this.add_dest_inputs(dest, window, cx);
        }
        this
    }

    fn add_dest_inputs(&mut self, dest: &Destination, window: &mut Window, cx: &mut Context<Self>) {
        let id = dest.id;
        let mut field = |value: &str,
                         placeholder: &'static str,
                         masked: bool,
                         set: fn(&mut Destination, String),
                         cx: &mut Context<Self>| {
            let state = cx.new(|cx| {
                InputState::new(window, cx).default_value(value.to_string()).placeholder(placeholder).masked(masked)
            });
            self._subs.push(cx.subscribe(&state, move |this: &mut Self, state, ev: &InputEvent, cx| {
                if !matches!(ev, InputEvent::Change) {
                    return;
                }
                let value = state.read(cx).value().trim().to_string();
                this.main.update(cx, |m, cx| {
                    if let Some(dest) = m.config.destinations.iter_mut().find(|d| d.id == id) {
                        set(dest, value);
                        // Un destino sin clave o servidor no puede quedar activo.
                        if !dest.is_configured() {
                            dest.enabled = false;
                        }
                        m.settings_changed(cx);
                    }
                });
            }));
            state
        };
        let [name_placeholder, server_placeholder, key_placeholder] = dest_placeholders();
        let name = field(&dest.name, name_placeholder, false, |d, v| d.name = if v.is_empty() { d.platform.label().into() } else { v }, cx);
        let server = field(&dest.server, server_placeholder, false, |d, v| d.server = v, cx);
        let key = field(&dest.key, key_placeholder, true, |d, v| d.key = v, cx);
        self.dests.push(DestInputs { id, name, server, key });
    }

    /// Pone en el idioma actual los textos de ejemplo de los campos.
    fn sync_placeholders(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let english = crate::i18n::is_english();
        if english == self.english {
            return;
        }
        self.english = english;
        let mut set = |input: &Entity<InputState>, text: &'static str| {
            input.update(cx, |s, cx| s.set_placeholder(text, window, cx));
        };
        for dest in &self.dests {
            for (input, text) in [&dest.name, &dest.server, &dest.key].into_iter().zip(dest_placeholders()) {
                set(input, text);
            }
        }
        for (input, text) in self.youtube_client.iter().zip(youtube_client_placeholders()) {
            set(input, text);
        }
        for (input, text) in self.kick_client.iter().zip(kick_client_placeholders()) {
            set(input, text);
        }
    }

    /// Crea los campos de destinos nuevos y actualiza las claves o servidores cambiados desde fuera.
    fn sync_dest_inputs(&mut self, main: &Entity<MainView>, window: &mut Window, cx: &mut Context<Self>) {
        // Se llama con cada cambio de la app: sólo se copia lo que hay que tocar.
        let (mut missing, mut updates) = (Vec::new(), Vec::new());
        for dest in &main.read(cx).config.destinations {
            match self.dests.iter().find(|d| d.id == dest.id) {
                None => missing.push(dest.clone()),
                Some(inputs) => {
                    if inputs.server.read(cx).value().trim() != dest.server {
                        updates.push((inputs.server.clone(), dest.server.clone()));
                    }
                    if inputs.key.read(cx).value().trim() != dest.key {
                        updates.push((inputs.key.clone(), dest.key.clone()));
                    }
                }
            }
        }
        for dest in &missing {
            self.add_dest_inputs(dest, window, cx);
        }
        for (input, value) in updates {
            input.update(cx, |s, cx| s.set_value(value, window, cx));
        }
    }

    fn set_tab(&mut self, tab: usize, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            cx.notify();
        }
    }

    /// Despliega el destino `id` o, si ya lo estaba, lo pliega.
    fn toggle_dest(&mut self, id: u64, cx: &mut Context<Self>) {
        self.expanded = if self.expanded == Some(id) { None } else { Some(id) };
        cx.notify();
    }

    fn add_vertical(&mut self, platform: Platform, window: &mut Window, cx: &mut Context<Self>) {
        let dest = self.main.update(cx, |m, cx| {
            let dest = m.config.add_vertical_destination(platform);
            m.settings_changed(cx);
            dest
        });
        self.add_dest_inputs(&dest, window, cx);
        // Recién añadido: desplegado, para ponerle la clave.
        self.expanded = Some(dest.id);
    }

    fn add_custom(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dest = Destination::new(Platform::Custom);
        self.add_dest_inputs(&dest, window, cx);
        self.expanded = Some(dest.id);
        self.main.update(cx, |m, cx| {
            m.config.destinations.push(dest);
            m.settings_changed(cx);
        });
    }

    fn remove_dest(&mut self, id: u64, cx: &mut Context<Self>) {
        self.dests.retain(|d| d.id != id);
        self.main.update(cx, |m, cx| {
            m.config.destinations.retain(|d| d.id != id);
            m.settings_changed(cx);
        });
    }
}

/// Textos de ejemplo de los campos de un destino: nombre, servidor y clave.
fn dest_placeholders() -> [&'static str; 3] {
    [tr("Nombre", "Name"), tr("rtmps://servidor/app", "rtmps://server/app"), tr("Clave de emisión", "Stream key")]
}

/// Textos de ejemplo de la app de Kick: Client ID y secreto.
fn kick_client_placeholders() -> [&'static str; 2] {
    ["Client ID", tr("Secreto del cliente", "Client secret")]
}

/// Textos de ejemplo del cliente OAuth de YouTube: Client ID y secreto.
fn youtube_client_placeholders() -> [&'static str; 2] {
    ["Client ID (….apps.googleusercontent.com)", tr("Secreto del cliente", "Client secret")]
}

/// Opciones del selector de micrófono: el predeterminado del sistema (con el
/// nombre del que es ahora), los conectados y, si el elegido no está conectado,
/// ese mismo marcado como tal para que se vea cuál era.
pub fn mic_choices(
    mics: &[DeviceInfo],
    default: Option<&DeviceInfo>,
    current: &Option<String>,
) -> Vec<(String, Option<String>)> {
    let default = match default {
        Some(d) => trf!("Predeterminado del sistema ({})", "System default ({})", d.name),
        None => tr("Predeterminado del sistema", "System default").into(),
    };
    let mut out = vec![(default, None)];
    out.extend(mics.iter().map(|d| (d.name.clone(), Some(d.id.clone()))));
    if !out.iter().any(|(_, id)| id == current) {
        let name = current
            .as_deref()
            .and_then(devices::name_from_unique_id)
            .unwrap_or_else(|| tr("Micrófono", "Microphone").into());
        out.push((trf!("{name} (no conectado)", "{name} (not connected)"), current.clone()));
    }
    out
}

/// Selector desplegable de una opción entre varias.
fn choice<T: Clone + PartialEq + 'static>(
    id: impl Into<ElementId>,
    main: &Entity<MainView>,
    options: Vec<(String, T)>,
    current: T,
    disabled: bool,
    apply: fn(&mut MainView, T, &mut Context<MainView>),
) -> AnyElement {
    let label = options.iter().find(|(_, v)| *v == current).map(|(l, _)| l.clone()).unwrap_or_else(|| "—".into());
    let button = Button::new(id).outline().small().label(label).dropdown_caret(true);
    if disabled {
        return button.disabled(true).into_any_element();
    }
    let weak = main.downgrade();
    button
        .dropdown_menu(move |mut menu, _, _| {
            for (label, value) in options.iter().cloned() {
                let weak = weak.clone();
                let checked = value == current;
                menu = menu.item(PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
                    weak.update(cx, |m, cx| apply(m, value.clone(), cx)).ok();
                }));
            }
            menu
        })
        .into_any_element()
}

/// Título de un grupo de ajustes, en mayúsculas sobre su tarjeta.
/// Nombres separados por comas o espacios, sin @ ni repetidos.
fn parse_names(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    for name in text.split([',', ' ', ';']).map(|n| n.trim().trim_start_matches('@').to_string()) {
        if !name.is_empty() && !names.iter().any(|n| n.eq_ignore_ascii_case(&name)) {
            names.push(name);
        }
    }
    names
}

fn group_title(title: &'static str, cx: &App) -> Div {
    div().px_1().text_xs().font_semibold().text_color(cx.theme().muted_foreground).child(title.to_uppercase())
}

/// Tarjeta con una fila por ajuste, separadas por una línea.
fn card(rows: impl IntoIterator<Item = AnyElement>, cx: &App) -> Div {
    let theme = cx.theme();
    v_flex().rounded(theme.radius_lg).border_1().border_color(theme.border).bg(palette::panel()).children(
        rows.into_iter()
            .enumerate()
            .map(|(i, row)| div().when(i > 0, |el| el.border_t_1().border_color(theme.border)).child(row)),
    )
}

/// Grupo de ajustes: su título y la tarjeta con sus filas.
fn group(title: &'static str, rows: impl IntoIterator<Item = AnyElement>, cx: &App) -> Div {
    v_flex().gap_2().child(group_title(title, cx)).child(card(rows, cx))
}

/// Fila de un ajuste: el nombre y su explicación a la izquierda, el control a la derecha.
fn row(label: impl Into<SharedString>, hint: Option<&'static str>, control: impl IntoElement, cx: &App) -> AnyElement {
    h_flex()
        .gap_6()
        .px_4()
        .py_3()
        .min_h(px(52.))
        .child(row_label(label, hint, cx).flex_1())
        .child(h_flex().flex_none().max_w(px(340.)).justify_end().child(control))
        .into_any_element()
}

/// Fila de un ajuste con un control ancho (una ruta, por ejemplo): va debajo del nombre.
fn row_stacked(label: impl Into<SharedString>, hint: Option<&'static str>, control: impl IntoElement, cx: &App) -> AnyElement {
    v_flex().gap_2p5().px_4().py_3().child(row_label(label, hint, cx)).child(control).into_any_element()
}

/// Como `row`, con una explicación que se arma al pintar.
fn row_owned_hint(label: impl Into<SharedString>, hint: String, control: impl IntoElement, cx: &App) -> AnyElement {
    let label = row_label(label, None, cx).child(div().text_xs().text_color(cx.theme().muted_foreground).child(hint));
    h_flex()
        .gap_6()
        .px_4()
        .py_3()
        .min_h(px(52.))
        .child(label.flex_1())
        .child(h_flex().flex_none().max_w(px(340.)).justify_end().child(control))
        .into_any_element()
}

fn row_label(label: impl Into<SharedString>, hint: Option<&'static str>, cx: &App) -> Div {
    v_flex()
        .min_w_0()
        .gap_0p5()
        .child(div().text_sm().child(label.into()))
        .when_some(hint, |el, hint| el.child(div().text_xs().text_color(cx.theme().muted_foreground).child(hint)))
}

/// Campo con su nombre encima, dentro de un destino desplegado.
fn labeled(label: &'static str, control: impl IntoElement, cx: &App) -> Div {
    v_flex()
        .gap_1p5()
        .child(div().text_xs().font_medium().text_color(cx.theme().muted_foreground).child(label))
        .child(control)
}

/// Nota bajo un grupo.
fn footnote(text: impl Into<SharedString>, cx: &App) -> Div {
    div().px_1().text_xs().text_color(cx.theme().muted_foreground).child(text.into())
}

/// Estado de un destino: listo, le falta la clave o está sin configurar.
fn dest_status(dest: &Destination, cx: &App) -> (&'static str, Hsla) {
    if dest.is_configured() {
        (tr("Listo", "Ready"), palette::ok())
    } else if dest.server.trim().is_empty() {
        (tr("Sin configurar", "Not set up"), cx.theme().muted_foreground)
    } else {
        (tr("Falta la clave", "Missing key"), palette::warn())
    }
}

/// Etiqueta pequeña de una opción activa en un destino (modo prueba, Enhanced Broadcasting).
fn tag(text: &'static str, color: Hsla) -> Div {
    div().px_1p5().py_0p5().rounded(px(4.)).bg(color.opacity(0.14)).text_xs().font_medium().text_color(color).child(text)
}

/// Lienzo que recibe un destino, con su icono.
fn canvas_chip(canvas: Canvas, cx: &App) -> Div {
    let muted = cx.theme().muted_foreground;
    let icon = match canvas {
        Canvas::Main => AppIcon::Monitor.icon(),
        Canvas::Vertical => AppIcon::Smartphone.icon(),
    };
    h_flex()
        .flex_none()
        .gap_1()
        .px_1p5()
        .py_0p5()
        .rounded(px(4.))
        .bg(cx.theme().muted)
        .text_xs()
        .text_color(muted)
        .child(icon.size(px(12.)).text_color(muted))
        .child(canvas.label())
}

#[derive(Clone, Copy)]
enum TwitchOption {
    Enhanced,
    DualFormat,
    TestMode,
}

/// Cambia una opción de Twitch del destino `id`.
fn set_twitch(main: &Entity<MainView>, id: u64, option: TwitchOption) -> impl Fn(&bool, &mut Window, &mut App) + 'static {
    on(main, move |m: &mut MainView, on: &bool, _, cx| {
        if let Some(d) = m.config.destinations.iter_mut().find(|d| d.id == id) {
            match option {
                TwitchOption::Enhanced => d.enhanced = *on,
                TwitchOption::DualFormat => d.enhanced_vertical = *on,
                TwitchOption::TestMode => d.bandwidth_test = *on,
            }
            m.settings_changed(cx);
        }
    })
}

/// Opciones propias de Twitch: Enhanced Broadcasting (con Dual Format y su
/// estado en directo) y el modo prueba.
fn twitch_block(ix: usize, dest: &Destination, main: &Entity<MainView>, m: &MainView, cx: &App) -> Div {
    use crate::engine::enhanced::EnhancedState;
    let theme = cx.theme();
    let main = main.clone();
    let id = dest.id;
    let vertical_on = m.config.vertical.enabled;
    let status = (dest.enhanced && m.stats.streaming).then(|| m.stats.enhanced.clone()).flatten().map(|state| match state {
        EnhancedState::Preparing => {
            (tr("Pidiendo las calidades a Twitch…", "Requesting qualities from Twitch…").to_string(), theme.muted_foreground)
        }
        EnhancedState::Active { summary, warning } => (
            match warning {
                Some(w) => trf!("En directo: {summary}. Aviso de Twitch: {w}", "Live: {summary}. Twitch warning: {w}"),
                None => trf!("En directo: {summary}", "Live: {summary}"),
            },
            palette::ok(),
        ),
        EnhancedState::Fallback(reason) => (
            trf!(
                "No disponible ({reason}). Twitch recibe la emisión normal.",
                "Unavailable ({reason}). Twitch gets the regular stream."
            ),
            palette::warn(),
        ),
    });
    let hint = |text: &'static str| div().text_xs().text_color(theme.muted_foreground).child(text);
    v_flex()
        .gap_1p5()
        .pt_1()
        .child(
            h_flex()
                .gap_2()
                .child(div().flex_1().text_sm().child("Enhanced Broadcasting"))
                .child(Switch::new(("enhanced", ix)).small().checked(dest.enhanced).on_change(set_twitch(&main, id, TwitchOption::Enhanced))),
        )
        .child(hint(tr(
            "KebiLive codifica aquí las calidades que pide Twitch (con el codificador de la tarjeta gráfica, sin CPU) y las envía juntas: \
             tus espectadores eligen calidad sin depender de la transcodificación de Twitch.",
            "KebiLive encodes the qualities Twitch asks for here (on the graphics card's encoder, no CPU) and sends them \
             together: your viewers pick a quality without relying on Twitch transcoding.",
        )))
        .when(dest.enhanced, |el| {
            el.child(
                h_flex()
                    .gap_2()
                    .pt_1()
                    .child(div().flex_1().text_sm().child(tr("Dual Format: también en vertical", "Dual Format: vertical too")))
                    .child(
                        Switch::new(("enhanced-vertical", ix))
                            .small()
                            .checked(dest.enhanced_vertical && vertical_on)
                            .disabled(!vertical_on)
                            .on_change(set_twitch(&main, id, TwitchOption::DualFormat)),
                    ),
            )
            .child(hint(if vertical_on {
                tr(
                    "Envía también el lienzo vertical: Twitch lo muestra a quien ve el directo en el móvil.",
                    "Also sends the vertical canvas: Twitch shows it to viewers watching on mobile.",
                )
            } else {
                tr(
                    "Activa el lienzo vertical en Ajustes → Vídeo para enviarlo también.",
                    "Turn on the vertical canvas in Settings → Video to send it too.",
                )
            }))
        })
        .when(dest.enhanced && vertical_on && dest.canvas == Canvas::Vertical, |el| {
            el.child(hint(tr(
                "Sólo funciona con Twitch en el lienzo principal; en el vertical emite como siempre.",
                "Only works with Twitch on the main canvas; on the vertical one it streams as usual.",
            )))
        })
        .when(dest.enhanced && m.engine.is_streaming() && status.is_none(), |el| {
            el.child(hint(tr("Se aplicará en la próxima emisión.", "Applies from the next stream.")))
        })
        .when_some(status, |el, (text, color)| el.child(div().text_xs().text_color(color).child(text)))
        .child(
            h_flex()
                .gap_2()
                .pt_2()
                .child(div().flex_1().text_sm().child(tr("Modo prueba: no sale en directo", "Test mode: doesn't go live")))
                .child(
                    Switch::new(("twitch-test", ix))
                        .small()
                        .checked(dest.bandwidth_test)
                        .on_change(set_twitch(&main, id, TwitchOption::TestMode)),
                ),
        )
        .child(hint(tr(
            "Twitch recibe la emisión pero no la publica ni avisa a tus seguidores (bandwidthtest). \
             Sirve para probar la conexión y Enhanced Broadcasting.",
            "Twitch receives the stream but doesn't publish it or notify your followers (bandwidthtest). \
             Useful for testing the connection and Enhanced Broadcasting.",
        )))
        .when(dest.bandwidth_test, |el| {
            el.child(
                h_flex().child(
                    Button::new(("twitch-inspector", ix))
                        .xsmall()
                        .ghost()
                        .icon(IconName::ExternalLink)
                        .label(tr("Ver la prueba en Twitch Inspector", "View the test in Twitch Inspector"))
                        .on_click(|_, _, cx| cx.open_url("https://inspector.twitch.tv")),
                ),
            )
        })
}

fn notice(text: &'static str, cx: &App) -> Div {
    h_flex()
        .gap_2()
        .px_3()
        .py_2p5()
        .rounded(cx.theme().radius_lg)
        .border_1()
        .border_color(palette::warn().opacity(0.25))
        .bg(palette::warn().opacity(0.08))
        .text_color(palette::warn())
        .text_xs()
        .child(Icon::new(IconName::TriangleAlert).size(px(14.)).flex_none())
        .child(div().flex_1().child(text))
}

impl SettingsView {
    fn stream_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = self.main.clone();
        let m = main.read(cx);
        let auto_reconnect = m.config.output.auto_reconnect;
        let dests: Vec<Destination> = m.config.destinations.clone();
        let first_youtube = m.config.primary_destination(Platform::YouTube).map(|d| d.id);
        let has_youtube_vertical = dests.iter().any(|d| d.platform == Platform::YouTube && Some(d.id) != first_youtube);
        let active = dests.iter().filter(|d| d.enabled).count();
        let last = dests.len().saturating_sub(1);
        let rows: Vec<AnyElement> =
            dests.iter().enumerate().filter_map(|(ix, dest)| self.dest_row(ix, ix == 0, ix == last, dest, cx)).collect();
        let add_custom = Button::new("add-custom")
            .outline()
            .small()
            .icon(IconName::Plus)
            .label(tr("Añadir RTMP personalizado", "Add custom RTMP"))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.add_custom(window, cx)));
        let add_youtube_vertical = Button::new("add-youtube-vertical")
            .outline()
            .small()
            .icon(IconName::Plus)
            .label(tr("Añadir YouTube vertical", "Add YouTube vertical"))
            .tooltip(tr(
                "Un segundo directo en YouTube, con otra clave, que recibe el lienzo vertical",
                "A second YouTube stream, with its own key, that gets the vertical canvas",
            ))
            .on_click(cx.listener(|this, _: &ClickEvent, window, cx| this.add_vertical(Platform::YouTube, window, cx)));
        let cx: &App = cx;
        v_flex()
            .gap_6()
            .child(
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .child(group_title(tr("Destinos", "Destinations"), cx))
                            .child(div().flex_1())
                            .child(footnote(trf!("{active} de {} activos", "{active} of {} on", dests.len()), cx)),
                    )
                    .child(card(rows, cx))
                    .child(h_flex().gap_2().pt_1().child(add_custom).when(!has_youtube_vertical, |el| el.child(add_youtube_vertical))),
            )
            .child(
                group(
                    tr("General", "General"),
                    [row(
                        tr("Reconexión automática", "Auto reconnect"),
                        Some(tr(
                            "Si un destino se cae, se reintenta sin detener los demás.",
                            "If a destination drops, it retries without stopping the others.",
                        )),
                        Switch::new("auto-reconnect").checked(auto_reconnect).on_change(on(&main, |m, on: &bool, _, cx| {
                            m.config.output.auto_reconnect = *on;
                            m.settings_changed(cx);
                        })),
                        cx,
                    )],
                    cx,
                )
                .child(footnote(
                    tr(
                        "Las claves se guardan sólo en este PC, en la carpeta de tu usuario.",
                        "Keys are stored only on this PC, in your user folder.",
                    ),
                    cx,
                )),
            )
            .child(group(
                tr("Chat", "Chat"),
                [row_stacked(
                    tr("Moderadores de confianza", "Trusted moderators"),
                    Some(tr(
                        "Si mencionan a tu cuenta (@tu_canal), el mensaje se destaca y queda fijado sobre el chat.",
                        "If they mention your account (@your_channel), the message is highlighted and pinned above the chat.",
                    )),
                    Input::new(&self.alert_moderators).small(),
                    cx,
                )],
                cx,
            ))
    }

    /// Fila de un destino: logo, nombre, lienzo, estado e interruptor. Al pulsarla
    /// se despliegan su cuenta, su servidor, su clave y sus opciones.
    fn dest_row(&self, ix: usize, first: bool, last: bool, dest: &Destination, cx: &mut Context<Self>) -> Option<AnyElement> {
        let inputs = self.dests.iter().find(|d| d.id == dest.id)?;
        let id = dest.id;
        let expanded = self.expanded == Some(id);
        let configured = dest.is_configured();
        let toggle = cx.listener(move |this, _: &ClickEvent, _, cx| this.toggle_dest(id, cx));
        let switch_changed = cx.listener(move |this, on: &bool, window, cx| {
            if configured {
                this.main.update(cx, |m, cx| m.set_destination_enabled(id, *on, window, cx));
            } else {
                // Sin clave no se puede activar: se despliega para ponérsela.
                this.expanded = Some(id);
                cx.notify();
            }
        });
        let remove = cx.listener(move |this, _: &ClickEvent, _, cx| this.remove_dest(id, cx));
        let cx: &App = cx;
        let main = self.main.clone();
        let m = main.read(cx);
        let theme = cx.theme();
        let muted = theme.muted_foreground;
        let custom = dest.platform == Platform::Custom;
        // Las cuentas se vinculan al destino principal de su plataforma.
        let primary = m.config.primary_destination(dest.platform).map(|d| d.id) == Some(id);
        let linked = primary && dest.platform == Platform::Twitch;
        let linked_youtube = primary && dest.platform == Platform::YouTube;
        let linked_kick = primary && dest.platform == Platform::Kick;
        // Señal extra de una plataforma (p. ej. YouTube vertical): con nombre propio y se puede borrar.
        let extra = !custom && !primary;
        let named = custom || extra;
        let twitch_options = dest.platform == Platform::Twitch && !extra;
        // En YouTube la clave elige el directo programado: se puede cambiar siempre.
        let key_from_account = linked && m.config.twitch.is_some();
        let vertical_on = m.config.vertical.enabled;
        let twitch = m.twitch.clone();
        let youtube = m.youtube.clone();
        let kick = m.kick.clone();
        let account = if linked {
            twitch.read(cx).user.as_ref().map(|u| u.display_name.clone())
        } else if linked_youtube {
            youtube.read(cx).channel.as_ref().map(|c| c.title.clone())
        } else if linked_kick {
            kick.read(cx).slug.clone()
        } else {
            None
        };
        let title = if named { dest.name.clone() } else { dest.platform.label().to_string() };
        let (status, status_color) = dest_status(dest, cx);
        // Las esquinas de la tarjeta (radio menos su borde) recortan el fondo al pasar el ratón.
        let radius = theme.radius_lg - px(1.);
        let header = h_flex()
            .id(("settings-dest", ix))
            .debug_selector(move || format!("settings-dest-{ix}"))
            .h(px(56.))
            .px_4()
            .gap_3()
            .cursor_pointer()
            .hover(|s| s.bg(palette::row_hover()))
            .when(first, |el| el.rounded_tl(radius).rounded_tr(radius))
            .when(last && !expanded, |el| el.rounded_bl(radius).rounded_br(radius))
            .on_click(toggle)
            .child(super::platform_logo_sized(dest.platform, 20., muted))
            .child(
                v_flex()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .child(div().min_w_0().text_sm().font_medium().truncate().child(title))
                            .child(canvas_chip(dest.canvas, cx)),
                    )
                    .when_some(account, |el, name| {
                        el.child(div().text_xs().text_color(muted).truncate().child(trf!("Conectado como {name}", "Connected as {name}")))
                    }),
            )
            .child(div().flex_1())
            .when(twitch_options && dest.bandwidth_test, |el| el.child(tag(tr("Modo prueba", "Test mode"), palette::warn())))
            .when(twitch_options && dest.enhanced, |el| el.child(tag("Enhanced", palette::accent())))
            .child(
                h_flex()
                    .flex_none()
                    .gap_1p5()
                    .child(div().size(px(6.)).rounded_full().bg(status_color))
                    .child(div().text_xs().text_color(status_color).child(status)),
            )
            // El interruptor no despliega la fila.
            .child(
                div()
                    .debug_selector(move || format!("settings-dest-on-{ix}"))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(Switch::new(("settings-dest-on", ix)).small().checked(dest.enabled).on_change(switch_changed)),
            )
            .child(lucide(if expanded { "chevron-down" } else { "chevron-right" }).size(px(16.)).text_color(muted));
        let details = expanded.then(|| {
            v_flex()
                .gap_3()
                // Alineado con el nombre: margen, logo y hueco de la fila.
                .pl(px(48.))
                .pr_4()
                .pt_1()
                .pb_4()
                .when(linked, |el| el.child(super::twitch::settings_block(&twitch, &main, cx)))
                .when(linked_youtube && youtube.read(cx).asks_client(), |el| {
                    let [client_id, secret] = &self.youtube_client;
                    el.child(labeled(
                        tr("Cliente OAuth de YouTube", "YouTube OAuth client"),
                        v_flex()
                            .gap_2()
                            .child(div().debug_selector(|| "youtube-client-id".into()).child(Input::new(client_id).small()))
                            .child(Input::new(secret).small().mask_toggle()),
                        cx,
                    ))
                })
                .when(linked_youtube, |el| el.child(super::youtube::settings_block(&youtube, &main, cx)))
                .when(linked_kick && kick.read(cx).asks_client(), |el| {
                    let [client_id, secret] = &self.kick_client;
                    el.child(labeled(
                        tr("App de Kick", "Kick app"),
                        v_flex()
                            .gap_2()
                            .child(div().debug_selector(|| "kick-client-id".into()).child(Input::new(client_id).small()))
                            .child(Input::new(secret).small().mask_toggle()),
                        cx,
                    ))
                })
                .when(linked_kick, |el| el.child(super::kick::settings_block(&kick, &main, cx)))
                .when(named, |el| el.child(labeled(tr("Nombre", "Name"), Input::new(&inputs.name).small(), cx)))
                .child(labeled(tr("Servidor", "Server"), Input::new(&inputs.server).small(), cx))
                .when(!key_from_account, |el| {
                    el.child(labeled(tr("Clave de emisión", "Stream key"), Input::new(&inputs.key).small().mask_toggle(), cx))
                        .child(
                            h_flex()
                                .gap_1p5()
                                .text_xs()
                                .text_color(muted)
                                .child(lucide("info").size(px(12.)).flex_none().text_color(muted))
                                .child(dest.platform.hint()),
                        )
                })
                .when(vertical_on, |el| {
                    let current = dest.canvas;
                    let weak = main.downgrade();
                    el.child(labeled(
                        tr("Lienzo", "Canvas"),
                        h_flex().child(
                            Button::new(("settings-dest-canvas", ix))
                                .outline()
                                .small()
                                .label(current.label())
                                .dropdown_caret(true)
                                .dropdown_menu(move |mut menu, _, _| {
                                    for canvas in Canvas::ALL {
                                        let weak = weak.clone();
                                        menu = menu.item(PopupMenuItem::new(canvas.label()).checked(canvas == current).on_click(
                                            move |_, _, cx| {
                                                weak.update(cx, |m, cx| {
                                                    if let Some(d) = m.config.destinations.iter_mut().find(|d| d.id == id) {
                                                        d.canvas = canvas;
                                                        m.settings_changed(cx);
                                                    }
                                                })
                                                .ok();
                                            },
                                        ));
                                    }
                                    menu
                                }),
                        ),
                        cx,
                    ))
                })
                .when(dest.needs_vertical() && !vertical_on, |el| {
                    el.child(div().text_xs().text_color(muted).child(tr(
                        "Emite el lienzo vertical: al activar este destino se activa también el lienzo.",
                        "Streams the vertical canvas: turning on this destination turns on the canvas too.",
                    )))
                })
                .when(twitch_options, |el| {
                    el.child(div().pt_3().border_t_1().border_color(theme.border).child(twitch_block(ix, dest, &main, m, cx)))
                })
                .when(named, |el| {
                    el.child(
                        h_flex().justify_end().child(
                            Button::new(("settings-dest-del", ix))
                                .ghost()
                                .small()
                                .icon(IconName::Delete)
                                .label(tr("Eliminar destino", "Remove destination"))
                                .on_click(remove),
                        ),
                    )
                })
        });
        Some(v_flex().debug_selector(move || format!("settings-dest-block-{ix}")).child(header).children(details).into_any_element())
    }

    fn output_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = &self.main;
        let m = main.read(cx);
        let out = m.config.output.clone();
        let live = m.is_live();
        let cx: &App = cx;
        v_flex()
            .gap_6()
            .when(live, |el| {
                el.child(notice(
                    tr(
                        "Hay una emisión o grabación en curso: los cambios se aplicarán en la siguiente.",
                        "A stream or recording is in progress: changes will apply to the next one.",
                    ),
                    cx,
                ))
            })
            .child(group(
                tr("Vídeo", "Video"),
                [
                    row(
                        tr("Codificador", "Encoder"),
                        Some(tr(
                            "Hardware = mínimo uso de CPU. HEVC sólo en plataformas con Enhanced RTMP (YouTube).",
                            "Hardware = minimal CPU use. HEVC only on platforms with Enhanced RTMP (YouTube).",
                        )),
                        choice(
                            "encoder",
                            main,
                            EncoderKind::ALL.iter().map(|e| (e.label().to_string(), *e)).collect(),
                            out.encoder,
                            false,
                            |m, v, cx| {
                                m.config.output.encoder = v;
                                m.settings_changed(cx);
                            },
                        ),
                        cx,
                    ),
                    row(
                        tr("Control de bitrate", "Rate control"),
                        Some(tr("CBR es lo que piden las plataformas de directo.", "CBR is what streaming platforms ask for.")),
                        choice(
                            "rate-control",
                            main,
                            RateControl::ALL.iter().map(|e| (e.label().to_string(), *e)).collect(),
                            out.rate_control,
                            false,
                            |m, v, cx| {
                                m.config.output.rate_control = v;
                                m.settings_changed(cx);
                            },
                        ),
                        cx,
                    ),
                    row(
                        tr("Bitrate (kbps)", "Bitrate (kbps)"),
                        Some("1080p30: 4500–6000 · 1080p60: 6000–9000 · 720p30: 2500–4000"),
                        Input::new(&self.bitrate).small().w(px(120.)),
                        cx,
                    ),
                    row(
                        tr("Perfil H.264", "H.264 profile"),
                        out.encoder.is_hevc().then_some(tr("Sólo se aplica con H.264.", "Only applies to H.264.")),
                        choice(
                            "profile",
                            main,
                            H264Profile::ALL.iter().map(|e| (e.label().to_string(), *e)).collect(),
                            out.profile,
                            out.encoder.is_hevc(),
                            |m, v, cx| {
                                m.config.output.profile = v;
                                m.settings_changed(cx);
                            },
                        ),
                        cx,
                    ),
                    row(
                        tr("Intervalo de keyframes", "Keyframe interval"),
                        Some(tr(
                            "2 s es el valor recomendado por Twitch, YouTube y Kick.",
                            "2 s is the value Twitch, YouTube and Kick recommend.",
                        )),
                        choice(
                            "keyframe",
                            main,
                            (1..=4u32).map(|s| (format!("{s} s"), s)).collect(),
                            out.keyframe_interval_sec,
                            false,
                            |m, v, cx| {
                                m.config.output.keyframe_interval_sec = v;
                                m.settings_changed(cx);
                            },
                        ),
                        cx,
                    ),
                ],
                cx,
            ))
            .child(group(
                tr("Red", "Network"),
                [row(
                    tr("Bitrate dinámico", "Dynamic bitrate"),
                    Some(tr(
                        "Si un destino se satura, baja el bitrate de vídeo de su lienzo hasta que la red se recupera (y luego lo sube poco a poco).",
                        "If a destination gets congested, lowers its canvas's video bitrate until the network recovers (then raises it gradually).",
                    )),
                    Switch::new("dynamic-bitrate").checked(out.dynamic_bitrate).on_change(on(main, |m, on: &bool, _, cx| {
                        m.config.output.dynamic_bitrate = *on;
                        m.settings_changed(cx);
                    })),
                    cx,
                )],
                cx,
            ))
            .child(group(
                "Audio",
                [row(
                    tr("Bitrate de audio (AAC)", "Audio bitrate (AAC)"),
                    None,
                    choice(
                        "audio-bitrate",
                        main,
                        AUDIO_BITRATES.iter().map(|b| (format!("{b} kbps"), *b)).collect(),
                        out.audio_bitrate_kbps,
                        false,
                        |m, v, cx| {
                            m.config.output.audio_bitrate_kbps = v;
                            m.settings_changed(cx);
                        },
                    ),
                    cx,
                )],
                cx,
            ))
    }

    fn video_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = &self.main;
        let m = main.read(cx);
        let video = m.config.video.clone();
        let vertical = m.config.vertical.clone();
        let live = m.is_live();
        let cx: &App = cx;
        let mut vertical_resolutions: Vec<(String, (u32, u32))> =
            VERTICAL_RESOLUTIONS.iter().map(|(w, h, label)| (label.to_string(), (*w, *h))).collect();
        if !vertical_resolutions.iter().any(|(_, r)| *r == (vertical.width, vertical.height)) {
            vertical_resolutions.push((format!("{}×{}", vertical.width, vertical.height), (vertical.width, vertical.height)));
        }
        let mut resolutions: Vec<(String, (u32, u32))> =
            RESOLUTIONS.iter().map(|(w, h, label)| (label.to_string(), (*w, *h))).collect();
        if !resolutions.iter().any(|(_, r)| *r == (video.width, video.height)) {
            resolutions.push((format!("{}×{}", video.width, video.height), (video.width, video.height)));
        }
        let mut vertical_rows = vec![row(
            tr("Emitir también en vertical", "Also stream vertically"),
            Some(tr(
                "Un segundo lienzo, con sus propias posiciones, que se codifica aparte para TikTok, Instagram o Shorts mientras emites en horizontal. Elige qué destinos lo reciben en Emisión.",
                "A second canvas, with its own layout, encoded separately for TikTok, Instagram or Shorts while you stream in landscape. Choose which destinations get it in Stream.",
            )),
            Switch::new("vertical-enabled")
                .checked(vertical.enabled)
                .disabled(live)
                .on_change(on(main, |m, on: &bool, _, cx| m.set_vertical_enabled(*on, cx))),
            cx,
        )];
        if vertical.enabled {
            vertical_rows.push(row(
                tr("Resolución", "Resolution"),
                None,
                choice("vertical-resolution", main, vertical_resolutions, (vertical.width, vertical.height), live, |m, (w, h), cx| {
                    m.config.vertical.width = w;
                    m.config.vertical.height = h;
                    m.vertical_changed(cx);
                }),
                cx,
            ));
            vertical_rows.push(row(
                tr("Bitrate (kbps)", "Bitrate (kbps)"),
                Some(tr(
                    "Se suma al del lienzo principal: asegúrate de que tu subida aguanta los dos.",
                    "Adds to the main canvas bitrate: make sure your upload can handle both.",
                )),
                Input::new(&self.vertical_bitrate).small().w(px(120.)),
                cx,
            ));
        }
        v_flex()
            .gap_6()
            .when(live, |el| {
                el.child(notice(
                    tr(
                        "Detén la emisión y la grabación para cambiar la resolución o los fps.",
                        "Stop streaming and recording to change the resolution or fps.",
                    ),
                    cx,
                ))
            })
            .child(group(
                tr("Lienzo principal", "Main canvas"),
                [
                    row(
                        tr("Resolución", "Resolution"),
                        Some(tr(
                            "Es también la resolución de salida. Para TikTok o Instagram a la vez, activa el lienzo vertical.",
                            "It's also the output resolution. For TikTok or Instagram at the same time, turn on the vertical canvas.",
                        )),
                        choice("resolution", main, resolutions, (video.width, video.height), live, |m, (w, h), cx| {
                            m.config.video.width = w;
                            m.config.video.height = h;
                            m.video_changed(cx);
                        }),
                        cx,
                    ),
                    row(
                        tr("Fotogramas por segundo", "Frames per second"),
                        None,
                        choice(
                            "fps",
                            main,
                            FRAME_RATES.iter().map(|f| (format!("{f} fps"), *f)).collect(),
                            video.fps,
                            live,
                            |m, v, cx| {
                                m.config.video.fps = v;
                                m.video_changed(cx);
                            },
                        ),
                        cx,
                    ),
                ],
                cx,
            ))
            .child(group(tr("Lienzo vertical", "Vertical canvas"), vertical_rows, cx))
            .when_some(self.gpu_row(&video.gpu, cx), |el, row| el.child(group(tr("Tarjeta gráfica", "Graphics card"), [row], cx)))
            .child(group(
                tr("Vista previa", "Preview"),
                [row(
                    tr("Modo ahorro", "Eco mode"),
                    Some(tr(
                        "Limita el preview a 30 fps mientras no emites ni grabas.",
                        "Limits the preview to 30 fps while you're not streaming or recording.",
                    )),
                    Switch::new("eco").checked(video.eco_preview).on_change(on(main, |m, on: &bool, _, cx| {
                        m.config.video.eco_preview = *on;
                        m.video_changed(cx);
                    })),
                    cx,
                )],
                cx,
            ))
    }

    /// Con más de una GPU, cuál compone y captura. Se aplica al reiniciar.
    fn gpu_row(&self, chosen: &str, cx: &App) -> Option<AnyElement> {
        if self.gpus.len() < 2 && chosen.is_empty() {
            return None;
        }
        let mut options = vec![(tr("Automática (la de Windows)", "Automatic (Windows' choice)").to_string(), String::new())];
        options.extend(self.gpus.iter().map(|name| (name.clone(), name.clone())));
        if !chosen.is_empty() && !self.gpus.iter().any(|g| g == chosen) {
            options.push((trf!("{chosen} (no está)", "{chosen} (missing)"), chosen.to_string()));
        }
        let using = ::platform::d3d::Device::shared().map(|d| d.name().to_string()).unwrap_or_else(|| "—".into());
        let hint = trf!(
            "Se aplica al volver a abrir KebiLive. Ahora usa: {using}. Codifica con la misma si puede.",
            "Applies when you reopen KebiLive. Now using: {using}. It encodes on the same one when it can."
        );
        Some(row_owned_hint(
            tr("GPU", "GPU"),
            hint,
            choice("gpu", &self.main, options, chosen.to_string(), false, |m, gpu, cx| {
                m.config.video.gpu = gpu;
                m.settings_changed(cx);
            }),
            cx,
        ))
    }

    fn audio_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = &self.main;
        let audio = main.read(cx).config.audio.clone();
        let m = main.read(cx);
        let mics = mic_choices(&m.mics, m.default_mic.as_ref(), &audio.mic_device);
        let cx: &App = cx;
        v_flex()
            .gap_6()
            .child(group(
                tr("Micrófono", "Microphone"),
                [
                    row(
                        tr("Usar el micrófono", "Use the microphone"),
                        None,
                        Switch::new("mic-enabled").checked(audio.mic_enabled).on_change(on(main, |m, on: &bool, _, cx| {
                            m.config.audio.mic_enabled = *on;
                            m.audio_changed(cx);
                        })),
                        cx,
                    ),
                    row(
                        tr("Dispositivo de entrada", "Input device"),
                        None,
                        choice("mic-device", main, mics, audio.mic_device.clone(), !audio.mic_enabled, |m, v, cx| {
                            m.config.audio.mic_device = v;
                            m.audio_changed(cx);
                        }),
                        cx,
                    ),
                    row(
                        tr("Procesado de voz", "Voice processing"),
                        Some(tr(
                            "Filtro de graves (80 Hz) y compresor en el micrófono: evitan los golpes de aire y que la voz \
                             sature al acercarte o subir el tono. La salida siempre pasa por un limitador a −1 dBFS.",
                            "Low-cut filter (80 Hz) and compressor on the mic: they prevent plosives and stop your voice \
                             clipping when you get closer or louder. The output always goes through a −1 dBFS limiter.",
                        )),
                        Switch::new("voice-processing").checked(audio.voice_processing).disabled(!audio.mic_enabled).on_change(
                            on(main, |m, on: &bool, _, cx| {
                                m.config.audio.voice_processing = *on;
                                m.audio_changed(cx);
                            }),
                        ),
                        cx,
                    ),
                ],
                cx,
            ))
            .child(group(
                tr("Sonido del PC", "PC sound"),
                [
                    row(
                        tr("Audio del sistema", "System audio"),
                        Some(tr(
                            "Captura todo lo que suena por la salida de audio predeterminada del PC, también las fuentes de navegador y las aplicaciones. Para emitir solo algunas aplicaciones, déjalo apagado y añádelas con el botón + del mezclador.",
                            "Captures everything playing through the PC's default audio output, browser sources and apps included. To stream only some apps, leave it off and add them with the + button of the mixer.",
                        )),
                        Switch::new("system-enabled").checked(audio.system_enabled).on_change(on(main, |m, on: &bool, _, cx| {
                            m.config.audio.system_enabled = *on;
                            m.audio_changed(cx);
                        })),
                        cx,
                    ),
                    row(
                        tr("Audio de las páginas web", "Web page audio"),
                        Some(tr(
                            "El sonido de las fuentes de navegador (alertas, vídeos) entra en la emisión como un canal más del mezclador, sin activar el audio del sistema. Con el audio del sistema activo ya va en él.",
                            "Sound from browser sources (alerts, videos) goes to the stream as one more mixer channel, without turning system audio on. With system audio on it is already part of it.",
                        )),
                        Switch::new("web-enabled").checked(audio.web_enabled).on_change(on(main, |m, on: &bool, _, cx| {
                            m.config.audio.web_enabled = *on;
                            m.audio_changed(cx);
                        })),
                        cx,
                    ),
                ],
                cx,
            ))
    }

    fn record_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = self.main.clone();
        let m = main.read(cx);
        let quality = m.config.output.record_quality;
        let codec = m.config.output.record_codec;
        let recording = m.stats.recording;
        let (replay, replay_seconds) = (m.config.output.replay, m.config.output.replay_seconds);
        let dir_state = self.record_dir.clone();
        let browse = Button::new("browse-dir").outline().small().label(tr("Elegir…", "Choose…")).on_click(cx.listener(
            move |_, _: &ClickEvent, window, cx| {
                let paths = cx.prompt_for_paths(PathPromptOptions {
                    files: false,
                    directories: true,
                    multiple: false,
                    prompt: Some(tr("Elegir carpeta", "Choose folder").into()),
                });
                let dir_state = dir_state.clone();
                cx.spawn_in(window, async move |this, cx| {
                    let Ok(Ok(Some(paths))) = paths.await else { return };
                    let Some(dir) = paths.into_iter().next().map(|p| p.to_string_lossy().to_string()) else { return };
                    this.update_in(cx, |this, window, cx| {
                        dir_state.update(cx, |s, cx| s.set_value(dir.clone(), window, cx));
                        this.main.update(cx, |m, cx| {
                            m.config.output.record_dir = dir;
                            m.settings_changed(cx);
                        });
                    })
                    .ok();
                })
                .detach();
            },
        ));
        let reveal = Button::new("reveal-dir").ghost().small().icon(IconName::FolderOpen).tooltip(tr("Abrir en el Explorador", "Open in Explorer")).on_click(
            on(&main, |m, _: &ClickEvent, _, cx| cx.open_with_system(std::path::Path::new(&m.config.output.record_dir))),
        );
        let app: &App = cx;
        let codec_name = match codec {
            RecordCodec::Hevc => "HEVC",
            RecordCodec::H264 => "H.264",
        };
        let summary = match quality {
            RecordQuality::High => trf!(
                "Usa un codificador {codec_name} por hardware propio con calidad constante alta ({}×{} {} fps): texto y detalles nítidos sin depender del bitrate de emisión.",
                "Uses its own {codec_name} hardware encoder at high constant quality ({}×{} {} fps): sharp text and detail regardless of the stream bitrate.",
                m.config.video.width, m.config.video.height, m.config.video.fps,
            ),
            RecordQuality::Indistinguishable => trf!(
                "Usa un codificador {codec_name} por hardware propio con calidad casi sin pérdidas ({}×{} {} fps): máxima nitidez para edición y texto pequeño.",
                "Uses its own {codec_name} hardware encoder at near-lossless quality ({}×{} {} fps): maximum sharpness for editing and small text.",
                m.config.video.width, m.config.video.height, m.config.video.fps,
            ),
            RecordQuality::SameAsStream => tr(
                "La grabación reutiliza el vídeo ya codificado para el directo: no añade carga al codificador.",
                "The recording reuses the video already encoded for the stream: no extra encoder load.",
            )
            .into(),
        };
        v_flex()
            .gap_6()
            .when(recording, |el| {
                el.child(notice(
                    tr(
                        "Hay una grabación en curso: los cambios se aplicarán en la siguiente.",
                        "A recording is in progress: changes will apply to the next one.",
                    ),
                    app,
                ))
            })
            .child(group(
                tr("Archivos", "Files"),
                [row_stacked(
                    tr("Carpeta de grabaciones", "Recordings folder"),
                    None,
                    h_flex().gap_2().child(div().flex_1().min_w_0().child(Input::new(&self.record_dir).small())).child(browse).child(reveal),
                    app,
                )],
                app,
            ))
            .child(group(
                tr("Repetición instantánea", "Instant replay"),
                [
                    row(
                        tr("Recordar los últimos segundos", "Remember the last seconds"),
                        Some(tr(
                            "Mientras emites o grabas, KebiLive guarda en memoria lo último que salió. «Guardar repetición», en Controles o con un atajo de teclado, lo deja como vídeo en la carpeta de grabaciones. No usa más tarjeta gráfica: aprovecha lo que ya se codifica.",
                            "While you stream or record, KebiLive keeps the latest output in memory. “Save replay”, in Controls or with a keyboard shortcut, leaves it as a video in the recordings folder. It uses no extra graphics card: it reuses what is already being encoded.",
                        )),
                        Switch::new("replay")
                            .checked(replay)
                            .on_change(on(&main, |m, on: &bool, _, cx| m.set_replay(Some(*on), None, cx))),
                        app,
                    ),
                    row(
                        tr("Cuánto recuerda", "How much it remembers"),
                        None,
                        choice(
                            "replay-seconds",
                            &main,
                            replay_durations(replay_seconds),
                            replay_seconds,
                            !replay,
                            |m, seconds, cx| m.set_replay(None, Some(seconds), cx),
                        ),
                        app,
                    ),
                ],
                app,
            ))
            .child(
                group(
                    tr("Calidad", "Quality"),
                    [
                        row(
                            tr("Calidad", "Quality"),
                            Some(tr(
                                "Alta calidad graba con mayor nitidez y color fiel sin depender del bitrate de emisión.",
                                "High quality records sharper, with accurate color, regardless of the stream bitrate.",
                            )),
                            choice(
                                "record-quality",
                                &main,
                                RecordQuality::ALL.iter().map(|q| (q.label().to_string(), *q)).collect(),
                                quality,
                                false,
                                |m, v, cx| {
                                    m.config.output.record_quality = v;
                                    m.settings_changed(cx);
                                },
                            ),
                            app,
                        ),
                        row(
                            tr("Códec", "Codec"),
                            Some(tr(
                                "HEVC da mejor nitidez en texto y archivos más ligeros. H.264 ofrece la máxima compatibilidad.",
                                "HEVC gives sharper text and smaller files. H.264 offers the widest compatibility.",
                            )),
                            choice(
                                "record-codec",
                                &main,
                                RecordCodec::ALL.iter().map(|c| (c.label().to_string(), *c)).collect(),
                                codec,
                                quality == RecordQuality::SameAsStream,
                                |m, v, cx| {
                                    m.config.output.record_codec = v;
                                    m.settings_changed(cx);
                                },
                            ),
                            app,
                        ),
                    ],
                    app,
                )
                .child(footnote(summary, app)),
            )
    }

    fn mouse_tab(&self, cx: &mut Context<Self>) -> Div {
        let main = &self.main;
        let m = main.read(cx);
        let bindings = m.config.mouse_buttons.clone();
        let learning = m.mouse_learning;
        let scenes: Vec<(u64, String)> = m.config.scenes.iter().map(|s| (s.id, s.name.clone())).collect();
        let cx: &App = cx;
        let theme = cx.theme();
        let mut rows: Vec<AnyElement> = bindings
            .iter()
            .map(|binding| {
                let button = binding.button;
                let mut options: Vec<(String, (i64, MouseAction))> =
                    mouse_actions(&scenes).into_iter().map(|(label, action)| (label, (button, action))).collect();
                if !options.iter().any(|(_, (_, a))| *a == binding.action) {
                    options.push((tr("Escena borrada (no hace nada)", "Deleted scene (does nothing)").into(), (button, binding.action)));
                }
                row(
                    mouse_button_name(button),
                    None,
                    h_flex()
                        .gap_1()
                        .child(choice(("mouse-action", button as usize), main, options, (button, binding.action), false, |m, (b, a), cx| {
                            m.set_mouse_action(b, a, cx)
                        }))
                        .child(
                            Button::new(("mouse-remove", button as usize))
                                .ghost()
                                .small()
                                .icon(IconName::Delete)
                                .tooltip(tr("Quitar este botón", "Remove this button"))
                                .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.remove_mouse_button(button, cx))),
                        ),
                    cx,
                )
            })
            .collect();
        if learning {
            rows.push(
                h_flex()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .child(
                        div()
                            .flex_1()
                            .text_sm()
                            .text_color(theme.primary)
                            .child(tr("Pulsa el botón del ratón que quieras asignar…", "Press the mouse button you want to assign…")),
                    )
                    .child(
                        Button::new("mouse-learn-cancel")
                            .outline()
                            .small()
                            .label(tr("Cancelar", "Cancel"))
                            .on_click(on(main, |m, _: &ClickEvent, _, cx| m.learn_mouse_button(false, cx))),
                    )
                    .into_any_element(),
            );
        } else if rows.is_empty() {
            rows.push(
                div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(tr("Todavía no hay botones asignados.", "No buttons assigned yet."))
                    .into_any_element(),
            );
        }
        let auto_scenes = self.auto_scenes_group(cx);
        let keys = self.keys_group(cx);
        let missing_permission = (learning || !bindings.is_empty()) && !::platform::input::has_permission();
        let language = m.config.ui.language;
        let languages = crate::i18n::Language::ALL.iter().map(|l| (l.label().to_string(), *l)).collect();
        let check_updates = m.config.check_updates;
        let ui = m.config.ui.clone();
        v_flex()
            .gap_6()
            .child(group(
                tr("Aplicación", "App"),
                [
                    row(
                        tr("Idioma", "Language"),
                        None,
                        choice("language", main, languages, language, false, |m, l, cx| m.set_language(l, cx)),
                        cx,
                    ),
                    row(
                        tr("Buscar actualizaciones", "Check for updates"),
                        Some(tr(
                            "Al abrir la app y cada 6 horas. Si hay una versión nueva, sale un botón arriba a la derecha para instalarla.",
                            "When the app opens and every 6 hours. If there's a new version, a button at the top right installs it.",
                        )),
                        Switch::new("check-updates")
                            .checked(check_updates)
                            .on_change(on(main, |m, on: &bool, _, cx| m.set_check_updates(*on, cx))),
                        cx,
                    ),
                    row_owned_hint(
                        tr("Versión", "Version"),
                        trf!("Tienes KebiLive {}.", "You have KebiLive {}.", env!("CARGO_PKG_VERSION")),
                        Button::new("check-updates-now")
                            .small()
                            .outline()
                            .label(tr("Buscar ahora", "Check now"))
                            .on_click(on(main, |m, _: &ClickEvent, _, cx| m.updater.update(cx, |u, cx| u.check(true, cx)))),
                        cx,
                    ),
                ],
                cx,
            ))
            .child(group(
                tr("En segundo plano", "In the background"),
                [
                    row(
                        tr("Seguir en directo al cerrar la ventana", "Stay live when the window closes"),
                        Some(tr(
                            "Con un directo o una grabación en marcha, la X oculta KebiLive y queda su icono junto al reloj: un clic la abre y el botón derecho deja cambiar de escena, detener o salir. Sin directo, la X cierra la app.",
                            "With a stream or a recording running, the X hides KebiLive and leaves its icon next to the clock: a click opens it and a right-click lets you switch scenes, stop or quit. With no stream, the X closes the app.",
                        )),
                        Switch::new("close-to-tray")
                            .checked(!ui.close_quits_live)
                            .on_change(on(main, |m, on: &bool, _, cx| m.set_close_quits_live(!*on, cx))),
                        cx,
                    ),
                    row(
                        tr("Pausar la vista previa si no se ve", "Pause the preview when it can't be seen"),
                        Some(tr(
                            "Mientras otra ventana tapa KebiLive entera (un juego a pantalla completa), la vista previa deja de dibujarse y la tarjeta gráfica queda para el juego y el directo. Vuelve sola.",
                            "While another window covers KebiLive completely (a full screen game), the preview stops drawing and the graphics card is left for the game and the stream. It comes back by itself.",
                        )),
                        Switch::new("pause-covered-preview")
                            .checked(!ui.preview_while_covered)
                            .on_change(on(main, |m, on: &bool, _, cx| m.set_preview_while_covered(!*on, cx))),
                        cx,
                    ),
                    row(
                        tr("Vista previa en pausa", "Preview paused"),
                        Some(tr(
                            "No dibuja la vista previa hasta que la reanudes (también con el botón del ojo, arriba a la derecha de la vista previa). El directo y la grabación siguen igual.",
                            "Doesn't draw the preview until you resume it (also with the eye button at the top right of the preview). The stream and the recording carry on.",
                        )),
                        Switch::new("preview-paused")
                            .checked(ui.preview_paused)
                            .on_change(on(main, |m, on: &bool, _, cx| m.set_preview_paused(*on, cx))),
                        cx,
                    ),
                ],
                cx,
            ))
            .child(group(
                tr("Ayuda", "Help"),
                [
                    row(
                        tr("Enviar un reporte", "Send a report"),
                        Some(tr(
                            "Si algo falla o tienes una idea, cuéntalo. Puede llevar el registro de la app para encontrar el problema.",
                            "If something breaks or you have an idea, tell us. It can include the app's log to find the problem.",
                        )),
                        {
                            let main = main.clone();
                            Button::new("send-report").small().outline().label(tr("Enviar reporte…", "Send report…")).on_click(
                                move |_, window, cx| super::report::open(main.clone(), crate::report::Kind::Report, window, cx),
                            )
                        },
                        cx,
                    ),
                    row(
                        tr("Acerca de KebiLive", "About KebiLive"),
                        Some(tr("Versión, licencia y créditos.", "Version, license and credits.")),
                        Button::new("show-about")
                            .small()
                            .outline()
                            .label(tr("Ver", "View"))
                            .on_click(|_, window, cx| super::about::open_over(window, cx)),
                        cx,
                    ),
                ],
                cx,
            ))
            .child(auto_scenes)
            .child(keys)
            .child(
                v_flex()
                    .gap_2()
                    .child(group_title(tr("Botones del ratón", "Mouse buttons"), cx))
                    .when(missing_permission, |el| {
                        // El aviso se va solo al volver a la app con el permiso
                        // dado: la ventana se repinta al activarse.
                        el.child(
                            notice(
                                tr(
                                    "Falta el permiso de Accesibilidad: actívalo para KebiLive en Ajustes del Sistema.",
                                    "Accessibility permission missing: turn it on for KebiLive in System Settings.",
                                ),
                                cx,
                            )
                            .child(
                                Button::new("mouse-permission")
                                    .xsmall()
                                    .outline()
                                    .flex_none()
                                    .icon(IconName::ExternalLink)
                                    .label(tr("Dar permiso", "Grant permission"))
                                    .on_click(|_, _, cx| {
                                        ::platform::input::request_permission();
                                        cx.open_url(::platform::input::PERMISSION_SETTINGS_URL);
                                    }),
                            ),
                        )
                    })
                    .child(card(rows, cx))
                    .child(footnote(
                        tr(
                            "Los botones extra del ratón (la rueda y los laterales; nunca el izquierdo ni el derecho) funcionan aunque estés en otra app, y allí dejan de hacer lo que hacían: por ejemplo, atrás y adelante en el navegador.",
                            "Extra mouse buttons (the wheel and side buttons; never left or right) work even while you're in another app, and stop doing what they did there: back and forward in the browser, for example.",
                        ),
                        cx,
                    ))
                    .when(!learning, |el| {
                        el.child(
                            h_flex().pt_1().child(
                                Button::new("mouse-learn")
                                    .outline()
                                    .small()
                                    .icon(IconName::Plus)
                                    .label(tr("Asignar botón", "Assign button"))
                                    .on_click(on(main, |m, _: &ClickEvent, _, cx| m.learn_mouse_button(true, cx))),
                            ),
                        )
                    }),
            )
    }
}

/// Programas que sólo existen durante la partida, para elegirlos sin tener
/// una abierta: cómo se ofrecen y el nombre de su ejecutable.
const MATCH_PROGRAMS: [(&str, &str); 2] =
    [("League of Legends", "League of Legends"), ("VALORANT", "VALORANT-Win64-Shipping")];

impl SettingsView {
    /// Ajustes → General: escenas que se ponen solas al abrirse o cerrarse un programa.
    fn auto_scenes_group(&self, cx: &App) -> Div {
        let main = &self.main;
        let m = main.read(cx);
        let theme = cx.theme();
        let scenes: Vec<(u64, String)> = m.config.scenes.iter().map(|s| (s.id, s.name.clone())).collect();
        let small = |text: &'static str| div().text_xs().text_color(theme.muted_foreground).child(text);
        let mut rows: Vec<AnyElement> = m
            .config
            .auto_scenes
            .iter()
            .enumerate()
            .map(|(ix, rule)| {
                let app = rule.app.clone();
                let options = |current: Option<u64>| {
                    let mut options: Vec<(String, (String, Option<u64>))> =
                        vec![(tr("No cambiar", "Don't change").to_string(), (app.clone(), None))];
                    options.extend(scenes.iter().map(|(id, name)| (name.clone(), (app.clone(), Some(*id)))));
                    if !options.iter().any(|(_, (_, scene))| *scene == current) {
                        options.push((tr("Escena borrada (no cambia)", "Deleted scene (no change)").into(), (app.clone(), current)));
                    }
                    options
                };
                let (toggle, remove) = (app.clone(), app.clone());
                row_stacked(
                    app.clone(),
                    None,
                    h_flex()
                        .gap_2()
                        .child(small(tr("Al abrirse", "When it opens")))
                        .child(choice(
                            ("auto-open", ix),
                            main,
                            options(rule.on_open),
                            (app.clone(), rule.on_open),
                            false,
                            |m, (app, scene), cx| m.edit_auto_scene(&app, cx, |rule| rule.on_open = scene),
                        ))
                        .child(small(tr("Al cerrarse", "When it closes")).pl_2())
                        .child(choice(
                            ("auto-close", ix),
                            main,
                            options(rule.on_close),
                            (app.clone(), rule.on_close),
                            false,
                            |m, (app, scene), cx| m.edit_auto_scene(&app, cx, |rule| rule.on_close = scene),
                        ))
                        .child(div().flex_1())
                        .child(Switch::new(("auto-on", ix)).checked(rule.enabled).on_change(on(
                            main,
                            move |m, on: &bool, _, cx| {
                                let on = *on;
                                m.edit_auto_scene(&toggle, cx, |rule| rule.enabled = on)
                            },
                        )))
                        .child(
                            Button::new(("auto-remove", ix))
                                .ghost()
                                .small()
                                .icon(IconName::Delete)
                                .tooltip(tr("Quitar este programa", "Remove this program"))
                                .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.remove_auto_scene(&remove, cx))),
                        ),
                    cx,
                )
            })
            .collect();
        if rows.is_empty() {
            rows.push(
                div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(tr("Todavía no hay programas.", "No programs yet."))
                    .into_any_element(),
            );
        } else {
            rows.push(row(
                tr("Sólo en directo o grabando", "Only while streaming or recording"),
                Some(tr(
                    "Sin un directo ni una grabación en marcha, las escenas no cambian solas.",
                    "With no stream and no recording running, scenes don't change by themselves.",
                )),
                Switch::new("auto-live-only")
                    .checked(m.config.auto_scenes_live_only)
                    .on_change(on(main, |m, on: &bool, _, cx| m.set_auto_scenes_live_only(*on, cx))),
                cx,
            ));
        }
        let weak = main.downgrade();
        let add = Button::new("auto-scene-add")
            .outline()
            .small()
            .icon(IconName::Plus)
            .label(tr("Añadir programa", "Add program"))
            .dropdown_caret(true)
            .dropdown_menu(move |mut menu, _, cx| {
                // Los programas abiertos se refrescan en segundo plano (ver `MainView::tick`).
                let (open, added) = weak
                    .read_with(cx, |m, _| {
                        let mut open: Vec<String> =
                            m.audio_apps.iter().flat_map(|app| std::iter::once(&app.app).chain(&app.also)).cloned().collect();
                        open.retain(|name| !MATCH_PROGRAMS.iter().any(|(_, program)| program.eq_ignore_ascii_case(name)));
                        open.sort_by_key(|name| name.to_lowercase());
                        open.dedup_by(|a, b| a.eq_ignore_ascii_case(b));
                        (open, m.config.auto_scenes.clone())
                    })
                    .unwrap_or_default();
                let item = |label: String, program: String| {
                    let weak = weak.clone();
                    let checked = added.iter().any(|rule| rule.is(&program));
                    PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
                        weak.update(cx, |m, cx| m.add_auto_scene(&program, cx)).ok();
                    })
                };
                for (name, program) in MATCH_PROGRAMS {
                    menu = menu.item(item(trf!("{name} (la partida)", "{name} (the match)"), program.to_string()));
                }
                if !open.is_empty() {
                    menu = menu.separator();
                }
                for name in open {
                    menu = menu.item(item(name.clone(), name));
                }
                menu
            });
        v_flex()
            .gap_2()
            .child(group_title(tr("Escenas automáticas", "Automatic scenes"), cx))
            .child(card(rows, cx))
            .child(footnote(
                tr(
                    "KebiLive cambia de escena cuando un programa se abre o se cierra. La partida de un juego suele ser un programa aparte de su cliente: se abre con la pantalla de carga y se cierra al terminar. Así pasas sola a la escena del juego y vuelves a la de espera.",
                    "KebiLive switches scene when a program opens or closes. A game's match is usually a separate program from its client: it opens with the loading screen and closes when the match ends. That takes you to the game scene and back to the waiting one by itself.",
                ),
                cx,
            ))
            .child(h_flex().pt_1().child(add))
    }

    /// Ajustes → General: los atajos de teclado que funcionan en todo el sistema.
    fn keys_group(&self, cx: &App) -> Div {
        let main = &self.main;
        let m = main.read(cx);
        let learning = m.key_learning;
        let scenes: Vec<(u64, String)> = m.config.scenes.iter().map(|s| (s.id, s.name.clone())).collect();
        let theme = cx.theme();
        let mut rows: Vec<AnyElement> = m
            .config
            .hotkeys
            .iter()
            .enumerate()
            .map(|(ix, binding)| {
                let combo = binding.combo();
                let mut options: Vec<(String, ((u8, u32), MouseAction))> =
                    key_actions(&scenes).into_iter().map(|(label, action)| (label, (combo, action))).collect();
                if !options.iter().any(|(_, (_, a))| *a == binding.action) {
                    options.push((tr("Escena borrada (no hace nada)", "Deleted scene (does nothing)").into(), (combo, binding.action)));
                }
                let rejected = m.keys_rejected.contains(&combo).then(|| {
                    tr(
                        "No funciona: ya la usa otra app o Windows. Prueba con otra combinación.",
                        "Not working: another app or Windows already uses it. Try another combination.",
                    )
                });
                row(
                    key_combo_name(combo),
                    rejected,
                    h_flex()
                        .gap_1()
                        .child(choice(("key-action", ix), main, options, (combo, binding.action), false, |m, (c, a), cx| {
                            m.set_key_action(c, a, cx)
                        }))
                        .child(
                            Button::new(("key-remove", ix))
                                .ghost()
                                .small()
                                .icon(IconName::Delete)
                                .tooltip(tr("Quitar este atajo", "Remove this shortcut"))
                                .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.remove_key(combo, cx))),
                        ),
                    cx,
                )
            })
            .collect();
        let any = !rows.is_empty();
        if learning {
            rows.push(
                h_flex()
                    .gap_3()
                    .px_4()
                    .py_3()
                    .child(div().flex_1().text_sm().text_color(theme.primary).child(tr(
                        "Pulsa la combinación de teclas que quieras asignar… (Escape la cancela)",
                        "Press the key combination you want to assign… (Escape cancels)",
                    )))
                    .child(
                        Button::new("key-learn-cancel")
                            .outline()
                            .small()
                            .label(tr("Cancelar", "Cancel"))
                            .on_click(on(main, |m, _: &ClickEvent, _, cx| m.learn_key(false, cx))),
                    )
                    .into_any_element(),
            );
        } else if !any {
            rows.push(
                div()
                    .px_4()
                    .py_3()
                    .text_sm()
                    .text_color(theme.muted_foreground)
                    .child(tr("Todavía no hay atajos asignados.", "No shortcuts assigned yet."))
                    .into_any_element(),
            );
        }
        if any {
            rows.push(row(
                tr("Avisar de lo que hace un atajo", "Tell me what a shortcut did"),
                Some(tr(
                    "Sin KebiLive delante, un aviso junto al reloj dice si el directo o la grabación empezó o se detuvo, o si se guardó la repetición.",
                    "Without KebiLive in front, a notice next to the clock says whether the stream or the recording started or stopped, or the replay was saved.",
                )),
                Switch::new("hotkey-notices")
                    .checked(!m.config.ui.quiet_hotkeys)
                    .on_change(on(main, |m, on: &bool, _, cx| m.set_quiet_hotkeys(!*on, cx))),
                cx,
            ));
        }
        v_flex()
            .gap_2()
            .child(group_title(tr("Atajos de teclado", "Keyboard shortcuts"), cx))
            .child(card(rows, cx))
            .child(footnote(
                tr(
                    "Funcionan aunque estés en otra app o dentro de un juego, y allí esa combinación deja de hacer lo que hacía. Las teclas de función (F1…F24) y las del teclado numérico valen solas; las letras y los números necesitan Ctrl, Alt o Windows.",
                    "They work even while you're in another app or inside a game, and that combination stops doing what it did there. Function keys (F1…F24) and numeric keypad keys work on their own; letters and digits need Ctrl, Alt or Windows.",
                ),
                cx,
            ))
            .when(!learning, |el| {
                el.child(
                    h_flex().pt_1().child(
                        Button::new("key-learn")
                            .outline()
                            .small()
                            .icon(IconName::Plus)
                            .label(tr("Añadir atajo", "Add shortcut"))
                            .on_click(on(main, |m, _: &ClickEvent, _, cx| m.learn_key(true, cx))),
                    ),
                )
            })
    }
}

/// Las duraciones de la repetición instantánea, con la guardada si es otra.
fn replay_durations(current: u32) -> Vec<(String, u32)> {
    let label = |seconds: u32| match seconds {
        s if s % 60 == 0 => trf!("{} min", "{} min", s / 60),
        s => trf!("{s} s", "{s} s"),
    };
    let mut seconds = crate::config::REPLAY_SECONDS.to_vec();
    if !seconds.contains(&current) {
        seconds.push(current);
        seconds.sort_unstable();
    }
    seconds.into_iter().map(|s| (label(s), s)).collect()
}

/// Cómo se lee una combinación: «Ctrl + Alt + F5».
pub fn key_combo_name((mods, key): (u8, u32)) -> String {
    use ::platform::hotkey::{ALT, CTRL, SHIFT, WIN, key_name};
    let names = [(CTRL, "Ctrl"), (ALT, "Alt"), (SHIFT, tr("Mayús", "Shift")), (WIN, "Win")];
    let mut parts: Vec<String> = names.iter().filter(|(bit, _)| mods & bit != 0).map(|(_, name)| name.to_string()).collect();
    parts.push(key_name(key));
    parts.join(" + ")
}

/// Lo que puede hacer un atajo de teclado: lo mismo que un botón del ratón y,
/// además, emitir, grabar y enseñar u ocultar la ventana.
fn key_actions(scenes: &[(u64, String)]) -> Vec<(String, MouseAction)> {
    let mut out = mouse_actions(scenes);
    out.extend([
        (tr("Iniciar o detener la retransmisión", "Start or stop streaming").to_string(), MouseAction::ToggleStream),
        (tr("Iniciar o detener la grabación", "Start or stop recording").into(), MouseAction::ToggleRecord),
        (tr("Mostrar u ocultar KebiLive", "Show or hide KebiLive").into(), MouseAction::ToggleWindow),
        (tr("Guardar la repetición instantánea", "Save the instant replay").into(), MouseAction::SaveReplay),
    ]);
    out
}

/// Nombre de un botón del ratón por su número (ver `MouseBinding::button`).
fn mouse_button_name(button: i64) -> String {
    match button {
        2 => tr("Rueda (clic central)", "Wheel (middle click)").into(),
        3 => tr("Lateral trasero", "Back side button").into(),
        4 => tr("Lateral delantero", "Forward side button").into(),
        n => trf!("Botón {}", "Button {}", n + 1),
    }
}

/// Lo que puede hacer un botón del ratón. Emitir y grabar se quedan fuera: un
/// clic sin querer no debe cortar un directo.
fn mouse_actions(scenes: &[(u64, String)]) -> Vec<(String, MouseAction)> {
    let mut out = vec![
        (tr("Escena siguiente", "Next scene").to_string(), MouseAction::NextScene),
        (tr("Escena anterior", "Previous scene").into(), MouseAction::PreviousScene),
        (tr("Volver a la escena de antes", "Back to the last scene").into(), MouseAction::LastScene),
    ];
    out.extend(scenes.iter().map(|(id, name)| (trf!("Ir a «{name}»", "Go to “{name}”"), MouseAction::Scene(*id))));
    out.extend([
        (tr("Silenciar o activar el micrófono", "Mute or unmute the mic").into(), MouseAction::ToggleMic),
        (tr("Silenciar o activar el audio del sistema", "Mute or unmute system audio").into(), MouseAction::ToggleSystemAudio),
        (
            tr("Iniciar o pausar las cuentas atrás de la escena", "Start or pause the scene's countdowns").into(),
            MouseAction::ToggleCountdowns,
        ),
        (tr("Quitar el mensaje destacado del chat", "Clear the highlighted chat message").into(), MouseAction::ClearChatHighlight),
    ]);
    out
}

/// Veces que se ha construido el cuerpo de Ajustes en este hilo.
#[cfg(test)]
pub fn renders() -> usize {
    RENDERS.with(std::cell::Cell::get)
}

#[cfg(test)]
thread_local! {
    static RENDERS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

impl Render for SettingsView {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        RENDERS.with(|n| n.set(n.get() + 1));
        let tab = self.tab;
        let body = match tab {
            0 => self.stream_tab(cx),
            1 => self.output_tab(cx),
            2 => self.video_tab(cx),
            3 => self.audio_tab(cx),
            4 => self.record_tab(cx),
            _ => self.mouse_tab(cx),
        };
        let theme = cx.theme();
        // La barra lateral la pinta `SettingsNav` (ver `open_with`): aquí la cabecera y el cuerpo.
        v_flex()
            .size_full()
            .child(
                v_flex()
                    .flex_none()
                    .gap_1()
                    .pl_8()
                    // Hueco para el botón de cerrar del diálogo.
                    .pr_12()
                    .pt_6()
                    .pb_4()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(div().text_xl().font_semibold().child(tabs()[tab]))
                    .child(div().text_sm().text_color(theme.muted_foreground).child(section_lead(tab))),
            )
            .child(
                div().flex_1().min_h_0().child(
                    v_flex()
                        .size_full()
                        .child(body.px_8().pt_6().pb_8())
                        .overflow_y_scrollbar()
                        // Cada sección con su desplazamiento: al cambiar de una a otra se empieza arriba.
                        .id(("settings-body", tab)),
                ),
            )
    }
}
