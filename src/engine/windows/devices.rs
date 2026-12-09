//! Captura en Windows: pantallas y ventanas (Windows.Graphics.Capture),
//! cámaras (Media Foundation) y micrófonos y audio del sistema (WASAPI).
//!
//! Pendiente: de momento no se enumera ni se captura nada. La interfaz
//! funciona y las fuentes quedan vacías.

use crate::engine::audio::AudioInput;
use crate::engine::capture::{DisplayRef, FrameSlot};
use crate::config::VideoSettings;
use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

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

pub fn list_shareable() -> ShareableContent {
    ShareableContent::default()
}

pub fn display_names() -> HashMap<u32, String> {
    HashMap::new()
}

pub fn main_display_id() -> u32 {
    0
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

/// Captura mientras existe; al soltarla se detiene.
pub struct ScreenCapture;

impl ScreenCapture {
    pub fn start(
        target: ScreenTarget,
        _slot: Option<Arc<FrameSlot>>,
        _audio: Option<Arc<AudioInput>>,
        _video: &VideoSettings,
        _active: Option<Arc<AtomicBool>>,
    ) -> Self {
        log::warn!("Captura sin implementar en Windows: {target:?}");
        Self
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
