//! Captura en Windows: pantallas y ventanas (Windows.Graphics.Capture),
//! cámaras (Media Foundation) y micrófonos y audio del sistema (WASAPI).
//!
use crate::config::VideoSettings;
use crate::engine::audio::{AudioInput, SAMPLE_RATE};
use crate::engine::capture::{DisplayRef, FrameSlot};
use parking_lot::Mutex;
use platform::audio::{AudioCapture, Block, Source as AudioSource};
use platform::camera::CameraCapture;
use platform::capture::{CaptureSession, Target};
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

// ---------- Permisos ----------

/// Windows no pide permiso para capturar la pantalla.
pub fn screen_permission() -> bool {
    true
}

pub fn request_screen_permission() -> bool {
    true
}

// ---------- Enumeración ----------

#[derive(Clone, Debug, PartialEq)]
pub struct DisplayInfo {
    pub id: u32,
    /// Vacío si el sistema no lo da.
    pub uuid: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct WindowInfo {
    pub id: u32,
    pub title: String,
    pub app: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShareableContent {
    pub displays: Vec<DisplayInfo>,
    pub windows: Vec<WindowInfo>,
}

/// Lista pantallas y ventanas capturables.
pub fn list_shareable() -> ShareableContent {
    let displays = platform::capture::monitors()
        .into_iter()
        .map(|m| DisplayInfo { id: m.id, uuid: m.device, width: m.width, height: m.height })
        .collect();
    let windows = platform::capture::windows()
        .into_iter()
        .filter(|w| w.width >= 120 && w.height >= 80)
        .map(|w| WindowInfo { id: w.id, title: w.title, app: w.app, width: w.width, height: w.height })
        .collect();
    ShareableContent { displays, windows }
}

/// Nombre de cada pantalla por su id: el de su dispositivo («DISPLAY1»).
pub fn display_names() -> HashMap<u32, String> {
    platform::capture::monitors()
        .into_iter()
        .map(|m| (m.id, m.device.trim_start_matches(r"\\.\").to_string()))
        .collect()
}

pub fn main_display_id() -> u32 {
    platform::capture::monitors().first().map_or(0, |m| m.id)
}

pub fn list_cameras() -> Vec<DeviceInfo> {
    platform::camera::cameras().into_iter().map(|c| DeviceInfo { id: c.id, name: c.name }).collect()
}

pub fn list_microphones() -> Vec<DeviceInfo> {
    platform::audio::capture_endpoints().into_iter().map(|e| DeviceInfo { id: e.id, name: e.name }).collect()
}

pub fn default_microphone() -> Option<DeviceInfo> {
    platform::audio::default_capture_endpoint().map(|e| DeviceInfo { id: e.id, name: e.name })
}

pub fn name_from_unique_id(id: &str) -> Option<String> {
    platform::audio::capture_endpoints().into_iter().find(|e| e.id == id).map(|e| e.name)
}

/// Margen entre la captura de una muestra y su sitio en la mezcla.
/// El mezclador cierra cada bloque de 21 ms justo al acabar y descarta
/// lo que llega después: un micrófono USB entrega sus paquetes de 10 ms entre 20 y
/// 40 ms después de capturarlos, así que sin margen se perdía la mitad de la voz
/// (10 ms de voz y 10-15 ms de ceros, una y otra vez).
const CAPTURE_PLAYOUT: Duration = Duration::from_millis(50);

/// Dónde va en la mezcla el primer frame de un bloque capturado `offset_ns` antes
/// (o después) de `now`. Nunca en el pasado: un dispositivo que entrega muy tarde
/// debe seguir sonando en vez de descartarse entero.
fn playout_time(now: Instant, offset_ns: i64) -> Option<Instant> {
    let offset = Duration::from_nanos(offset_ns.unsigned_abs());
    let captured = if offset_ns < 0 { now.checked_sub(offset) } else { now.checked_add(offset) }?;
    Some((captured + CAPTURE_PLAYOUT).max(now))
}

/// Pasa al mezclador un bloque capturado, con el instante de su primer frame.
pub(super) fn push_block(input: &AudioInput, block: &Block<'_>) {
    let at = playout_time(Instant::now(), block.offset_ns);
    let channels = block.channels;
    if block.rate == SAMPLE_RATE {
        input.push_interleaved(block.samples, channels, at);
    } else {
        let right = channels.min(2) - 1;
        let samples = block.samples;
        input.push_resampled(samples.len() / channels, block.rate, at, |i| [samples[i * channels], samples[i * channels + right]]);
    }
}

// ---------- Pantalla, ventanas y audio del sistema ----------

#[derive(Clone, Debug)]
pub enum ScreenTarget {
    Display { display: DisplayRef, cursor: bool },
    Window { id: u32, cursor: bool, copy: bool, whole: bool, title: String, app: String },
    /// Sólo audio del sistema.
    SystemAudio,
}

impl ScreenTarget {
    /// Qué capturar ahora y si lleva cursor. `None` si la pantalla no está
    /// conectada, la ventana ya no existe o es sólo audio.
    fn resolve(&self) -> Option<(Target, bool)> {
        match self {
            ScreenTarget::Display { display, cursor } => {
                let ids = platform::display::active_displays();
                Some((Target::Monitor(display.resolve(ids, platform::display::display_uuid)?), *cursor))
            }
            ScreenTarget::Window { id, cursor, copy, whole, title, app } => {
                // La guardada o, si la aplicación se cerró y volvió a abrirse, la de ahora.
                let current = platform::capture::target_exists(Target::Window(*id))
                    .then(|| platform::capture::window_app(*id).unwrap_or_default());
                let open: Vec<(u32, String, String)> = match &current {
                    Some(current) if app.is_empty() || current.eq_ignore_ascii_case(app) => Vec::new(),
                    _ => platform::capture::windows().into_iter().map(|w| (w.id, w.title, w.app)).collect(),
                };
                let found = crate::engine::capture::resolve_window(*id, current.as_deref(), title, app, &open)?;
                if found != *id {
                    log::info!("La ventana de «{title}» ({app}) se abrió de nuevo: se captura la actual");
                }
                let target = match (*copy, *whole) {
                    (true, _) => Target::WindowCopy(found),
                    (false, true) => Target::Window(found),
                    (false, false) => Target::WindowContent(found),
                };
                Some((target, *cursor))
            }
            ScreenTarget::SystemAudio => None,
        }
    }
}

/// Cada cuánto se reintenta abrir un origen que no está (pantalla apagada,
/// ventana cerrada) o cuya captura cerró el sistema.
const RETRY_EVERY: Duration = Duration::from_secs(2);

/// Captura mientras existe; al soltarla se detiene.
pub struct ScreenCapture {
    cancelled: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl ScreenCapture {
    /// `active`: si alguien usa los frames; mientras no, no se copian.
    pub fn start(
        target: ScreenTarget,
        slot: Option<Arc<FrameSlot>>,
        audio: Option<Arc<AudioInput>>,
        video: &VideoSettings,
        active: Option<Arc<AtomicBool>>,
    ) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let Some(slot) = slot else {
            // Sólo audio: lo que suena por la salida predeterminada.
            let stop = cancelled.clone();
            let spawned = audio.and_then(|input| {
                std::thread::Builder::new().name("kebilive-system-audio".into()).spawn(move || system_audio(&input, &stop)).ok()
            });
            return Self { cancelled, thread: spawned };
        };
        // Un poco menos que el periodo del lienzo: la pantalla puede ir más
        // deprisa y no hace falta copiar los frames que nadie va a componer.
        let min_interval = Duration::from_secs_f64(0.9 / f64::from(video.fps.max(1)));
        let stop = cancelled.clone();
        let spawned = std::thread::Builder::new().name("kebilive-screen".into()).spawn(move || {
            let mut warned = false;
            while !stop.load(Ordering::Relaxed) {
                let session = open(&target, &slot, active.clone(), min_interval);
                if session.is_none() && !std::mem::replace(&mut warned, true) {
                    log::warn!("Captura no disponible todavía, se reintenta: {target:?}");
                }
                warned &= session.is_none();
                // Mientras funcione, sólo se vigila; si el sistema la cierra, se reabre.
                let opened = Instant::now();
                while !stop.load(Ordering::Relaxed) {
                    match &session {
                        Some(session) if !session.is_closed() => {}
                        _ if opened.elapsed() >= RETRY_EVERY => break,
                        _ => {}
                    }
                    std::thread::park_timeout(Duration::from_millis(200));
                }
            }
        });
        if let Err(e) = &spawned {
            log::warn!("No se pudo arrancar el hilo de captura: {e}");
        }
        Self { cancelled, thread: spawned.ok() }
    }
}

/// Captura el audio del sistema hasta que `stop`. Sigue a la salida
/// predeterminada (al cambiar de altavoces a auriculares) y se reabre si se corta.
fn system_audio(input: &Arc<AudioInput>, stop: &AtomicBool) {
    let mut warned = false;
    while !stop.load(Ordering::Relaxed) {
        let sink = input.clone();
        let capture = AudioCapture::start(AudioSource::Loopback, move |block| push_block(&sink, &block));
        match &capture {
            Some(capture) => log::info!("Audio del sistema: {}", capture.endpoint().name),
            None if !std::mem::replace(&mut warned, true) => log::warn!("No hay salida de audio que capturar; se reintenta"),
            None => {}
        }
        warned &= capture.is_none();
        let opened = Instant::now();
        while !stop.load(Ordering::Relaxed) {
            std::thread::park_timeout(Duration::from_millis(250));
            if opened.elapsed() < RETRY_EVERY {
                continue;
            }
            let current = capture.as_ref().filter(|c| c.is_running()).map(|c| c.endpoint());
            if current.is_none() || platform::audio::default_render_endpoint().as_ref() != current {
                break;
            }
        }
    }
}

fn open(
    target: &ScreenTarget,
    slot: &Arc<FrameSlot>,
    active: Option<Arc<AtomicBool>>,
    min_interval: Duration,
) -> Option<CaptureSession> {
    let (target, cursor) = target.resolve()?;
    let device = platform::d3d::Device::shared()?;
    let last = Mutex::new(None::<Instant>);
    let wanted = move || {
        if active.as_ref().is_some_and(|active| !active.load(Ordering::Relaxed)) {
            return false;
        }
        let now = Instant::now();
        let mut last = last.lock();
        if last.is_some_and(|at| now.saturating_duration_since(at) < min_interval) {
            return false;
        }
        *last = Some(now);
        true
    };
    let slot = slot.clone();
    let session = CaptureSession::start(&device, target, cursor, wanted, move |frame| slot.publish(frame.into()))?;
    log::info!("Captura abierta: {target:?}");
    Some(session)
}

impl Drop for ScreenCapture {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            // Cerrar la sesión tarda poco, pero no se hace esperar a quien suelta la captura.
            platform::process::spawn_detached("kebilive-screen-stop", move || {
                let _ = thread.join();
            });
        }
    }
}

// ---------- Cámaras y micrófonos ----------

/// Tras abrir (o fallar al abrir), lo que se espera antes de plantearse reabrir.
const REOPEN_AFTER: Duration = Duration::from_secs(3);

pub struct AvCapture {
    video: bool,
    /// Hilo que mantiene abierta la cámara y la reabre si se desconecta.
    camera: Option<(Arc<AtomicBool>, std::thread::JoinHandle<()>)>,
    /// Micrófono pedido (`None`: el predeterminado del sistema).
    wanted: Option<String>,
    audio: Option<AudioCapture>,
    opened: Instant,
}

impl AvCapture {
    /// `canvas`: alto y fps del lienzo; se pide a la cámara el modo más cercano.
    pub fn camera(device_id: &str, slot: Arc<FrameSlot>, canvas: (u32, u32), active: Arc<AtomicBool>) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let (stop, id) = (cancelled.clone(), device_id.to_string());
        let spawned = std::thread::Builder::new().name("kebilive-camera-watch".into()).spawn(move || {
            let mut warned = false;
            while !stop.load(Ordering::Relaxed) {
                let capture = open_camera(&id, &slot, canvas, &active);
                if capture.is_none() && !std::mem::replace(&mut warned, true) {
                    log::warn!("Cámara no disponible todavía, se reintenta: {id}");
                }
                warned &= capture.is_none();
                // Mientras entregue, sólo se vigila; si se desconecta, se reabre.
                let opened = Instant::now();
                while !stop.load(Ordering::Relaxed) {
                    match &capture {
                        Some(capture) if !capture.is_closed() => {}
                        _ if opened.elapsed() >= RETRY_EVERY => break,
                        _ => {}
                    }
                    std::thread::park_timeout(Duration::from_millis(200));
                }
            }
        });
        if let Err(e) = &spawned {
            log::warn!("No se pudo arrancar el hilo de la cámara: {e}");
        }
        let camera = spawned.ok().map(|thread| (cancelled, thread));
        Self { video: true, camera, wanted: None, audio: None, opened: Instant::now() }
    }

    pub fn microphone(device_id: Option<&str>, input: Arc<AudioInput>) -> Self {
        let wanted = device_id.filter(|id| !id.is_empty()).map(str::to_string);
        let open = |id: Option<String>| {
            let sink = input.clone();
            AudioCapture::start(AudioSource::Microphone(id), move |block| push_block(&sink, &block))
        };
        // El pedido; si no está conectado, el predeterminado.
        let audio = wanted.clone().and_then(|id| open(Some(id))).or_else(|| open(None));
        match &audio {
            Some(capture) => log::info!("Micrófono: {}", capture.endpoint().name),
            None => log::warn!("No se pudo abrir ningún micrófono"),
        }
        Self { video: false, camera: None, wanted, audio, opened: Instant::now() }
    }

    /// ¿Conviene cerrar esta captura y abrir otra? Sí cuando el micrófono
    /// abierto se desconectó, el pedido no estaba al arrancar y ya está, o
    /// cambió el predeterminado del sistema. Con `follow_default` a `false` (en
    /// directo) no se cambia al nuevo predeterminado mientras el abierto funcione.
    pub fn needs_restart(&self, follow_default: bool) -> bool {
        if self.video || self.opened.elapsed() < REOPEN_AFTER {
            return false;
        }
        let Some(open) = self.audio.as_ref().filter(|capture| capture.is_running()) else {
            return platform::audio::default_capture_endpoint().is_some();
        };
        match &self.wanted {
            Some(id) => open.endpoint().id != *id && platform::audio::capture_endpoints().iter().any(|e| e.id == *id),
            None => follow_default && platform::audio::default_capture_endpoint().is_some_and(|e| e != *open.endpoint()),
        }
    }

    pub fn is_camera(&self) -> bool {
        self.video
    }
}

/// Abre la cámara `id` (vacío: la primera) si está conectada.
fn open_camera(id: &str, slot: &Arc<FrameSlot>, canvas: (u32, u32), active: &Arc<AtomicBool>) -> Option<CameraCapture> {
    let cameras = platform::camera::cameras();
    let camera = if id.is_empty() { cameras.first() } else { cameras.iter().find(|c| c.id == id) }?;
    let device = platform::d3d::Device::shared()?;
    let (active, slot) = (active.clone(), slot.clone());
    let capture = CameraCapture::start(
        &device,
        &camera.id,
        canvas.0,
        canvas.1,
        move || active.load(Ordering::Relaxed),
        move |frame| slot.publish(frame.into()),
    )?;
    log::info!("Cámara: {}", camera.name);
    Some(capture)
}

impl Drop for AvCapture {
    fn drop(&mut self) {
        if let Some((cancelled, thread)) = self.camera.take() {
            cancelled.store(true, Ordering::Relaxed);
            thread.thread().unpark();
            // Soltar la cámara espera a su último frame: no se hace esperar a quien la suelta.
            platform::process::spawn_detached("kebilive-camera-stop", move || {
                let _ = thread.join();
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Una fuente guardada con el identificador de una ventana que ya no
    /// existe encuentra la que su aplicación tiene abierta ahora.
    #[test]
    fn a_window_that_no_longer_exists_is_found_again_by_app_and_title() {
        let Some(open) = platform::capture::windows().into_iter().find(|w| !w.app.is_empty()) else { return };
        let window = |id: u32, copy: bool, whole: bool, title: &str, app: &str| {
            ScreenTarget::Window { id, cursor: true, copy, whole, title: title.into(), app: app.into() }.resolve()
        };
        let target = |id: u32, title: &str, app: &str| window(id, false, false, title, app);
        // La primera ventana de la lista con ese título y esa aplicación (puede haber varias iguales).
        let expected = platform::capture::windows().into_iter().find(|w| w.title == open.title && w.app == open.app).map(|w| w.id);
        assert_eq!(target(0, &open.title, &open.app).map(|found| found.0), expected.map(Target::WindowContent));
        // Mientras exista y sea de su aplicación, la guardada.
        assert_eq!(target(open.id, "otro título", &open.app.to_uppercase()), Some((Target::WindowContent(open.id), true)));
        // Lo normal es sólo su contenido; entera o copiando su imagen, si se pide.
        assert_eq!(window(open.id, false, true, "", &open.app), Some((Target::Window(open.id), true)));
        assert_eq!(window(open.id, true, false, "", &open.app), Some((Target::WindowCopy(open.id), true)));
        assert_eq!(window(open.id, true, true, "", &open.app), Some((Target::WindowCopy(open.id), true)));
        // Cerrada y sin su aplicación abierta: todavía nada.
        assert_eq!(target(0, "título que no existe", "aplicacion-que-no-existe"), None);
        assert_eq!(target(0, "", ""), None);
    }

    #[test]
    fn captured_audio_is_placed_ahead_of_its_late_delivery() {
        let now = Instant::now();
        // Un micrófono USB inalámbrico entrega el primer frame de cada paquete 18-29 ms tarde.
        for late_ms in [0i64, 18, 29, 40] {
            let at = playout_time(now, -late_ms * 1_000_000).unwrap();
            assert_eq!(at, now - Duration::from_millis(late_ms as u64) + CAPTURE_PLAYOUT);
            assert!(at > now, "{late_ms} ms: el paquete entero tiene que llegar antes de mezclarse");
        }
        // Muy tarde (Bluetooth, un driver lento): suena desde ya en vez de perderse.
        assert_eq!(playout_time(now, -120_000_000), Some(now));
        // Un reloj algo adelantado no lo retrasa de más.
        assert_eq!(playout_time(now, 2_000_000), Some(now + Duration::from_millis(2) + CAPTURE_PLAYOUT));
    }
}
