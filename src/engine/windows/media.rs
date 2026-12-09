//! Reproducción de archivos de vídeo en Windows (Media Foundation).
//! Pendiente: el archivo no se reproduce.

use crate::engine::audio::AudioInput;
use crate::engine::capture::FrameSlot;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Ajustes que cambian sin reiniciar la reproducción.
pub struct VideoControl {
    pub audio: Arc<AudioInput>,
    pub looping: AtomicBool,
}

impl Default for VideoControl {
    fn default() -> Self {
        Self { audio: Arc::new(AudioInput::default()), looping: AtomicBool::new(true) }
    }
}

/// Reproduce mientras existe; al soltarlo se detiene.
pub struct VideoPlayer {
    control: Arc<VideoControl>,
}

impl VideoPlayer {
    pub fn start(path: &str, _slot: Arc<FrameSlot>, control: Arc<VideoControl>, _active: Arc<AtomicBool>, _fps: u32) -> Self {
        log::warn!("Vídeos sin implementar en Windows: {path}");
        Self { control }
    }
}

impl Drop for VideoPlayer {
    fn drop(&mut self) {
        self.control.audio.clear();
    }
}
