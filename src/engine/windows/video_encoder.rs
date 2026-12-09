//! Codificador de vídeo en Windows (Media Foundation: NVENC, Quick Sync, AMF
//! o software). Pendiente: crear uno falla, así que emitir y grabar avisan del
//! error en vez de enviar un vídeo vacío.

use crate::engine::sys::PixelBuffer;
use anyhow::{Result, bail};
use std::sync::Arc;

pub use crate::engine::encoding::{FrameTick, KeyframeClock, KeyframeNeed, KeyframeRequester, PacketSink, VideoEncoderConfig};

pub struct VideoEncoder {
    cfg: VideoEncoderConfig,
    keyframes: Arc<KeyframeClock>,
}

impl VideoEncoder {
    pub fn new(cfg: &VideoEncoderConfig, sink: PacketSink) -> Result<Self> {
        Self::new_track(cfg, 0, (cfg.width, cfg.height), sink)
    }

    pub fn new_track(cfg: &VideoEncoderConfig, track: u8, input_size: (u32, u32), sink: PacketSink) -> Result<Self> {
        Self::new_in_group(cfg, track, input_size, sink, KeyframeClock::new())
    }

    pub fn new_in_group(
        _cfg: &VideoEncoderConfig,
        _track: u8,
        _input_size: (u32, u32),
        _sink: PacketSink,
        _keyframes: Arc<KeyframeClock>,
    ) -> Result<Self> {
        bail!("{}", crate::i18n::tr(
            "La codificación de vídeo todavía no está disponible en Windows",
            "Video encoding is not available on Windows yet",
        ))
    }

    pub fn hardware(&self) -> Option<bool> {
        None
    }

    pub fn bitrate_kbps(&self) -> u32 {
        self.cfg.bitrate_kbps
    }

    pub fn set_bitrate(&self, _kbps: u32) -> bool {
        false
    }

    pub fn request(&self, need: KeyframeNeed) {
        self.keyframes.request(need);
    }

    pub fn encode(&self, _frame: &PixelBuffer, _pts_ms: u64, _duration_ms: u64) -> bool {
        false
    }

    pub fn encode_at(&self, _frame: &PixelBuffer, _pts_ms: u64, _duration_ms: u64, _tick: FrameTick) -> bool {
        false
    }

    pub fn frames_encoded(&self) -> u64 {
        0
    }

    pub fn frames_failed(&self) -> u64 {
        0
    }
}
