//! Captura en Windows: pantallas y ventanas (Windows.Graphics.Capture),
//! cámaras (Media Foundation) y micrófonos y audio del sistema (WASAPI).
//!
//! Hecho: pantallas y ventanas. Pendiente: cámaras, micrófonos y audio del
//! sistema (no se enumeran ni se capturan).

use crate::config::VideoSettings;
use crate::engine::audio::AudioInput;
use crate::engine::capture::{DisplayRef, FrameSlot};
use parking_lot::Mutex;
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
    Vec::new()
}

pub fn list_microphones() -> Vec<DeviceInfo> {
    Vec::new()
}

pub fn default_microphone() -> Option<DeviceInfo> {
    None
}

pub fn name_from_unique_id(_id: &str) -> Option<String> {
    None
}

// ---------- Pantalla, ventanas y audio del sistema ----------

#[derive(Clone, Debug)]
pub enum ScreenTarget {
    Display { display: DisplayRef, cursor: bool },
    Window(u32),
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
            ScreenTarget::Window(id) => {
                let target = Target::Window(*id);
                platform::capture::target_exists(target).then_some((target, true))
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
        _audio: Option<Arc<AudioInput>>,
        video: &VideoSettings,
        active: Option<Arc<AtomicBool>>,
    ) -> Self {
        let cancelled = Arc::new(AtomicBool::new(false));
        let Some(slot) = slot else {
            log::warn!("Audio del sistema sin implementar en Windows");
            return Self { cancelled, thread: None };
        };
        // Un poco menos que el periodo del lienzo: la pantalla puede ir más
        // deprisa y no hace falta copiar los frames que nadie va a componer.
        let min_interval = Duration::from_secs_f64(0.9 / f64::from(video.fps.max(1)));
        let stop = cancelled.clone();
        let spawned = std::thread::Builder::new().name("midulive-screen".into()).spawn(move || {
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
            platform::process::spawn_detached("midulive-screen-stop", move || {
                let _ = thread.join();
            });
        }
    }
}

// ---------- Cámaras y micrófonos ----------

pub struct AvCapture {
    video: bool,
}

impl AvCapture {
    pub fn camera(device_id: &str, _slot: Arc<FrameSlot>, _canvas: (u32, u32), _active: Arc<AtomicBool>) -> Self {
        log::warn!("Cámara sin implementar en Windows: {device_id}");
        Self { video: true }
    }

    pub fn microphone(device_id: Option<&str>, _input: Arc<AudioInput>) -> Self {
        log::warn!("Micrófono sin implementar en Windows: {}", device_id.unwrap_or("predeterminado"));
        Self { video: false }
    }

    /// Reabrirlo no cambiaría nada mientras no haya captura.
    pub fn needs_restart(&self, _follow_default: bool) -> bool {
        false
    }

    pub fn is_camera(&self) -> bool {
        self.video
    }
}
