//! Quitar el fondo de la cámara en Windows. Pendiente: no se calcula la
//! máscara, así que la cámara se ve entera.

use crate::engine::capture::{FrameSlot, MaskedSlot};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub struct Segmenter {
    pub output: Arc<MaskedSlot>,
    /// Calidad «rápida» (menos CPU) en vez de «equilibrada».
    pub fast: bool,
}

impl Segmenter {
    pub fn start(_input: Arc<FrameSlot>, fast: bool, _active: Arc<AtomicBool>) -> Self {
        Self { output: Arc::new(MaskedSlot::default()), fast }
    }
}
