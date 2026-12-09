//! Fuentes de navegador en Windows (WebView2). Pendiente: la página no se abre.

use crate::config::BrowserSource;
use crate::engine::capture::FrameSlot;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

/// Sesión de captura de una página. Al soltarla se cierra la página.
pub struct BrowserCapture;

impl BrowserCapture {
    pub fn start(source: &BrowserSource, _slot: Arc<FrameSlot>, _active: Arc<AtomicBool>) -> Self {
        log::warn!("Fuentes de navegador sin implementar en Windows: {}", source.url);
        Self
    }
}
