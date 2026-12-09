//! Compositor en Windows (Direct3D 11). Pendiente: acepta la escena pero no
//! dibuja, así que el preview y la salida quedan vacíos.
//!
//! Expone lo mismo que el compositor de Metal (`engine/compositor.rs`) para que
//! el bucle de render (`engine/core.rs`) sea el mismo en los dos sistemas.

use crate::config::{ChatHighlight, ChatMessage, Countdown, Scene, TwitchAlert};
use crate::engine::gpu::Renderer;
use crate::engine::sys::PixelBuffer;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

/// Frame de una fuente y, si se le quita el fondo, la máscara de la persona.
pub struct SourceFrame {
    pub frame: PixelBuffer,
    pub person: Option<PixelBuffer>,
}

/// Una capa ya resuelta: contenido y rectángulo de destino en el lienzo.
#[derive(Clone)]
pub struct Layer;

/// A dónde va lo que se compone: la salida del programa (lo que recibe el
/// codificador) o el preview (al tamaño exacto en pantalla).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Program,
    Preview(u32, u32),
}

/// Render enviado a la GPU, pendiente de terminar.
pub struct PendingRender;

/// Capas de las fuentes «Alertas de Twitch» del último `compose`.
pub struct TwitchLayers {
    pub layers: Vec<Layer>,
    pub preview_only: bool,
}

/// Dispositivo y pipelines que comparten los dos lienzos.
#[derive(Clone)]
pub struct MetalResources;

impl MetalResources {
    pub fn prepare() -> Option<Self> {
        Some(Self)
    }
}

pub struct Compositor {
    /// Tamaño nativo de cada fuente (según el último frame o recurso cargado).
    pub native_sizes: HashMap<u64, (f32, f32)>,
    /// Dónde queda la tarjeta del mensaje destacado en el lienzo.
    pub chat_rect: Option<(f32, f32, f32, f32)>,
}

impl Compositor {
    pub fn new(_resources: MetalResources) -> Self {
        Self { native_sizes: HashMap::new(), chat_rect: None }
    }

    pub fn renderer(&self) -> Renderer {
        Renderer::Failed
    }

    pub fn set_canvas(&mut self, _width: u32, _height: u32) {}

    pub fn release_unused_pools(&mut self, _program: bool, _preview: bool) {}

    pub fn finish_transition(&self) {}

    pub fn share_images(&mut self, _other: &Compositor) {}

    pub fn clear_images(&self) {}

    pub fn retain_sources(&mut self, keep: &HashMap<u64, bool>, _chat: Option<Arc<ChatHighlight>>) {
        self.native_sizes.retain(|id, _| keep.contains_key(id));
    }

    pub fn take_sizes_changed(&mut self) -> bool {
        false
    }

    pub fn compose_at(
        &mut self,
        _scene: &Scene,
        _now_ms: u64,
        _frame_for: impl FnMut(usize) -> Option<SourceFrame>,
    ) -> Vec<Layer> {
        Vec::new()
    }

    pub fn waiting_for_images(&self) -> bool {
        false
    }

    pub fn has_fresh_images(&self) -> bool {
        false
    }

    pub fn set_clock(&mut self, _tick: Instant) {}

    pub fn animating(&self) -> bool {
        false
    }

    pub fn update_feeds(&mut self, _messages: &Arc<Vec<ChatMessage>>, _live: bool) -> bool {
        false
    }

    pub fn needs_chat_settle(&self) -> bool {
        false
    }

    pub fn set_twitch_alert(&mut self, _alert: Option<Arc<TwitchAlert>>) {}

    pub fn take_twitch_layers(&mut self) -> Option<TwitchLayers> {
        None
    }

    pub fn shows_twitch_alert(&self) -> bool {
        false
    }

    pub fn render(&mut self, _layers: &[Layer], _target: Target) -> Option<PixelBuffer> {
        None
    }

    pub fn render_frame(
        &mut self,
        _layers: &[Layer],
        _target: Target,
        _preview_size: Option<(u32, u32)>,
    ) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        None
    }

    pub fn submit_frame(
        &mut self,
        _layers: &[Layer],
        _target: Target,
        _preview_size: Option<(u32, u32)>,
    ) -> Option<PendingRender> {
        None
    }

    pub fn submit_transition(
        &mut self,
        _first: &[Layer],
        _second: Option<&[Layer]>,
        _opacity: f32,
        _target: Target,
        _preview_size: Option<(u32, u32)>,
    ) -> Option<PendingRender> {
        None
    }

    pub fn complete_render(&mut self, _pending: PendingRender) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        None
    }

    pub fn full_layer(&self, _frame: PixelBuffer, _opacity: f32) -> Layer {
        Layer
    }

    pub fn render_preview_from_output(&mut self, _output: &PixelBuffer, _pw: u32, _ph: u32) -> Option<PixelBuffer> {
        None
    }
}

/// Tamaño en píxeles de una imagen en disco.
pub fn image_size(_path: &str) -> Option<(f32, f32)> {
    None
}

/// Tamaño de la caja de una cuenta atrás, en píxeles de lienzo.
pub fn countdown_size(_countdown: &Countdown) -> Option<(f32, f32)> {
    None
}
