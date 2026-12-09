//! Compositor en Windows (Direct3D 11).
//!
//! Expone lo mismo que el compositor de Metal (`engine/compositor.rs`) para que
//! el bucle de render (`engine/core.rs`) sea el mismo en los dos sistemas.
//!
//! Hecho: capturas (pantallas y ventanas), imágenes, colores, textos y cuentas
//! atrás, con recorte, opacidad y transiciones. Pendiente: chat y alertas
//! de Twitch, máscaras, bordes y sombras, y quitar el fondo.

use crate::config::{
    ChatHighlight, ChatMessage, Countdown, CountdownFont, CountdownStyle, CountdownWeight, Scene, SourceKind, TwitchAlert, contain,
};
use crate::engine::gpu::Renderer;
use crate::engine::sys::PixelBuffer;
use platform::d3d::{Device, Draw, Texture};
use platform::text;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

/// Frame de una fuente y, si se le quita el fondo, la máscara de la persona.
pub struct SourceFrame {
    pub frame: PixelBuffer,
    pub person: Option<PixelBuffer>,
}

#[derive(Clone)]
enum Content {
    Color(u32),
    Texture(Arc<Texture>),
}

const FULL_REGION: [f32; 4] = [0.0, 0.0, 1.0, 1.0];

/// Una capa ya resuelta: contenido y rectángulo de destino en el lienzo.
#[derive(Clone)]
pub struct Layer {
    content: Content,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    opacity: f32,
    /// Parte del contenido que se dibuja (u0, v0, u1, v1).
    region: [f32; 4],
}

/// A dónde va lo que se compone: la salida del programa (lo que recibe el
/// codificador) o el preview (al tamaño exacto en pantalla).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Program,
    Preview(u32, u32),
}

/// Render ya hecho. Direct3D encola el trabajo y sólo espera quien lea el
/// resultado, así que no hay nada pendiente que recoger.
pub struct PendingRender {
    output: PixelBuffer,
    preview: Option<PixelBuffer>,
}

/// Capas de las fuentes «Alertas de Twitch» del último `compose`.
pub struct TwitchLayers {
    pub layers: Vec<Layer>,
    pub preview_only: bool,
}

/// Dispositivo y pipelines que comparten los dos lienzos.
#[derive(Clone)]
pub struct GpuResources {
    renderer: Arc<platform::d3d::Renderer>,
}

/// El bucle de render lo conoce por el nombre que tiene en macOS.
pub type MetalResources = GpuResources;

impl GpuResources {
    pub fn prepare() -> Option<Self> {
        let device = Device::shared()?;
        Some(Self { renderer: Arc::new(platform::d3d::Renderer::new(&device)?) })
    }
}

pub struct Compositor {
    gpu: GpuResources,
    canvas: (u32, u32),
    /// Imágenes de archivo ya cargadas, por ruta (`None`: no se pudo leer).
    images: HashMap<String, Option<Arc<Texture>>>,
    /// Texto ya dibujado de cada fuente, con la descripción de lo que se dibujó.
    texts: HashMap<u64, (String, Option<Arc<Texture>>)>,
    /// Tamaño nativo de cada fuente (según el último frame o recurso cargado).
    pub native_sizes: HashMap<u64, (f32, f32)>,
    sizes_changed: bool,
    /// Dónde queda la tarjeta del mensaje destacado en el lienzo.
    pub chat_rect: Option<(f32, f32, f32, f32)>,
}

impl Compositor {
    pub fn new(gpu: GpuResources) -> Self {
        Self {
            gpu,
            canvas: (1920, 1080),
            images: HashMap::new(),
            texts: HashMap::new(),
            native_sizes: HashMap::new(),
            sizes_changed: false,
            chat_rect: None,
        }
    }

    pub fn renderer(&self) -> Renderer {
        Renderer::Direct3D { name: self.gpu.renderer.device().name().to_string() }
    }

    pub fn set_canvas(&mut self, width: u32, height: u32) {
        self.canvas = (width.max(16), height.max(16));
    }

    pub fn release_unused_pools(&mut self, program: bool, preview: bool) {
        if !program && !preview {
            self.gpu.renderer.release_pool();
        }
    }

    pub fn finish_transition(&self) {}

    pub fn share_images(&mut self, _other: &Compositor) {}

    pub fn clear_images(&self) {}

    pub fn retain_sources(&mut self, keep: &HashMap<u64, bool>, _chat: Option<Arc<ChatHighlight>>) {
        let before = self.native_sizes.len();
        self.native_sizes.retain(|id, _| keep.contains_key(id));
        self.texts.retain(|id, _| keep.contains_key(id));
        self.sizes_changed |= self.native_sizes.len() != before;
    }

    fn note_size(&mut self, id: u64, size: (f32, f32)) {
        self.sizes_changed |= self.native_sizes.insert(id, size) != Some(size);
    }

    pub fn take_sizes_changed(&mut self) -> bool {
        std::mem::take(&mut self.sizes_changed)
    }

    /// Imagen de archivo como textura. Se decodifica la primera vez que se ve.
    fn image(&mut self, path: &str) -> Option<Arc<Texture>> {
        if let Some(known) = self.images.get(path) {
            return known.clone();
        }
        let loaded = load_image(self.gpu.renderer.device(), path);
        if loaded.is_none() {
            log::warn!("No se pudo cargar la imagen {path}");
        }
        // Sólo se recuerdan las de la escena en uso.
        if self.images.len() >= 64 {
            self.images.clear();
        }
        self.images.insert(path.to_string(), loaded.clone());
        loaded
    }

    /// El texto de la fuente `id` como textura. Sólo se vuelve a dibujar
    /// cuando cambia `key`, que describe todo lo que se ve.
    fn text_texture(&mut self, id: u64, key: String, draw: impl FnOnce() -> Option<text::Bitmap>) -> Option<Arc<Texture>> {
        if let Some((known, texture)) = self.texts.get(&id)
            && *known == key
        {
            return texture.clone();
        }
        let device = self.gpu.renderer.device();
        let texture = draw()
            .and_then(|bitmap| Texture::from_bgra(device, bitmap.width, bitmap.height, &bitmap.bgra, bitmap.width as usize * 4))
            .map(Arc::new);
        self.texts.insert(id, (key, texture.clone()));
        texture
    }

    /// Resuelve la escena en una lista de capas (no renderiza aún).
    pub fn compose_at(
        &mut self,
        scene: &Scene,
        now_ms: u64,
        mut frame_for: impl FnMut(usize) -> Option<SourceFrame>,
    ) -> Vec<Layer> {
        self.chat_rect = None;
        let mut layers = Vec::with_capacity(scene.sources.len());
        for (index, source) in scene.sources.iter().enumerate() {
            if !source.visible || source.w < 1.0 || source.h < 1.0 || source.opacity <= 0.001 {
                continue;
            }
            let texture = match &source.kind {
                SourceKind::Color { rgb } => {
                    self.note_size(source.id, (source.w, source.h));
                    layers.push(Layer {
                        content: Content::Color(*rgb),
                        x: source.x,
                        y: source.y,
                        w: source.w,
                        h: source.h,
                        opacity: source.opacity,
                        region: FULL_REGION,
                    });
                    continue;
                }
                SourceKind::Image { path } => self.image(path),
                SourceKind::Display { .. }
                | SourceKind::Window { .. }
                | SourceKind::Camera { .. }
                | SourceKind::Video { .. }
                | SourceKind::Browser(_) => frame_for(index).and_then(|s| self.texture_of(&s.frame)),
                SourceKind::Text { text, size, rgb } => {
                    let key = format!("{size} {rgb} {text}");
                    self.text_texture(source.id, key, || text::render(text, &text_style(*size, *rgb), None))
                }
                SourceKind::Countdown(countdown) => {
                    let shown = countdown.display_text(now_ms);
                    let key = format!("{:?} {shown}", countdown.style);
                    let (style, background) = countdown_style(&countdown.style);
                    self.text_texture(source.id, key, || text::render(&shown, &style, background.as_ref()))
                }
                // Pendiente: chat y alertas.
                _ => None,
            };
            let Some(texture) = texture else { continue };
            let (iw, ih) = (texture.width() as f32, texture.height() as f32);
            if iw < 1.0 || ih < 1.0 {
                continue;
            }
            // Se guarda el tamaño sin recortar: es la referencia del recorte.
            self.note_size(source.id, (iw, ih));
            // "Contain": la parte visible nunca se deforma dentro de su rectángulo.
            let ((x, y, w, h), _) = contain(source.rect(), source.crop.visible((iw, ih)));
            layers.push(Layer {
                content: Content::Texture(texture),
                x,
                y,
                w,
                h,
                opacity: source.opacity,
                region: source.crop.uv((iw, ih)),
            });
        }
        layers
    }

    /// La textura de un frame: la suya si vive en la GPU; si no, se sube.
    fn texture_of(&self, frame: &PixelBuffer) -> Option<Arc<Texture>> {
        if let Some(texture) = frame.texture() {
            return Some(texture.clone());
        }
        if frame.format() != platform::frame::PixelFormat::Bgra {
            return None;
        }
        let plane = frame.plane(0)?;
        let device = self.gpu.renderer.device();
        Texture::from_bgra(device, plane.width as u32, plane.height as u32, plane.data, plane.stride).map(Arc::new)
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

    /// Tamaño de la salida de `target`.
    fn target_size(&self, target: Target) -> (u32, u32) {
        match target {
            Target::Program => self.canvas,
            Target::Preview(w, h) => (w.max(16), h.max(16)),
        }
    }

    /// Dibuja `layers` (en coordenadas de lienzo) sobre una textura de `size`.
    fn draw(&self, layers: &[(&Layer, f32)], size: (u32, u32)) -> Option<PixelBuffer> {
        let (sx, sy) = (size.0 as f32 / self.canvas.0 as f32, size.1 as f32 / self.canvas.1 as f32);
        let draws: Vec<Draw> = layers
            .iter()
            .map(|(layer, opacity)| {
                let (texture, color) = match &layer.content {
                    Content::Texture(texture) => (Some(texture.as_ref()), [0.0; 4]),
                    Content::Color(rgb) => {
                        let channel = |shift: u32| ((rgb >> shift) & 0xFF) as f32 / 255.0;
                        (None, [channel(16), channel(8), channel(0), 1.0])
                    }
                };
                Draw {
                    texture,
                    color,
                    rect: [layer.x * sx, layer.y * sy, layer.w * sx, layer.h * sy],
                    region: layer.region,
                    opacity: layer.opacity * opacity,
                }
            })
            .collect();
        self.gpu.renderer.render(size.0, size.1, &draws).map(PixelBuffer::from)
    }

    pub fn render(&mut self, layers: &[Layer], target: Target) -> Option<PixelBuffer> {
        let layers: Vec<(&Layer, f32)> = layers.iter().map(|layer| (layer, 1.0)).collect();
        self.draw(&layers, self.target_size(target))
    }

    /// Como `render` y, con `preview_size`, además una copia reducida para el preview.
    pub fn render_frame(
        &mut self,
        layers: &[Layer],
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        let output = self.render(layers, target)?;
        let preview = preview_size.and_then(|(w, h)| self.render_preview_from_output(&output, w, h));
        Some((output, preview))
    }

    pub fn submit_frame(
        &mut self,
        layers: &[Layer],
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<PendingRender> {
        let (output, preview) = self.render_frame(layers, target, preview_size)?;
        Some(PendingRender { output, preview })
    }

    /// Mezcla dos escenas: `first` entera y `second` encima con `opacity`. Sin
    /// `second`, `first` con `opacity` sobre negro.
    pub fn submit_transition(
        &mut self,
        first: &[Layer],
        second: Option<&[Layer]>,
        opacity: f32,
        target: Target,
        preview_size: Option<(u32, u32)>,
    ) -> Option<PendingRender> {
        // Cada escena se compone entera y luego se mezclan: fundir capa a capa
        // dejaría ver unas a través de otras.
        let below = self.render(first, Target::Program)?;
        let above = match second {
            Some(second) => Some(self.render(second, Target::Program)?),
            None => None,
        };
        let below_layer = self.full_layer(below, 1.0);
        let mut mixed = vec![(&below_layer, if above.is_some() { 1.0 } else { opacity })];
        let above_layer = above.map(|frame| self.full_layer(frame, 1.0));
        if let Some(layer) = &above_layer {
            mixed.push((layer, opacity));
        }
        let output = self.draw(&mixed, self.target_size(target))?;
        let preview = preview_size.and_then(|(w, h)| self.render_preview_from_output(&output, w, h));
        Some(PendingRender { output, preview })
    }

    pub fn complete_render(&mut self, pending: PendingRender) -> Option<(PixelBuffer, Option<PixelBuffer>)> {
        Some((pending.output, pending.preview))
    }

    /// Capa que cubre todo el lienzo con `frame` (un render anterior).
    pub fn full_layer(&self, frame: PixelBuffer, opacity: f32) -> Layer {
        let content = self.texture_of(&frame).map_or(Content::Color(0), Content::Texture);
        Layer { content, x: 0.0, y: 0.0, w: self.canvas.0 as f32, h: self.canvas.1 as f32, opacity, region: FULL_REGION }
    }

    /// Preview a partir de la salida de programa ya renderizada (una sola capa).
    pub fn render_preview_from_output(&mut self, output: &PixelBuffer, pw: u32, ph: u32) -> Option<PixelBuffer> {
        let layer = self.full_layer(output.clone(), 1.0);
        self.draw(&[(&layer, 1.0)], (pw.max(16), ph.max(16)))
    }
}

/// Decodifica una imagen y la sube a la GPU (BGRA con alfa premultiplicado).
fn load_image(device: &Arc<Device>, path: &str) -> Option<Arc<Texture>> {
    if path.is_empty() || !std::path::Path::new(path).is_file() {
        return None;
    }
    let image = image::open(path).ok()?.into_rgba8();
    let (width, height) = image.dimensions();
    let mut pixels = image.into_raw();
    for pixel in pixels.chunks_exact_mut(4) {
        let alpha = u32::from(pixel[3]);
        let premultiplied = |channel: u8| ((u32::from(channel) * alpha + 127) / 255) as u8;
        (pixel[0], pixel[1], pixel[2]) = (premultiplied(pixel[2]), premultiplied(pixel[1]), premultiplied(pixel[0]));
    }
    Texture::from_bgra(device, width, height, &pixels, width as usize * 4).map(Arc::new)
}

/// Tamaño en píxeles de una imagen en disco.
pub fn image_size(path: &str) -> Option<(f32, f32)> {
    if path.is_empty() || !std::path::Path::new(path).is_file() {
        return None;
    }
    let (width, height) = image::image_dimensions(path).ok()?;
    Some((width as f32, height as f32))
}

/// Letra de las fuentes «Texto»: la del sistema, en negrita.
fn text_style(size: f32, rgb: u32) -> text::Style {
    text::Style { size, rgb, family: text::Family::System, weight: 700, tabular: false }
}

/// Letra de la cuenta atrás (siempre con cifras de ancho fijo) y su caja de fondo.
fn countdown_style(style: &CountdownStyle) -> (text::Style, Option<text::Background>) {
    let letter = text::Style {
        size: style.size,
        rgb: style.rgb,
        family: match style.font {
            CountdownFont::System => text::Family::System,
            CountdownFont::Rounded => text::Family::Rounded,
            CountdownFont::Serif => text::Family::Serif,
            CountdownFont::Mono => text::Family::Mono,
        },
        weight: match style.weight {
            CountdownWeight::Regular => 400,
            CountdownWeight::Semibold => 600,
            CountdownWeight::Bold => 700,
            CountdownWeight::Black => 900,
        },
        tabular: true,
    };
    let background = style.background.then(|| text::Background {
        rgb: style.bg_rgb,
        opacity: style.bg_opacity,
        radius: style.bg_radius,
        padding: style.bg_padding,
    });
    (letter, background)
}

/// Tamaño de la caja de una cuenta atrás: el de su texto más ancho (duración
/// completa o texto final), en píxeles de lienzo.
pub fn countdown_size(countdown: &Countdown) -> Option<(f32, f32)> {
    let (style, background) = countdown_style(&countdown.style);
    let padding = background.map_or(0.0, |b| b.padding.clamp(0.0, 1000.0).round() * 2.0);
    countdown
        .layout_texts()
        .iter()
        .filter_map(|shown| text::measure(shown, &style))
        .map(|(w, h)| (w + padding, h + padding))
        .reduce(|a, b| (a.0.max(b.0), a.1.max(b.1)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Source;

    /// El color (B, G, R) del píxel (x, y) de un frame de la GPU.
    fn pixel(frame: &PixelBuffer, x: usize, y: usize) -> [u8; 3] {
        let memory = frame.to_memory().unwrap();
        let plane = memory.plane(0).unwrap();
        let at = y * plane.stride + x * 4;
        [plane.data[at], plane.data[at + 1], plane.data[at + 2]]
    }

    #[test]
    fn composes_colors_and_frames_into_program_and_preview() {
        let Some(gpu) = GpuResources::prepare() else { return };
        let device = Device::shared().unwrap();
        let mut comp = Compositor::new(gpu);
        comp.set_canvas(64, 32);
        let mut scene = Scene::new("Prueba");
        // Fondo rojo y, encima, una «captura» verde en la mitad derecha.
        scene.sources.push(Source::new("Fondo", SourceKind::Color { rgb: 0xFF0000 }, (64, 32)));
        let mut capture = Source::new("Captura", SourceKind::Window { window_id: 1, title: String::new() }, (64, 32));
        capture.set_rect((32.0, 0.0, 32.0, 32.0));
        scene.sources.push(capture);
        let pixels: Vec<u8> = [0, 255, 0, 255].repeat(16 * 16);
        let green = Arc::new(Texture::from_bgra(&device, 16, 16, &pixels, 64).unwrap());
        let layers = comp.compose_at(&scene, 0, |index| {
            (index == 1).then(|| SourceFrame { frame: PixelBuffer::from(green.clone()), person: None })
        });
        assert_eq!(layers.len(), 2);
        assert_eq!(comp.native_sizes[&scene.sources[1].id], (16.0, 16.0));

        let (output, preview) = comp.render_frame(&layers, Target::Program, Some((32, 16))).unwrap();
        assert_eq!((output.width(), output.height()), (64, 32));
        assert_eq!(pixel(&output, 8, 16), [0, 0, 255], "izquierda: el fondo rojo");
        assert_eq!(pixel(&output, 48, 16), [0, 255, 0], "derecha: la captura");
        let preview = preview.unwrap();
        assert_eq!((preview.width(), preview.height()), (32, 16));
        assert_eq!(pixel(&preview, 24, 8), [0, 255, 0]);

        // A mitad de un fundido a negro, el rojo va a la mitad.
        let pending = comp.submit_transition(&layers, None, 0.5, Target::Program, None).unwrap();
        let (faded, _) = comp.complete_render(pending).unwrap();
        let [_, _, red] = pixel(&faded, 8, 16);
        assert!((126..=129).contains(&red), "rojo a la mitad: {red}");
    }
}
