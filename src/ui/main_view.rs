//! Ventana principal: barra superior, preview interactivo y paneles inferiores.
//!
//! El preview vive en su propia vista: sólo ella se repinta a 30/60 fps; el
//! resto de la ventana queda cacheado y no consume CPU mientras no cambie.

use super::clipboard::{self, Clip};
use super::dialogs;
use super::history::{self, History};
use super::palette;
use super::settings;
use super::chat::Chat;
use super::live_panel::LivePanel;
use super::meters::{self, Meters};
use super::twitch::Twitch;
use super::update::Updater;
use super::youtube::YouTube;
use super::kick::Kick;
use super::{CopyItem, PasteItem, Redo, Undo};
use super::{
    AppIcon, DeleteSelected, NudgeDown, NudgeLeft, NudgeRight, NudgeUp, OpenSettings, ShowAbout, ToggleRecord,
    ToggleStream, ToggleChatPanel, ChatZoomIn, ChatZoomOut, format_bytes, format_clock, steady,
};
use super::{Scene1, Scene2, Scene3, Scene4, Scene5, Scene6, Scene7, Scene8, Scene9};
use crate::config::{
    AutoScene, Canvas, Config, Countdown, CountdownState, CountdownStyle, Crop, Destination, KeyBinding, MouseAction,
    MouseBinding, Platform,
    Rect, Row, Scene, Source, Spot,
    FRAME_RATES, SourceKind, TRANSITION_DURATIONS, TransitionKind, now_ms,
};
use crate::engine::compositor;
use crate::engine::devices::{self, DeviceInfo, ShareableContent};
use crate::engine::enhanced::EnhancedState;
use crate::engine::{DestState, DestStats, Engine, FrameHealth, Stats};
use crate::i18n::tr;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{ContextMenuExt as _, DropdownMenu as _, PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::resizable::{
    ResizablePanel, ResizablePanelEvent, ResizableState, h_resizable, resizable_panel, resize_handle,
};
use gpui_kit::base::{InteractiveElementExt as _, ResizeHandleRenderer, ResizeHandleState};
use gpui_kit::component::scroll::ScrollableElement as _;
use gpui_kit::component::slider::{Slider, SliderEvent, SliderState};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tooltip::Tooltip;
use gpui_kit::component::{
    ActiveTheme as _, Disableable as _, Icon, IconName, Sizable as _, StyledExt as _, TitleBar,
    WindowExt as _, h_flex, v_flex,
};
use gpui_kit::prelude::*;
use gpui_kit::*;
use arrayvec::ArrayVec;
use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;
use std::time::{Duration, Instant};

/// `KEBILIVE_DEBUG_UI`: traza ticks y repintados del preview. Se lee una vez
/// (consultar el entorno en cada frame toma un cerrojo global y reserva memoria).
fn debug_ui() -> bool {
    static ON: std::sync::LazyLock<bool> = std::sync::LazyLock::new(|| std::env::var_os("KEBILIVE_DEBUG_UI").is_some());
    *ON
}

/// Altura por defecto del panel inferior (sin la barra de estado).
const DOCK_HEIGHT: f32 = 268.;
const DOCK_MIN_HEIGHT: f32 = 160.;
/// Lo mínimo que se deja al preview al agrandar el panel inferior.
const PREVIEW_MIN_HEIGHT: f32 = 140.;
const STATUS_HEIGHT: f32 = 28.;
pub(crate) const TOP_HEIGHT: f32 = 40.;
const STAGE_PADDING: f32 = 18.;
const HANDLE: f32 = 9.;

// Bordes que mueve un tirador (máscara de bits).
pub(super) const LEFT: u8 = 1;
pub(super) const TOP: u8 = 2;
pub(super) const RIGHT: u8 = 4;
pub(super) const BOTTOM: u8 = 8;

/// Recorte y caja resultantes de arrastrar los bordes `edges` de una fuente de
/// tamaño original `native` un desplazamiento `delta` en píxeles de lienzo.
pub(super) fn drag_crop(edges: u8, delta: (f32, f32), native: (f32, f32), rect: Rect, crop: Crop) -> (Rect, Crop) {
    // El recorte va en píxeles originales: se convierte con la escala de la fuente.
    let (_, scale) = crate::config::contain(rect, crop.visible(native));
    let (ux, uy) = (delta.0 / scale.max(1e-6), delta.1 / scale.max(1e-6));
    let start = crop.clamped(native);
    let mut next = start;
    // Cada borde arrastrado choca contra el opuesto, que no se mueve.
    let room = |fixed: f32, size: f32| (size - fixed - crate::config::MIN_VISIBLE).max(0.);
    if edges & LEFT != 0 {
        next.left = (start.left + ux).clamp(0., room(start.right, native.0));
    }
    if edges & RIGHT != 0 {
        next.right = (start.right - ux).clamp(0., room(start.left, native.0));
    }
    if edges & TOP != 0 {
        next.top = (start.top + uy).clamp(0., room(start.bottom, native.1));
    }
    if edges & BOTTOM != 0 {
        next.bottom = (start.bottom - uy).clamp(0., room(start.top, native.1));
    }
    let next = next.clamped(native);
    (start.recrop_rect(next, rect, native), next)
}

/// Tiradores de la caja de selección: posición y bordes que arrastran.
/// Las esquinas van primero para que ganen si se solapan con un lateral.
fn handles((x, y, w, h): Rect) -> [((f32, f32), u8); 8] {
    [
        ((x, y), LEFT | TOP),
        ((x + w, y), RIGHT | TOP),
        ((x, y + h), LEFT | BOTTOM),
        ((x + w, y + h), RIGHT | BOTTOM),
        ((x + w / 2., y), TOP),
        ((x + w / 2., y + h), BOTTOM),
        ((x, y + h / 2.), LEFT),
        ((x + w, y + h / 2.), RIGHT),
    ]
}

#[derive(Clone, Copy, PartialEq)]
enum DragKind {
    Move,
    /// Escala la fuente desde los bordes indicados.
    Resize(u8),
    /// Recorta la fuente (de tamaño original conocido) por los bordes indicados.
    Crop(u8, (f32, f32)),
}

struct Drag {
    id: u64,
    kind: DragKind,
    start_mouse: (f32, f32),
    start_rect: Rect,
    start_crop: Crop,
}

/// Estado de la aplicación y toda la lógica de edición. No es una vista.
pub struct MainView {
    pub config: Config,
    pub engine: Engine,
    pub selected: Option<u64>,
    /// Carpeta elegida en la lista de fuentes (ver [`MainView::selected_folder`]).
    selected_folder: Option<u64>,
    pub stats: Stats,
    /// Micrófonos conectados y el predeterminado del sistema (se refrescan cada segundo).
    pub mics: Vec<DeviceInfo>,
    pub default_mic: Option<DeviceInfo>,
    drag: Option<Drag>,
    dirty: bool,
    /// Hay un guardado en segundo plano en curso: el siguiente espera a que
    /// acabe, para que uno antiguo nunca quede escrito encima de otro más nuevo.
    saving: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Micros y predeterminado leídos en segundo plano (ver `tick`), y si hay
    /// una lectura en curso.
    device_probe: std::sync::Arc<parking_lot::Mutex<Option<(Vec<DeviceInfo>, Option<DeviceInfo>)>>>,
    probing: std::sync::Arc<std::sync::atomic::AtomicBool>,
    save_failed: std::sync::Arc<std::sync::atomic::AtomicBool>,
    pub(super) enumerating_devices: bool,
    mic_slider: Entity<SliderState>,
    system_slider: Entity<SliderState>,
    web_slider: Entity<SliderState>,
    /// Un deslizador por canal de aplicación (`AppAudio::id`).
    app_sliders: Vec<(u64, Entity<SliderState>, Subscription)>,
    /// Aplicaciones que se pueden añadir al mezclador (se leen en segundo plano).
    pub audio_apps: Vec<crate::engine::process_audio::AudioApp>,
    app_probe: std::sync::Arc<parking_lot::Mutex<Option<Vec<crate::engine::process_audio::AudioApp>>>>,
    app_probe_at: Option<Instant>,
    history: History,
    /// Pantallas conectadas en la última comprobación (`sync_displays`).
    displays_seen: Vec<u32>,
    clipboard: Option<Clip>,
    /// Panel con el que se interactuó por última vez: decide qué copia Ctrl+C.
    target: EditTarget,
    /// Cuentas atrás de todas las escenas y si se ven ahora mismo.
    countdowns_shown: HashMap<u64, bool>,
    /// Chat combinado de Twitch y YouTube.
    pub chat: Entity<Chat>,
    /// Sesión de Twitch: inicio de sesión, chat e información del canal.
    pub twitch: Entity<Twitch>,
    /// Sesión de YouTube: inicio de sesión y chat.
    pub youtube: Entity<YouTube>,
    /// Sesión de Kick: inicio de sesión, clave e información del directo.
    pub kick: Entity<Kick>,
    /// Versiones nuevas de la app: el botón «Actualizar» de la barra superior.
    pub updater: Entity<Updater>,
    /// Mensaje del chat que se muestra ahora en el directo.
    pub chat_highlight: Option<crate::config::ChatHighlight>,
    /// Lienzo que se edita en el preview (ver `editing_canvas`).
    pub editing: Canvas,
    /// Espectadores en directo según cada plataforma (`None`: sin dato).
    pub viewers: Viewers,
    /// Se notifica cada segundo (CPU, memoria y fps de la barra de estado). El
    /// resto de vistas sólo se repinta si cambia algo más (ver `tick`).
    pub ticker: Entity<Ticker>,
    /// Se notifica al arrastrar en el preview: sólo cambia el recuadro de la
    /// selección, así que no hace falta reconstruir el resto de la ventana.
    pub preview_signal: Entity<Ticker>,
    /// En directo, cada segundo: reloj, kbps y estado de los destinos. Sólo la
    /// observan las vistas que los muestran; el resto de la ventana no se rehace.
    pub live_signal: Entity<Ticker>,
    /// Al arrastrar el volumen del mezclador: sólo repinta la columna del mezclador.
    pub audio_signal: Entity<Ticker>,
    /// Cuentas atrás en marcha en el último tick: al terminar una cambia su botón.
    running_countdowns: Vec<u64>,
    /// Captura de los botones extra del ratón; se crea al asignar el primero.
    mouse_hook: Option<::platform::input::MouseButtonHook>,
    /// Ajustes → Ratón espera a que se pulse el botón que se va a asignar.
    pub mouse_learning: bool,
    /// Ajustes → General espera la combinación de teclas que se va a asignar.
    pub key_learning: bool,
    /// Atajos que Windows no ha dejado registrar: los tiene otra app.
    pub keys_rejected: Vec<(u8, u32)>,
    /// Avisos para enseñar junto al reloj: los recoge `Shell`.
    pub tray_notices: Vec<String>,
    /// Escenas automáticas: lo último que se vio de sus programas (ver `programs_seen`).
    auto_seen: Option<(Vec<String>, Vec<String>)>,
    /// Lo que se acaba de ver, que llega de segundo plano en el siguiente tick.
    auto_probe: std::sync::Arc<parking_lot::Mutex<Option<(Vec<String>, Vec<String>)>>>,
    /// Escena en pantalla y la anterior, para «volver a la escena de antes».
    scene_now: u64,
    scene_before: Option<u64>,
    _subs: Vec<Subscription>,
}

/// Señal sin estado: de un segundo para la barra de estado o de arrastre para el preview.
pub struct Ticker;

/// Espectadores en directo que informan Twitch y YouTube.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Viewers {
    pub twitch: Option<u64>,
    pub youtube: Option<u64>,
}


#[derive(Clone, Copy, PartialEq, Eq)]
enum EditTarget {
    Scenes,
    Sources,
}

impl MainView {
    fn new(config: Config, engine: Engine, cx: &mut Context<Self>) -> Self {
        let mic_slider =
            cx.new(|_| SliderState::new().min(0.).max(1.5).step(0.01).default_value(config.audio.mic_volume));
        let system_slider =
            cx.new(|_| SliderState::new().min(0.).max(1.5).step(0.01).default_value(config.audio.system_volume));
        let web_slider =
            cx.new(|_| SliderState::new().min(0.).max(1.5).step(0.01).default_value(config.audio.web_volume));
        let subs = vec![
            cx.subscribe(&mic_slider, |this: &mut Self, _, ev: &SliderEvent, cx| match ev {
                SliderEvent::Change(v) => {
                    this.config.audio.mic_volume = v.start();
                    this.audio_volume_dragging(cx);
                }
                SliderEvent::Release(v) => {
                    this.config.audio.mic_volume = v.start();
                    this.audio_changed(cx);
                }
            }),
            cx.subscribe(&system_slider, |this: &mut Self, _, ev: &SliderEvent, cx| match ev {
                SliderEvent::Change(v) => {
                    this.config.audio.system_volume = v.start();
                    this.audio_volume_dragging(cx);
                }
                SliderEvent::Release(v) => {
                    this.config.audio.system_volume = v.start();
                    this.audio_changed(cx);
                }
            }),
            cx.subscribe(&web_slider, |this: &mut Self, _, ev: &SliderEvent, cx| match ev {
                SliderEvent::Change(v) => {
                    this.config.audio.web_volume = v.start();
                    this.audio_volume_dragging(cx);
                }
                SliderEvent::Release(v) => {
                    this.config.audio.web_volume = v.start();
                    this.audio_changed(cx);
                }
            }),
        ];

        // Estadísticas, dispositivos de audio y guardado (1 Hz). Los vúmetros van aparte (`meters`).
        cx.spawn(async move |this, cx| {
            let mut tick = 0u32;
            loop {
                cx.background_executor().timer(Duration::from_secs(1)).await;
                tick += 1;
                if debug_ui() {
                    eprintln!("[ui] tick {tick}");
                }
                if this.update(cx, |this, cx| this.tick(cx)).is_err() {
                    break;
                }
            }
        })
        .detach();

        let active_scene = config.active_scene;
        let history = History::new(&config.scenes, config.active_scene);
        let countdowns_shown = countdowns_shown(&config);
        let weak = cx.weak_entity();
        let chat = cx.new(|cx| Chat::new(weak.clone(), engine.clone(), &config.ui, cx));
        let twitch = cx.new(|_| Twitch::new(weak.clone(), chat.clone()));
        let youtube = cx.new(|_| YouTube::new(weak.clone(), chat.clone()));
        let kick = cx.new(|_| Kick::new(weak.clone(), chat.clone()));
        let updater = cx.new(|_| Updater::new(config.check_updates, weak));
        let ticker = cx.new(|_| Ticker);
        let preview_signal = cx.new(|_| Ticker);
        let live_signal = cx.new(|_| Ticker);
        let audio_signal = cx.new(|_| Ticker);
        let mut this = Self {
            config,
            engine,
            selected: None,
            selected_folder: None,
            stats: Stats::default(),
            mics: devices::list_microphones(),
            default_mic: devices::default_microphone(),
            drag: None,
            dirty: false,
            saving: Default::default(),
            device_probe: Default::default(),
            probing: Default::default(),
            save_failed: Default::default(),
            enumerating_devices: false,
            mic_slider,
            system_slider,
            web_slider,
            app_sliders: Vec::new(),
            audio_apps: Vec::new(),
            app_probe: Default::default(),
            app_probe_at: None,
            history,
            displays_seen: Vec::new(),
            clipboard: None,
            target: EditTarget::Sources,
            countdowns_shown,
            chat,
            twitch,
            youtube,
            kick,
            updater,
            chat_highlight: None,
            editing: Canvas::Main,
            viewers: Viewers::default(),
            ticker,
            preview_signal,
            live_signal,
            audio_signal,
            running_countdowns: Vec::new(),
            mouse_hook: None,
            mouse_learning: false,
            key_learning: false,
            keys_rejected: Vec::new(),
            tray_notices: Vec::new(),
            auto_seen: None,
            auto_probe: Default::default(),
            scene_now: active_scene,
            scene_before: None,
            _subs: subs,
        };
        this.engine.set_preview_canvases(this.shown_canvases());
        this.sync_app_sliders(cx);
        this.engine.set_replay(this.config.output.replay_secs());
        this.apply_mouse_buttons(cx);
        let rule = this.alert_rule();
        this.chat.update(cx, |c, cx| c.set_alert_rule(rule, cx));
        this
    }

    pub(super) fn tick(&mut self, cx: &mut Context<Self>) {
        self.sync_displays(cx);
        let stats = self.engine.stats();
        // Los dispositivos se consultan en segundo plano: el sistema puede
        // tardar mientras se conecta uno (Bluetooth, USB) y aquí congelaría la
        // ventana. Lo leído llega en el siguiente tick.
        let probed = self.device_probe.lock().take();
        let (mics, default_mic) = probed.unwrap_or_else(|| (self.mics.clone(), self.default_mic.clone()));
        if let Some(apps) = self.app_probe.lock().take() {
            self.audio_apps = apps;
        }
        let seen = self.auto_probe.lock().take();
        if let Some((asked, open)) = seen {
            self.programs_seen(asked, open, cx);
        }
        // Los programas con escena automática, para mirar si están abiertos.
        let programs: Vec<String> = self.config.auto_scenes.iter().map(|rule| rule.app.to_lowercase()).collect();
        if programs.is_empty() {
            self.auto_seen = None;
        }
        // La configuración puede haber cambiado entera (importar, restablecer).
        self.sync_app_sliders(cx);
        if !self.probing.swap(true, std::sync::atomic::Ordering::AcqRel) {
            let (engine, slot, probing) = (self.engine.clone(), self.device_probe.clone(), self.probing.clone());
            // Las aplicaciones con sonido, para el «+» del mezclador, de vez en cuando.
            let apps = self.app_probe_at.is_none_or(|at| at.elapsed() >= APP_PROBE_EVERY).then(|| self.app_probe.clone());
            if apps.is_some() {
                self.app_probe_at = Some(Instant::now());
            }
            let auto = (!programs.is_empty()).then(|| self.auto_probe.clone());
            cx.background_spawn(async move {
                if let Some(apps) = apps {
                    *apps.lock() = Some(crate::engine::process_audio::audio_apps());
                }
                if let Some(auto) = auto {
                    let mut open: Vec<String> = ::platform::process::running().into_iter().map(|p| p.name.to_lowercase()).collect();
                    open.retain(|name| programs.contains(name));
                    *auto.lock() = Some((programs, open));
                }
                // Sigue al micro elegido cuando se enchufa y vuelve al predeterminado si se desenchufa.
                engine.check_audio_devices();
                *slot.lock() = Some((devices::list_microphones(), devices::default_microphone()));
                probing.store(false, std::sync::atomic::Ordering::Release);
            })
            .detach();
        }
        let running = self.running_countdowns();
        // En directo cambian cada segundo el reloj, los kbps y el estado de los
        // destinos: sólo se rehacen las vistas que los muestran (`live_signal`).
        // La barra de estado (CPU, memoria, fps) sigue a `ticker`. El resto de
        // la ventana sólo al empezar o terminar el directo o si cambia otra cosa.
        let live = stats.streaming || stats.recording || self.stats.streaming || self.stats.recording;
        let changed = stats.streaming != self.stats.streaming
            || stats.recording != self.stats.recording
            || stats.frames_failed != self.stats.frames_failed
            || mics != self.mics
            || default_mic != self.default_mic
            || running != self.running_countdowns;
        self.stats = stats;
        self.mics = mics;
        self.default_mic = default_mic;
        self.running_countdowns = running;
        if self.save_failed.swap(false, std::sync::atomic::Ordering::AcqRel) {
            self.dirty = true;
        }
        if self.dirty && !self.saving.swap(true, std::sync::atomic::Ordering::AcqRel) {
            self.dirty = false;
            let config = self.config.clone();
            let seq = crate::config::next_save_seq();
            let saving = self.saving.clone();
            let save_failed = self.save_failed.clone();
            cx.background_spawn(async move {
                if let Err(e) = config.save_seq(seq) {
                    log::warn!("No se pudo guardar la configuración: {e}");
                    save_failed.store(true, std::sync::atomic::Ordering::Release);
                }
                saving.store(false, std::sync::atomic::Ordering::Release);
            })
            .detach();
        }
        if changed {
            cx.notify();
        } else if live {
            self.live_signal.update(cx, |_, cx| cx.notify());
        }
        self.ticker.update(cx, |_, cx| cx.notify());
    }

    /// Ids de las cuentas atrás que siguen en marcha (en todas las escenas).
    fn running_countdowns(&self) -> Vec<u64> {
        let now = now_ms();
        self.config
            .scenes
            .iter()
            .flat_map(|scene| &scene.sources)
            .filter(|s| matches!(&s.kind, SourceKind::Countdown(c) if c.is_running(now)))
            .map(|s| s.id)
            .collect()
    }

    /// Tamaño del lienzo que se edita.
    pub fn canvas(&self) -> (u32, u32) {
        self.config.canvas_size(self.editing_canvas())
    }

    /// Lienzo que se edita: uno de los que se ven en el preview.
    pub fn editing_canvas(&self) -> Canvas {
        let shown = self.shown_canvases();
        if shown.contains(&self.editing) { self.editing } else { shown[0] }
    }

    /// Lienzos que se ven en el preview, en orden: el vertical sólo si está
    /// activado, y nunca ninguno.
    pub fn shown_canvases(&self) -> &'static [Canvas] {
        let hidden = &self.config.ui.hidden_canvases;
        if !self.config.vertical.enabled {
            return &[Canvas::Main];
        }
        match (hidden.contains(&Canvas::Main), hidden.contains(&Canvas::Vertical)) {
            (true, false) => &[Canvas::Vertical],
            (false, true) => &[Canvas::Main],
            _ => &Canvas::ALL,
        }
    }

    /// Lienzos visibles con su tamaño, tal como los reparte el preview.
    fn shown_canvas_sizes(&self) -> ArrayVec<(Canvas, (u32, u32)), 2> {
        self.shown_canvases().iter().map(|&c| (c, self.config.canvas_size(c))).collect()
    }

    /// Cambia el lienzo que se edita (sólo entre los que se ven).
    pub fn set_editing(&mut self, canvas: Canvas, cx: &mut Context<Self>) {
        if self.editing_canvas() != canvas && self.shown_canvases().contains(&canvas) {
            self.editing = canvas;
            self.drag = None;
            cx.notify();
        }
    }

    /// Muestra u oculta un lienzo en el preview. Siempre queda al menos uno y
    /// el que se muestra pasa a ser el que se edita.
    pub fn toggle_canvas_shown(&mut self, canvas: Canvas, cx: &mut Context<Self>) {
        if !self.config.vertical.enabled {
            return;
        }
        let shown = self.shown_canvases();
        let hidden = &mut self.config.ui.hidden_canvases;
        if shown.contains(&canvas) {
            if shown.len() == 1 {
                return;
            }
            hidden.push(canvas);
        } else {
            hidden.retain(|c| *c != canvas);
            self.editing = canvas;
        }
        self.drag = None;
        self.engine.set_preview_canvases(self.shown_canvases());
        self.settings_changed(cx);
    }

    /// Tras cambiar los ajustes del lienzo vertical: da posición vertical a las
    /// fuentes que no la tengan y avisa al motor.
    pub fn vertical_changed(&mut self, cx: &mut Context<Self>) {
        let vertical = &self.config.vertical;
        self.engine.set_vertical(vertical.enabled.then_some((vertical.width, vertical.height)));
        if vertical.enabled {
            self.config.ensure_vertical_layouts();
            self.engine.set_scene(self.config.active_scene());
        }
        self.engine.set_preview_canvases(self.shown_canvases());
        self.drag = None;
        self.dirty = true;
        cx.notify();
    }

    /// Enciende o apaga el lienzo vertical. Al encenderlo, Instagram y TikTok
    /// pasan a él; al apagarlo, se desactivan los destinos que sólo tienen
    /// sentido en vertical (como una segunda señal de YouTube).
    pub fn set_vertical_enabled(&mut self, on: bool, cx: &mut Context<Self>) {
        self.config.vertical.enabled = on;
        for dest in self.config.destinations.iter_mut() {
            if on && dest.platform.is_vertical() {
                dest.canvas = Canvas::Vertical;
            }
            if !on && dest.needs_vertical() {
                dest.enabled = false;
            }
        }
        self.vertical_changed(cx);
    }

    /// Activa o desactiva un destino, también en pleno directo: se suma al
    /// momento y, para quitarlo, se pide confirmación. Un destino del lienzo
    /// vertical enciende ese lienzo.
    pub fn set_destination_enabled(&mut self, id: u64, on: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(dest) = self.config.destinations.iter().find(|d| d.id == id).cloned() else { return };
        let streaming = self.engine.is_streaming();
        if on {
            if !dest.is_configured() {
                // Sin clave no se puede activar: se abre su configuración, desplegada.
                settings::open_destination(self, id, window, cx);
                return;
            }
            if dest.needs_vertical() && !self.config.vertical.enabled {
                self.set_vertical_enabled(true, cx);
            }
            self.set_dest_flag(id, true);
            if streaming && let Err(error) = self.engine.add_destination(&dest, &self.config) {
                self.set_dest_flag(id, false);
                window.push_notification(
                    Notification::error(format!("{error:#}"))
                        .title(trf!("No se pudo emitir a {}", "Couldn't stream to {}", dest.name)),
                    cx,
                );
            }
            self.stats = self.engine.stats();
            self.settings_changed(cx);
            return;
        }
        let sending: Vec<u64> = if streaming { self.engine.stats().dests.iter().map(|d| d.id).collect() } else { Vec::new() };
        if !sending.contains(&id) {
            self.set_dest_flag(id, false);
            self.settings_changed(cx);
            return;
        }
        let last = sending.iter().all(|other| *other == id);
        let (title, detail, confirm) = if last {
            (
                tr("¿Detener la transmisión?", "Stop streaming?").to_string(),
                trf!("{} es el único destino en directo.", "{} is the only live destination.", dest.name),
                tr("Detener", "Stop"),
            )
        } else {
            (
                trf!("¿Dejar de emitir a {}?", "Stop streaming to {}?", dest.name),
                tr("El resto de destinos sigue en directo.", "The other destinations stay live.").to_string(),
                tr("Dejar de emitir", "Stop streaming"),
            )
        };
        let answer =
            window.prompt(PromptLevel::Warning, &title, Some(&detail), &[confirm, tr("Cancelar", "Cancel")], cx);
        cx.spawn_in(window, async move |this, cx| {
            if answer.await != Ok(0) {
                return;
            }
            this.update_in(cx, |m, window, cx| {
                m.set_dest_flag(id, false);
                if last && m.engine.is_streaming() {
                    m.toggle_stream(window, cx);
                } else {
                    m.engine.remove_destination(id);
                    m.stats = m.engine.stats();
                }
                m.settings_changed(cx);
            })
            .ok();
        })
        .detach();
    }

    fn set_dest_flag(&mut self, id: u64, enabled: bool) {
        if let Some(dest) = self.config.destinations.iter_mut().find(|d| d.id == id) {
            dest.enabled = enabled && dest.is_configured();
        }
    }

    pub fn set_transition(&mut self, kind: Option<TransitionKind>, duration_ms: Option<u32>, cx: &mut Context<Self>) {
        if let Some(kind) = kind {
            self.config.transition.kind = kind;
        }
        if let Some(ms) = duration_ms {
            self.config.transition.duration_ms = ms;
        }
        self.engine.set_transition(self.config.transition);
        self.dirty = true;
        cx.notify();
    }

    pub fn set_viewers(&mut self, platform: Platform, count: Option<u64>, cx: &mut Context<Self>) {
        let slot = match platform {
            Platform::Twitch => &mut self.viewers.twitch,
            Platform::YouTube => &mut self.viewers.youtube,
            _ => return,
        };
        if *slot != count {
            *slot = count;
            cx.notify();
        }
    }

    pub fn is_live(&self) -> bool {
        self.engine.is_streaming() || self.engine.is_recording()
    }

    pub fn has_chat_accounts(&self) -> bool {
        self.config.twitch.is_some() || self.config.youtube.is_some() || self.config.kick.is_some()
    }

    pub fn toggle_chat_panel(&mut self, cx: &mut Context<Self>) {
        if self.has_chat_accounts() {
            self.config.ui.twitch_panel = !self.config.ui.twitch_panel;
            self.settings_changed(cx);
        }
    }

    /// Agranda (o reduce) la letra del chat.
    pub fn zoom_chat(&mut self, steps: i32, cx: &mut Context<Self>) {
        self.config.ui.chat_zoom = (self.config.ui.chat_zoom + steps).clamp(-3, 10);
        self.chat_look_changed(cx);
    }

    /// Tras cambiar el aspecto del chat en `config.ui`.
    pub fn chat_look_changed(&mut self, cx: &mut Context<Self>) {
        self.chat.update(cx, |c, cx| c.set_look(&self.config.ui, cx));
        self.settings_changed(cx);
    }

    /// Muestra (o quita) un mensaje del chat en el directo. Si la escena activa
    /// no tiene fuente «Chat individual», se añade una abajo a la izquierda.
    pub fn show_chat_highlight(&mut self, highlight: Option<crate::config::ChatHighlight>, cx: &mut Context<Self>) {
        self.engine.set_chat_highlight(highlight.clone());
        let missing =
            highlight.is_some() && !self.config.active_scene().sources.iter().any(|s| matches!(s.kind, SourceKind::Chat(_)));
        self.chat_highlight = highlight;
        if missing {
            let selected = self.selected;
            self.add_source(tr("Chat individual", "Chat message").into(), SourceKind::Chat(Default::default()), cx);
            // Que aparezca no debe quitar la selección con la que se estaba trabajando.
            self.selected = selected;
        }
        cx.notify();
    }

    // ----- cambios -----

    /// Tras modificar la escena activa: actualiza el motor, lo apunta en el
    /// historial de deshacer y marca para guardar.
    pub fn scene_changed(&mut self, cx: &mut Context<Self>) {
        // Una fuente pegada o recuperada al deshacer vuelve junto a las de su carpeta.
        self.config.active_scene_mut().normalize_folders();
        self.note_scene_switch();
        self.countdowns_on_shown();
        self.history.record(&self.config.scenes, self.config.active_scene, true);
        self.engine.set_scenes(&self.config.scenes);
        self.engine.set_scene(self.config.active_scene());
        self.dirty = true;
        cx.notify();
    }

    /// Al cambiar las pantallas conectadas, pone al día las capturas: el sistema
    /// da otro id a la que se apaga y vuelve, y se reconoce por su UUID. Las de
    /// antes, sin UUID, lo toman de la pantalla que tienen si está conectada.
    /// No es una edición: no deja paso de deshacer.
    fn sync_displays(&mut self, cx: &mut Context<Self>) {
        let ids = crate::engine::sys::active_displays();
        if ids == self.displays_seen {
            return;
        }
        let displays: Vec<(u32, String)> = ids.iter().map(|&id| (id, crate::engine::sys::display_uuid(id))).collect();
        self.displays_seen = ids;
        let mut changed = false;
        for source in self.config.scenes.iter_mut().flat_map(|s| &mut s.sources) {
            changed |= source.sync_display(&displays);
        }
        if !changed {
            return;
        }
        self.history.patch(|source| source.sync_display(&displays));
        self.engine.set_scenes(&self.config.scenes);
        self.engine.set_scene(self.config.active_scene());
        self.dirty = true;
        cx.notify();
    }

    // ----- deshacer, rehacer, copiar y pegar -----

    pub fn can_undo(&self) -> bool {
        self.history.can_undo()
    }

    pub fn can_redo(&self) -> bool {
        self.history.can_redo()
    }

    pub fn undo(&mut self, cx: &mut Context<Self>) {
        self.drag = None;
        // Lo que aún no se hubiera registrado (p. ej. un arrastre a medias) es el último paso.
        self.history.record(&self.config.scenes, self.config.active_scene, false);
        if let Some(step) = self.history.undo() {
            self.restore(step, cx);
        }
    }

    pub fn redo(&mut self, cx: &mut Context<Self>) {
        self.drag = None;
        self.history.record(&self.config.scenes, self.config.active_scene, false);
        if let Some(step) = self.history.redo() {
            self.restore(step, cx);
        }
    }

    fn restore(&mut self, step: history::Step, cx: &mut Context<Self>) {
        let mut scenes = step.scenes;
        history::keep_countdown_state(&mut scenes, &self.config.scenes);
        history::keep_folding(&mut scenes, &self.config.scenes);
        let prev = std::mem::replace(&mut self.config.scenes, scenes);
        // Un paso anterior a activar el lienzo vertical no tiene sus posiciones.
        self.config.ensure_vertical_layouts();
        let current = (self.config.active_scene, self.selected);
        (self.config.active_scene, self.selected) =
            history::focus_after(&prev, &self.config.scenes, current, step.active_scene);
        self.scene_changed(cx);
    }

    pub fn has_clip(&self) -> bool {
        self.clipboard.is_some()
    }

    /// Ctrl+C: la fuente seleccionada si se estaba trabajando con fuentes; si no, la escena activa.
    fn copy_selection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.selected.filter(|_| self.target == EditTarget::Sources) {
            Some(id) => self.copy_source(id, window, cx),
            None => self.copy_scene(self.config.active_scene, window, cx),
        }
    }

    pub fn copy_scene(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(scene) = self.config.scenes.iter().find(|s| s.id == id) else { return };
        self.set_clip(Clip::Scene(scene.clone()), window, cx);
    }

    pub fn copy_source(&mut self, id: u64, window: &mut Window, cx: &mut Context<Self>) {
        // La fuente completa, con su posición en cada lienzo.
        let Some(source) = self.config.active_scene().sources.iter().find(|s| s.id == id) else { return };
        self.set_clip(Clip::Source(source.clone()), window, cx);
    }

    fn set_clip(&mut self, clip: Clip, window: &mut Window, cx: &mut Context<Self>) {
        window.push_notification(Notification::info(trf!("{} copiada", "{} copied", clip.label())), cx);
        self.clipboard = Some(clip);
        cx.notify();
    }

    /// Ctrl+V: una escena se pega tras la activa; una fuente, encima de todo en la escena activa.
    pub fn paste(&mut self, cx: &mut Context<Self>) {
        match self.clipboard.clone() {
            Some(Clip::Scene(scene)) => self.paste_scene(&scene, cx),
            Some(Clip::Source(source)) => self.paste_source(&source, cx),
            None => {}
        }
    }

    fn paste_scene(&mut self, scene: &Scene, cx: &mut Context<Self>) {
        let copy = clipboard::scene_for(&self.config.scenes, scene);
        let at = self.config.scenes.iter().position(|s| s.id == self.config.active_scene).map_or(0, |ix| ix + 1);
        self.config.active_scene = copy.id;
        self.config.scenes.insert(at.min(self.config.scenes.len()), copy);
        self.selected = None;
        self.target = EditTarget::Scenes;
        self.scene_changed(cx);
    }

    fn paste_source(&mut self, source: &Source, cx: &mut Context<Self>) {
        let copy = clipboard::source_for(self.config.active_scene(), source);
        self.selected = Some(copy.id);
        self.selected_folder = None;
        self.config.active_scene_mut().sources.push(copy);
        self.target = EditTarget::Sources;
        self.scene_changed(cx);
    }

    /// Clic en una fila de escena: la activa y hace que Ctrl+C copie escenas.
    fn focus_scene(&mut self, id: u64, cx: &mut Context<Self>) {
        self.target = EditTarget::Scenes;
        self.select_scene(id, cx);
        cx.notify();
    }

    /// Clic en una fila de fuente: la selecciona y hace que Ctrl+C copie fuentes.
    fn focus_source(&mut self, id: u64, cx: &mut Context<Self>) {
        self.target = EditTarget::Sources;
        self.selected = Some(id);
        self.selected_folder = None;
        cx.notify();
    }

    /// Un deslizador de volumen por canal de aplicación: se crean con el canal
    /// y se sueltan con él.
    fn sync_app_sliders(&mut self, cx: &mut Context<Self>) {
        let apps = &self.config.audio.apps;
        if apps.len() == self.app_sliders.len() && apps.iter().zip(&self.app_sliders).all(|(app, slider)| app.id == slider.0) {
            return;
        }
        let mut old = std::mem::take(&mut self.app_sliders);
        for (id, volume) in apps.iter().map(|app| (app.id, app.volume)).collect::<Vec<_>>() {
            if let Some(at) = old.iter().position(|slider| slider.0 == id) {
                self.app_sliders.push(old.swap_remove(at));
                continue;
            }
            let slider = cx.new(|_| SliderState::new().min(0.).max(1.5).step(0.01).default_value(volume));
            let changed = cx.subscribe(&slider, move |this: &mut Self, _, ev: &SliderEvent, cx| {
                let (SliderEvent::Change(value) | SliderEvent::Release(value)) = ev;
                if let Some(app) = this.config.audio.apps.iter_mut().find(|app| app.id == id) {
                    app.volume = value.start();
                }
                match ev {
                    SliderEvent::Change(_) => this.audio_volume_dragging(cx),
                    SliderEvent::Release(_) => this.audio_changed(cx),
                }
            });
            self.app_sliders.push((id, slider, changed));
        }
    }

    pub fn audio_changed(&mut self, cx: &mut Context<Self>) {
        self.sync_app_sliders(cx);
        self.engine.apply_audio(&self.config.audio);
        self.dirty = true;
        cx.notify();
    }

    fn audio_volume_dragging(&mut self, cx: &mut Context<Self>) {
        self.engine.apply_audio(&self.config.audio);
        self.dirty = true;
        self.audio_signal.update(cx, |_, cx| cx.notify());
    }

    pub fn video_changed(&mut self, cx: &mut Context<Self>) {
        self.engine.set_video(&self.config.video);
        self.dirty = true;
        cx.notify();
    }

    /// Cambia los fps del lienzo. Como en Ajustes → Vídeo, no mientras se
    /// emite o se graba: el motor no los aplicaría y la configuración mentiría.
    pub fn set_fps(&mut self, fps: u32, cx: &mut Context<Self>) {
        if self.is_live() || self.config.video.fps == fps {
            return;
        }
        self.config.video.fps = fps;
        self.video_changed(cx);
    }

    pub fn toggle_eco_preview(&mut self, cx: &mut Context<Self>) {
        self.config.video.eco_preview = !self.config.video.eco_preview;
        self.video_changed(cx);
    }

    pub fn settings_changed(&mut self, cx: &mut Context<Self>) {
        self.dirty = true;
        // Diferido: quien cambia algo puede estar dentro del chat (sería un doble préstamo).
        let (chat, rule) = (self.chat.clone(), self.alert_rule());
        cx.defer(move |cx| chat.update(cx, |c, cx| c.set_alert_rule(rule, cx)));
        cx.notify();
    }

    /// Avisos de moderadores: los elegidos en Ajustes, mencionando cualquiera de las cuentas.
    pub fn alert_rule(&self) -> super::chat::AlertRule {
        let c = &self.config;
        let channels = c.twitch.iter().map(|t| t.login.clone()).chain(c.kick.iter().map(|k| k.slug.clone()));
        super::chat::AlertRule::new(&c.ui.alert_moderators, channels)
    }

    pub fn save_now(&mut self) {
        self.dirty = false;
        if let Err(e) = self.config.save() {
            log::warn!("No se pudo guardar la configuración: {e}");
        }
    }

    // ----- escenas -----

    fn select_scene(&mut self, id: u64, cx: &mut Context<Self>) {
        if self.config.active_scene != id {
            self.config.active_scene = id;
            self.selected = None;
            self.scene_changed(cx);
        }
    }

    /// La siguiente de la lista (o la anterior, con `step` -1), dando la vuelta.
    pub(super) fn step_scene(&mut self, step: isize, cx: &mut Context<Self>) {
        let scenes = &self.config.scenes;
        let current = scenes.iter().position(|s| s.id == self.config.active_scene);
        if let Some(i) = current {
            let next = (i as isize + step).rem_euclid(scenes.len() as isize) as usize;
            self.select_scene(scenes[next].id, cx);
        }
    }

    /// Apunta qué escena había antes si la activa ha cambiado (por cualquier
    /// camino: clic, atajo, deshacer, borrar…).
    fn note_scene_switch(&mut self) {
        if self.config.active_scene != self.scene_now {
            self.scene_before = Some(self.scene_now);
            self.scene_now = self.config.active_scene;
        }
    }

    /// Vuelve a la escena que estaba antes; otra vez, a la de ahora.
    pub(super) fn last_scene(&mut self, cx: &mut Context<Self>) {
        self.note_scene_switch();
        let before = self.scene_before.filter(|id| self.config.scenes.iter().any(|s| s.id == *id));
        if let Some(id) = before {
            self.select_scene(id, cx);
        }
    }

    /// Inicia las cuentas atrás de la escena activa o, si alguna corre, las pausa.
    fn toggle_countdowns(&mut self, cx: &mut Context<Self>) {
        let now = now_ms();
        let countdowns: Vec<(u64, bool)> = self
            .config
            .active_scene()
            .sources
            .iter()
            .filter_map(|s| match &s.kind {
                SourceKind::Countdown(c) => Some((s.id, c.is_running(now))),
                _ => None,
            })
            .collect();
        let pause = countdowns.iter().any(|(_, running)| *running);
        for (id, running) in countdowns {
            if running == pause {
                self.edit_countdown(id, |c| c.toggle(now), cx);
            }
        }
    }

    pub fn run_mouse_action(&mut self, action: MouseAction, cx: &mut Context<Self>) {
        match action {
            MouseAction::NextScene => self.step_scene(1, cx),
            MouseAction::PreviousScene => self.step_scene(-1, cx),
            MouseAction::LastScene => self.last_scene(cx),
            MouseAction::Scene(id) => {
                if self.config.scenes.iter().any(|s| s.id == id) {
                    self.select_scene(id, cx);
                }
            }
            MouseAction::ToggleMic => {
                self.config.audio.mic_muted = !self.config.audio.mic_muted;
                self.audio_changed(cx);
            }
            MouseAction::ToggleSystemAudio => {
                self.config.audio.system_muted = !self.config.audio.system_muted;
                self.audio_changed(cx);
            }
            MouseAction::ToggleCountdowns => self.toggle_countdowns(cx),
            MouseAction::ClearChatHighlight => {
                if self.chat_highlight.is_some() {
                    self.show_chat_highlight(None, cx);
                }
            }
            // Necesitan la ventana: las hace `Shell::run_action`.
            MouseAction::ToggleStream | MouseAction::ToggleRecord | MouseAction::ToggleWindow | MouseAction::SaveReplay => {}
        }
    }

    /// Lo que se acaba de ver de los programas con escena automática: por
    /// cuáles se preguntó (`asked`) y cuáles están abiertos (`open`), en
    /// minúsculas. Si uno se ha abierto o cerrado desde la vez anterior, pasa a
    /// la escena de su regla.
    pub fn programs_seen(&mut self, asked: Vec<String>, open: Vec<String>, cx: &mut Context<Self>) {
        let before = self.auto_seen.replace((asked, open.clone()));
        // La primera vez sólo se anota: un juego que ya estaba abierto no «se abre».
        let Some((asked_before, open_before)) = before else { return };
        if self.config.auto_scenes_live_only && !(self.engine.is_streaming() || self.engine.is_recording()) {
            return;
        }
        let mut target = None;
        for rule in self.config.auto_scenes.iter().filter(|rule| rule.enabled) {
            let name = rule.app.to_lowercase();
            // Por un programa recién añadido aún no se preguntaba: tampoco «se abre».
            if !asked_before.contains(&name) {
                continue;
            }
            let (scene, what) = match (open_before.contains(&name), open.contains(&name)) {
                (false, true) => (rule.on_open, "se abrió"),
                (true, false) => (rule.on_close, "se cerró"),
                _ => continue,
            };
            if let Some(scene) = scene.filter(|id| self.config.scenes.iter().any(|s| s.id == *id)) {
                log::info!("Escena automática: {what} «{}»", rule.app);
                target = Some(scene);
            }
        }
        if let Some(scene) = target {
            self.select_scene(scene, cx);
        }
    }

    /// Ajustes → General: una escena automática para el programa `app`.
    pub fn add_auto_scene(&mut self, app: &str, cx: &mut Context<Self>) {
        let app = app.trim();
        if !app.is_empty() && !self.config.auto_scenes.iter().any(|rule| rule.is(app)) {
            self.config.auto_scenes.push(AutoScene { app: app.to_string(), enabled: true, on_open: None, on_close: None });
            self.settings_changed(cx);
        }
    }

    /// Cambia algo de la escena automática de `app`.
    pub fn edit_auto_scene(&mut self, app: &str, cx: &mut Context<Self>, edit: impl FnOnce(&mut AutoScene)) {
        if let Some(rule) = self.config.auto_scenes.iter_mut().find(|rule| rule.is(app)) {
            edit(rule);
            self.settings_changed(cx);
        }
    }

    pub fn remove_auto_scene(&mut self, app: &str, cx: &mut Context<Self>) {
        self.config.auto_scenes.retain(|rule| !rule.is(app));
        self.settings_changed(cx);
    }

    pub fn set_auto_scenes_live_only(&mut self, on: bool, cx: &mut Context<Self>) {
        self.config.auto_scenes_live_only = on;
        self.settings_changed(cx);
    }

    /// Ajustes → General: la siguiente combinación de teclas que se pulse se asigna.
    pub fn learn_key(&mut self, on: bool, cx: &mut Context<Self>) {
        self.key_learning = on;
        cx.notify();
    }

    /// La combinación pulsada mientras se esperaba una; `None`: Escape, no se asigna.
    pub fn key_learned(&mut self, combo: Option<(u8, u32)>, cx: &mut Context<Self>) {
        if !self.key_learning {
            return;
        }
        self.key_learning = false;
        if let Some((mods, key)) = combo
            && !self.config.hotkeys.iter().any(|b| b.combo() == (mods, key))
        {
            self.config.hotkeys.push(KeyBinding { mods, key, action: MouseAction::NextScene });
        }
        self.settings_changed(cx);
    }

    pub fn set_key_action(&mut self, combo: (u8, u32), action: MouseAction, cx: &mut Context<Self>) {
        if let Some(binding) = self.config.hotkeys.iter_mut().find(|b| b.combo() == combo) {
            binding.action = action;
            self.settings_changed(cx);
        }
    }

    pub fn remove_key(&mut self, combo: (u8, u32), cx: &mut Context<Self>) {
        self.config.hotkeys.retain(|b| b.combo() != combo);
        self.keys_rejected.retain(|c| *c != combo);
        self.settings_changed(cx);
    }

    /// Lo que hace la combinación `combo`, si está asignada.
    pub fn key_action(&self, combo: (u8, u32)) -> Option<MouseAction> {
        self.config.hotkeys.iter().find(|b| b.combo() == combo).map(|b| b.action)
    }

    /// Los atajos que Windows no ha dejado registrar (llega de su hilo).
    pub fn set_keys_rejected(&mut self, rejected: Vec<(u8, u32)>, cx: &mut Context<Self>) {
        if self.keys_rejected != rejected {
            self.keys_rejected = rejected;
            cx.notify();
        }
    }

    pub fn set_quiet_hotkeys(&mut self, on: bool, cx: &mut Context<Self>) {
        self.config.ui.quiet_hotkeys = on;
        self.dirty = true;
        cx.notify();
    }

    /// Pulsación de un botón extra del ratón (llega del hilo del event tap).
    pub(super) fn mouse_button_pressed(&mut self, button: i64, cx: &mut Context<Self>) {
        if self.mouse_learning {
            self.mouse_learning = false;
            if !self.config.mouse_buttons.iter().any(|b| b.button == button) {
                self.config.mouse_buttons.push(MouseBinding { button, action: MouseAction::NextScene });
            }
            self.apply_mouse_buttons(cx);
            self.settings_changed(cx);
            return;
        }
        if let Some(binding) = self.config.mouse_buttons.iter().find(|b| b.button == button).copied() {
            self.run_mouse_action(binding.action, cx);
        }
    }

    /// Ajustes → Ratón: el siguiente botón extra que se pulse se asigna.
    pub fn learn_mouse_button(&mut self, on: bool, cx: &mut Context<Self>) {
        self.mouse_learning = on;
        self.apply_mouse_buttons(cx);
        cx.notify();
    }

    /// Cambia el idioma de la interfaz: menús y ventanas salen ya en el nuevo.
    pub fn set_language(&mut self, language: crate::i18n::Language, cx: &mut Context<Self>) {
        self.config.ui.language = language;
        crate::i18n::apply(language);
        super::set_menus(cx);
        self.settings_changed(cx);
        cx.refresh_windows();
    }

    /// Ajustes → General: buscar versiones nuevas de la app.
    /// Pausa o reanuda la vista previa (el directo y la grabación no cambian).
    pub fn set_preview_paused(&mut self, paused: bool, cx: &mut Context<Self>) {
        self.config.ui.preview_paused = paused;
        self.dirty = true;
        cx.notify();
    }

    pub fn set_preview_while_covered(&mut self, on: bool, cx: &mut Context<Self>) {
        self.config.ui.preview_while_covered = on;
        self.dirty = true;
        cx.notify();
    }

    pub fn set_close_quits_live(&mut self, on: bool, cx: &mut Context<Self>) {
        self.config.ui.close_quits_live = on;
        self.dirty = true;
        cx.notify();
    }

    pub fn set_check_updates(&mut self, on: bool, cx: &mut Context<Self>) {
        self.config.check_updates = on;
        self.updater.update(cx, |u, cx| u.set_auto(on, cx));
        self.settings_changed(cx);
    }

    pub fn set_mouse_action(&mut self, button: i64, action: MouseAction, cx: &mut Context<Self>) {
        if let Some(binding) = self.config.mouse_buttons.iter_mut().find(|b| b.button == button) {
            binding.action = action;
            self.settings_changed(cx);
        }
    }

    pub fn remove_mouse_button(&mut self, button: i64, cx: &mut Context<Self>) {
        self.config.mouse_buttons.retain(|b| b.button != button);
        self.apply_mouse_buttons(cx);
        self.settings_changed(cx);
    }

    /// El gancho del ratón se pone al asignar el primer botón; después sólo
    /// cambia qué botones captura.
    fn apply_mouse_buttons(&mut self, cx: &mut Context<Self>) {
        let wanted = self.mouse_learning || !self.config.mouse_buttons.is_empty();
        // En los tests no se toca el ratón del sistema.
        if self.mouse_hook.is_none() && wanted && !cfg!(test) {
            let (tx, rx) = async_channel::unbounded::<i64>();
            self.mouse_hook = Some(::platform::input::MouseButtonHook::start(move |button| {
                let _ = tx.try_send(button);
            }));
            cx.spawn(async move |this, cx| {
                while let Ok(button) = rx.recv().await {
                    if this.update(cx, |this, cx| this.mouse_button_pressed(button, cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        if let Some(hook) = &self.mouse_hook {
            hook.set_buttons(self.config.mouse_buttons.iter().map(|b| b.button));
            hook.set_learning(self.mouse_learning);
        }
    }

    /// Atajos Ctrl+1…Ctrl+9.
    fn select_scene_index(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(id) = self.config.scenes.get(index).map(|s| s.id) {
            self.select_scene(id, cx);
        }
    }

    pub fn add_scene(&mut self, cx: &mut Context<Self>) {
        let scene = Scene::new(trf!("Escena {}", "Scene {}", self.config.scenes.len() + 1));
        self.config.active_scene = scene.id;
        self.config.scenes.push(scene);
        self.selected = None;
        self.scene_changed(cx);
    }

    /// Añade una escena ya armada (de una plantilla) y la activa.
    pub fn add_template_scene(&mut self, scene: crate::config::Scene, cx: &mut Context<Self>) {
        self.config.active_scene = scene.id;
        self.config.scenes.push(scene);
        self.selected = None;
        self.scene_changed(cx);
    }

    fn duplicate_scene(&mut self, cx: &mut Context<Self>) {
        let mut copy = self.config.active_scene().clone();
        copy.id = crate::config::new_id();
        copy.name = trf!("{} (copia)", "{} (copy)", copy.name);
        copy.renew_ids();
        self.config.active_scene = copy.id;
        self.config.scenes.push(copy);
        self.selected = None;
        self.scene_changed(cx);
    }

    fn delete_scene(&mut self, cx: &mut Context<Self>) {
        if self.config.scenes.len() <= 1 {
            return;
        }
        let id = self.config.active_scene;
        if let Some(ix) = self.config.scenes.iter().position(|s| s.id == id) {
            self.config.scenes.remove(ix);
        }
        if let Some(first) = self.config.scenes.first() {
            self.config.active_scene = first.id;
        }
        self.selected = None;
        self.scene_changed(cx);
    }

    #[cfg(test)]
    pub fn rename_scene(&mut self, name: String, cx: &mut Context<Self>) {
        self.rename_scene_by_id(self.config.active_scene, name, cx);
    }

    pub fn rename_scene_by_id(&mut self, scene_id: u64, name: String, cx: &mut Context<Self>) {
        let name = name.trim();
        if !name.is_empty()
            && let Some(scene) = self.config.scenes.iter_mut().find(|s| s.id == scene_id)
        {
            scene.name = name.to_string();
            self.scene_changed(cx);
        }
    }

    // ----- fuentes -----

    /// La fuente tal como está en el lienzo que se edita (posición, recorte y
    /// visibilidad de ese lienzo).
    pub fn source(&self, id: u64) -> Option<Source> {
        let canvas = self.editing_canvas();
        self.config.active_scene().sources.iter().find(|s| s.id == id).map(|s| s.view(canvas))
    }

    /// La fuente tal como está guardada (posición del lienzo principal).
    pub fn source_mut(&mut self, id: u64) -> Option<&mut Source> {
        self.config.active_scene_mut().sources.iter_mut().find(|s| s.id == id)
    }

    /// Edita la fuente tal como está en el lienzo que se edita: los cambios de
    /// posición, recorte y visibilidad van a ese lienzo; el resto, a la fuente.
    pub fn edit_source<R>(&mut self, id: u64, edit: impl FnOnce(&mut Source) -> R) -> Option<R> {
        let canvas = self.editing_canvas();
        let source = self.source_mut(id)?;
        if canvas == Canvas::Main {
            return Some(edit(source));
        }
        let mut view = source.view(canvas);
        let result = edit(&mut view);
        source.apply_view(canvas, view);
        Some(result)
    }

    /// Vuelve a abrir la captura de una fuente (p. ej. recargar una página web).
    pub fn reload_source(&mut self, id: u64) {
        if let Some(source) = self.config.active_scene().sources.iter().find(|s| s.id == id) {
            self.engine.restart_capture(&source.kind);
        }
    }

    pub fn add_source(&mut self, name: String, kind: SourceKind, cx: &mut Context<Self>) -> u64 {
        let source = self.config.new_source(name, kind);
        let id = source.id;
        self.config.active_scene_mut().sources.push(source);
        self.selected = Some(id);
        self.selected_folder = None;
        self.scene_changed(cx);
        id
    }

    /// Borra la fuente seleccionada o, si lo seleccionado es una carpeta, la
    /// carpeta con sus fuentes.
    fn delete_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.selected.take() {
            self.config.active_scene_mut().sources.retain(|s| s.id != id);
            self.scene_changed(cx);
        } else if let Some(folder) = self.selected_folder() {
            self.delete_folder(folder, cx);
        }
    }

    /// Suelta en la lista lo que se arrastra (una fuente o una carpeta entera)
    /// sobre una fila: otra fuente o la cabecera de una carpeta.
    fn drop_in_list(&mut self, item: Spot, onto: Spot, cx: &mut Context<Self>) {
        let moved = match item {
            Spot::Source(id) => {
                self.focus_source(id, cx);
                self.config.active_scene_mut().drop_source(id, onto)
            }
            Spot::Folder(id) => {
                self.focus_folder(id, cx);
                self.config.active_scene_mut().drop_folder(id, onto)
            }
        };
        if moved {
            self.scene_changed(cx);
        }
    }

    /// `delta` > 0 trae hacia el frente la fuente o la carpeta seleccionada.
    fn reorder_selected(&mut self, delta: i32, cx: &mut Context<Self>) {
        let folder = self.selected_folder();
        let scene = self.config.active_scene_mut();
        let moved = match (self.selected, folder) {
            (Some(id), _) => scene.step_source(id, delta),
            (None, Some(id)) => scene.step_folder(id, delta),
            (None, None) => false,
        };
        if moved {
            self.scene_changed(cx);
        }
    }

    // ----- carpetas de fuentes -----

    /// La carpeta elegida en la lista: sólo cuenta sin fuente seleccionada y
    /// mientras siga en la escena activa.
    pub fn selected_folder(&self) -> Option<u64> {
        self.selected_folder.filter(|id| self.selected.is_none() && self.config.active_scene().folder(*id).is_some())
    }

    /// Clic en la cabecera de una carpeta.
    pub fn focus_folder(&mut self, id: u64, cx: &mut Context<Self>) {
        self.target = EditTarget::Sources;
        self.selected = None;
        self.selected_folder = Some(id);
        cx.notify();
    }

    /// Carpeta nueva en la escena activa; con `with`, con esa fuente dentro.
    pub fn add_folder(&mut self, with: Option<u64>, cx: &mut Context<Self>) -> u64 {
        let scene = self.config.active_scene_mut();
        let name = (1..)
            .map(|n| trf!("Carpeta {}", "Folder {}", n))
            .find(|name| !scene.folders.iter().any(|f| f.name == *name))
            .expect("siempre hay un nombre libre");
        let id = scene.add_folder(name, with);
        self.focus_folder(id, cx);
        self.scene_changed(cx);
        id
    }

    pub fn rename_folder(&mut self, id: u64, name: String, cx: &mut Context<Self>) {
        let name = name.trim();
        if !name.is_empty()
            && let Some(folder) = self.config.active_scene_mut().folder_mut(id)
        {
            folder.name = name.to_string();
            self.scene_changed(cx);
        }
    }

    /// Pliega o despliega la carpeta. Es cómo se mira la lista, no una
    /// edición: se guarda, pero no deja paso de deshacer.
    pub fn fold_folder(&mut self, id: u64, cx: &mut Context<Self>) {
        if let Some(folder) = self.config.active_scene_mut().folder_mut(id) {
            folder.collapsed = !folder.collapsed;
            self.dirty = true;
            cx.notify();
        }
    }

    /// Cambia las carpetas de la escena activa; `edit` devuelve si ha cambiado algo.
    fn edit_folders(&mut self, cx: &mut Context<Self>, edit: impl FnOnce(&mut Scene, Canvas) -> bool) {
        let canvas = self.editing_canvas();
        if edit(self.config.active_scene_mut(), canvas) {
            self.scene_changed(cx);
        }
    }

    /// Oculta de una vez las fuentes de la carpeta en el lienzo que se edita,
    /// o vuelve a mostrar las que se veían.
    pub fn toggle_folder_shown(&mut self, id: u64, cx: &mut Context<Self>) {
        self.edit_folders(cx, |scene, canvas| {
            let show = !scene.folder_shown(id, canvas);
            scene.show_folder(id, canvas, show)
        });
    }

    /// Bloquea la posición de todas las fuentes de la carpeta, o las desbloquea.
    pub fn toggle_folder_locked(&mut self, id: u64, cx: &mut Context<Self>) {
        self.edit_folders(cx, |scene, _| {
            let lock = !scene.folder_locked(id);
            scene.lock_folder(id, lock)
        });
    }

    /// Quita la carpeta y deja sus fuentes sueltas donde están.
    pub fn dissolve_folder(&mut self, id: u64, cx: &mut Context<Self>) {
        self.edit_folders(cx, |scene, _| scene.dissolve_folder(id));
    }

    /// Borra la carpeta con todas sus fuentes.
    pub fn delete_folder(&mut self, id: u64, cx: &mut Context<Self>) {
        self.edit_folders(cx, |scene, _| scene.remove_folder(id));
    }

    /// Mete la fuente en una carpeta o la saca (`None`).
    pub fn move_to_folder(&mut self, source: u64, folder: Option<u64>, cx: &mut Context<Self>) {
        self.focus_source(source, cx);
        self.edit_folders(cx, |scene, _| scene.set_folder(source, folder));
    }

    fn nudge(&mut self, dx: f32, dy: f32, cx: &mut Context<Self>) {
        let Some(id) = self.selected else { return };
        let moved = self.edit_source(id, |source| {
            if !source.locked {
                source.x += dx;
                source.y += dy;
            }
            !source.locked
        });
        if moved == Some(true) {
            self.scene_changed(cx);
        }
    }

    /// Ajusta la fuente al lienzo respetando su proporción nativa.
    pub fn fit_to_canvas(&mut self, id: u64, cx: &mut Context<Self>) {
        let (cw, ch) = (self.canvas().0 as f32, self.canvas().1 as f32);
        let native = self.engine.native_size(id);
        let fitted = self.edit_source(id, |source| {
            // Con recorte se ajusta la parte visible, no la imagen completa.
            let (nw, nh) = native.map(|n| source.crop.visible(n)).unwrap_or((source.w.max(1.), source.h.max(1.)));
            let scale = (cw / nw).min(ch / nh);
            source.w = (nw * scale).round();
            source.h = (nh * scale).round();
            source.x = ((cw - source.w) / 2.).round();
            source.y = ((ch - source.h) / 2.).round();
        });
        if fitted.is_some() {
            self.scene_changed(cx);
        }
    }

    pub fn center_source(&mut self, id: u64, cx: &mut Context<Self>) {
        let (cw, ch) = (self.canvas().0 as f32, self.canvas().1 as f32);
        let centered = self.edit_source(id, |source| {
            source.x = ((cw - source.w) / 2.).round();
            source.y = ((ch - source.h) / 2.).round();
        });
        if centered.is_some() {
            self.scene_changed(cx);
        }
    }

    // ----- cuenta atrás -----

    /// Modifica una cuenta atrás sin notificar todavía (`(cambió, redimensionó)`).
    pub(super) fn edit_countdown_silent(&mut self, id: u64, edit: impl FnOnce(&mut Countdown)) -> (bool, bool) {
        let editing_canvas = self.editing_canvas();
        let Some(source) = self.source_mut(id) else { return (false, false) };
        let SourceKind::Countdown(countdown) = &mut source.kind else { return (false, false) };
        let before = countdown.clone();
        edit(countdown);
        if *countdown == before {
            return (false, false);
        }
        let after = countdown.clone();
        // La caja se reajusta en cada lienzo que tenga su propia posición.
        let mut resized = relayout_countdown(source, &before, &after);
        if source.vertical.is_some() {
            let mut view = source.view(Canvas::Vertical);
            if relayout_countdown(&mut view, &before, &after) {
                source.apply_view(Canvas::Vertical, view);
                resized |= editing_canvas == Canvas::Vertical;
            }
        }
        (true, resized)
    }

    /// Modifica una cuenta atrás. Si cambia el tamaño de su texto, la caja se
    /// redimensiona alrededor de su centro conservando la escala que tuviera.
    /// Devuelve `true` si la caja ha cambiado.
    pub fn edit_countdown(&mut self, id: u64, edit: impl FnOnce(&mut Countdown), cx: &mut Context<Self>) -> bool {
        let (changed, resized) = self.edit_countdown_silent(id, edit);
        if changed {
            self.scene_changed(cx);
        }
        resized
    }

    /// Inicia, pausa o reanuda (y, si había terminado, vuelve a empezar).
    pub fn countdown_toggle(&mut self, id: u64, cx: &mut Context<Self>) {
        let now = now_ms();
        self.edit_countdown(id, |c| c.toggle(now), cx);
    }

    /// Para la cuenta atrás y la devuelve a la duración completa.
    pub fn countdown_reset(&mut self, id: u64, cx: &mut Context<Self>) {
        self.edit_countdown(id, Countdown::reset, cx);
    }

    /// Aplica «al mostrar» a las cuentas atrás que acaban de pasar a verse
    /// (mostrada con el ojo o al cambiar a su escena). Las recién creadas o
    /// pegadas no cuentan: antes no existían.
    fn countdowns_on_shown(&mut self) {
        let now = now_ms();
        for source in &mut self.config.active_scene_mut().sources {
            if let SourceKind::Countdown(c) = &mut source.kind
                && source.visible
                && self.countdowns_shown.get(&source.id) == Some(&false)
            {
                c.on_shown(now);
            }
        }
        self.countdowns_shown = countdowns_shown(&self.config);
    }

    /// Devuelve la caja de la cuenta atrás a su tamaño real (1:1), sin moverle el centro.
    pub fn countdown_actual_size(&mut self, id: u64, cx: &mut Context<Self>) {
        let resized = self.edit_source(id, |source| {
            let SourceKind::Countdown(countdown) = &source.kind else { return false };
            let Some((w, h)) = compositor::countdown_size(countdown) else { return false };
            let (cx_, cy_) = (source.x + source.w / 2., source.y + source.h / 2.);
            source.set_rect(((cx_ - w / 2.).round(), (cy_ - h / 2.).round(), w, h));
            true
        });
        if resized == Some(true) {
            self.scene_changed(cx);
        }
    }

    /// Recorta una fuente manteniendo en su sitio lo que ya se veía.
    pub fn set_crop(&mut self, id: u64, crop: Crop, cx: &mut Context<Self>) {
        let native = self.engine.native_size(id);
        let changed = self.edit_source(id, |source| {
            let changed = source.kind.supports_crop() && source.crop != crop;
            if changed {
                source.set_crop(crop, native);
            }
            changed
        });
        if changed == Some(true) {
            self.scene_changed(cx);
        }
    }

    // ----- interacción con el preview (coordenadas de lienzo) -----

    /// `crop_modifier` (Alt): las esquinas recortan en vez de escalar. Los
    /// tiradores laterales siempre recortan las fuentes que lo admiten.
    fn preview_mouse_down(&mut self, pos: (f32, f32), handle_radius: f32, crop_modifier: bool, cx: &mut Context<Self>) {
        self.target = EditTarget::Sources;
        // 1) Tiradores de la fuente seleccionada.
        if let Some(source) = self.selected.and_then(|id| self.source(id)).filter(|s| !s.locked && s.visible) {
            let hit = handles(source.rect()).into_iter().find(|((hx, hy), _)| {
                (pos.0 - hx).abs() <= handle_radius && (pos.1 - hy).abs() <= handle_radius
            });
            if let Some((_, edges)) = hit {
                let corner = edges.count_ones() == 2;
                // Sin un frame todavía no se conoce el tamaño original y no se puede recortar.
                let native = self.engine.native_size(source.id).filter(|_| source.kind.supports_crop());
                let kind = match native {
                    Some(native) if !corner || crop_modifier => DragKind::Crop(edges, native),
                    _ => DragKind::Resize(edges),
                };
                self.drag = Some(Drag {
                    id: source.id,
                    kind,
                    start_mouse: pos,
                    start_rect: source.rect(),
                    start_crop: source.crop,
                });
                return;
            }
        }
        // 2) Fuente bajo el cursor, de delante hacia atrás.
        let canvas = self.editing_canvas();
        let hit = self.config.active_scene().sources.iter().rev().find_map(|source| {
            let l = source.layout(canvas);
            (l.visible && pos.0 >= l.x && pos.0 <= l.x + l.w && pos.1 >= l.y && pos.1 <= l.y + l.h)
                .then_some((source.id, source.locked, (l.x, l.y, l.w, l.h), l.crop))
        });
        match hit {
            Some((id, locked, rect, crop)) => {
                self.selected = Some(id);
                self.selected_folder = None;
                self.drag = (!locked).then_some(Drag {
                    id,
                    kind: DragKind::Move,
                    start_mouse: pos,
                    start_rect: rect,
                    start_crop: crop,
                });
            }
            None => {
                self.selected = None;
                self.selected_folder = None;
                self.drag = None;
            }
        }
        cx.notify();
    }

    fn preview_mouse_move(&mut self, pos: (f32, f32), free: bool, snap: f32, cx: &mut Context<Self>) {
        let Some(drag) = &self.drag else { return };
        let (dx, dy) = (pos.0 - drag.start_mouse.0, pos.1 - drag.start_mouse.1);
        let (sx, sy, sw, sh) = drag.start_rect;
        let (cw, ch) = (self.canvas().0 as f32, self.canvas().1 as f32);
        let mut crop = drag.start_crop;
        let rect = match drag.kind {
            DragKind::Move => {
                let snap_axis = |value: f32, size: f32, canvas: f32| {
                    [0., canvas - size, (canvas - size) / 2.]
                        .into_iter()
                        .find(|target| (value - target).abs() <= snap)
                        .unwrap_or(value)
                };
                let (x, y) = (sx + dx, sy + dy);
                let (x, y) = if free { (x, y) } else { (snap_axis(x, sw, cw), snap_axis(y, sh, ch)) };
                (x.round(), y.round(), sw, sh)
            }
            DragKind::Resize(edges) if edges.count_ones() == 1 => {
                // Lateral: cambia un solo eje.
                let (mut x, mut y, mut w, mut h) = (sx, sy, sw, sh);
                match edges {
                    LEFT => (x, w) = (sx + dx.min(sw - 16.), (sw - dx).max(16.)),
                    RIGHT => w = (sw + dx).max(16.),
                    TOP => (y, h) = (sy + dy.min(sh - 16.), (sh - dy).max(16.)),
                    _ => h = (sh + dy).max(16.),
                }
                (x.round(), y.round(), w.round(), h.round())
            }
            DragKind::Resize(edges) => {
                let right = edges & RIGHT != 0;
                let bottom = edges & BOTTOM != 0;
                let w = (sw + if right { dx } else { -dx }).max(16.);
                let h = if free { (sh + if bottom { dy } else { -dy }).max(16.) } else { w * sh / sw.max(1.) };
                let x = if right { sx } else { sx + sw - w };
                let y = if bottom { sy } else { sy + sh - h };
                (x.round(), y.round(), w.round(), h.round())
            }
            DragKind::Crop(edges, native) => {
                let (rect, new_crop) = drag_crop(edges, (dx, dy), native, drag.start_rect, drag.start_crop);
                crop = new_crop;
                rect
            }
        };
        let id = drag.id;
        let canvas = self.editing_canvas();
        if self.source_mut(id).is_some_and(|source| source.set_geometry(canvas, rect, crop)) {
            self.engine.set_source_geometry(id, canvas, rect, crop);
            // Al soltar (`preview_mouse_up`) se notifica a toda la ventana.
            self.preview_signal.update(cx, |_, cx| cx.notify());
        }
    }

    fn preview_mouse_up(&mut self, cx: &mut Context<Self>) {
        if self.drag.take().is_some() {
            // Cada arrastre es un paso propio de deshacer.
            self.history.record(&self.config.scenes, self.config.active_scene, false);
            self.dirty = true;
            cx.notify();
        }
    }

    // ----- emisión y grabación -----

    /// Botón y atajo de emisión: al iniciar, antes revisa que todo esté en
    /// orden y, si algo no lo está, pregunta si emitir igualmente.
    pub fn toggle_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.engine.is_streaming() {
            self.engine.stop_stream();
            self.stats = self.engine.stats();
            self.viewers = Viewers::default();
            cx.notify();
            return;
        }
        let problems = self.preflight();
        if problems.is_empty() {
            self.start_stream(window, cx);
            return;
        }
        let detail = problems.iter().map(|p| format!("• {p}")).collect::<Vec<_>>().join("\n");
        let answer = window.prompt(
            PromptLevel::Warning,
            tr("Revisa esto antes de emitir", "Check this before streaming"),
            Some(&detail),
            &[tr("Emitir igualmente", "Stream anyway"), tr("Cancelar", "Cancel")],
            cx,
        );
        cx.spawn_in(window, async move |this, cx| {
            if answer.await == Ok(0) {
                this.update_in(cx, |m, window, cx| m.start_stream(window, cx)).ok();
            }
        })
        .detach();
    }

    /// Inicia la emisión sin más comprobaciones.
    pub fn start_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Err(error) = self.engine.start_stream(&self.config) {
            window.push_notification(
                Notification::error(format!("{error:#}"))
                    .title(tr("No se pudo iniciar la transmisión", "Couldn't start streaming")),
                cx,
            );
        } else {
            self.youtube.read(cx).stream_started();
        }
        self.stats = self.engine.stats();
        cx.notify();
    }

    /// Páginas donde se prepara el directo de los destinos activos, sin repetir
    /// (YouTube puede tener dos señales).
    fn live_pages(&self, cx: &App) -> Vec<String> {
        let mut pages = Vec::new();
        for dest in self.config.destinations.iter().filter(|d| d.enabled) {
            let page = match (dest.platform, &self.twitch.read(cx).user, &self.config.youtube) {
                (Platform::Twitch, Some(user), _) => Some(user.edit_stream_info_url()),
                (Platform::YouTube, _, Some(account)) => {
                    account.live_page().or_else(|| Platform::YouTube.live_page().map(String::from))
                }
                (platform, _, _) => platform.live_page().map(String::from),
            };
            pages.extend(page.filter(|p| !pages.contains(p)));
        }
        pages
    }

    /// Abre `live_pages` en el navegador predeterminado, una pestaña por página.
    fn open_live_pages(&self, _window: &mut Window, cx: &mut Context<Self>) {
        for page in self.live_pages(cx) {
            cx.open_url(&page);
        }
    }

    /// Lo que conviene revisar antes de emitir: micrófono silenciado o sin
    /// señal, fuentes en negro o sin imagen y destinos activos sin clave.
    pub fn preflight(&self) -> Vec<String> {
        let mic_live = self.engine.mixer().mic.is_live();
        let health = self.engine.frame_health(self.config.active_scene());
        preflight_problems(&self.config, mic_live, &health)
    }

    pub fn toggle_record(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.engine.is_recording() {
            if let Some(path) = self.engine.stop_record() {
                let reveal = path.clone();
                window.push_notification(
                    Notification::success(path.file_name().unwrap_or_default().to_string_lossy().to_string())
                        .title(tr("Grabación guardada", "Recording saved"))
                        .on_click(move |_, _, cx| cx.reveal_path(&reveal)),
                    cx,
                );
            }
        } else if let Err(error) = self.engine.start_record(&self.config) {
            window.push_notification(
                Notification::error(format!("{error:#}"))
                    .title(tr("No se pudo iniciar la grabación", "Couldn't start recording")),
                cx,
            );
        }
        self.stats = self.engine.stats();
        cx.notify();
    }

    // ----- repetición instantánea -----

    /// Ajustes → Grabación: recordar (o no) los últimos segundos, y cuántos.
    pub fn set_replay(&mut self, on: Option<bool>, seconds: Option<u32>, cx: &mut Context<Self>) {
        let output = &mut self.config.output;
        output.replay = on.unwrap_or(output.replay);
        output.replay_seconds = seconds.unwrap_or(output.replay_seconds);
        self.engine.set_replay(output.replay_secs());
        self.settings_changed(cx);
    }

    /// Guarda en la carpeta de grabaciones lo que recuerda la repetición
    /// instantánea. El archivo se escribe en segundo plano.
    pub fn save_replay(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.config.output.replay {
            let off = tr(
                "La repetición instantánea está apagada: actívala en Ajustes → Grabación.",
                "Instant replay is off: turn it on in Settings → Recording.",
            );
            self.replay_saved(Err(off.into()), window, cx);
            return;
        }
        let (engine, dir) = (self.engine.clone(), self.config.output.record_dir.clone());
        let saving = cx.background_spawn(async move { engine.save_replay(&dir).map_err(|error| format!("{error:#}")) });
        cx.spawn_in(window, async move |this, cx| {
            let result = saving.await;
            this.update_in(cx, |m, window, cx| m.replay_saved(result, window, cx)).ok();
        })
        .detach();
    }

    /// Cuenta cómo acabó `save_replay`: en la ventana y, si no está delante
    /// (se pidió con un atajo desde un juego), junto al reloj.
    fn replay_saved(&mut self, result: Result<std::path::PathBuf, String>, window: &mut Window, cx: &mut Context<Self>) {
        let seen = window.is_window_active();
        let (notification, notice) = match result {
            Ok(path) => {
                let name = path.file_name().unwrap_or_default().to_string_lossy().to_string();
                let notice = trf!("Repetición guardada: {name}", "Replay saved: {name}");
                let notification = Notification::success(name)
                    .title(tr("Repetición guardada", "Replay saved"))
                    .on_click(move |_, _, cx| cx.reveal_path(&path));
                (notification, notice)
            }
            Err(error) => {
                let notice = trf!("No se guardó la repetición. {error}", "The replay wasn't saved. {error}");
                let notification =
                    Notification::error(error).title(tr("No se pudo guardar la repetición", "Couldn't save the replay"));
                (notification, notice)
            }
        };
        window.push_notification(notification, cx);
        if !seen && !self.config.ui.quiet_hotkeys {
            self.tray_notices.push(notice);
            cx.notify();
        }
    }

    /// Simula un arrastre completo en el preview (coordenadas de lienzo).
    #[cfg(test)]
    pub fn test_drag(&mut self, from: (f32, f32), to: (f32, f32), free: bool, cx: &mut Context<Self>) {
        self.preview_mouse_down(from, 12., false, cx);
        self.preview_mouse_move(to, free, 10., cx);
        self.preview_mouse_up(cx);
    }

    /// Cada paso de un arrastre en el preview por separado: pulsar, mover (`Some`) o soltar (`None`).
    #[cfg(test)]
    pub fn test_drag_step(&mut self, step: Option<(f32, f32)>, pressed: bool, cx: &mut Context<Self>) {
        match (step, pressed) {
            (Some(pos), true) => self.preview_mouse_down(pos, 12., false, cx),
            (Some(pos), false) => self.preview_mouse_move(pos, true, 0., cx),
            (None, _) => self.preview_mouse_up(cx),
        }
    }

    fn dest_stats(&self, id: u64) -> Option<&DestStats> {
        self.stats.dests.iter().find(|d| d.id == id)
    }
}

/// Crea un manejador de eventos que actúa sobre `MainView`.
pub fn on<E: 'static>(
    main: &Entity<MainView>,
    f: impl Fn(&mut MainView, &E, &mut Window, &mut Context<MainView>) + 'static,
) -> impl Fn(&E, &mut Window, &mut App) + 'static {
    let main = main.clone();
    move |event, window, cx| main.update(cx, |m, cx| f(m, event, window, cx))
}

// =====================================================================
// Shell: raíz de la ventana
// =====================================================================

/// Identificador de la ventana para el sistema (su HWND). En las pruebas no
/// hay una ventana real.
fn system_window(window: &Window) -> Option<isize> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    if cfg!(test) {
        return None;
    }
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
        _ => None,
    }
}

// Opciones del menú del icono junto al reloj.
const TRAY_OPEN: u32 = 1;
const TRAY_STOP_STREAM: u32 = 2;
const TRAY_STOP_RECORD: u32 = 3;
const TRAY_MIC: u32 = 4;
const TRAY_QUIT: u32 = 5;
const TRAY_HIDE: u32 = 6;
/// La primera escena; las demás, a continuación.
const TRAY_SCENE: u32 = 100;
/// Escenas que caben en el menú del icono.
const TRAY_SCENES: usize = 30;

/// Lo que enseña el icono junto al reloj: si se está en directo y un menú con
/// lo que se puede hacer sin abrir la ventana. `hidden`: la ventana está oculta.
pub(super) fn tray_state(m: &MainView, hidden: bool) -> ::platform::tray::State {
    use ::platform::tray::Item;
    let (streaming, recording) = (m.engine.is_streaming(), m.engine.is_recording());
    let tooltip = match (streaming, recording) {
        (true, true) => tr("KebiLive · En directo y grabando", "KebiLive · Live and recording"),
        (true, false) => tr("KebiLive · En directo", "KebiLive · Live"),
        (false, true) => tr("KebiLive · Grabando", "KebiLive · Recording"),
        (false, false) => "KebiLive",
    };
    let mut menu = vec![Item::action(TRAY_OPEN, tr("Abrir KebiLive", "Open KebiLive"))];
    if !hidden {
        // En cualquier momento, también sin directo: queda sólo el icono.
        menu.push(Item::action(TRAY_HIDE, tr("Ocultar la ventana", "Hide the window")));
    }
    menu.push(Item::Separator);
    for (i, scene) in m.config.scenes.iter().enumerate().take(TRAY_SCENES) {
        // En un menú de Windows «&» subraya la letra siguiente.
        menu.push(Item::checked(TRAY_SCENE + i as u32, scene.name.replace('&', "&&"), scene.id == m.config.active_scene));
    }
    menu.push(Item::Separator);
    if m.config.audio.mic_enabled {
        menu.push(Item::checked(TRAY_MIC, tr("Micrófono silenciado", "Microphone muted"), m.config.audio.mic_muted));
    }
    if streaming {
        menu.push(Item::action(TRAY_STOP_STREAM, tr("Detener la retransmisión", "Stop the stream")));
    }
    if recording {
        menu.push(Item::action(TRAY_STOP_RECORD, tr("Detener la grabación", "Stop the recording")));
    }
    if m.config.audio.mic_enabled || streaming || recording {
        menu.push(Item::Separator);
    }
    menu.push(Item::action(TRAY_QUIT, tr("Salir", "Quit")));
    ::platform::tray::State { tooltip: tooltip.into(), live: streaming || recording, menu }
}

/// Lo que se avisa junto al reloj tras emitir o grabar con un atajo: qué se
/// pidió (`stream` o grabar), si estaba en marcha, si lo está ahora y si
/// KebiLive preguntó antes de emitir.
pub(super) fn hotkey_notice(stream: bool, was: bool, now: bool, asks: bool) -> &'static str {
    match (stream, was, now) {
        (true, true, _) => tr("Retransmisión detenida.", "Stream stopped."),
        (true, false, true) => tr("Retransmisión iniciada.", "Stream started."),
        (true, false, false) if asks => tr(
            "Hay algo que revisar antes de emitir: responde en la ventana de KebiLive.",
            "There's something to check before streaming: answer in the KebiLive window.",
        ),
        (true, false, false) => tr(
            "No se pudo iniciar la retransmisión. Abre KebiLive para ver el motivo.",
            "Couldn't start streaming. Open KebiLive to see why.",
        ),
        (false, true, _) => tr("Grabación guardada.", "Recording saved."),
        (false, false, true) => tr("Grabación iniciada.", "Recording started."),
        (false, false, false) => tr(
            "No se pudo iniciar la grabación. Abre KebiLive para ver el motivo.",
            "Couldn't start recording. Open KebiLive to see why.",
        ),
    }
}

#[derive(PartialEq, Eq)]
enum CloseState {
    Open,
    Confirming,
    Stopping,
}

pub struct Shell {
    close_state: CloseState,
    main: Entity<MainView>,
    top: Entity<TopBar>,
    preview: Entity<PreviewView>,
    dock: Entity<Dock>,
    status: Entity<StatusBar>,
    /// Vúmetros (~60 Hz): su nivel lo pinta `Shell` encima del panel inferior.
    meters: Entity<Meters>,
    meter_slots: MeterSlots,
    chat_panel: Entity<LivePanel>,
    /// Panel de chat a la derecha del preview (alguna cuenta conectada y panel no oculto).
    show_chat: bool,
    focus: FocusHandle,
    /// La ventana para el sistema, con la que se oculta y se vuelve a mostrar.
    system_window: Option<isize>,
    /// El icono junto al reloj.
    tray: Option<::platform::tray::Tray>,
    /// El icono marcaba «en directo» la última vez que se puso al día.
    tray_live: bool,
    /// Ya se avisó de que la ventana se oculta en vez de cerrarse.
    told_hidden: bool,
    /// La ventana está oculta: sólo queda el icono junto al reloj.
    hidden: bool,
    /// Los atajos de teclado globales (en los tests no hay).
    hotkeys: Option<::platform::hotkey::Hotkeys>,
    /// Lo último que se les pidió: las combinaciones y si se espera una nueva.
    hotkeys_asked: Option<(Vec<(u8, u32)>, bool)>,
    _subs: Vec<Subscription>,
}

fn chat_panel_visible(main: &Entity<MainView>, cx: &App) -> bool {
    let m = main.read(cx);
    m.config.ui.twitch_panel && m.has_chat_accounts()
}

/// Cada minuto mira la memoria de la app (ver `crate::report::MemoryWatch`).
/// Si se dispara, reabre las capturas y ofrece enviar un reporte.
#[cfg(not(test))]
fn watch_memory(main: Entity<MainView>, handle: AnyWindowHandle, cx: &mut App) {
    cx.spawn(async move |cx| {
        let mut watch = crate::report::MemoryWatch::default();
        loop {
            cx.background_executor().timer(std::time::Duration::from_secs(60)).await;
            let Some(private) = ::platform::process::phys_footprint() else { continue };
            let gpu = ::platform::d3d::Device::shared().and_then(|d| d.video_memory_usage());
            let ram = ::platform::process::system_memory().map(|(total, _)| total);
            let engine = main.read_with(cx, |m, _| m.engine.clone());
            let check = watch.check(private, gpu, ram, &engine.capture_summary());
            match (&check.log, check.warn) {
                (Some(line), true) => log::warn!("{line}"),
                (Some(line), false) => log::info!("{line}"),
                _ => {}
            }
            if !check.alarm {
                continue;
            }
            engine.restart_captures();
            let main = main.clone();
            let shown = handle.update(cx, move |_, window, cx| {
                let notification = Notification::warning(trf!(
                    "KebiLive está usando {} MB de memoria. Se reabrieron las fuentes para liberarla; si vuelve a pasar, envía un reporte.",
                    "KebiLive is using {} MB of memory. Sources were reopened to free it; if it happens again, send a report.",
                    private >> 20
                ))
                .title(tr("Demasiada memoria", "Too much memory"))
                .action(move |_, _, _| {
                    let main = main.clone();
                    Button::new("memory-report").small().primary().label(tr("Enviar reporte", "Send a report")).on_click(
                        move |_, window, cx| super::report::open(main.clone(), crate::report::Kind::Memory, window, cx),
                    )
                });
                window.push_notification(notification, cx);
            });
            if shown.is_err() {
                break;
            }
        }
    })
    .detach();
}

/// Avisa cuando la GPU se reinicia y el motor se recupera: si la imagen o el
/// directo se cortaron un momento, que se sepa por qué.
#[cfg(not(test))]
fn watch_gpu(main: Entity<MainView>, handle: AnyWindowHandle, cx: &mut App) {
    cx.spawn(async move |cx| {
        let engine = main.read_with(cx, |m, _| m.engine.clone());
        let mut seen = engine.gpu_resets();
        loop {
            cx.background_executor().timer(std::time::Duration::from_secs(2)).await;
            let resets = engine.gpu_resets();
            if resets == seen {
                continue;
            }
            seen = resets;
            let shown = handle.update(cx, |_, window, cx| {
                let notification = Notification::warning(tr(
                    "La tarjeta gráfica se reinició (falló su controlador) y KebiLive se recuperó. Si pasa a menudo, prueba a actualizar el controlador o a elegir otra en Ajustes → Vídeo.",
                    "The graphics card restarted (its driver failed) and KebiLive recovered. If it happens often, try updating the driver or choosing another one in Settings → Video.",
                ))
                .title(tr("Se reinició la GPU", "The GPU restarted"));
                window.push_notification(notification, cx);
            });
            if shown.is_err() {
                break;
            }
        }
    })
    .detach();
}

impl Shell {
    pub fn new(config: Config, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (engine, preview_rx) = Engine::new(&config);
        let main = cx.new(|cx| MainView::new(config, engine.clone(), cx));
        let top = cx.new(|cx| TopBar::new(main.clone(), cx));
        let meters = cx.new(|cx| Meters::new(engine.clone(), cx));
        let meter_slots = MeterSlots::default();
        let dock = cx.new(|cx| Dock::new(main.clone(), meters.clone(), meter_slots.clone(), cx));
        let status = cx.new(|cx| StatusBar::new(main.clone(), cx));
        let preview = cx.new(|cx| PreviewView::new(main.clone(), engine, preview_rx, meters.clone(), cx));
        let focus = cx.focus_handle();
        focus.focus(window, cx);

        // Twitch y YouTube: retoman las sesiones guardadas y se prepara el panel de chat.
        let (chat, twitch, youtube, kick) = {
            let m = main.read(cx);
            (m.chat.clone(), m.twitch.clone(), m.youtube.clone(), m.kick.clone())
        };
        let (twitch_account, youtube_account, kick_account) = {
            let config = &main.read(cx).config;
            (config.twitch.clone(), config.youtube.clone(), config.kick.clone())
        };
        let handle = window.window_handle();
        twitch.update(cx, |t, cx| t.start(twitch_account, handle, cx));
        youtube.update(cx, |y, cx| y.start(youtube_account, handle, cx));
        kick.update(cx, |k, cx| k.start(kick_account, handle, cx));
        let updater = main.read(cx).updater.clone();
        updater.update(cx, |u, cx| u.start(handle, cx));
        // Desde el menú, también con el foco en un diálogo.
        App::on_action(cx, move |_: &super::CheckForUpdates, cx| updater.update(cx, |u, cx| u.check(true, cx)));
        #[cfg(not(test))]
        watch_memory(main.clone(), handle, cx);
        #[cfg(not(test))]
        watch_gpu(main.clone(), handle, cx);
        let chat_panel = cx.new(|cx| LivePanel::new(main.clone(), chat, twitch, youtube, kick, window, cx));
        let show_chat = chat_panel_visible(&main, cx);
        let _subs = vec![
            cx.observe(&main, |this: &mut Self, main, cx| {
                this.sync_tray(cx);
                this.sync_hotkeys(cx);
                this.tell_notices(cx);
                let show = chat_panel_visible(&main, cx);
                if show != this.show_chat {
                    this.show_chat = show;
                    cx.notify();
                }
            }),
            cx.observe(&meters, |_, _, cx| cx.notify()),
            // Mientras Ajustes espera una combinación, las teclas no hacen nada
            // más en la app: Ctrl+Q no sale y Escape no cierra Ajustes.
            cx.intercept_keystrokes({
                let main = main.clone();
                move |_, _, cx| {
                    if main.read(cx).key_learning {
                        cx.stop_propagation();
                    }
                }
            }),
        ];
        // Al cambiar de ventana con Ctrl pulsado no llega la suelta de la tecla.
        cx.observe_window_activation(window, |this: &mut Self, window, cx| {
            if !window.is_window_active() {
                this.dock.update(cx, |dock, cx| dock.set_scene_hints(false, cx));
            }
            // La vista previa mira si la ventana quedó delante o tapada.
            this.preview.update(cx, |_, cx| cx.notify());
        })
        .detach();

        let shell = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            shell.update(cx, |s, cx| s.request_close(window, cx)).ok();
            false
        });
        // Ctrl+Q también funciona con el foco en un diálogo de ajustes.
        let shell = cx.weak_entity();
        App::on_action(cx, move |_: &super::Quit, cx| {
            let shell = shell.clone();
            cx.defer(move |cx| {
                handle
                    .update(cx, |_, window, cx| {
                        shell.update(cx, |s, cx| s.request_quit(window, cx)).ok();
                    })
                    .ok();
            });
        });
        cx.on_app_quit(|shell, cx| {
            let engine = shell.shutdown(cx);
            cx.background_spawn(async move { engine.wait_for_outputs() })
        })
        .detach();

        // Flags de depuración: --settings[=N], --stream, --record (se ejecutan tras abrir la ventana).
        let args: Vec<String> = std::env::args().collect();
        if args.iter().any(|a| a.starts_with("--settings") || a == "--stream" || a == "--record") {
            let main = main.clone();
            cx.spawn_in(window, async move |_, cx| {
                cx.background_executor().timer(Duration::from_millis(1200)).await;
                main.update_in(cx, |m, window, cx| {
                    if args.iter().any(|a| a == "--stream") {
                        m.toggle_stream(window, cx);
                    }
                    if args.iter().any(|a| a == "--record") {
                        m.toggle_record(window, cx);
                    }
                    if let Some(arg) = args.iter().find(|a| a.starts_with("--settings")) {
                        let tab = arg.split('=').nth(1).and_then(|t| t.parse().ok()).unwrap_or(0);
                        settings::open_tab(m, tab, window, cx);
                    }
                })
                .ok();
            })
            .detach();
        }

        let system_window = system_window(window);
        // El icono junto al reloj; lo que se pide desde él llega por un canal.
        let tray = system_window.and_then(|_| {
            let (tx, rx) = async_channel::unbounded();
            let tray = ::platform::tray::Tray::start(Default::default(), move |event| {
                let _ = tx.try_send(event);
            })?;
            cx.spawn_in(window, async move |shell, cx| {
                while let Ok(event) = rx.recv().await {
                    if shell.update_in(cx, |shell, window, cx| shell.tray_event(event, window, cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
            Some(tray)
        });
        // Los atajos de teclado; lo que pasa con ellos llega por un canal. En
        // los tests no se toca el teclado del sistema.
        let hotkeys = (!cfg!(test)).then(|| {
            let (tx, rx) = async_channel::unbounded();
            let hotkeys = ::platform::hotkey::Hotkeys::start(move |event| {
                let _ = tx.try_send(event);
            });
            cx.spawn_in(window, async move |shell, cx| {
                while let Ok(event) = rx.recv().await {
                    if shell.update_in(cx, |shell, window, cx| shell.hotkey_event(event, window, cx)).is_err() {
                        break;
                    }
                }
            })
            .detach();
            hotkeys
        });
        let mut shell = Self {
            close_state: CloseState::Open, main, top, preview, dock, status, meters, meter_slots,
            chat_panel, show_chat, focus, system_window, tray, tray_live: false, told_hidden: false, hidden: false,
            hotkeys, hotkeys_asked: None, _subs,
        };
        shell.sync_tray(cx);
        shell.sync_hotkeys(cx);
        shell
    }
}

impl Shell {
    /// Pone al día el icono junto al reloj (no hace nada si ya lo estaba).
    fn sync_tray(&mut self, cx: &mut Context<Self>) {
        let Some(tray) = &self.tray else { return };
        let state = tray_state(self.main.read(cx), self.hidden);
        let live = state.live;
        tray.set(state);
        // Con la ventana oculta nadie ve que el directo se cortó o terminó.
        if self.tray_live && !live && self.hidden {
            tray.notify(
                "KebiLive",
                tr("La retransmisión o la grabación terminó.", "The stream or the recording ended."),
            );
        }
        self.tray_live = live;
    }

    /// Lo que se pide desde el icono junto al reloj.
    fn tray_event(&mut self, event: ::platform::tray::Event, window: &mut Window, cx: &mut Context<Self>) {
        use ::platform::tray::Event;
        match event {
            Event::Open | Event::Chosen(TRAY_OPEN) => self.show_window(cx),
            Event::Chosen(TRAY_HIDE) => {
                self.hide_window(cx);
            }
            Event::Chosen(TRAY_QUIT) => {
                // La pregunta de «detener y salir» necesita la ventana a la vista.
                self.show_window(cx);
                self.request_quit(window, cx);
            }
            Event::Chosen(id) => self.main.update(cx, |m, cx| match id {
                TRAY_STOP_STREAM if m.engine.is_streaming() => m.toggle_stream(window, cx),
                TRAY_STOP_RECORD if m.engine.is_recording() => m.toggle_record(window, cx),
                TRAY_MIC => {
                    m.config.audio.mic_muted = !m.config.audio.mic_muted;
                    m.audio_changed(cx);
                }
                id if id >= TRAY_SCENE => m.select_scene_index((id - TRAY_SCENE) as usize, cx),
                _ => {}
            }),
        }
    }

    /// Enseña junto al reloj los avisos que ha dejado `MainView`.
    fn tell_notices(&mut self, cx: &mut Context<Self>) {
        if self.main.read(cx).tray_notices.is_empty() {
            return;
        }
        let notices = self.main.update(cx, |m, _| std::mem::take(&mut m.tray_notices));
        if let Some(tray) = &self.tray {
            for notice in &notices {
                tray.notify("KebiLive", notice);
            }
        }
    }

    /// Pide a Windows los atajos asignados (no hace nada si ya los tiene).
    fn sync_hotkeys(&mut self, cx: &mut Context<Self>) {
        let Some(hotkeys) = &self.hotkeys else { return };
        let m = self.main.read(cx);
        let asked = (m.config.hotkeys.iter().map(KeyBinding::combo).collect::<Vec<_>>(), m.key_learning);
        if self.hotkeys_asked.as_ref() != Some(&asked) {
            hotkeys.set(asked.0.iter().map(|&(mods, key)| ::platform::hotkey::Combo { mods, key }));
            hotkeys.set_learning(asked.1);
            self.hotkeys_asked = Some(asked);
        }
    }

    /// Lo que llega del hilo de los atajos.
    fn hotkey_event(&mut self, event: ::platform::hotkey::Event, window: &mut Window, cx: &mut Context<Self>) {
        use ::platform::hotkey::Event;
        match event {
            Event::Pressed(combo) => {
                if let Some(action) = self.main.read(cx).key_action((combo.mods, combo.key)) {
                    self.run_action(action, window, cx);
                }
            }
            Event::Learned(combo) => {
                let learned = (!combo.is_cancel()).then_some((combo.mods, combo.key));
                self.main.update(cx, |m, cx| m.key_learned(learned, cx));
            }
            Event::Applied => {
                let rejected = ::platform::hotkey::rejected().into_iter().map(|c| (c.mods, c.key)).collect();
                self.main.update(cx, |m, cx| m.set_keys_rejected(rejected, cx));
            }
        }
    }

    /// Lo que hace un atajo de teclado. Emitir, grabar y la ventana pasan por
    /// aquí; el resto es lo mismo que con un botón del ratón.
    pub fn run_action(&mut self, action: MouseAction, window: &mut Window, cx: &mut Context<Self>) {
        let stream = match action {
            MouseAction::ToggleWindow => {
                // Detrás de otra ventana cuenta como oculta: se trae delante.
                if self.hidden || !window.is_window_active() {
                    self.show_window(cx);
                } else {
                    self.hide_window(cx);
                }
                return;
            }
            MouseAction::SaveReplay => return self.main.update(cx, |m, cx| m.save_replay(window, cx)),
            MouseAction::ToggleStream => true,
            MouseAction::ToggleRecord => false,
            other => return self.main.update(cx, |m, cx| m.run_mouse_action(other, cx)),
        };
        // Con KebiLive delante ya se ve lo que pasa; si no, se avisa junto al reloj.
        let seen = !self.hidden && window.is_window_active();
        let running = |m: &MainView| if stream { m.engine.is_streaming() } else { m.engine.is_recording() };
        let m = self.main.read(cx);
        let was = running(m);
        let asks = stream && !was && !m.preflight().is_empty();
        if asks && self.hidden {
            // La pregunta de «emitir igualmente» necesita la ventana a la vista.
            self.show_window(cx);
        }
        self.main.update(cx, |m, cx| if stream { m.toggle_stream(window, cx) } else { m.toggle_record(window, cx) });
        let m = self.main.read(cx);
        let text = hotkey_notice(stream, was, running(m), asks);
        // El aviso de «terminó» de `sync_tray` sobraría: ya se dice aquí.
        self.tray_live = m.engine.is_streaming() || m.engine.is_recording();
        if !seen && !m.config.ui.quiet_hotkeys && let Some(tray) = &self.tray {
            tray.notify("KebiLive", text);
        }
    }

    fn show_window(&mut self, cx: &mut Context<Self>) {
        if let Some(id) = self.system_window {
            ::platform::window::show(id);
            self.hidden = false;
            self.sync_tray(cx);
        }
    }

    /// Quita la ventana de la pantalla y de la barra de tareas; la app sigue,
    /// con su icono junto al reloj. Sin icono no se oculta: no habría cómo volver.
    fn hide_window(&mut self, cx: &mut Context<Self>) -> bool {
        let (Some(_), Some(id)) = (&self.tray, self.system_window) else { return false };
        ::platform::window::hide(id);
        self.hidden = true;
        self.sync_tray(cx);
        true
    }

    /// La X de la ventana. Con un directo o una grabación en marcha la oculta
    /// (sigue el icono junto al reloj) en vez de cortar; si no, sale.
    fn request_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_state != CloseState::Open {
            return;
        }
        let m = self.main.read(cx);
        let (streaming, recording) = (m.engine.is_streaming(), m.engine.is_recording());
        let keep = (streaming || recording) && !m.config.ui.close_quits_live;
        if keep && self.hide_window(cx) {
            if !self.told_hidden && let Some(tray) = &self.tray {
                self.told_hidden = true;
                let title = if streaming {
                    tr("KebiLive sigue en directo", "KebiLive is still live")
                } else {
                    tr("KebiLive sigue grabando", "KebiLive is still recording")
                };
                tray.notify(title, tr(
                    "La ventana se ocultó. Ábrela con un clic en el icono junto al reloj; con el botón derecho puedes detener o salir.",
                    "The window is hidden. Click the icon next to the clock to open it; right-click it to stop or quit.",
                ));
            }
            return;
        }
        self.request_quit(window, cx);
    }

    /// Salir de la app: con un directo o una grabación en marcha, pregunta antes.
    fn request_quit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.close_state != CloseState::Open {
            return;
        }
        let engine = &self.main.read(cx).engine;
        let detail = match (engine.is_streaming(), engine.is_recording()) {
            (true, true) => tr(
                "Se detendrá la retransmisión y se guardará la grabación antes de salir.",
                "The stream will stop and the recording will be saved before quitting.",
            ),
            (true, false) => tr(
                "Se detendrá la retransmisión antes de salir.",
                "The stream will stop before quitting.",
            ),
            (false, true) => tr(
                "Se guardará la grabación antes de salir.",
                "The recording will be saved before quitting.",
            ),
            (false, false) => return self.finish_close(window, cx),
        };
        self.close_state = CloseState::Confirming;
        let answer = window.prompt(
            PromptLevel::Warning,
            tr("¿Quieres salir de KebiLive?", "Quit KebiLive?"),
            Some(detail),
            &[
                PromptButton::cancel(tr("Cancelar", "Cancel")),
                PromptButton::new(tr("Detener y salir", "Stop and quit")),
            ],
            cx,
        );
        cx.spawn_in(window, async move |shell, cx| {
            let confirmed = answer.await == Ok(1);
            shell
                .update_in(cx, |shell, window, cx| {
                    if confirmed {
                        shell.finish_close(window, cx);
                    } else {
                        shell.close_state = CloseState::Open;
                    }
                })
                .ok();
        })
        .detach();
    }

    fn shutdown(&mut self, cx: &mut Context<Self>) -> Engine {
        if self.close_state != CloseState::Stopping {
            self.close_state = CloseState::Stopping;
            // El icono junto al reloj se quita ya: la app está saliendo.
            self.tray = None;
            // Los tokens renovados en segundo plano, antes del último guardado.
            let (twitch, youtube, kick) = self.main.read_with(cx, |m, _| (m.twitch.clone(), m.youtube.clone(), m.kick.clone()));
            twitch.update(cx, |t, cx| t.sync_tokens(cx));
            youtube.update(cx, |y, cx| y.sync_tokens(cx));
            kick.update(cx, |k, cx| k.sync_tokens(cx));
            self.main.update(cx, |m, _| {
                m.save_now();
                m.engine.shutdown();
            });
        }
        self.main.read(cx).engine.clone()
    }

    fn finish_close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let engine = self.shutdown(cx);
        window.close_all_dialogs(cx);
        cx.notify();
        let stopped = cx.background_spawn(async move { engine.wait_for_outputs() });
        window
            .spawn(cx, async move |cx| {
                stopped.await;
                cx.update(|window, _| window.remove_window()).ok();
            })
            .detach();
    }

    #[cfg(test)]
    pub fn main(&self) -> &Entity<MainView> {
        &self.main
    }

    /// Rectángulo del vídeo en pantalla tal como lo registró el último frame pintado.
    #[cfg(test)]
    pub fn preview_video_rect(&self, cx: &App) -> Option<Bounds<Pixels>> {
        self.preview_canvas_rect(self.main.read(cx).editing_canvas(), cx)
    }

    /// Rectángulo en pantalla de un lienzo visible en el preview.
    #[cfg(test)]
    pub fn preview_canvas_rect(&self, canvas: Canvas, cx: &App) -> Option<Bounds<Pixels>> {
        self.preview.read(cx).rects(cx).into_iter().find(|(c, _)| *c == canvas).map(|(_, r)| r)
    }

    #[cfg(test)]
    pub fn chat_panel(&self) -> Option<&Entity<LivePanel>> {
        self.show_chat.then_some(&self.chat_panel)
    }

    /// Estado de las columnas redimensionables del panel inferior.
    #[cfg(test)]
    pub fn dock_columns(&self, cx: &App) -> Entity<ResizableState> {
        self.dock.read(cx).columns.clone()
    }

    /// Veces que se han construido el panel inferior y la barra de estado.
    #[cfg(test)]
    pub fn dock_renders(&self, cx: &App) -> (usize, usize) {
        (self.dock.read(cx).renders, self.status.read(cx).renders)
    }

    #[cfg(test)]
    pub fn notify_dock(&self, cx: &mut App) {
        self.dock.update(cx, |_, cx| cx.notify());
    }

    /// Veces que se ha construido cada columna del panel inferior (escenas,
    /// fuentes, mezclador, destinos y controles).
    #[cfg(test)]
    pub fn dock_panel_renders(&self, cx: &App) -> [usize; 5] {
        self.dock.read(cx).panels.each_ref().map(|panel| panel.read(cx).renders)
    }

    /// Veces que se ha construido el preview.
    #[cfg(test)]
    pub fn preview_renders(&self, cx: &App) -> usize {
        self.preview.read(cx).renders
    }

    /// Dónde se pintan las barras de los vúmetros.
    #[cfg(test)]
    pub fn meter_slots(&self) -> Vec<Option<(Bounds<Pixels>, Bounds<Pixels>)>> {
        self.meter_slots.borrow().clone()
    }

    /// Simula un frame nuevo del preview (lo que hace el motor 30-60 veces por segundo).
    #[cfg(test)]
    pub fn notify_preview(&self, cx: &mut App) {
        self.preview.update(cx, |_, cx| cx.notify());
    }

    /// Vúmetros del mezclador.
    #[cfg(test)]
    pub fn dock_meters(&self) -> Entity<Meters> {
        self.meters.clone()
    }
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if self.close_state == CloseState::Stopping {
            return v_flex().size_full().bg(cx.theme().background).items_center().justify_center()
                .child(tr("Cerrando KebiLive…", "Closing KebiLive…")).into_any_element();
        }
        let main = &self.main;
        let top_style = StyleRefinement::default().w_full().h(px(TOP_HEIGHT)).flex_none();
        let dock_height = clamp_dock_height(main.read(cx).config.ui.dock_height, window.viewport_size().height.into());
        v_flex()
            .size_full()
            .bg(cx.theme().background)
            .key_context("KebiLive")
            .track_focus(&self.focus)
            // Arrastre del borde superior del panel inferior: cambia su altura.
            .on_drag_move(cx.listener(|this, ev: &DragMoveEvent<DockResize>, _, cx| {
                let bottom: f32 = ev.bounds.bottom().into();
                let wanted = bottom - f32::from(ev.event.position.y) - STATUS_HEIGHT;
                let height = clamp_dock_height(wanted.max(DOCK_MIN_HEIGHT), ev.bounds.size.height.into()).round();
                this.main.update(cx, |m, _| {
                    if m.config.ui.dock_height != height {
                        m.config.ui.dock_height = height;
                        m.dirty = true;
                    }
                });
                cx.notify();
            }))
            .on_modifiers_changed(cx.listener(|this, ev: &ModifiersChangedEvent, _, cx| {
                let m = ev.modifiers;
                let only_ctrl = m.control && !(m.shift || m.alt || m.platform);
                this.dock.update(cx, |dock, cx| dock.set_scene_hints(only_ctrl, cx));
            }))
            .on_action(on(main, |m, _: &OpenSettings, window, cx| settings::open(m, window, cx)))
            .on_action(on(main, |_, _: &ShowAbout, window, cx| super::about::open(window, cx)))
            .on_action(on(main, |m, _: &ToggleStream, window, cx| m.toggle_stream(window, cx)))
            .on_action(on(main, |m, _: &ToggleRecord, window, cx| m.toggle_record(window, cx)))
            .on_action(on(main, |m, _: &DeleteSelected, _, cx| m.delete_selected(cx)))
            .on_action(on(main, |m, _: &Undo, _, cx| m.undo(cx)))
            .on_action(on(main, |m, _: &Redo, _, cx| m.redo(cx)))
            .on_action(on(main, |m, _: &CopyItem, window, cx| m.copy_selection(window, cx)))
            .on_action(on(main, |m, _: &PasteItem, _, cx| m.paste(cx)))
            .on_action(on(main, |m, _: &ToggleChatPanel, _, cx| m.toggle_chat_panel(cx)))
            .on_action(on(main, |m, _: &ChatZoomIn, _, cx| m.zoom_chat(1, cx)))
            .on_action(on(main, |m, _: &ChatZoomOut, _, cx| m.zoom_chat(-1, cx)))
            .on_action(on(main, |m, _: &NudgeLeft, _, cx| m.nudge(-1., 0., cx)))
            .on_action(on(main, |m, _: &NudgeRight, _, cx| m.nudge(1., 0., cx)))
            .on_action(on(main, |m, _: &NudgeUp, _, cx| m.nudge(0., -1., cx)))
            .on_action(on(main, |m, _: &NudgeDown, _, cx| m.nudge(0., 1., cx)))
            .on_action(on(main, |m, _: &Scene1, _, cx| m.select_scene_index(0, cx)))
            .on_action(on(main, |m, _: &Scene2, _, cx| m.select_scene_index(1, cx)))
            .on_action(on(main, |m, _: &Scene3, _, cx| m.select_scene_index(2, cx)))
            .on_action(on(main, |m, _: &Scene4, _, cx| m.select_scene_index(3, cx)))
            .on_action(on(main, |m, _: &Scene5, _, cx| m.select_scene_index(4, cx)))
            .on_action(on(main, |m, _: &Scene6, _, cx| m.select_scene_index(5, cx)))
            .on_action(on(main, |m, _: &Scene7, _, cx| m.select_scene_index(6, cx)))
            .on_action(on(main, |m, _: &Scene8, _, cx| m.select_scene_index(7, cx)))
            .on_action(on(main, |m, _: &Scene9, _, cx| m.select_scene_index(8, cx)))
            .child(AnyView::from(self.top.clone()).cached(top_style))
            .child(
                div()
                    .flex()
                    .flex_row()
                    .flex_1()
                    .min_h(px(PREVIEW_MIN_HEIGHT))
                    .w_full()
                    .child(self.preview.clone())
                    // Cacheado: si no, se volvería a construir con cada frame del preview.
                    .when(self.show_chat, |el| {
                        let style = StyleRefinement::default()
                            .w(px(super::live_panel::PANEL_WIDTH))
                            .flex_none()
                            .h_full()
                            .min_h_0();
                        el.child(AnyView::from(self.chat_panel.clone()).cached(style))
                    }),
            )
            .child(
                v_flex()
                    .relative()
                    .flex_none()
                    .w_full()
                    .h(px(dock_height + STATUS_HEIGHT))
                    .child(AnyView::from(self.dock.clone()).cached(StyleRefinement::default().w_full().h(px(dock_height))))
                    .child(
                        AnyView::from(self.status.clone())
                            .cached(StyleRefinement::default().w_full().flex_none().h(px(STATUS_HEIGHT))),
                    )
                    // El nivel de los vúmetros, encima de sus pistas (ver `MeterSlots`).
                    .child({
                        let slots = self.meter_slots.clone();
                        let db = self.meters.read(cx).db.clone();
                        let audio = &main.read(cx).config.audio;
                        // En el orden de las barras (ver `meters::FIXED_BARS`).
                        let separate = audio.separate_channels();
                        let mut active = vec![
                            audio.mic_enabled && !audio.mic_muted,
                            audio.system_enabled && !audio.system_muted,
                            true,
                            separate && audio.web_enabled && !audio.web_muted,
                        ];
                        active.extend(audio.apps.iter().map(|app| separate && !app.muted));
                        let gray = cx.theme().border;
                        canvas(
                            |_, _, _| {},
                            move |_, _, window, _| paint_meter_levels(window, &slots.borrow(), &db, &active, gray),
                        )
                        .absolute()
                        .top_0()
                        .left_0()
                        .size_full()
                    })
                    .child(
                        resize_handle::<DockResize, DockResize>("dock-height", Axis::Vertical)
                            .with_appearance(divider_handle())
                            .on_drag(DockResize, |drag, _, _, cx| {
                                cx.stop_propagation();
                                cx.new(|_| drag.clone())
                            })
                            // Doble clic: vuelve a la altura por defecto.
                            .on_double_click(on(main, |m, _: &ClickEvent, _, cx| {
                                m.config.ui.dock_height = 0.;
                                m.settings_changed(cx);
                            })),
                    ),
            )
            .into_any_element()
    }
}

/// Lo que se arrastra en la lista de fuentes para cambiar su orden: una
/// fuente o una carpeta entera.
#[derive(Clone)]
struct DraggedSource {
    item: Spot,
    /// Su fila en la lista al empezar (0 = la de delante).
    row: usize,
    name: SharedString,
    icon: Icon,
}

impl Render for DraggedSource {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme();
        h_flex()
            .h(px(30.))
            .max_w(px(260.))
            .pl_2()
            .pr_3()
            .gap_2()
            .rounded(theme.radius)
            .bg(palette::row_selected())
            .border_1()
            .border_color(palette::accent())
            .shadow_md()
            .opacity(0.92)
            .child(self.icon.clone().small().text_color(theme.muted_foreground))
            .child(div().min_w_0().truncate().text_sm().text_color(theme.foreground).child(self.name.clone()))
    }
}

/// Carga del arrastre que cambia la altura del panel inferior.
#[derive(Clone)]
struct DockResize;

impl Render for DockResize {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// Altura del panel inferior (sin la barra de estado): la guardada o la de por
/// defecto, sin bajar del mínimo ni dejar el preview sin sitio.
fn clamp_dock_height(saved: f32, window_height: f32) -> f32 {
    let wanted = if saved.is_finite() && saved > 0. { saved } else { DOCK_HEIGHT };
    let max = (window_height - TOP_HEIGHT - STATUS_HEIGHT - PREVIEW_MIN_HEIGHT).max(DOCK_MIN_HEIGHT);
    wanted.clamp(DOCK_MIN_HEIGHT, max)
}

// =====================================================================
// Barra superior
// =====================================================================

struct TopBar {
    main: Entity<MainView>,
    _subs: [Subscription; 3],
}

impl TopBar {
    fn new(main: Entity<MainView>, cx: &mut Context<Self>) -> Self {
        let (live, updater) = main.read_with(cx, |m, _| (m.live_signal.clone(), m.updater.clone()));
        let _subs = [
            cx.observe(&main, |_, _, cx| cx.notify()),
            cx.observe(&live, |_, _, cx| cx.notify()),
            cx.observe(&updater, |_, _, cx| cx.notify()),
        ];
        Self { main, _subs }
    }
}

/// Que un clic en un control de la barra superior no llegue a la propia barra:
/// su `on_double_click` maximiza la ventana, y dos clics seguidos en un botón
/// (p. ej. «Horizontal») no deben hacerlo.
fn own_clicks<E: InteractiveElement>(el: E) -> E {
    el.on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
}

impl Render for TopBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let main = self.main.clone();
        let m = main.read(cx);
        let theme = cx.theme();
        let (cw, ch) = m.canvas();
        let stats = &m.stats;
        let badge = |label: String, color: Hsla| {
            h_flex()
                .gap_1p5()
                .px_2()
                .h(px(22.))
                .rounded(px(11.))
                .bg(color.opacity(0.16))
                .text_color(color)
                .text_xs()
                .font_semibold()
                .child(div().size(px(7.)).rounded_full().bg(color))
                .child(label)
        };
        TitleBar::new()
            .h(px(TOP_HEIGHT))
            .bg(theme.title_bar)
            .border_b_1()
            .border_color(theme.border)
            .child(
                h_flex()
                    .gap_2()
                    .child(div().font_bold().text_sm().child("KebiLive"))
                    .child(div().text_color(theme.muted_foreground).text_xs().child("/"))
                    .child(div().text_sm().text_color(theme.muted_foreground).child(m.config.active_scene().name.clone())),
            )
            .child(
                h_flex()
                    .gap_2()
                    .pr_3()
                    .children(super::update::button(&m.updater, m.is_live(), cx))
                    .when(stats.streaming, |el| {
                        el.child(badge(trf!("EN VIVO  {}", "LIVE  {}", format_clock(stats.stream_secs)), palette::live()))
                    })
                    .when(stats.recording, |el| {
                        el.child(badge(format!("REC  {}", format_clock(stats.record_secs)), palette::live()))
                    })
                    .map(|el| {
                        if !m.config.vertical.enabled {
                            return el.child(
                                div().text_xs().text_color(theme.muted_foreground).child(format!("{cw}×{ch}")),
                            );
                        }
                        // Con dos lienzos: qué lienzos se ven en el preview (uno o los dos, nunca ninguno).
                        let shown = m.shown_canvases();
                        let segment = |canvas: Canvas| {
                            let (id, icon) = match canvas {
                                Canvas::Main => ("canvas-main", AppIcon::Monitor),
                                Canvas::Vertical => ("canvas-vertical", AppIcon::Smartphone),
                            };
                            let on_ = shown.contains(&canvas);
                            let last = on_ && shown.len() == 1;
                            let name = canvas.label().to_lowercase();
                            let tip: SharedString = if last {
                                tr("Siempre se ve al menos un lienzo", "At least one canvas is always shown").into()
                            } else if on_ {
                                trf!("Ocultar el lienzo {name} del preview", "Hide the {name} canvas from the preview").into()
                            } else {
                                trf!("Ver también el lienzo {name} en el preview", "Also show the {name} canvas in the preview")
                                    .into()
                            };
                            h_flex()
                                .id(id)
                                .h(px(22.))
                                .px_2p5()
                                .gap_1p5()
                                .rounded(px(5.))
                                .text_xs()
                                .font_medium()
                                .map(|el| {
                                    if on_ {
                                        el.bg(theme.secondary_active)
                                            .text_color(theme.foreground)
                                            .shadow(vec![BoxShadow {
                                                color: hsla(0., 0., 0., 0.35),
                                                offset: point(px(0.), px(1.)),
                                                blur_radius: px(2.),
                                                spread_radius: px(0.),
                                                inset: false,
                                            }])
                                    } else {
                                        el.text_color(theme.muted_foreground)
                                            .hover(|s| s.bg(theme.secondary_hover).text_color(theme.foreground))
                                    }
                                })
                                .when(!last, |el| el.cursor_pointer())
                                .child(icon.icon().small())
                                .child(canvas.label())
                                .tooltip(move |window, cx| Tooltip::new(tip.clone()).build(window, cx))
                                .on_click(on(&main, move |m, _: &ClickEvent, _, cx| m.toggle_canvas_shown(canvas, cx)))
                        };
                        el.child(own_clicks(
                            h_flex()
                                .id("canvas-toggle")
                                .flex_none()
                                .p(px(2.))
                                .gap(px(2.))
                                .rounded(px(7.))
                                .bg(theme.muted)
                                .border_1()
                                .border_color(theme.border)
                                .children(Canvas::ALL.map(segment)),
                        ))
                    })
                    .when(m.has_chat_accounts(), |el| {
                        el.child(own_clicks(
                            super::live_panel::toggle_button(m.config.ui.twitch_panel)
                                .on_click(on(&main, |m, _: &ClickEvent, _, cx| m.toggle_chat_panel(cx))),
                        ))
                    })
                    .child(own_clicks(
                        h_flex()
                            .id("undo-redo")
                            .child(
                                Button::new("undo")
                                    .ghost()
                                    .small()
                                    .icon(lucide("undo-2"))
                                    .tooltip(format!("{} ({})", tr("Deshacer", "Undo"), super::shortcut("Z")))
                                    .disabled(!m.can_undo())
                                    .on_click(on(&main, |m, _: &ClickEvent, _, cx| m.undo(cx))),
                            )
                            .child(
                                Button::new("redo")
                                    .ghost()
                                    .small()
                                    .icon(lucide("redo-2"))
                                    .tooltip(format!("{} ({})", tr("Rehacer", "Redo"), super::shift_shortcut("Z")))
                                    .disabled(!m.can_redo())
                                    .on_click(on(&main, |m, _: &ClickEvent, _, cx| m.redo(cx))),
                            ),
                    ))
                    .child(own_clicks(
                        Button::new("open-settings")
                            .ghost()
                            .small()
                            .icon(IconName::Settings)
                            .tooltip(format!("{} ({})", tr("Ajustes", "Settings"), super::shortcut(",")))
                            .on_click(on(&main, |m, _: &ClickEvent, window, cx| settings::open(m, window, cx))),
                    )),
            )
    }
}

// =====================================================================
// Preview
// =====================================================================

struct PreviewView {
    main: Entity<MainView>,
    engine: Engine,
    bounds: Rc<Cell<Option<Bounds<Pixels>>>>,
    /// Último frame de cada lienzo ya convertido en imagen para pintarlo.
    images: Vec<(Canvas, crate::engine::sys::PixelBuffer, std::sync::Arc<RenderImage>)>,
    /// Otra ventana tapa la de la app entera (según la última comprobación).
    covered: bool,
    cover_checked: Instant,
    /// La ventana tenía el foco la última vez que se pintó.
    was_active: bool,
    #[cfg(test)]
    renders: usize,
    _subs: [Subscription; 2],
}

/// Por qué no se dibuja la vista previa.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PreviewPause {
    /// Lo pidió quien usa la app.
    Asked,
    /// Otra ventana tapa la de la app entera: no la ve nadie.
    Covered,
}

/// Cada cuánto se mira si otra ventana tapa la de la app.
const COVER_CHECK: Duration = Duration::from_millis(500);

/// Alto reservado sobre cada lienzo para su nombre cuando se ven los dos.
const CANVAS_LABEL: f32 = 22.;
/// Separación entre lienzos cuando se ven los dos.
const CANVAS_GAP: f32 = 16.;

type CanvasRects = ArrayVec<(Canvas, Bounds<Pixels>), 2>;

/// Dónde se pinta cada lienzo dentro del contenedor. Uno solo ocupa todo lo
/// que puede ("contain"); varios van uno al lado del otro, a la misma altura y
/// con su nombre encima, centrados como grupo.
fn canvas_rects(container: Bounds<Pixels>, canvases: &[(Canvas, (u32, u32))]) -> CanvasRects {
    if let [(canvas, size)] = canvases {
        return [(*canvas, video_rect(container, *size))].into_iter().collect();
    }
    let (cw, ch): (f32, f32) = (container.size.width.into(), container.size.height.into());
    let aspects = canvases.iter().map(|(_, (w, h))| *w as f32 / (*h).max(1) as f32);
    let aspect_sum: f32 = aspects.clone().sum();
    let gap = CANVAS_GAP * canvases.len().saturating_sub(1) as f32;
    let h = (ch - CANVAS_LABEL).min((cw - gap) / aspect_sum.max(0.01)).max(1.);
    let total = h * aspect_sum + gap;
    let mut x = (cw - total) / 2.;
    let y = (ch - h - CANVAS_LABEL) / 2. + CANVAS_LABEL;
    canvases
        .iter()
        .zip(aspects)
        .map(|((canvas, _), aspect)| {
            let rect = Bounds {
                origin: point(container.origin.x + px(x), container.origin.y + px(y)),
                size: size(px(h * aspect), px(h)),
            };
            x += h * aspect + CANVAS_GAP;
            (*canvas, rect)
        })
        .collect()
}

/// Nombre del lienzo encima de él; el que se edita, resaltado y con un punto de acento.
fn paint_canvas_label(
    canvas: Canvas,
    rect: Bounds<Pixels>,
    active: bool,
    foreground: Hsla,
    muted: Hsla,
    window: &mut Window,
    cx: &mut App,
) {
    let mut font = window.text_style().font();
    if active {
        font.weight = FontWeight::SEMIBOLD;
    }
    let text: SharedString = canvas.label().into();
    let run = TextRun {
        len: text.len(),
        font,
        color: if active { foreground } else { muted },
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    let line_height = px(16.);
    let top = rect.origin.y - px(CANVAS_LABEL) + (px(CANVAS_LABEL - 4.) - line_height) / 2.;
    let mut x = rect.origin.x;
    if active {
        let dot = px(6.);
        let bounds = Bounds { origin: point(x, top + (line_height - dot) / 2.), size: size(dot, dot) };
        window.paint_quad(fill(bounds, palette::accent()).corner_radii(dot / 2.));
        x += dot + px(6.);
    }
    let line = window.text_system().shape_line(text, px(12.), &[run], None);
    let _ = line.paint(point(x, top), line_height, TextAlign::Left, None, window, cx);
}

/// Rectángulo del vídeo dentro del contenedor (ajuste "contain").
fn video_rect(container: Bounds<Pixels>, canvas: (u32, u32)) -> Bounds<Pixels> {
    let (cw, ch): (f32, f32) = (container.size.width.into(), container.size.height.into());
    let aspect = canvas.0.max(1) as f32 / canvas.1.max(1) as f32;
    let (w, h) = if cw / ch.max(1.) > aspect { (ch * aspect, ch) } else { (cw, cw / aspect) };
    Bounds {
        origin: point(container.origin.x + px((cw - w) / 2.), container.origin.y + px((ch - h) / 2.)),
        size: size(px(w), px(h)),
    }
}

impl PreviewView {
    fn new(
        main: Entity<MainView>,
        engine: Engine,
        frames: async_channel::Receiver<()>,
        meters: Entity<Meters>,
        cx: &mut Context<Self>,
    ) -> Self {
        let signal = main.read(cx).preview_signal.clone();
        let _subs = [cx.observe(&main, |_, _, cx| cx.notify()), cx.observe(&signal, |_, _, cx| cx.notify())];
        // En los tests headless el planificador es determinista y no admite
        // despertares desde el hilo del compositor.
        #[cfg(not(test))]
        cx.spawn(async move |this, cx| {
            let mut n = 0u64;
            while frames.recv().await.is_ok() {
                n += 1;
                if n % 30 == 0 && debug_ui() {
                    eprintln!("[ui] preview frame {n}");
                }
                // Los vúmetros se leen en el mismo repintado que el frame.
                if this.update(cx, |_, cx| {
                    cx.notify();
                    meters.update(cx, |m, cx| m.preview_frame(cx));
                }).is_err() {
                    break;
                }
            }
            if debug_ui() {
                eprintln!("[ui] preview loop ended after {n} frames");
            }
        })
        .detach();
        #[cfg(test)]
        drop((frames, meters));
        Self {
            main,
            engine,
            bounds: Rc::new(Cell::new(None)),
            images: Vec::new(),
            covered: false,
            cover_checked: Instant::now(),
            was_active: true,
            #[cfg(test)]
            renders: 0,
            _subs,
        }
    }

    /// ¿Está en pausa la vista previa? Lo está si se pidió, o mientras otra
    /// ventana (un juego a pantalla completa) tapa la de la app entera. En
    /// pausa el motor no la compone ni la baja de la tarjeta gráfica.
    fn pause(&mut self, window: &Window, cx: &App) -> Option<PreviewPause> {
        let ui = &self.main.read(cx).config.ui;
        if ui.preview_paused {
            return Some(PreviewPause::Asked);
        }
        if ui.preview_while_covered {
            return None;
        }
        // Al ganar o perder el foco se mira ya: es cuando pasa a estar delante o detrás.
        let active = window.is_window_active();
        if active != self.was_active || self.cover_checked.elapsed() >= COVER_CHECK {
            self.was_active = active;
            self.cover_checked = Instant::now();
            self.covered = system_window(window).is_some_and(::platform::window::is_covered);
        }
        self.covered.then_some(PreviewPause::Covered)
    }

    /// Los frames del preview como imágenes de GPUI. GPUI no pinta texturas
    /// ajenas: el frame se baja de la GPU y se le entrega en memoria.
    fn frame_images(
        &mut self,
        frames: &[(Canvas, crate::engine::sys::PixelBuffer)],
        window: &mut Window,
    ) -> ArrayVec<(Canvas, std::sync::Arc<RenderImage>), 2> {
        let mut old = std::mem::take(&mut self.images);
        let mut out = ArrayVec::new();
        for (canvas, frame) in frames {
            let known = old.iter().position(|(c, f, _)| c == canvas && f == frame);
            let image = match known {
                Some(at) => old.swap_remove(at).2,
                None => {
                    let (width, height) = (frame.width() as u32, frame.height() as u32);
                    let Some(bytes) = frame.to_memory().and_then(|memory| memory.into_bytes()) else { continue };
                    let Some(pixels) = image::RgbaImage::from_raw(width, height, bytes) else { continue };
                    std::sync::Arc::new(RenderImage::new([image::Frame::new(pixels)]))
                }
            };
            self.images.push((*canvas, frame.clone(), image.clone()));
            out.push((*canvas, image));
        }
        // Las que ya no se pintan se sacan del atlas de la ventana.
        for (_, _, image) in old {
            let _ = window.drop_image(image);
        }
        out
    }

    /// Rectángulos en pantalla de los lienzos visibles según el último frame pintado.
    fn rects(&self, cx: &App) -> CanvasRects {
        let Some(container) = self.bounds.get() else { return CanvasRects::new() };
        canvas_rects(container, &self.main.read(cx).shown_canvas_sizes())
    }

    /// X para quitar el mensaje del chat, en su esquina. Es de la interfaz: no sale en el directo.
    fn hide_chat_buttons(&self, cx: &App) -> Vec<AnyElement> {
        const SIZE: f32 = 24.;
        let m = self.main.read(cx);
        let Some(container) = self.bounds.get().filter(|_| m.chat_highlight.is_some()) else { return Vec::new() };
        let button = |(canvas, rect): (Canvas, Bounds<Pixels>)| {
            let (x, y, w, _) = self.engine.chat_rect(canvas)?;
            let k = f32::from(rect.size.width) / m.config.canvas_size(canvas).0.max(1) as f32;
            let corner = rect.origin - container.origin + point(px((x + w) * k), px(y * k));
            let chat = m.chat.clone();
            Some(
                div()
                    .id(("hide-chat", canvas as usize))
                    .debug_selector(|| "hide-chat".into())
                    .absolute()
                    .left(corner.x - px(SIZE / 2.))
                    .top(corner.y - px(SIZE / 2.))
                    .size(px(SIZE))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded_full()
                    .bg(gpui_kit::white())
                    .shadow_md()
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(0xD5D8E0)))
                    // Pulsarla no selecciona la fuente que hay debajo.
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .on_click(move |_, _, cx| chat.update(cx, |c, cx| c.hide_on_stream(cx)))
                    .tooltip(|window, cx| Tooltip::new(tr("Quitar del directo", "Remove from stream")).build(window, cx))
                    .child(Icon::new(IconName::Close).with_size(px(14.)).text_color(rgb(0x15171C)))
                    .into_any_element(),
            )
        };
        self.rects(cx).into_iter().filter_map(button).collect()
    }

    /// Marca de las fuentes que sólo salen en Twitch: un marco discontinuo y una
    /// etiqueta. Es de la interfaz: no sale en el directo.
    fn twitch_marks(&self, cx: &App) -> Vec<AnyElement> {
        let m = self.main.read(cx);
        let Some(container) = self.bounds.get() else { return Vec::new() };
        let purple = rgb(super::TWITCH_PURPLE);
        let mut marks = Vec::new();
        for (canvas, rect) in self.rects(cx) {
            let k = f32::from(rect.size.width) / m.config.canvas_size(canvas).0.max(1) as f32;
            for source in m.config.active_scene().sources.iter().filter(|s| s.kind.twitch_only()) {
                let layout = source.layout(canvas);
                if !layout.visible || layout.w < 1. || layout.h < 1. {
                    continue;
                }
                let origin = rect.origin - container.origin + point(px(layout.x * k), px(layout.y * k));
                let tag = h_flex()
                    .absolute()
                    .top_0()
                    .left_0()
                    .gap_1()
                    .px_1p5()
                    .py_0p5()
                    .rounded_br(px(4.))
                    .bg(purple)
                    .text_color(gpui_kit::white())
                    .text_xs()
                    .child(super::twitch_glyph().with_size(px(11.)))
                    .child(tr("Sólo Twitch", "Twitch only"));
                marks.push(
                    div()
                        .debug_selector(|| "twitch-only".into())
                        .absolute()
                        .left(origin.x)
                        .top(origin.y)
                        .w(px(layout.w * k))
                        .h(px(layout.h * k))
                        .border_1()
                        .border_dashed()
                        .border_color(purple)
                        .child(tag)
                        .into_any_element(),
                );
            }
        }
        marks
    }

    /// Lienzo bajo el puntero; fuera de todos, el que se edita (p. ej. al
    /// agarrar un tirador que sobresale del lienzo).
    fn canvas_at(&self, position: Point<Pixels>, cx: &App) -> Canvas {
        self.rects(cx)
            .into_iter()
            .find(|(_, rect)| rect.contains(&position))
            .map_or_else(|| self.main.read(cx).editing_canvas(), |(canvas, _)| canvas)
    }

    /// Convierte una posición de ventana a coordenadas de un lienzo y devuelve
    /// también cuántos píxeles de lienzo equivalen a un píxel de pantalla.
    fn to_canvas(&self, position: Point<Pixels>, canvas: Canvas, cx: &App) -> Option<((f32, f32), f32)> {
        let rect = self.rects(cx).into_iter().find(|(c, _)| *c == canvas)?.1;
        let (rw, rh): (f32, f32) = (rect.size.width.into(), rect.size.height.into());
        if rw < 1. || rh < 1. {
            return None;
        }
        let x: f32 = (position.x - rect.origin.x).into();
        let y: f32 = (position.y - rect.origin.y).into();
        let scale = self.main.read(cx).config.canvas_size(canvas).0 as f32 / rw;
        Some(((x * scale, y * scale), scale))
    }
}

impl Render for PreviewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        if debug_ui() {
            static RENDERS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let n = RENDERS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if n % 30 == 0 {
                eprintln!("[ui] preview render {n}");
            }
        }
        let pause = self.pause(window, cx);
        let frames = {
            let shown = self.main.read(cx).shown_canvas_sizes();
            // En pausa no se pinta ninguno (y se sueltan los que había).
            let frames: ArrayVec<(Canvas, crate::engine::sys::PixelBuffer), 2> = shown
                .iter()
                .filter(|_| pause.is_none())
                .filter_map(|(c, _)| Some((*c, self.engine.preview_frame(*c)?)))
                .collect();
            self.frame_images(&frames, window)
        };
        let m = self.main.read(cx);
        let editing = m.editing_canvas();
        let canvas_size = m.config.canvas_size(editing);
        let canvases = m.shown_canvas_sizes();
        let selection = m.selected.and_then(|id| m.config.active_scene().sources.iter().find(|s| s.id == id)).map(|source| {
            let layout = source.layout(editing);
            ((layout.x, layout.y, layout.w, layout.h), layout.crop, source.locked)
        });
        let empty = m.config.active_scene().sources.is_empty();
        // El motor sólo compone la vista previa mientras se le dice que se ve.
        // Tapada entera, tampoco hace falta mover los vúmetros a su ritmo.
        match pause {
            None => self.engine.preview_seen(),
            Some(PreviewPause::Asked) => self.engine.ui_seen(),
            Some(PreviewPause::Covered) => {}
        }
        let main = self.main.clone();
        let hide_chat = self.hide_chat_buttons(cx);
        let twitch_marks = self.twitch_marks(cx);
        let muted = cx.theme().muted_foreground;
        let foreground = cx.theme().foreground;

        let engine = self.engine.clone();
        let bounds_cell = self.bounds.clone();
        let accent = palette::accent();
        div()
            .id("stage")
            .relative()
            .flex_1()
            .min_h(px(PREVIEW_MIN_HEIGHT))
            .w_full()
            .bg(palette::stage())
            .p(px(STAGE_PADDING))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    // Con los dos lienzos a la vista, se edita el que se pulsa.
                    let canvas = this.canvas_at(ev.position, cx);
                    this.main.update(cx, |m, cx| m.set_editing(canvas, cx));
                    if let Some((pos, scale)) = this.to_canvas(ev.position, canvas, cx) {
                        let alt = ev.modifiers.alt;
                        this.main.update(cx, |m, cx| m.preview_mouse_down(pos, HANDLE * scale, alt, cx));
                    }
                }),
            )
            .on_mouse_move(cx.listener(move |this, ev: &MouseMoveEvent, _, cx| {
                if ev.pressed_button != Some(MouseButton::Left) {
                    return;
                }
                let canvas = this.main.read(cx).editing_canvas();
                if let Some((pos, scale)) = this.to_canvas(ev.position, canvas, cx) {
                    let free = ev.modifiers.shift;
                    this.main.update(cx, |m, cx| m.preview_mouse_move(pos, free, 8. * scale, cx));
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.main.update(cx, |m, cx| m.preview_mouse_up(cx))),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, _, cx| this.main.update(cx, |m, cx| m.preview_mouse_up(cx))),
            )
            .child(
                div()
                    .relative()
                    .size_full()
                    .child({
                        let canvases = canvases.clone();
                        canvas(
                            move |bounds, window, _| {
                                bounds_cell.set(Some(bounds));
                                let rects = canvas_rects(bounds, &canvases);
                                let scale = window.scale_factor();
                                for ((canvas, rect), (_, size)) in rects.iter().zip(&canvases) {
                                    let pw = (f32::from(rect.size.width) * scale) as u32;
                                    let ph = (f32::from(rect.size.height) * scale) as u32;
                                    engine.set_preview_size(*canvas, pw.min(size.0), ph.min(size.1));
                                }
                                rects
                            },
                            move |_, rects, window, cx| {
                                for (canvas, rect) in &rects {
                                    if let Some((_, frame)) = frames.iter().find(|(c, _)| c == canvas) {
                                        let _ = window.paint_image(*rect, *rect, Corners::default(), frame.clone(), 0, false);
                                    }
                                }
                                if rects.len() > 1 {
                                    for (canvas, rect) in &rects {
                                        paint_canvas_label(*canvas, *rect, *canvas == editing, foreground, muted, window, cx);
                                    }
                                }
                            },
                        )
                        .absolute()
                        .size_full()
                    })
                    .when_some(pause, |el, pause| {
                        let main = main.clone();
                        el.child(
                            v_flex()
                                .debug_selector(|| "preview-paused".into())
                                .absolute()
                                .size_full()
                                .items_center()
                                .justify_center()
                                .gap_1()
                                .text_color(muted)
                                .child(Icon::new(IconName::EyeOff).with_size(px(28.)))
                                .child(div().text_sm().child(tr("Vista previa en pausa", "Preview paused")))
                                .child(div().text_xs().child(match pause {
                                    PreviewPause::Asked => tr(
                                        "El directo y la grabación siguen igual.",
                                        "The stream and the recording carry on.",
                                    ),
                                    PreviewPause::Covered => tr(
                                        "Otra ventana tapa KebiLive. Vuelve sola en cuanto se ve.",
                                        "Another window covers KebiLive. It comes back as soon as it shows.",
                                    ),
                                }))
                                .when(pause == PreviewPause::Asked, |el| {
                                    el.child(
                                        div()
                                            .debug_selector(|| "preview-resume".into())
                                            .mt_2()
                                            .occlude()
                                            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                                            .child(
                                                Button::new("preview-resume")
                                                    .small()
                                                    .outline()
                                                    .label(tr("Reanudar", "Resume"))
                                                    .on_click(on(&main, |m, _: &ClickEvent, _, cx| {
                                                        m.set_preview_paused(false, cx)
                                                    })),
                                            ),
                                    )
                                }),
                        )
                    })
                    .when(empty && pause.is_none(), |el| {
                        el.child(
                            v_flex()
                                .absolute()
                                .size_full()
                                .items_center()
                                .justify_center()
                                .gap_1()
                                .text_color(muted)
                                .child(AppIcon::Layers.icon().with_size(px(28.)))
                                .child(div().text_sm().child(tr("Escena vacía", "Empty scene")))
                                .child(div().text_xs().child(tr(
                                    "Añade una fuente con «+» en el panel Fuentes",
                                    "Add a source with “+” in the Sources panel",
                                ))),
                        )
                    })
                    .child(
                        canvas(
                            |_, _, _| {},
                            move |bounds, _, window, _| {
                                let Some(((x, y, w, h), crop, locked)) = selection else { return };
                                let Some((_, rect)) =
                                    canvas_rects(bounds, &canvases).into_iter().find(|(c, _)| *c == editing)
                                else {
                                    return;
                                };
                                let k = f32::from(rect.size.width) / canvas_size.0.max(1) as f32;
                                let color = if locked { palette::warn() } else { accent };
                                let left = rect.origin.x + px(x * k);
                                let top = rect.origin.y + px(y * k);
                                let (bw, bh) = (px(w * k), px(h * k));
                                let t = px(1.5);
                                let quad = |x: Pixels, y: Pixels, w: Pixels, h: Pixels| Bounds {
                                    origin: point(x, y),
                                    size: size(w, h),
                                };
                                // Los lados recortados se marcan en verde.
                                for (edge, cropped) in [
                                    (quad(left, top, bw, t), crop.top > 0.),
                                    (quad(left, top + bh - t, bw, t), crop.bottom > 0.),
                                    (quad(left, top, t, bh), crop.left > 0.),
                                    (quad(left + bw - t, top, t, bh), crop.right > 0.),
                                ] {
                                    window.paint_quad(fill(edge, if cropped { palette::ok() } else { color }));
                                }
                                if !locked {
                                    let hs = px(HANDLE);
                                    for ((hx, hy), edges) in handles((x * k, y * k, w * k, h * k)) {
                                        // Esquinas cuadradas; laterales alargados en el sentido del borde.
                                        let (hw, hh) = match edges {
                                            TOP | BOTTOM => (hs * 1.6, hs * 0.7),
                                            LEFT | RIGHT => (hs * 0.7, hs * 1.6),
                                            _ => (hs, hs),
                                        };
                                        let (hx, hy) = (rect.origin.x + px(hx), rect.origin.y + px(hy));
                                        let handle = quad(hx - hw / 2., hy - hh / 2., hw, hh);
                                        window.paint_quad(fill(handle, gpui_kit::white()));
                                        let inner = quad(hx - hw / 2. + t, hy - hh / 2. + t, hw - t * 2., hh - t * 2.);
                                        window.paint_quad(fill(inner, color));
                                    }
                                }
                            },
                        )
                        .absolute()
                        .size_full(),
                    )
                    .children(twitch_marks)
                    .children(hide_chat),
            )
            // En el margen, arriba a la derecha: pausar o reanudar la vista previa.
            .child(
                div()
                    .debug_selector(|| "preview-pause".into())
                    .absolute()
                    .top_0()
                    .right_0()
                    .occlude()
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .child(
                        Button::new("preview-pause")
                            .ghost()
                            .xsmall()
                            .icon(if pause == Some(PreviewPause::Asked) { IconName::EyeOff } else { IconName::Eye })
                            .tooltip(if pause == Some(PreviewPause::Asked) {
                                tr("Reanudar la vista previa", "Resume the preview")
                            } else {
                                tr(
                                    "Pausar la vista previa (el directo no cambia)",
                                    "Pause the preview (the stream does not change)",
                                )
                            })
                            .on_click(on(&main, |m, _: &ClickEvent, _, cx| {
                                m.set_preview_paused(!m.config.ui.preview_paused, cx)
                            })),
                    ),
            )
    }
}

// =====================================================================
// Paneles inferiores
// =====================================================================

struct Dock {
    main: Entity<MainView>,
    columns: Entity<ResizableState>,
    /// Cada columna es una vista cacheada propia (ver `DockColumn`).
    panels: [Entity<DockColumn>; 5],
    meters: Entity<Meters>,
    /// Dónde quedó cada barra de los vúmetros (ver `paint_meter_levels`).
    meter_slots: MeterSlots,
    /// Señal en el micrófono y en el audio del sistema, y si el micro llega
    /// saturado, al último repintado.
    live: (bool, bool, bool),
    /// Ctrl pulsado: las escenas muestran su atajo (Ctrl+1…Ctrl+9).
    scene_hints: bool,
    /// Botón de emisión: cuánto lleva pulsado (ver `Hold`).
    hold: Hold,
    /// Se soltó antes de tiempo: debajo se recuerda que hay que mantenerlo.
    hold_hint: bool,
    /// Al pulsar, inicia o detiene la emisión cuando se cumple el tiempo; al
    /// soltar, quita el aviso al rato. Soltar o volver a pulsar la cancela.
    hold_task: Option<Task<()>>,
    /// Veces que se ha construido (para comprobar qué se repinta).
    #[cfg(test)]
    renders: usize,
    _subs: [Subscription; 4],
}

/// Qué muestra cada columna del panel inferior.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum DockPanel {
    Scenes,
    Sources,
    Mixer,
    Destinations,
    Controls,
}

impl DockPanel {
    const ALL: [DockPanel; 5] =
        [DockPanel::Scenes, DockPanel::Sources, DockPanel::Mixer, DockPanel::Destinations, DockPanel::Controls];
}

/// Una columna del panel inferior como vista cacheada propia. Cada una se
/// rehace sólo cuando cambia lo que muestra: en directo, el tick de cada
/// segundo rehace destinos y controles, no escenas, fuentes ni mezclador.
/// (GPUI rehace todas las vistas que contienen a una que cambia, así que con
/// el panel entero en una sola vista se reconstruían las cinco columnas.)
struct DockColumn {
    dock: WeakEntity<Dock>,
    main: Entity<MainView>,
    panel: DockPanel,
    #[cfg(test)]
    renders: usize,
    _subs: Vec<Subscription>,
}

impl DockColumn {
    fn new(dock: WeakEntity<Dock>, main: Entity<MainView>, panel: DockPanel, cx: &mut Context<Self>) -> Self {
        let mut _subs = vec![cx.observe(&main, |_, _, cx| cx.notify())];
        if matches!(panel, DockPanel::Destinations | DockPanel::Controls) {
            // En directo: kbps y estado de cada destino, y lo que muestran los controles.
            let live = main.read(cx).live_signal.clone();
            _subs.push(cx.observe(&live, |_, _, cx| cx.notify()));
        }
        if panel == DockPanel::Mixer {
            let audio = main.read(cx).audio_signal.clone();
            _subs.push(cx.observe(&audio, |_, _, cx| cx.notify()));
        }
        Self {
            dock,
            main,
            panel,
            #[cfg(test)]
            renders: 0,
            _subs,
        }
    }
}

impl Render for DockColumn {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let root = v_flex().size_full();
        let Some(dock) = self.dock.upgrade() else { return root };
        let main = self.main.clone();
        let d = dock.read(cx);
        let m = main.read(cx);
        let content = match self.panel {
            DockPanel::Scenes => d.scenes_panel(m, cx),
            DockPanel::Sources => d.sources_panel(m, cx),
            DockPanel::Mixer => d.mixer_panel(m, cx),
            DockPanel::Destinations => d.destinations_panel(m, cx),
            DockPanel::Controls => {
                // Relleno del botón de emisión: mientras se anima, un frame tras otro.
                let hold = d.hold.progress(cx.background_executor().now());
                match d.hold {
                    Hold::Idle => {}
                    Hold::Releasing { .. } if hold == 0. => {}
                    _ => window.request_animation_frame(),
                }
                d.controls_panel(m, hold, self.dock.clone(), cx)
            }
        };
        // Como raíz de una vista cacheada, ocupa todo el hueco de su columna.
        root.child(content)
    }
}

/// Lo que hay que mantener pulsado el botón para iniciar o detener la emisión.
pub const HOLD_TO_TOGGLE: Duration = Duration::from_millis(1200);
/// Lo que tarda la barra en vaciarse del todo al soltar antes de tiempo.
const HOLD_RELEASE: Duration = Duration::from_millis(250);
/// Lo que se ve el aviso «Mantén pulsado…» tras soltar antes de tiempo.
const HOLD_HINT: Duration = Duration::from_millis(2500);

/// Estado del botón de mantener pulsado. Mientras no está en reposo, el panel
/// se repinta en cada frame para animar el relleno (sólo dura lo que la pulsación).
#[derive(Clone, Copy, Default, PartialEq)]
enum Hold {
    #[default]
    Idle,
    /// Pulsado desde este instante.
    Pressed(Instant),
    /// Soltado antes de tiempo: el relleno vuelve a cero desde `from`.
    Releasing { from: f32, at: Instant },
}

impl Hold {
    /// Fracción del botón rellena (0–1).
    fn progress(self, now: Instant) -> f32 {
        let secs = |since: Instant| now.saturating_duration_since(since).as_secs_f32();
        match self {
            Hold::Idle => 0.,
            Hold::Pressed(at) => (secs(at) / HOLD_TO_TOGGLE.as_secs_f32()).min(1.),
            Hold::Releasing { from, at } => (from - secs(at) / HOLD_RELEASE.as_secs_f32()).max(0.),
        }
    }
}

/// Rectángulo de cada barra de los vúmetros (micro, sistema y máster; L y R)
/// y la zona visible que la recorta, según el último repintado del panel.
///
/// El panel inferior está cacheado y sólo pinta las pistas, que no cambian; el
/// nivel lo pinta encima `Shell` (que se reconstruye en cada frame de todos
/// modos). Así los vúmetros (~60 Hz) no reconstruyen el panel: GPUI repinta
/// una vista cacheada si cambia cualquiera de sus descendientes, y entonces
/// rehace también todas las que contiene.
type MeterSlots = Rc<std::cell::RefCell<Vec<Option<(Bounds<Pixels>, Bounds<Pixels>)>>>>;

/// Barra de estado: vista cacheada propia, que se repinta cada segundo (CPU,
/// memoria, fps) sin reconstruir el resto de la ventana.
struct StatusBar {
    main: Entity<MainView>,
    /// Veces que se ha construido (para comprobar qué se repinta).
    #[cfg(test)]
    renders: usize,
    _subs: [Subscription; 2],
}

impl StatusBar {
    fn new(main: Entity<MainView>, cx: &mut Context<Self>) -> Self {
        let ticker = main.read(cx).ticker.clone();
        let _subs = [cx.observe(&main, |_, _, cx| cx.notify()), cx.observe(&ticker, |_, _, cx| cx.notify())];
        Self {
            main,
            #[cfg(test)]
            renders: 0,
            _subs,
        }
    }
}

impl Render for StatusBar {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        // Vista cacheada: se maqueta como raíz y necesita su ancho explícito.
        status_bar(&self.main, cx).w_full()
    }
}

/// Una columna del panel inferior. Las fijas conservan su ancho al cambiar el
/// tamaño de la ventana; las demás se reparten el espacio que queda.
struct Column {
    default: Option<f32>,
    min: f32,
    max: f32,
    fixed: bool,
}

/// Escenas, fuentes, mezclador, destinos y controles.
const COLUMNS: [Column; 5] = [
    Column { default: Some(190.), min: 140., max: 420., fixed: true },
    Column { default: None, min: 180., max: f32::MAX, fixed: false },
    Column { default: None, min: 220., max: f32::MAX, fixed: false },
    Column { default: None, min: 180., max: f32::MAX, fixed: false },
    Column { default: Some(236.), min: 200., max: 360., fixed: true },
];
/// Separación horizontal entre columnas (la mitad a cada lado de cada una).
const COLUMN_GAP: f32 = 8.;

impl Dock {
    fn new(main: Entity<MainView>, meters: Entity<Meters>, meter_slots: MeterSlots, cx: &mut Context<Self>) -> Self {
        let columns = cx.new(|_| ResizableState::default());
        let dock = cx.weak_entity();
        let panels = DockPanel::ALL.map(|panel| cx.new(|cx| DockColumn::new(dock.clone(), main.clone(), panel, cx)));
        let _subs = [
            // Los anchos guardados de las columnas.
            cx.observe(&main, |_, _, cx| cx.notify()),
            // De los vúmetros, el mezclador sólo muestra si hay señal; el nivel lo pinta `Shell`.
            cx.observe(&meters, |this: &mut Self, meters, cx| {
                let m = meters.read(cx);
                let live = (m.mic_live, m.system_live, m.mic_clipping);
                if live != this.live {
                    this.live = live;
                    this.notify_panel(DockPanel::Mixer, cx);
                }
            }),
            cx.observe(&columns, |_, _, cx| cx.notify()),
            // Recuerda los anchos al soltar un divisor.
            cx.subscribe(&columns, |this: &mut Self, columns, _: &ResizablePanelEvent, cx| {
                let sizes: Vec<f32> = columns.read(cx).sizes().iter().map(|w| f32::from(*w).round()).collect();
                this.main.update(cx, |m, cx| {
                    if sizes.len() == COLUMNS.len() && m.config.ui.dock_columns != sizes {
                        m.config.ui.dock_columns = sizes;
                        m.settings_changed(cx);
                    }
                });
            }),
        ];
        Self {
            main,
            columns,
            panels,
            meters,
            meter_slots,
            live: (false, false, false),
            scene_hints: false,
            hold: Hold::Idle,
            hold_hint: false,
            hold_task: None,
            #[cfg(test)]
            renders: 0,
            _subs,
        }
    }

    /// La columna `panel` muestra estado del propio panel (atajos, botón de emisión…).
    fn notify_panel(&self, panel: DockPanel, cx: &mut Context<Self>) {
        self.panels[panel as usize].update(cx, |_, cx| cx.notify());
    }

    /// Pulsar el botón de emisión: si se mantiene `HOLD_TO_TOGGLE`, la inicia o la detiene.
    fn press_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.hold = Hold::Pressed(cx.background_executor().now());
        self.hold_hint = false;
        self.hold_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(HOLD_TO_TOGGLE).await;
            this.update_in(cx, |dock, window, cx| {
                if !matches!(dock.hold, Hold::Pressed(_)) {
                    return;
                }
                dock.hold = Hold::Idle;
                dock.main.update(cx, |m, cx| m.toggle_stream(window, cx));
                dock.notify_panel(DockPanel::Controls, cx);
            })
            .ok();
        }));
        self.notify_panel(DockPanel::Controls, cx);
    }

    /// Soltar el botón (o salir de él) antes de tiempo: no hace nada, el relleno
    /// se vacía y debajo se recuerda que hay que mantenerlo pulsado.
    fn release_stream(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !matches!(self.hold, Hold::Pressed(_)) {
            return;
        }
        let now = cx.background_executor().now();
        self.hold = Hold::Releasing { from: self.hold.progress(now), at: now };
        self.hold_hint = true;
        self.hold_task = Some(cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(HOLD_HINT).await;
            this.update(cx, |dock, cx| {
                dock.hold_hint = false;
                dock.notify_panel(DockPanel::Controls, cx);
            })
            .ok();
        }));
        self.notify_panel(DockPanel::Controls, cx);
    }

    fn set_scene_hints(&mut self, show: bool, cx: &mut Context<Self>) {
        if self.scene_hints != show {
            self.scene_hints = show;
            self.notify_panel(DockPanel::Scenes, cx);
        }
    }

    /// Anchos con los que arrancan las columnas: los guardados, reajustados a
    /// la ventana actual (las fijas se respetan; las demás, en proporción).
    fn initial_widths(saved: &[f32], available: f32) -> [Option<f32>; 5] {
        if saved.len() != COLUMNS.len() || saved.iter().any(|w| !w.is_finite() || *w <= 0.) {
            return COLUMNS.each_ref().map(|c| c.default);
        }
        let width = |ix: usize| saved[ix].clamp(COLUMNS[ix].min, COLUMNS[ix].max);
        let fixed: f32 = (0..COLUMNS.len()).filter(|&ix| COLUMNS[ix].fixed).map(width).sum();
        let flexible: f32 = (0..COLUMNS.len()).filter(|&ix| !COLUMNS[ix].fixed).map(width).sum();
        let scale = ((available - fixed) / flexible).max(0.);
        std::array::from_fn(|ix| {
            let c = &COLUMNS[ix];
            Some(if c.fixed { width(ix) } else { (width(ix) * scale).max(c.min) })
        })
    }
}

/// Divisor (entre columnas o sobre el panel inferior): una línea fina en
/// reposo y una barra de acento al pasar por encima o arrastrar.
fn divider_handle() -> ResizeHandleRenderer {
    Rc::new(|handle, _, cx| {
        let (length, opacity) = match handle.state() {
            ResizeHandleState::Idle => (0., 0.),
            ResizeHandleState::Hovered => (36., 0.55),
            ResizeHandleState::Pressed => (52., 0.85),
            ResizeHandleState::Dragging => (72., 1.),
        };
        // Vertical: el tirador cambia alturas, así que la línea es horizontal.
        let horizontal = handle.axis() == Axis::Vertical;
        let line = div().flex_none().flex().bg(cx.theme().border.opacity(0.6));
        let line = if horizontal { line.h(px(1.)).w_full().justify_center() } else { line.w(px(1.)).h_full().items_center() };
        Some(
            line.when(length > 0., |line| {
                let bar = div().flex_none().rounded_full().bg(palette::accent()).opacity(opacity);
                line.child(if horizontal {
                    bar.h(px(3.)).mt(px(-1.)).w(px(length))
                } else {
                    bar.w(px(3.)).ml(px(-1.)).h(px(length))
                })
            })
            .into_any_element(),
        )
    })
}

fn column(ix: usize, width: Option<f32>, content: Div) -> ResizablePanel {
    let c = &COLUMNS[ix];
    resizable_panel()
        .px(px(COLUMN_GAP / 2.))
        .size_range(px(c.min)..px(c.max))
        .when_some(width, |panel, w| panel.size(px(w)))
        .when(c.fixed, |panel| panel.fixed())
        .child(content.flex_1())
}

/// `title` y `title_en`: el título en español y en inglés. El selector de los
/// tests usa siempre el español.
fn panel(
    title: &'static str,
    title_en: &'static str,
    actions: impl IntoElement,
    body: impl IntoElement,
    cx: &App,
) -> Div {
    let theme = cx.theme();
    v_flex()
        // El selector sólo existe para comprobar en los tests que ocupa toda su columna.
        .debug_selector(move || format!("panel-{title}"))
        .h_full()
        .min_w_0()
        .overflow_hidden()
        .child(
            h_flex()
                .flex_none()
                .h(px(28.))
                .pl_3()
                .pr_1()
                .justify_between()
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(theme.muted_foreground)
                        .child(tr(title, title_en).to_uppercase()),
                )
                .child(actions),
        )
        .child(div().flex_1().min_h_0().child(body))
}

fn tool(id: &'static str, icon: impl Into<Icon>, tip: &'static str) -> Button {
    Button::new(id).ghost().xsmall().icon(icon.into()).tooltip(tip)
}

/// Icono del set Lucide incluido en gpui-kit que no tiene variante en `IconName`.
fn lucide(name: &'static str) -> Icon {
    Icon::default().path(SharedString::from(format!("icons/{name}.svg")))
}

/// Opción de menú contextual que actúa sobre `MainView`.
fn menu_item(
    main: &WeakEntity<MainView>,
    label: impl Into<SharedString>,
    f: impl Fn(&mut MainView, &mut Window, &mut Context<MainView>) + 'static,
) -> PopupMenuItem {
    let main = main.clone();
    PopupMenuItem::new(label).on_click(move |_, window, cx| {
        main.update(cx, |m, cx| f(m, window, cx)).ok();
    })
}

fn scene_menu(menu: PopupMenu, main: &WeakEntity<MainView>, id: u64, can_paste: bool, can_delete: bool) -> PopupMenu {
    menu.item(menu_item(main, tr("Copiar escena", "Copy scene"), move |m, window, cx| m.copy_scene(id, window, cx)).action(Box::new(CopyItem)))
        .item(
            menu_item(main, tr("Pegar", "Paste"), move |m, _, cx| {
                m.focus_scene(id, cx);
                m.paste(cx);
            })
            .action(Box::new(PasteItem))
            .disabled(!can_paste),
        )
        .item(menu_item(main, tr("Duplicar", "Duplicate"), move |m, _, cx| {
            m.focus_scene(id, cx);
            m.duplicate_scene(cx);
        }))
        .separator()
        .item(menu_item(main, tr("Renombrar…", "Rename…"), move |m, window, cx| {
            m.focus_scene(id, cx);
            dialogs::rename_scene(m, window, cx);
        }))
        .item(
            menu_item(main, tr("Eliminar", "Delete"), move |m, _, cx| {
                m.focus_scene(id, cx);
                m.delete_scene(cx);
            })
            .disabled(!can_delete),
        )
}

/// Menú de una fuente de la lista. `folders`: las carpetas de la escena;
/// `inside`: la suya.
fn source_menu(
    menu: PopupMenu,
    main: &WeakEntity<MainView>,
    id: u64,
    can_paste: bool,
    folders: &[(u64, SharedString)],
    inside: Option<u64>,
) -> PopupMenu {
    let mut menu = menu
        .item(menu_item(main, tr("Copiar fuente", "Copy source"), move |m, window, cx| m.copy_source(id, window, cx)).action(Box::new(CopyItem)))
        .item(menu_item(main, tr("Pegar", "Paste"), |m, _, cx| m.paste(cx)).action(Box::new(PasteItem)).disabled(!can_paste))
        .separator()
        .item(menu_item(main, tr("Propiedades…", "Properties…"), move |m, window, cx| {
            m.focus_source(id, cx);
            dialogs::edit_source(m, id, window, cx);
        }))
        .separator()
        .item(menu_item(main, tr("Nueva carpeta con esta fuente", "New folder with this source"), move |m, _, cx| {
            m.add_folder(Some(id), cx);
        }));
    for (folder, name) in folders.iter().filter(|(folder, _)| Some(*folder) != inside) {
        let folder = *folder;
        let label = trf!("Mover a «{}»", "Move to “{}”", name);
        menu = menu.item(menu_item(main, label, move |m, _, cx| m.move_to_folder(id, Some(folder), cx)));
    }
    if inside.is_some() {
        let label = tr("Sacar de la carpeta", "Take out of the folder");
        menu = menu.item(menu_item(main, label, move |m, _, cx| m.move_to_folder(id, None, cx)));
    }
    menu.separator().item(
        menu_item(main, tr("Eliminar", "Delete"), move |m, _, cx| {
            m.focus_source(id, cx);
            m.delete_selected(cx);
        })
        .action(Box::new(DeleteSelected)),
    )
}

/// Menú de la cabecera de una carpeta de fuentes.
fn folder_menu(menu: PopupMenu, main: &WeakEntity<MainView>, id: u64, shown: bool, locked: bool, empty: bool) -> PopupMenu {
    let eye = if shown { tr("Ocultar sus fuentes", "Hide its sources") } else { tr("Mostrar sus fuentes", "Show its sources") };
    let lock = if locked { tr("Desbloquear sus fuentes", "Unlock its sources") } else { tr("Bloquear sus fuentes", "Lock its sources") };
    menu.item(menu_item(main, tr("Renombrar…", "Rename…"), move |m, window, cx| dialogs::rename_folder(m, id, window, cx)))
        .separator()
        .item(menu_item(main, eye, move |m, _, cx| m.toggle_folder_shown(id, cx)).disabled(empty))
        .item(menu_item(main, lock, move |m, _, cx| m.toggle_folder_locked(id, cx)).disabled(empty))
        .separator()
        .item(menu_item(main, tr("Desagrupar (conserva las fuentes)", "Ungroup (keeps the sources)"), move |m, _, cx| m.dissolve_folder(id, cx)))
        .item(menu_item(main, tr("Eliminar la carpeta y sus fuentes", "Delete the folder and its sources"), move |m, _, cx| {
            m.delete_folder(id, cx)
        }))
}

/// Problemas que conviene revisar antes de emitir (vacío: todo en orden).
pub fn preflight_problems(config: &Config, mic_live: bool, health: &[(u64, FrameHealth)]) -> Vec<String> {
    let mut problems = Vec::new();
    let audio = &config.audio;
    if audio.mic_enabled && audio.mic_muted {
        problems.push(tr("El micrófono está silenciado.", "The microphone is muted.").to_string());
    } else if audio.mic_enabled && !mic_live {
        problems.push(
            tr(
                "El micrófono no recibe señal: revisa que esté conectado y que KebiLive tenga permiso.",
                "The microphone has no signal: check that it's connected and that KebiLive has permission.",
            )
            .into(),
        );
    }
    let scene = config.active_scene();
    for (id, state) in health {
        let Some(source) = scene.sources.iter().find(|s| s.id == *id) else { continue };
        match state {
            FrameHealth::Missing => problems.push(trf!(
                "«{}» no muestra imagen: revisa el permiso, el dispositivo o la ventana capturada.",
                "“{}” shows no image: check the permission, the device or the captured window.",
                source.name
            )),
            FrameHealth::Black => problems.push(trf!("«{}» se ve en negro.", "“{}” is showing black.", source.name)),
            FrameHealth::Ok => {}
        }
    }
    for dest in config.destinations.iter().filter(|d| d.enabled) {
        if dest.key.trim().is_empty() {
            problems.push(trf!("{}: falta la clave de emisión.", "{}: stream key missing.", dest.name));
        } else if dest.server.trim().is_empty() {
            problems.push(trf!("{}: falta la URL del servidor.", "{}: server URL missing.", dest.name));
        } else if config.dest_canvas(dest) == Canvas::Main
            && config.output.encoder.is_hevc()
            && !dest.platform.supports_hevc()
            && !dest.uses_enhanced(config)
        {
            problems.push(trf!(
                "{} no admite HEVC: elige H.264 en Ajustes → Salida.",
                "{} doesn't support HEVC: choose H.264 in Settings → Output.",
                dest.name
            ));
        }
        if dest.test_mode() {
            problems.push(trf!(
                "{} está en modo prueba: no saldrás en directo ahí.",
                "{} is in test mode: you won't go live there.",
                dest.name
            ));
        }
    }
    problems
}

/// "1.234" (separador de miles español; en inglés, "1,234").
pub fn format_count(n: u64) -> String {
    let separator = if crate::i18n::is_english() { ',' } else { '.' };
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i) % 3 == 0 {
            out.push(separator);
        }
        out.push(c);
    }
    out
}

/// Cada cuenta atrás de todas las escenas y si se ve (visible en la escena activa).
fn countdowns_shown(config: &Config) -> HashMap<u64, bool> {
    config
        .scenes
        .iter()
        .flat_map(|scene| {
            let active = scene.id == config.active_scene;
            scene
                .sources
                .iter()
                .filter(|s| matches!(s.kind, SourceKind::Countdown(_)))
                .map(move |s| (s.id, active && s.visible))
        })
        .collect()
}

/// Lo que influye en el tamaño de la caja de una cuenta atrás (no los colores).
fn countdown_layout(c: &Countdown) -> (Vec<String>, CountdownStyle) {
    let mut style = c.style.clone();
    (style.rgb, style.bg_rgb, style.bg_opacity, style.bg_radius) = (0, 0, 0., 0.);
    if !style.background {
        style.bg_padding = 0.;
    }
    (c.layout_texts(), style)
}

fn relayout_countdown(source: &mut Source, before: &Countdown, after: &Countdown) -> bool {
    if countdown_layout(before) == countdown_layout(after) {
        return false;
    }
    let Some(new) = compositor::countdown_size(after) else { return false };
    // Escala actual de la caja respecto a su contenido: se conserva al cambiar el texto.
    let old = compositor::countdown_size(before).unwrap_or(new);
    let scale = (source.w / old.0.max(1.)).min(source.h / old.1.max(1.));
    let (w, h) = ((new.0 * scale).round().max(1.), (new.1 * scale).round().max(1.));
    let (cx, cy) = (source.x + source.w / 2., source.y + source.h / 2.);
    source.set_rect(((cx - w / 2.).round(), (cy - h / 2.).round(), w, h));
    true
}

fn source_icon(kind: &SourceKind) -> Icon {
    match kind {
        SourceKind::Display { .. } => AppIcon::Monitor.icon(),
        SourceKind::Window { .. } => AppIcon::Window.icon(),
        SourceKind::Camera { .. } => AppIcon::Camera.icon(),
        SourceKind::Image { .. } => AppIcon::Image.icon(),
        SourceKind::Video { .. } => AppIcon::Film.icon(),
        SourceKind::Color { .. } => Icon::new(IconName::Palette),
        SourceKind::Text { .. } => AppIcon::Type.icon(),
        SourceKind::Countdown(_) => AppIcon::Timer.icon(),
        SourceKind::Chat(_) => AppIcon::MessageSquare.icon(),
        SourceKind::ChatFeed(_) => AppIcon::MessagesSquare.icon(),
        SourceKind::Browser(_) => lucide("globe"),
        SourceKind::TwitchAlerts(_) => super::twitch_glyph(),
        SourceKind::Spout(_) => AppIcon::Blend.icon(),
    }
}

impl Dock {
    fn scenes_panel(&self, m: &MainView, cx: &App) -> Div {
        let main = &self.main;
        let theme = cx.theme();
        let actions = h_flex()
            .gap_0p5()
            .child(tool("scene-add", IconName::Plus, tr("Nueva escena", "New scene")).on_click(on(main, |m, _: &ClickEvent, _, cx| m.add_scene(cx))))
            .child({
                let main = main.clone();
                tool("scene-template", AppIcon::Sparkles.icon(), tr("Nueva escena desde plantilla", "New scene from template")).dropdown_menu(
                    move |mut menu, _, _| {
                        for template in super::templates::Template::ALL {
                            let main = main.clone();
                            menu = menu.item(
                                PopupMenuItem::new(template.label())
                                    .on_click(move |_, _, cx| super::templates::add(&main, template, cx)),
                            );
                        }
                        menu
                    },
                )
            })
            .child(tool("scene-dup", IconName::Copy, tr("Duplicar escena", "Duplicate scene")).on_click(on(main, |m, _: &ClickEvent, _, cx| m.duplicate_scene(cx))))
            .child(
                tool("scene-rename", AppIcon::Pencil.icon(), tr("Renombrar escena", "Rename scene"))
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| dialogs::rename_scene(m, window, cx))),
            )
            .child(
                tool("scene-del", IconName::Delete, tr("Eliminar escena", "Delete scene"))
                    .disabled(m.config.scenes.len() <= 1)
                    .on_click(on(main, |m, _: &ClickEvent, _, cx| m.delete_scene(cx))),
            );
        let can_paste = m.has_clip();
        let can_delete = m.config.scenes.len() > 1;
        let rows = m.config.scenes.iter().enumerate().map(|(ix, scene)| {
            let active = scene.id == m.config.active_scene;
            let id = scene.id;
            h_flex()
                .id(("scene", ix))
                .h(px(30.))
                .px_2()
                .gap_2()
                .rounded(theme.radius)
                .cursor_pointer()
                .when(active, |el| el.bg(palette::row_selected()))
                .when(!active, |el| el.hover(|s| s.bg(palette::row_hover())))
                .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.focus_scene(id, cx)))
                .on_mouse_down(MouseButton::Right, on(main, move |m, _: &MouseDownEvent, _, cx| m.focus_scene(id, cx)))
                .child(
                    div()
                        .size(px(6.))
                        .rounded_full()
                        .bg(if active { palette::accent() } else { theme.border }),
                )
                .child(div().flex_1().min_w_0().truncate().text_sm().child(scene.name.clone()))
                .when(self.scene_hints && ix < 9, |el| {
                    el.child(div().text_xs().text_color(theme.muted_foreground).child(super::shortcut(&(ix + 1).to_string())))
                })
                .context_menu({
                    let weak = main.downgrade();
                    move |menu, _, _| scene_menu(menu, &weak, id, can_paste, can_delete)
                })
        });
        let list = v_flex().size_full().p_1().gap_0p5().overflow_y_scrollbar().children(rows);
        let body = div().id("scenes-list").size_full().child(list).context_menu({
            let weak = main.downgrade();
            move |menu, _, _| {
                menu.item(menu_item(&weak, tr("Nueva escena", "New scene"), |m, _, cx| m.add_scene(cx)))
                    .item(menu_item(&weak, tr("Pegar", "Paste"), |m, _, cx| m.paste(cx)).action(Box::new(PasteItem)).disabled(!can_paste))
            }
        });
        panel("Escenas", "Scenes", actions, body, cx)
    }

    fn sources_panel(&self, m: &MainView, cx: &App) -> Div {
        let main = &self.main;
        let theme = cx.theme();
        let has_selection = m.selected.is_some() || m.selected_folder().is_some();
        let weak = main.downgrade();
        let add = Button::new("source-add").ghost().xsmall().icon(IconName::Plus).tooltip(tr("Añadir fuente", "Add source")).dropdown_menu(
            move |menu, _, _| {
                let item = |label: &'static str, icon: Icon, kind: dialogs::NewSource| {
                    let weak = weak.clone();
                    PopupMenuItem::new(label).icon(icon.mr_1()).on_click(move |_, window, cx| {
                        weak.update(cx, |m, cx| dialogs::add_source(m, kind, window, cx)).ok();
                    })
                };
                menu.item(item(tr("Captura de pantalla", "Screen capture"), AppIcon::Monitor.icon(), dialogs::NewSource::Display))
                    .item(item(tr("Captura de ventana", "Window capture"), AppIcon::Window.icon(), dialogs::NewSource::Window))
                    .item(item(tr("Cámara", "Camera"), AppIcon::Camera.icon(), dialogs::NewSource::Camera))
                    .separator()
                    .item(item(tr("Imagen", "Image"), AppIcon::Image.icon(), dialogs::NewSource::Image))
                    .item(item(tr("Vídeo", "Video"), AppIcon::Film.icon(), dialogs::NewSource::Video))
                    .item(item(tr("Texto", "Text"), AppIcon::Type.icon(), dialogs::NewSource::Text))
                    .item(item("Color", Icon::new(IconName::Palette), dialogs::NewSource::Color))
                    .item(item(tr("Cuenta atrás", "Countdown"), AppIcon::Timer.icon(), dialogs::NewSource::Countdown))
                    .item(item("Chat", AppIcon::MessagesSquare.icon(), dialogs::NewSource::ChatFeed))
                    .item(item(tr("Chat individual", "Chat message"), AppIcon::MessageSquare.icon(), dialogs::NewSource::Chat))
                    .item(item(tr("Alertas de Twitch", "Twitch alerts"), super::twitch_glyph(), dialogs::NewSource::TwitchAlerts))
                    .item(item(tr("Navegador (web)", "Browser (web)"), lucide("globe"), dialogs::NewSource::Browser))
                    .item(item(
                        tr("Spout2 (imagen de otro programa)", "Spout2 (image from another app)"),
                        AppIcon::Blend.icon(),
                        dialogs::NewSource::Spout,
                    ))
            },
        );
        let actions = h_flex()
            .gap_0p5()
            .child(add)
            .child(
                tool("source-folder", AppIcon::FolderPlus.icon(), tr("Nueva carpeta (con la fuente seleccionada)", "New folder (with the selected source)"))
                    .on_click(on(main, |m, _: &ClickEvent, _, cx| {
                        // La que ya está en una carpeta se queda en ella: la nueva nace vacía.
                        let loose = m.selected.filter(|id| m.config.active_scene().folder_of(*id).is_none());
                        m.add_folder(loose, cx);
                    })),
            )
            .child(
                tool("source-up", IconName::ArrowUp, tr("Traer adelante", "Bring forward"))
                    .disabled(!has_selection)
                    .on_click(on(main, |m, _: &ClickEvent, _, cx| m.reorder_selected(1, cx))),
            )
            .child(
                tool("source-down", IconName::ArrowDown, tr("Enviar atrás", "Send backward"))
                    .disabled(!has_selection)
                    .on_click(on(main, |m, _: &ClickEvent, _, cx| m.reorder_selected(-1, cx))),
            )
            .child(
                tool("source-props", IconName::Settings2, tr("Propiedades", "Properties"))
                    .disabled(!has_selection)
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| {
                        if let Some(id) = m.selected {
                            dialogs::edit_source(m, id, window, cx);
                        } else if let Some(folder) = m.selected_folder() {
                            dialogs::rename_folder(m, folder, window, cx);
                        }
                    })),
            )
            .child(
                tool("source-del", IconName::Delete, tr("Eliminar (⌫)", "Delete (⌫)"))
                    .disabled(!has_selection)
                    .on_click(on(main, |m, _: &ClickEvent, _, cx| m.delete_selected(cx))),
            );
        let can_paste = matches!(m.clipboard, Some(Clip::Source(_)));
        let now = now_ms();
        let editing = m.editing_canvas();
        let scene = m.config.active_scene();
        let folders: Rc<[(u64, SharedString)]> = scene.folders.iter().map(|f| (f.id, f.name.clone().into())).collect();
        let selected_folder = m.selected_folder();
        let line = |style: StyleRefinement, from: usize, ix: usize| match from.cmp(&ix) {
            // Raya arriba si sube (queda delante) y abajo si baja.
            std::cmp::Ordering::Greater => style.border_t_2().pt_0().border_color(palette::accent()),
            std::cmp::Ordering::Less => style.border_b_2().pb_0().border_color(palette::accent()),
            std::cmp::Ordering::Equal => style,
        };
        let folder_row = |ix: usize, folder: &crate::config::Folder, count: usize| {
            let id = folder.id;
            let selected = selected_folder == Some(id);
            let (shown, locked, empty) = (scene.folder_shown(id, editing), scene.folder_locked(id), count == 0);
            let dim = if shown || empty { theme.foreground } else { theme.muted_foreground };
            let icon = lucide(if folder.collapsed { "folder" } else { "folder-open" });
            let dragged = DraggedSource { item: Spot::Folder(id), row: ix, name: folder.name.clone().into(), icon: icon.clone() };
            h_flex()
                .id(("folder", ix))
                .debug_selector(move || format!("folder-row-{ix}"))
                .h(px(30.))
                .px_1()
                .py(px(2.))
                .gap_1()
                .rounded(theme.radius)
                .cursor_pointer()
                .when(selected, |el| el.bg(palette::row_selected()))
                .when(!selected, |el| el.hover(|s| s.bg(palette::row_hover())))
                .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                // Una fuente entra en la carpeta: se marca entera. Otra carpeta
                // cambia de sitio con ella: la raya.
                .drag_over::<DraggedSource>(move |style, dragged, _, _| match dragged.item {
                    Spot::Source(_) => style.bg(palette::row_selected()),
                    Spot::Folder(_) => line(style, dragged.row, ix),
                })
                .on_drop(on(main, move |m, dragged: &DraggedSource, _, cx| m.drop_in_list(dragged.item, Spot::Folder(id), cx)))
                .on_click(on(main, move |m, ev: &ClickEvent, window, cx| {
                    m.focus_folder(id, cx);
                    if ev.click_count() >= 2 {
                        dialogs::rename_folder(m, id, window, cx);
                    }
                }))
                .on_mouse_down(MouseButton::Right, on(main, move |m, _: &MouseDownEvent, _, cx| m.focus_folder(id, cx)))
                .child(
                    Button::new(("folder-fold", ix))
                        .ghost()
                        .xsmall()
                        .icon(lucide(if folder.collapsed { "chevron-right" } else { "chevron-down" }))
                        .tooltip(if folder.collapsed { tr("Desplegar", "Expand") } else { tr("Plegar", "Collapse") })
                        .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.fold_folder(id, cx))),
                )
                .child(icon.small().text_color(theme.muted_foreground))
                .child(div().flex_1().min_w_0().pl_1().truncate().text_sm().font_medium().text_color(dim).child(folder.name.clone()))
                .child(div().px_1().text_xs().text_color(theme.muted_foreground).child(count.to_string()))
                // El candado y el ojo, en columna con los de las fuentes.
                .child(h_flex().gap_2().child(
                    Button::new(("folder-lock", ix))
                        .ghost()
                        .xsmall()
                        .icon(if locked { AppIcon::Lock.icon() } else { AppIcon::Unlock.icon() })
                        .tooltip(if locked { tr("Desbloquear sus fuentes", "Unlock its sources") } else { tr("Bloquear sus fuentes", "Lock its sources") })
                        .disabled(empty)
                        .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.toggle_folder_locked(id, cx))),
                ).child(
                    Button::new(("folder-eye", ix))
                        .ghost()
                        .xsmall()
                        .icon(if shown || empty { IconName::Eye } else { IconName::EyeOff })
                        .tooltip(if shown { tr("Ocultar sus fuentes", "Hide its sources") } else { tr("Mostrar sus fuentes", "Show its sources") })
                        .disabled(empty)
                        .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.toggle_folder_shown(id, cx))),
                ))
                .context_menu({
                    let weak = main.downgrade();
                    move |menu, _, _| folder_menu(menu, &weak, id, shown, locked, empty)
                })
                .into_any_element()
        };
        // La lista muestra primero la fuente que queda delante; cada carpeta,
        // con las suyas debajo.
        let rows = scene.rows().into_iter().enumerate().map(|(ix, row)| {
            let (source, inside) = match row {
                Row::Folder { folder, count } => return folder_row(ix, folder, count),
                Row::Source { source, inside } => (source, inside),
            };
            let id = source.id;
            let selected = m.selected == Some(id);
            let visible = source.layout(editing).visible;
            let dim = if visible { theme.foreground } else { theme.muted_foreground };
            let countdown = match &source.kind {
                SourceKind::Countdown(c) => Some((c.is_running(now), c.state == CountdownState::Stopped)),
                _ => None,
            };
            let dragged = DraggedSource { item: Spot::Source(id), row: ix, name: source.name.clone().into(), icon: source_icon(&source.kind) };
            let (folders, folder) = (folders.clone(), source.folder);
            h_flex()
                .id(("source", ix))
                .debug_selector(move || format!("source-row-{ix}"))
                .h(px(30.))
                // Las de una carpeta, sangradas bajo su cabecera.
                .pl(px(if inside { 28. } else { 8. }))
                .pr_1()
                // El hueco de la raya que marca dónde caerá una fuente arrastrada.
                .py(px(2.))
                .gap_2()
                .rounded(theme.radius)
                .cursor_pointer()
                .when(selected, |el| el.bg(palette::row_selected()))
                .when(!selected, |el| el.hover(|s| s.bg(palette::row_hover())))
                .on_drag(dragged, |dragged, _, _, cx| cx.new(|_| dragged.clone()))
                .drag_over::<DraggedSource>(move |style, dragged, _, _| line(style, dragged.row, ix))
                .on_drop(on(main, move |m, dragged: &DraggedSource, _, cx| m.drop_in_list(dragged.item, Spot::Source(id), cx)))
                .on_click(on(main, move |m, ev: &ClickEvent, window, cx| {
                    m.focus_source(id, cx);
                    if ev.click_count() >= 2 {
                        dialogs::edit_source(m, id, window, cx);
                    }
                }))
                .on_mouse_down(MouseButton::Right, on(main, move |m, _: &MouseDownEvent, _, cx| m.focus_source(id, cx)))
                .child(source_icon(&source.kind).small().text_color(theme.muted_foreground))
                .child(div().flex_1().min_w_0().truncate().text_sm().text_color(dim).child(source.name.clone()))
                .when_some(countdown, |el, (running, stopped)| {
                    el.child(
                        Button::new(("source-timer", ix))
                            .ghost()
                            .xsmall()
                            .icon(if running { AppIcon::Pause.icon() } else { AppIcon::Play.icon() })
                            .tooltip(if running { tr("Pausar cuenta atrás", "Pause countdown") } else { tr("Iniciar cuenta atrás", "Start countdown") })
                            .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.countdown_toggle(id, cx))),
                    )
                    // Siempre presente (deshabilitado si está parada) para que los
                    // botones de la fila no se desplacen al pulsar play.
                    .child(
                        Button::new(("source-timer-reset", ix))
                            .ghost()
                            .xsmall()
                            .icon(AppIcon::RotateCcw.icon())
                            .tooltip(tr("Reiniciar cuenta atrás", "Reset countdown"))
                            .disabled(stopped)
                            .on_click(on(main, move |m, _: &ClickEvent, _, cx| m.countdown_reset(id, cx))),
                    )
                })
                .child(
                    Button::new(("source-lock", ix))
                        .ghost()
                        .xsmall()
                        .icon(if source.locked { AppIcon::Lock.icon() } else { AppIcon::Unlock.icon() })
                        .tooltip(if source.locked { tr("Desbloquear", "Unlock") } else { tr("Bloquear posición", "Lock position") })
                        .on_click(on(main, move |m, _: &ClickEvent, _, cx| {
                            if let Some(s) = m.source_mut(id) {
                                s.locked = !s.locked;
                                m.scene_changed(cx);
                            }
                        })),
                )
                .child(
                    Button::new(("source-eye", ix))
                        .ghost()
                        .xsmall()
                        .icon(if visible { IconName::Eye } else { IconName::EyeOff })
                        .tooltip(if visible { tr("Ocultar", "Hide") } else { tr("Mostrar", "Show") })
                        .on_click(on(main, move |m, _: &ClickEvent, _, cx| {
                            if m.edit_source(id, |s| s.visible = !s.visible).is_some() {
                                m.scene_changed(cx);
                            }
                        })),
                )
                .context_menu({
                    let weak = main.downgrade();
                    move |menu, _, _| source_menu(menu, &weak, id, can_paste, &folders, folder)
                })
                .into_any_element()
        });
        let list = v_flex().size_full().p_1().gap_0p5().overflow_y_scrollbar().children(rows);
        let body = div().id("sources-list").size_full().child(list).context_menu({
            let weak = main.downgrade();
            move |menu, _, _| {
                menu.item(menu_item(&weak, tr("Nueva carpeta", "New folder"), |m, _, cx| {
                    m.add_folder(None, cx);
                }))
                .item(menu_item(&weak, tr("Pegar", "Paste"), |m, _, cx| m.paste(cx)).action(Box::new(PasteItem)).disabled(!can_paste))
            }
        });
        panel("Fuentes", "Sources", actions, body, cx)
    }

    /// Tramos de la escala de color de `meters::segments` hasta `db`, con opacidad `alpha`.
    fn meter_scale(db: f32, alpha: f32) -> Div {
        let segments = meters::segments(db);
        let last = segments.len().saturating_sub(1);
        h_flex().size_full().children(segments.into_iter().enumerate().map(|(i, (width, from, to))| {
            let (from, to) = (from.opacity(alpha), to.opacity(alpha));
            let fill: Background = if from == to {
                from.into()
            } else {
                linear_gradient(90., linear_color_stop(from, 0.), linear_color_stop(to, 1.))
            };
            div()
                .h_full()
                .w(relative(width))
                .flex_none()
                .when(i == 0, |d| d.rounded_l_full())
                .when(i == last, |d| d.rounded_r_full())
                .bg(fill)
        }))
    }

    /// Par de barras L/R (huecos `slot` y `slot + 1` de `meter_slots`). Activas,
    /// el fondo deja ver tenue la escala de color (verde → amarillo → rojo según
    /// la zona de dB) y el nivel la pinta entera encima; desactivadas o en
    /// silencio, en gris. Aquí sólo se pinta la pista, que no cambia: el nivel
    /// lo pinta `paint_meter_levels` en la posición que se anota aquí.
    fn meter(&self, slot: usize, active: bool, cx: &App) -> Div {
        let theme = cx.theme();
        let bar = |slot: usize| {
            let slots = self.meter_slots.clone();
            let track = div().relative().h(px(4.)).w_full().rounded_full().bg(theme.muted).overflow_hidden();
            track.when(active, |track| track.child(Self::meter_scale(0., 0.2))).child(
                canvas(
                    move |bounds, window, _| {
                        let mut slots = slots.borrow_mut();
                        if slots.len() <= slot {
                            slots.resize(slot + 1, None);
                        }
                        slots[slot] = Some((bounds, window.content_mask().bounds));
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
        };
        v_flex().gap(px(3.)).child(bar(slot)).child(bar(slot + 1))
    }

    /// Selector del micrófono del mezclador. Los dispositivos se vuelven a listar al
    /// abrirlo, así aparece lo que se acabe de enchufar.
    fn mic_device_menu(&self, m: &MainView) -> impl IntoElement {
        let current = m.config.audio.mic_device.clone();
        let label = settings::mic_choices(&m.mics, m.default_mic.as_ref(), &current)
            .into_iter()
            .find(|(_, id)| *id == current)
            .map(|(label, _)| label)
            .unwrap_or_default();
        let weak = self.main.downgrade();
        Button::new("mixer-mic-device")
            .ghost()
            .xsmall()
            .max_w_full()
            .icon(IconName::Mic)
            .label(label)
            .dropdown_caret(true)
            .tooltip(tr("Dispositivo de entrada", "Input device"))
            .dropdown_menu(move |mut menu, _, cx| {
                // Usa la caché refrescada cada segundo en segundo plano para no bloquear
                // el hilo de la UI en CoreAudio al abrir el menú.
                let (mics, default, current) = weak
                    .read_with(cx, |m, _| (m.mics.clone(), m.default_mic.clone(), m.config.audio.mic_device.clone()))
                    .unwrap_or_default();
                for (label, id) in settings::mic_choices(&mics, default.as_ref(), &current) {
                    let weak = weak.clone();
                    let checked = id == current;
                    menu = menu.item(PopupMenuItem::new(label).checked(checked).on_click(move |_, _, cx| {
                        weak.update(cx, |m, cx| {
                            m.config.audio.mic_device = id.clone();
                            m.audio_changed(cx);
                        })
                        .ok();
                    }));
                }
                menu
            })
    }

    fn mixer_panel(&self, m: &MainView, cx: &App) -> Div {
        let main = &self.main;
        let theme = cx.theme();
        let audio = &m.config.audio;
        let meters = self.meters.read(cx);
        // Las barras de los canales que van y vienen (páginas web,
        // aplicaciones) se anotan otra vez al pintar las que sigan.
        self.meter_slots.borrow_mut().truncate(6);
        type Change = Rc<dyn Fn(&mut MainView)>;
        let channel = |id: SharedString,
                       name: SharedString,
                       source: AnyElement,
                       enabled: bool,
                       muted: bool,
                       volume: f32,
                       live: bool,
                       clipping: bool,
                       // Por qué no suena, en vez de «sin señal».
                       note: Option<&'static str>,
                       slot: usize,
                       slider: Option<&Entity<SliderState>>,
                       icons: (Icon, Icon),
                       toggle: Change,
                       enable: Change,
                       // Botón al final de la fila: su icono, lo que dice y lo que hace.
                       remove: Option<(Icon, &'static str, Change)>| {
            let db = if volume <= 0.001 { "-∞ dB".to_string() } else { format!("{:+.1} dB", 20. * volume.log10()) };
            let state = if !enabled {
                tr("desactivado", "disabled")
            } else if let Some(note) = note {
                note
            } else if live {
                ""
            } else {
                tr("sin señal", "no signal")
            };
            // Lo que llega recortado del dispositivo no se puede reparar aquí.
            let clipping = enabled && live && clipping;
            let part = |suffix: &str| SharedString::from(format!("{id}-{suffix}"));
            v_flex()
                .gap_1p5()
                .px_3()
                .py_2()
                .child(
                    h_flex()
                        .justify_between()
                        .child(
                            h_flex()
                                .min_w_0()
                                .gap_2()
                                .child(div().text_sm().truncate().child(name))
                                .child(div().flex_none().text_xs().text_color(theme.muted_foreground).child(state))
                                .when(clipping, |el| {
                                    el.child(
                                        div()
                                            .id(part("clip"))
                                            .text_xs()
                                            .text_color(palette::live())
                                            .child(tr("satura", "clipping"))
                                            .tooltip(|window, cx| {
                                                Tooltip::new(tr(
                                                    "La señal ya llega recortada del micrófono o de la interfaz. \
                                                     Baja su ganancia de entrada (o el volumen de entrada en \
                                                     Configuración → Sistema → Sonido) hasta que deje de aparecer.",
                                                    "The signal is already clipped when it leaves the microphone \
                                                     or the interface. Lower its input gain (or the input volume \
                                                     in Settings → System → Sound) until this goes away.",
                                                ))
                                                .build(window, cx)
                                            }),
                                    )
                                }),
                        )
                        .when(!enabled, |el| {
                            el.child(Button::new(part("enable")).xsmall().outline().label(tr("Activar", "Enable")).on_click(on(
                                main,
                                move |m, _: &ClickEvent, _, cx| {
                                    enable(m);
                                    m.audio_changed(cx);
                                },
                            )))
                        })
                        .when(enabled, |el| el.child(div().flex_none().text_xs().text_color(theme.muted_foreground).child(db))),
                )
                .child(source)
                .child(self.meter(slot, enabled && !muted && note.is_none(), cx))
                .child(
                    h_flex()
                        .gap_2()
                        .child(
                            Button::new(id.clone())
                                .ghost()
                                .xsmall()
                                .icon(if muted { icons.1 } else { icons.0 })
                                .when(muted, |b| b.text_color(palette::live()))
                                .tooltip(if muted { tr("Activar sonido", "Unmute") } else { tr("Silenciar", "Mute") })
                                .on_click(on(main, move |m, _: &ClickEvent, _, cx| {
                                    toggle(m);
                                    m.audio_changed(cx);
                                })),
                        )
                        .child(div().flex_1().children(slider.map(|slider| Slider::new(slider).disabled(!enabled))))
                        .children(remove.map(|(icon, tip, remove)| {
                            Button::new(part("remove"))
                                .ghost()
                                .xsmall()
                                .icon(icon)
                                .tooltip(tip)
                                .on_click(on(main, move |m, _: &ClickEvent, _, cx| {
                                    remove(m);
                                    m.audio_changed(cx);
                                }))
                        })),
                )
        };
        let hint = |text: &'static str| {
            div().text_xs().text_color(theme.muted_foreground).truncate().child(text).into_any_element()
        };
        let divider = || div().h(px(1.)).mx_3().bg(theme.border);
        let speaker = || (AppIcon::Volume.icon(), AppIcon::VolumeOff.icon());
        // Apagar un canal fijo: deja de capturarse (silenciarlo sólo lo calla).
        let turn_off = |tip: &'static str, off: fn(&mut MainView)| -> (Icon, &'static str, Change) { (AppIcon::Power.icon(), tip, Rc::new(off)) };
        // Con el audio del sistema sonando, páginas y aplicaciones ya van en él.
        let paused = (!audio.separate_channels()).then(|| tr("va en el audio del sistema", "in system audio"));
        let mut body = v_flex()
            .size_full()
            .overflow_y_scrollbar()
            .child(channel(
                "mute-mic".into(),
                tr("Micrófono", "Microphone").into(),
                // El selector sólo existe para localizar el desplegable en los tests de clic.
                h_flex().min_w_0().debug_selector(|| "mixer-mic-device".into()).child(self.mic_device_menu(m)).into_any_element(),
                audio.mic_enabled,
                audio.mic_muted,
                audio.mic_volume,
                meters.mic_live,
                meters.mic_clipping,
                None,
                0,
                Some(&m.mic_slider),
                (Icon::new(IconName::Mic), AppIcon::MicOff.icon()),
                Rc::new(|m| m.config.audio.mic_muted = !m.config.audio.mic_muted),
                Rc::new(|m| m.config.audio.mic_enabled = true),
                audio.mic_enabled.then(|| turn_off(tr("Desactivar el micrófono", "Turn the microphone off"), |m| m.config.audio.mic_enabled = false)),
            ))
            .child(divider())
            .child(channel(
                "mute-system".into(),
                tr("Audio del sistema", "System audio").into(),
                // No hay dispositivo que elegir: se captura la mezcla de todo el PC.
                hint(tr("Todo lo que suena en el PC", "Everything playing on the PC")),
                audio.system_enabled,
                audio.system_muted,
                audio.system_volume,
                meters.system_live,
                false,
                None,
                2,
                Some(&m.system_slider),
                speaker(),
                Rc::new(|m| m.config.audio.system_muted = !m.config.audio.system_muted),
                Rc::new(|m| m.config.audio.system_enabled = true),
                audio.system_enabled.then(|| {
                    turn_off(tr("Desactivar el audio del sistema", "Turn system audio off"), |m| m.config.audio.system_enabled = false)
                }),
            ));
        // El canal de las páginas sólo aparece si hay alguna fuente de navegador.
        if m.config.scenes.iter().flat_map(|scene| &scene.sources).any(|source| matches!(source.kind, SourceKind::Browser(_))) {
            body = body.child(divider()).child(channel(
                "mute-web".into(),
                tr("Páginas web", "Web pages").into(),
                hint(tr("El sonido de las fuentes de navegador", "Sound from the browser sources")),
                audio.web_enabled,
                audio.web_muted,
                audio.web_volume,
                meters.web_live,
                false,
                paused,
                meters::WEB_BAR,
                Some(&m.web_slider),
                speaker(),
                Rc::new(|m| m.config.audio.web_muted = !m.config.audio.web_muted),
                Rc::new(|m| m.config.audio.web_enabled = true),
                audio.web_enabled.then(|| {
                    turn_off(tr("Desactivar el sonido de las páginas", "Turn web page sound off"), |m| m.config.audio.web_enabled = false)
                }),
            ));
        }
        for (ix, app) in audio.apps.iter().enumerate() {
            let id = app.id;
            let level = meters.apps.iter().find(|level| level.0 == id);
            let closed = level.is_some_and(|level| !level.2).then(|| tr("no está abierta", "not running"));
            body = body.child(divider()).child(channel(
                format!("mute-app-{id}").into(),
                app.app.clone().into(),
                hint(tr("Solo el sonido de esta aplicación", "Only this app's sound")),
                true,
                app.muted,
                app.volume,
                level.is_some_and(|level| level.1),
                false,
                paused.or(closed),
                meters::FIXED_BARS + 2 * ix,
                m.app_sliders.iter().find(|slider| slider.0 == id).map(|slider| &slider.1),
                speaker(),
                Rc::new(move |m| {
                    if let Some(app) = m.config.audio.apps.iter_mut().find(|app| app.id == id) {
                        app.muted = !app.muted;
                    }
                }),
                Rc::new(|_| {}),
                Some((
                    Icon::new(IconName::Close),
                    tr("Quitar del mezclador", "Remove from the mixer"),
                    Rc::new(move |m| m.config.audio.apps.retain(|app| app.id != id)),
                )),
            ));
        }
        let body = body.child(divider()).child(
            v_flex()
                .gap_1p5()
                .px_3()
                .py_2()
                .child(div().text_xs().text_color(theme.muted_foreground).child(tr("Salida (máster)", "Output (master)")))
                .child(self.meter(4, true, cx)),
        );
        let weak = main.downgrade();
        let add = Button::new("mixer-add-app")
            .ghost()
            .xsmall()
            .icon(IconName::Plus)
            .tooltip(tr("Añadir el sonido de una aplicación", "Add the sound of one app"))
            .dropdown_menu(move |mut menu, _, cx| {
                // La lista se refresca en segundo plano (ver `MainView::tick`).
                let (apps, added) = weak
                    .read_with(cx, |m, _| (m.audio_apps.clone(), m.config.audio.apps.clone()))
                    .unwrap_or_default();
                if apps.is_empty() {
                    return menu.item(PopupMenuItem::new(tr("No hay aplicaciones abiertas", "No apps are running")));
                }
                for app in apps {
                    let weak = weak.clone();
                    // Con cualquiera de sus nombres: un canal de antes puede ser el de la partida.
                    let checked = added.iter().any(|known| app.is(&known.app));
                    menu = menu.item(PopupMenuItem::new(app.label()).checked(checked).on_click(move |_, _, cx| {
                        weak.update(cx, |m, cx| {
                            if checked {
                                m.config.audio.apps.retain(|known| !app.is(&known.app));
                            } else {
                                m.config.audio.add_app(&app.app);
                            }
                            m.audio_changed(cx);
                        })
                        .ok();
                    }));
                }
                menu
            });
        panel("Mezclador de audio", "Audio mixer", add, body, cx)
    }

    fn destination_row(&self, ix: usize, dest: &Destination, m: &MainView, cx: &App) -> Stateful<Div> {
        let main = &self.main;
        let theme = cx.theme();
        let id = dest.id;
        let stat = m.dest_stats(id);
        // Una señal vertical sigue siéndolo aunque el lienzo esté apagado (se enciende con ella).
        let canvas = if dest.needs_vertical() { Canvas::Vertical } else { m.config.dest_canvas(dest) };
        // Twitch con Enhanced Broadcasting lleva sus propios codificadores.
        let enhanced = dest.uses_enhanced(&m.config);
        let enhanced_state = if enhanced && m.stats.streaming { m.stats.enhanced.clone() } else { None };
        let hevc_unsupported = !enhanced
            && canvas == Canvas::Main
            && m.config.output.encoder.is_hevc()
            && !dest.platform.supports_hevc();
        let over_bitrate = !enhanced && m.config.canvas_bitrate(canvas) > dest.platform.max_bitrate_kbps();
        let (status, status_color, detail): (String, Hsla, Option<String>) = match stat.and_then(|s| Some((s, s.state.clone()?))) {
            Some((s, DestState::Live)) => {
                let dropped = if s.dropped_frames > 0 {
                    trf!(" · {} perdidos", " · {} dropped", s.dropped_frames)
                } else {
                    String::new()
                };
                // En modo prueba Twitch recibe la emisión pero no la publica.
                let on_air =
                    if dest.test_mode() { tr("Prueba (no público)", "Test (not public)") } else { tr("En vivo", "Live") };
                let live = format!("{on_air} · {} kbps{dropped}", s.kbps);
                match enhanced_state {
                    Some(EnhancedState::Active { summary, warning }) => (
                        format!("{on_air} · Enhanced · {} kbps{dropped}", s.kbps),
                        palette::ok(),
                        Some(match warning {
                            Some(w) => format!("Enhanced Broadcasting: {summary}\n{w}"),
                            None => format!("Enhanced Broadcasting: {summary}"),
                        }),
                    ),
                    Some(EnhancedState::Fallback(reason)) => (
                        live,
                        palette::warn(),
                        Some(trf!(
                            "Enhanced Broadcasting no disponible ({reason}). Twitch recibe la emisión normal.",
                            "Enhanced Broadcasting unavailable ({reason}). Twitch gets the regular stream."
                        )),
                    ),
                    _ => (live, palette::ok(), None),
                }
            }
            Some((_, DestState::Connecting)) if enhanced_state == Some(EnhancedState::Preparing) => {
                (tr("Pidiendo calidades a Twitch…", "Asking Twitch for qualities…").into(), palette::warn(), None)
            }
            Some((_, DestState::Connecting)) => (tr("Conectando…", "Connecting…").into(), palette::warn(), None),
            Some((_, DestState::Reconnecting { attempt, error })) => (
                trf!("Reconectando (intento {attempt})", "Reconnecting (attempt {attempt})"),
                palette::warn(),
                Some(error),
            ),
            Some((_, DestState::Failed(error))) => ("Error".into(), palette::live(), Some(error)),
            Some((_, DestState::Stopped)) => (tr("Detenido", "Stopped").into(), theme.muted_foreground, None),
            None if !dest.is_configured() => {
                (tr("Falta la clave de emisión", "Stream key missing").into(), theme.muted_foreground, None)
            }
            None if hevc_unsupported && dest.enabled => {
                (tr("No admite HEVC: usa H.264", "No HEVC support: use H.264").into(), palette::warn(), None)
            }
            None if over_bitrate && dest.enabled => (
                trf!(
                    "Listo · el directo irá a {} kbps",
                    "Ready · will stream at {} kbps",
                    m.config.stream_bitrate(canvas)
                ),
                palette::warn(),
                None,
            ),
            None if dest.test_mode() && dest.enabled => {
                (tr("Listo · modo prueba", "Ready · test mode").into(), palette::warn(), None)
            }
            None if enhanced && dest.enabled => (
                tr("Listo · Enhanced Broadcasting", "Ready · Enhanced Broadcasting").into(),
                theme.muted_foreground,
                None,
            ),
            None => (
                if dest.enabled { tr("Listo", "Ready") } else { tr("Desactivado", "Disabled") }.into(),
                theme.muted_foreground,
                None,
            ),
        };
        h_flex()
            .id(("dest", ix))
            .h(px(36.))
            .flex_none()
            .px_2()
            .gap_2()
            .rounded(theme.radius)
            .hover(|s| s.bg(palette::row_hover()))
            .when_some(detail, |el, detail| {
                el.tooltip(move |window, cx| Tooltip::new(detail.clone()).build(window, cx))
            })
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    // Desactivado: logo y textos atenuados; el interruptor queda nítido.
                    .when(!dest.enabled, |el| el.opacity(0.4))
                    .child(super::platform_logo(dest.platform, theme.muted_foreground))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .child(
                                h_flex()
                                    .gap_1p5()
                                    .min_w_0()
                                    .child(div().text_sm().truncate().child(dest.name.clone()))
                                    .when(canvas == Canvas::Vertical, |el| {
                                        el.child(
                                            div()
                                                .flex_none()
                                                .px_1()
                                                .rounded(px(4.))
                                                .bg(palette::accent().opacity(0.18))
                                                .text_color(palette::accent())
                                                .text_xs()
                                                .child("Vertical"),
                                        )
                                    }),
                            )
                            .child(div().text_xs().truncate().text_color(status_color).child(status)),
                    ),
            )
            .child(
                Switch::new(("dest-switch", ix))
                    .small()
                    .checked(dest.enabled)
                    .on_change(on(main, move |m, on: &bool, window, cx| m.set_destination_enabled(id, *on, window, cx))),
            )
    }

    fn destinations_panel(&self, m: &MainView, cx: &App) -> Div {
        let main = &self.main;
        let actions = h_flex()
            .child(
                tool("dest-pages", lucide("globe"), tr("Abrir las páginas de los destinos activos", "Open the pages of the active destinations"))
                    .disabled(m.live_pages(cx).is_empty())
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| m.open_live_pages(window, cx))),
            )
            .child(
                tool("dest-config", IconName::Settings2, tr("Configurar destinos", "Set up destinations"))
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| settings::open(m, window, cx))),
            );
        let rows: Vec<_> =
            m.config.destinations.iter().enumerate().map(|(ix, d)| self.destination_row(ix, d, m, cx)).collect();
        panel("Destinos", "Destinations", actions, v_flex().size_full().p_1().overflow_y_scrollbar().children(rows), cx)
    }

    /// `hold`: fracción rellena del botón de emisión, que se mantiene pulsado.
    fn controls_panel(&self, m: &MainView, hold: f32, dock: WeakEntity<Dock>, cx: &App) -> Div {
        let main = &self.main;
        let theme = cx.theme();
        let streaming = m.stats.streaming;
        let recording = m.stats.recording;
        let active = m.config.destinations.iter().filter(|d| d.enabled && d.is_configured()).count();
        let stream = hold_button(
            "toggle-stream",
            if streaming { Icon::new(IconName::Square) } else { AppIcon::Radio.icon() },
            if streaming { tr("Detener transmisión", "Stop streaming") } else { tr("Iniciar transmisión", "Start streaming") },
            if streaming { palette::live() } else { palette::accent() },
            hold,
            dock,
        );
        // Parar una grabación no necesita confirmación: se detiene al hacer clic.
        let record = Button::new("toggle-record")
            .w_full()
            .icon(if recording { Icon::new(IconName::Square) } else { AppIcon::Record.icon() })
            .label(if recording { tr("Detener grabación", "Stop recording") } else { tr("Iniciar grabación", "Start recording") })
            .map(|b| if recording { b.danger() } else { b.outline() })
            .on_click(on(main, |m, _: &ClickEvent, window, cx| m.toggle_record(window, cx)));
        let summary = format!(
            "{} · {} kbps · AAC {} kbps",
            if m.config.output.encoder.is_hevc() { "HEVC" } else { "H.264" },
            m.config.output.video_bitrate_kbps,
            m.config.output.audio_bitrate_kbps
        );
        let transition = m.config.transition;
        let transition_label = match transition.kind {
            TransitionKind::Cut => transition.kind.label().to_string(),
            kind => format!("{} · {} ms", kind.label(), transition.duration_ms),
        };
        let weak = main.downgrade();
        let transition_menu = Button::new("transition")
            .ghost()
            .small()
            .w_full()
            .icon(AppIcon::Blend.icon())
            .label(transition_label)
            .dropdown_caret(true)
            .tooltip(tr("Transición al cambiar de escena", "Transition between scenes"))
            .dropdown_menu(move |mut menu, _, _| {
                menu = menu.label(tr("Transición", "Transition"));
                for kind in TransitionKind::ALL {
                    let weak = weak.clone();
                    menu = menu.item(PopupMenuItem::new(kind.label()).checked(kind == transition.kind).on_click(
                        move |_, _, cx| {
                            weak.update(cx, |m, cx| m.set_transition(Some(kind), None, cx)).ok();
                        },
                    ));
                }
                menu = menu.separator().label(tr("Duración", "Duration"));
                for ms in TRANSITION_DURATIONS {
                    let weak = weak.clone();
                    let item = PopupMenuItem::new(format!("{ms} ms"))
                        .checked(ms == transition.duration_ms)
                        .disabled(transition.kind == TransitionKind::Cut)
                        .on_click(move |_, _, cx| {
                            weak.update(cx, |m, cx| m.set_transition(None, Some(ms), cx)).ok();
                        });
                    menu = menu.item(item);
                }
                menu
            });
        let body = v_flex()
            .size_full()
            .p_3()
            .gap_2()
            // El selector sólo existe para localizar el botón en los tests de clic.
            .child(div().w_full().debug_selector(|| "toggle-stream".into()).child(stream))
            .child(
                div()
                    .w_full()
                    .text_center()
                    .text_xs()
                    .text_color(if self.hold_hint || active == 0 { palette::warn() } else { theme.muted_foreground })
                    .child(match active {
                        _ if self.hold_hint && streaming => tr("Mantén pulsado para detener", "Hold to stop").to_string(),
                        _ if self.hold_hint => tr("Mantén pulsado para iniciar", "Hold to start").to_string(),
                        0 => tr("Ningún destino activo", "No active destinations").to_string(),
                        1 => tr("Emitirás a 1 destino", "You'll stream to 1 destination").to_string(),
                        n => trf!("Emitirás a {n} destinos a la vez", "You'll stream to {n} destinations at once"),
                    }),
            )
            .when(streaming, |body| {
                let resync = Button::new("resync-stream")
                    .w_full()
                    .small()
                    .outline()
                    .label(tr("Resincronizar audio y vídeo", "Resync audio and video"))
                    .tooltip(tr(
                        "Retoma el directo desde un fotograma clave y realinea el audio",
                        "Restarts the stream from a keyframe and realigns the audio",
                    ))
                    .disabled(!m.stats.dests.iter().any(|d| d.state == Some(DestState::Live)))
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| {
                        let message = if m.engine.resync_stream() {
                            tr("Resincronización solicitada", "Resync requested")
                        } else {
                            tr("Esperando a que se conecte un destino", "Waiting for a destination to connect")
                        };
                        window.push_notification(Notification::info(message), cx);
                    }));
                body.child(div().w_full().debug_selector(|| "resync-stream".into()).child(resync))
            })
            .child(record)
            .when(m.config.output.replay, |body| {
                let seconds = m.config.output.replay_seconds;
                let replay = Button::new("save-replay")
                    .w_full()
                    .small()
                    .outline()
                    .label(tr("Guardar repetición", "Save replay"))
                    .tooltip(trf!(
                        "Guarda como vídeo los últimos {seconds} s de lo que emites o grabas",
                        "Saves the last {seconds} s of what you stream or record as a video"
                    ))
                    .disabled(!(streaming || recording))
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| m.save_replay(window, cx)));
                body.child(div().w_full().debug_selector(|| "save-replay".into()).child(replay))
            })
            .child(div().w_full().debug_selector(|| "transition".into()).child(transition_menu))
            .child(div().flex_1())
            .child(div().w_full().text_center().text_xs().text_color(theme.muted_foreground).child(summary))
            .child(
                Button::new("controls-settings")
                    .ghost()
                    .small()
                    .w_full()
                    .icon(IconName::Settings)
                    .label(tr("Ajustes", "Settings"))
                    .on_click(on(main, |m, _: &ClickEvent, window, cx| settings::open(m, window, cx))),
            )
            // Si la columna es demasiado estrecha y el texto ocupa más líneas, se desplaza en vez de recortarse.
            .overflow_y_scrollbar();
        panel("Controles", "Controls", div(), body, cx)
    }

}

/// Botón que hay que mantener pulsado `HOLD_TO_TOGGLE` (iniciar y detener la
/// emisión, para que no se haga por un clic sin querer). En reposo va tintado
/// de `color`; al pulsarlo se rellena de izquierda a derecha y, si se suelta o
/// se sale de él antes de llenarse, se vacía sin hacer nada.
fn hold_button(
    id: &'static str,
    icon: Icon,
    label: &'static str,
    color: Hsla,
    progress: f32,
    dock: WeakEntity<Dock>,
) -> Stateful<Div> {
    let press = {
        let dock = dock.clone();
        move |_: &MouseDownEvent, window: &mut Window, cx: &mut App| {
            window.prevent_default();
            dock.update(cx, |dock, cx| dock.press_stream(window, cx)).ok();
        }
    };
    let release = move |window: &mut Window, cx: &mut App| {
        dock.update(cx, |dock, cx| dock.release_stream(window, cx)).ok();
    };
    let (on_up, on_up_out, on_leave) = (release.clone(), release.clone(), release);
    div()
        .id(id)
        .relative()
        .w_full()
        .h_9()
        .overflow_hidden()
        .rounded(px(6.))
        .border_1()
        .border_color(color.opacity(0.6))
        .bg(color.opacity(0.18))
        .hover(|el| el.bg(color.opacity(0.26)))
        .text_base()
        .text_color(gpui_kit::white())
        // GPUI recorta en rectángulo: el relleno redondea sus propias esquinas (por dentro del borde).
        .child(
            div()
                .absolute()
                .top_0()
                .left_0()
                .h_full()
                .w(relative(progress))
                .rounded_l(px(5.))
                .when(progress >= 1., |el| el.rounded_r(px(5.)))
                .bg(color),
        )
        .child(
            h_flex()
                .relative()
                .size_full()
                .px_3()
                .gap_2()
                .justify_center()
                .whitespace_nowrap()
                .child(icon)
                .child(div().min_w_0().text_ellipsis().child(label)),
        )
        .on_mouse_down(MouseButton::Left, press)
        .on_mouse_up(MouseButton::Left, move |_, window, cx| on_up(window, cx))
        .on_mouse_up_out(MouseButton::Left, move |_, window, cx| on_up_out(window, cx))
        .on_hover(move |hovered, window, cx| {
            if !hovered {
                on_leave(window, cx);
            }
        })
}

/// Barra de estado: emisión, grabación, avisos y rendimiento.
fn status_bar(main: &Entity<MainView>, cx: &App) -> Div {
    let m = main.read(cx);
    let theme = cx.theme();
    let s = &m.stats;
    let dropped: u64 = s.dests.iter().map(|d| d.dropped_frames).sum();
    let total: u64 = s.dests.iter().map(|d| d.total_frames).sum();
    let dropped_pct = if total > 0 { dropped as f64 * 100. / total as f64 } else { 0. };
    // Desglose por destino para el tooltip.
    let dropped_detail = s
        .dests
        .iter()
        .filter_map(|d| {
            let name = &m.config.destinations.iter().find(|c| c.id == d.id)?.name;
            let pct = if d.total_frames > 0 { d.dropped_frames as f64 * 100. / d.total_frames as f64 } else { 0. };
            Some(format!("{name}: {} / {} ({pct:.1} %)", d.dropped_frames, d.total_frames))
        })
        .chain(
            (s.frames_lagged > 0)
                .then(|| trf!("Por retraso de renderizado: {}", "Due to render lag: {}", s.frames_lagged)),
        )
        .collect::<Vec<_>>()
        .join("\n");
    fn item(icon: Option<Icon>, text: impl IntoElement, color: Hsla) -> Div {
        h_flex()
            .gap_1p5()
            .text_color(color)
            .when_some(icon, |el, icon| el.child(icon.xsmall()))
            .child(text)
    }
    let muted = theme.muted_foreground;
    h_flex()
        .flex_none()
        .h(px(STATUS_HEIGHT))
        // El selector sólo existe para comprobar en los tests que ocupa todo el ancho.
        .debug_selector(|| "status-bar".into())
        .px_3()
        .gap_4()
        .text_xs()
        .font_features(super::tabular_figures())
        .border_t_1()
        .border_color(theme.border)
        .bg(theme.title_bar)
        .child(if s.streaming {
            item(Some(AppIcon::Radio.icon()), trf!("EN VIVO {}", "LIVE {}", format_clock(s.stream_secs)), palette::live())
        } else {
            item(Some(AppIcon::Radio.icon()), tr("Sin emisión", "Not streaming"), muted)
        })
        .when(s.recording, |el| {
            el.child(item(
                Some(AppIcon::Record.icon()),
                steady(
                    format!("REC {} · {}", format_clock(s.record_secs), format_bytes(s.record_bytes)),
                    "REC 00:00:00 · 000.0 MB",
                ),
                palette::live(),
            ))
        })
        .when(s.frames_failed > 0, |el| {
            el.child(item(
                Some(Icon::new(IconName::TriangleAlert)),
                trf!("Codificador: {} frames fallidos", "Encoder: {} failed frames", s.frames_failed),
                palette::warn(),
            ))
        })
        .when_some(s.record_error.clone(), |el, error| {
            el.child(item(
                Some(Icon::new(IconName::TriangleAlert)),
                trf!("Grabación: {error}", "Recording: {error}"),
                palette::live(),
            ))
        })
        .child(div().flex_1())
        .when(m.viewers != Viewers::default(), |el| {
            let viewers = m.viewers;
            let count = |platform: Platform, n: u64| {
                h_flex()
                    .gap_1()
                    .child(super::platform_logo_sized(platform, 12., muted))
                    .child(format_count(n))
            };
            el.child(
                h_flex()
                    .id("viewers")
                    .gap_2()
                    .text_color(theme.foreground)
                    .child(Icon::new(IconName::Eye).xsmall().text_color(muted))
                    .when_some(viewers.twitch, |el, n| el.child(count(Platform::Twitch, n)))
                    .when_some(viewers.youtube, |el, n| el.child(count(Platform::YouTube, n)))
                    .tooltip(move |window, cx| {
                        let total = viewers.twitch.unwrap_or(0) + viewers.youtube.unwrap_or(0);
                        Tooltip::new(trf!("Espectadores en directo: {}", "Live viewers: {}", format_count(total)))
                            .build(window, cx)
                    }),
            )
        })
        .children(s.bitrates.iter().filter(|b| b.current < b.target).map(|b| {
            let canvas = if m.config.vertical.enabled { format!(" ({})", b.canvas.label().to_lowercase()) } else { String::new() };
            item(
                Some(Icon::new(IconName::Network)),
                trf!("Bitrate reducido{canvas}: {} / {} kbps", "Reduced bitrate{canvas}: {} / {} kbps", b.current, b.target),
                palette::warn(),
            )
        }))
        // Sólo si se ha perdido alguno: a cero no dice nada.
        .when(dropped > 0, |el| {
            el.child(
                item(
                    Some(Icon::new(IconName::TriangleAlert)),
                    steady(
                        trf!(
                            "Fotogramas perdidos: {dropped} ({dropped_pct:.1} %)",
                            "Dropped frames: {dropped} ({dropped_pct:.1} %)"
                        ),
                        tr("Fotogramas perdidos: 000 (0.0 %)", "Dropped frames: 000 (0.0 %)"),
                    ),
                    if dropped_pct >= 5. { palette::live() } else { palette::warn() },
                )
                .id("dropped-frames")
                .when(!dropped_detail.is_empty(), |el| {
                    el.tooltip(move |window, cx| Tooltip::new(dropped_detail.clone()).build(window, cx))
                }),
            )
        })
        .when(s.streaming, |el| {
            el.child(item(Some(Icon::new(IconName::Network)), steady(format!("{} kbps", s.total_kbps), "00000 kbps"), muted))
        })
        .child(fps_status(main, cx))
        .child(super::gpu::status_item(main, cx))
        .child(item(Some(Icon::new(IconName::Cpu)), steady(format!("{:.1} %", s.cpu_percent), "000.0 %"), muted))
        .child(item(Some(Icon::new(IconName::MemoryStick)), steady(format!("{:.0} MB", s.mem_mb), "0000 MB"), muted))
}

/// Fps de la barra de estado: los que da el render y, al hacer clic, un menú
/// para elegir los del lienzo y el modo ahorro del preview.
fn fps_status(main: &Entity<MainView>, cx: &App) -> Div {
    let m = main.read(cx);
    let video = m.config.video.clone();
    let live = m.is_live();
    // Mismo criterio que el bucle de render (`engine::core`): sin emitir ni
    // grabar, el modo ahorro deja el preview en 30 fps.
    let eco = video.eco_preview && !live && video.fps > 30;
    let tooltip = if eco {
        trf!(
            "Preview en modo ahorro: 30 fps mientras no emites ni grabas.\nLa emisión y la grabación van a {} fps. Haz clic para cambiarlo.",
            "Eco preview: 30 fps while you're not streaming or recording.\nThe stream and the recording run at {} fps. Click to change it.",
            video.fps
        )
    } else if live {
        trf!(
            "Lienzo a {} fps. Detén la emisión y la grabación para cambiarlos.",
            "Canvas at {} fps. Stop streaming and recording to change it.",
            video.fps
        )
    } else {
        trf!("Lienzo a {} fps. Haz clic para cambiarlos.", "Canvas at {} fps. Click to change it.", video.fps)
    };
    let weak = main.downgrade();
    let button = Button::new("fps-status")
        .ghost()
        .xsmall()
        .child(steady(format!("{:.0} fps", m.stats.render_fps), "00 fps"))
        .when(eco, |el| el.child(tr("· ahorro", "· eco")))
        .text_color(cx.theme().muted_foreground)
        .tooltip(tooltip)
        // La barra está al pie de la ventana: el menú se abre hacia arriba.
        .dropdown_menu_with_anchor(Anchor::BottomRight, move |mut menu, _, _| {
            menu = menu.label(tr("Fotogramas por segundo", "Frames per second"));
            for fps in FRAME_RATES {
                let weak = weak.clone();
                let item = PopupMenuItem::new(format!("{fps} fps"))
                    .checked(fps == video.fps)
                    .disabled(live)
                    .on_click(move |_, _, cx| {
                        weak.update(cx, |m, cx| m.set_fps(fps, cx)).ok();
                    });
                menu = menu.item(item);
            }
            if live {
                menu = menu.label(tr(
                    "Detén la emisión y la grabación para cambiarlos",
                    "Stop streaming and recording to change it",
                ));
            }
            let weak = weak.clone();
            menu.separator().item(
                PopupMenuItem::new(tr("Preview en modo ahorro (30 fps)", "Eco preview (30 fps)")).checked(video.eco_preview).on_click(
                    move |_, _, cx| {
                        weak.update(cx, |m, cx| m.toggle_eco_preview(cx)).ok();
                    },
                ),
            )
        });
    // El selector sólo existe para localizar el botón en los tests de clic.
    div().debug_selector(|| "fps-status".into()).child(button)
}

impl Render for Dock {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        #[cfg(test)]
        {
            self.renders += 1;
        }
        let main = self.main.clone();
        let m = main.read(cx);
        let cx: &App = cx;
        // Sólo cuentan hasta que la columna tiene tamaño propio (primer frame).
        let available = f32::from(window.viewport_size().width) - COLUMN_GAP;
        let widths = Self::initial_widths(&m.config.ui.dock_columns, available);
        v_flex().size_full().child(
            div()
                .flex_1()
                .min_h_0()
                .w_full()
                .px(px(COLUMN_GAP / 2.))
                .py_2()
                .border_t_1()
                .border_color(cx.theme().border)
                .child(
                    h_resizable("dock-columns")
                        .with_state(&self.columns)
                        .with_handle_appearance(divider_handle())
                        .children(self.panels.iter().enumerate().map(|(ix, panel)| {
                            let view = AnyView::from(panel.clone()).cached(StyleRefinement::default().size_full());
                            column(ix, widths[ix], v_flex().size_full().child(view))
                        })),
                ),
        )
    }
}

/// Pinta el nivel de cada vúmetro sobre su pista (ver `MeterSlots`), igual que
/// lo haría el panel: la escala de color hasta el nivel si el canal está
/// activo y una barra gris si no. `active`: micro, sistema y máster.
fn paint_meter_levels(window: &mut Window, slots: &[Option<(Bounds<Pixels>, Bounds<Pixels>)>], db: &[f32], active: &[bool], gray: Hsla) {
    // `rounded_full`: radio de la mitad del lado menor.
    let quad = |bounds: Bounds<Pixels>, background: Background, left: bool, right: bool| {
        let r = bounds.size.width.min(bounds.size.height) / 2.;
        let (l, r) = (if left { r } else { px(0.) }, if right { r } else { px(0.) });
        fill(bounds, background).corner_radii(Corners { top_left: l, bottom_left: l, top_right: r, bottom_right: r })
    };
    for (ix, slot) in slots.iter().enumerate() {
        let Some((track, visible)) = *slot else { continue };
        // Un canal recién añadido aún no tiene nivel: vacío hasta la siguiente lectura.
        let level = db.get(ix).copied().unwrap_or(meters::FLOOR_DB);
        let width = f32::from(track.size.width);
        // La pista recorta su contenido (`overflow_hidden`), igual que la zona visible del panel.
        let mask = ContentMask { bounds: track.intersect(&visible) };
        window.with_content_mask(Some(mask), |window| {
            if !active.get(ix / 2).copied().unwrap_or(false) {
                let w = width * meters::fraction(level);
                if w > 0. {
                    let bounds = Bounds { origin: track.origin, size: size(px(w), track.size.height) };
                    window.paint_quad(quad(bounds, gray.into(), true, true));
                }
                return;
            }
            let segments = meters::segments(level);
            let last = segments.len().saturating_sub(1);
            let mut x = track.origin.x;
            for (i, (fraction, from, to)) in segments.into_iter().enumerate() {
                let w = px(width * fraction);
                let background: Background = if from == to {
                    from.into()
                } else {
                    linear_gradient(90., linear_color_stop(from, 0.), linear_color_stop(to, 1.))
                };
                let bounds = Bounds { origin: point(x, track.origin.y), size: size(w, track.size.height) };
                window.paint_quad(quad(bounds, background, i == 0, i == last));
                x += w;
            }
        });
    }
}

/// Cada cuánto se vuelve a leer qué aplicaciones se pueden añadir al mezclador.
const APP_PROBE_EVERY: Duration = Duration::from_secs(3);

/// Datos de dispositivos para los diálogos de «Añadir fuente».
pub struct Devices {
    pub shareable: ShareableContent,
    pub cameras: Vec<DeviceInfo>,
}

impl Devices {
    /// Bloqueante (hasta ~3 s): llamar en segundo plano.
    pub fn load(kind: dialogs::NewSource) -> Self {
        if kind == dialogs::NewSource::Camera {
            Self { shareable: ShareableContent::default(), cameras: devices::list_cameras() }
        } else {
            Self { shareable: devices::list_shareable(), cameras: Vec::new() }
        }
    }
}
