//! Recorte de la persona para quitar el fondo de la cámara: el modelo «Selfie
//! Segmentation» de MediaPipe (versión apaisada) en Windows ML. Cada frame se
//! reduce en la GPU al tamaño del modelo y su máscara vuelve como textura.

use crate::d3d::{Device, Draw, Renderer, Texture, TexturePool};
use crate::ml::Model;
use std::borrow::Cow;
use std::marker::PhantomData;
use std::sync::Arc;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};

/// MediaPipe Selfie Segmentation apaisado (Google, Apache-2.0), en el ONNX que
/// publica onnx-community. De dónde sale: `resources/windows/README.md`.
const MODEL: &[u8] = include_bytes!("../../../resources/windows/selfie_segmentation_landscape.onnx");

/// Recortador de personas. Se crea y se usa en un mismo hilo, que dedica a él:
/// inicia WinRT en ese hilo y lo cierra al soltarse.
pub struct PersonSegmenter {
    model: Model,
    renderer: Renderer,
    device: Arc<Device>,
    width: u32,
    height: u32,
    input: Vec<f32>,
    output: Vec<f32>,
    luma: Vec<u8>,
    bgra: Vec<u8>,
    masks: TexturePool,
    // El último campo: WinRT se cierra cuando ya se ha soltado todo lo demás.
    _apartment: Apartment,
}

impl PersonSegmenter {
    /// Prepara el modelo, en la GPU si se puede. Falla si este Windows no
    /// tiene un Windows ML que lo entienda (hace falta Windows 11 al día).
    pub fn new(device: &Arc<Device>) -> Result<Self, String> {
        let apartment = Apartment::enter();
        let model = Model::load(&model_bytes(), true)?;
        // [lote, canales RGB, alto, ancho]
        let (height, width) = match model.input_shape() {
            &[_, 3, h, w] if h > 0 && w > 0 => (h as u32, w as u32),
            other => return Err(format!("entrada del modelo inesperada: {other:?}")),
        };
        let renderer = Renderer::new(device).ok_or("no se pudo preparar el compositor")?;
        Ok(Self {
            model,
            renderer,
            device: device.clone(),
            width,
            height,
            input: Vec::new(),
            output: Vec::new(),
            luma: Vec::new(),
            bgra: Vec::new(),
            masks: TexturePool::new(false),
            _apartment: apartment,
        })
    }

    /// Ancho y alto de la máscara (los de la entrada del modelo).
    pub fn size(&self) -> (u32, u32) {
        (self.width, self.height)
    }

    pub fn on_gpu(&self) -> bool {
        self.model.on_gpu()
    }

    /// La máscara de la persona en `frame` (0..=1 por punto, fila a fila, de
    /// `size()`) y la luma de la imagen en esa misma rejilla. La imagen se
    /// estira al tamaño del modelo: la máscara cubre el frame entero.
    pub fn segment(&mut self, frame: &Texture) -> Result<(&[f32], &[u8]), String> {
        let (w, h) = (self.width, self.height);
        let reduce = Draw {
            texture: Some(frame),
            rect: [0.0, 0.0, w as f32, h as f32],
            region: [0.0, 0.0, 1.0, 1.0],
            opacity: 1.0,
            ..Draw::default()
        };
        let small = self.renderer.render(w, h, &[reduce]).ok_or("no se pudo reducir el frame")?;
        let bgra = small.read_bgra().ok_or("no se pudo leer el frame reducido")?;
        let w = w as usize;
        if bgra.len() != w * h as usize * 4 {
            return Err("frame reducido de tamaño inesperado".into());
        }
        self.prepare(|x, y| {
            let at = (y * w + x) * 4;
            [bgra[at], bgra[at + 1], bgra[at + 2]]
        });
        self.evaluate()
    }

    /// Como `segment`, con un frame BGRA en memoria: se muestrea aquí (media de
    /// 2×2 píxeles por punto) en vez de subirlo entero a la GPU, que en 4K son
    /// 33 MB por frame.
    pub fn segment_bgra(&mut self, bgra: &[u8], width: usize, height: usize, stride: usize) -> Result<(&[f32], &[u8]), String> {
        if width < 2 || height < 2 || stride < width * 4 || bgra.len() < (height - 1) * stride + width * 4 {
            return Err("frame vacío o incompleto".into());
        }
        let (w, h) = (self.width as usize, self.height as usize);
        self.prepare(|x, y| {
            let fx = ((2 * x + 1) * width / (2 * w)).min(width - 2);
            let fy = ((2 * y + 1) * height / (2 * h)).min(height - 2);
            let (top, bottom) = (fy * stride + fx * 4, (fy + 1) * stride + fx * 4);
            // Empieza en 2 (medio paso) para redondear la media.
            let mut sum = [2u32; 3];
            for at in [top, top + 4, bottom, bottom + 4] {
                for (sum, &value) in sum.iter_mut().zip(&bgra[at..at + 3]) {
                    *sum += u32::from(value);
                }
            }
            sum.map(|sum| (sum / 4) as u8)
        });
        self.evaluate()
    }

    /// Rellena la entrada del modelo y la luma con el color (B, G, R) de cada punto.
    fn prepare(&mut self, color: impl Fn(usize, usize) -> [u8; 3]) {
        let (w, h) = (self.width as usize, self.height as usize);
        let plane = w * h;
        // Planos R, G y B en 0..=1, como se entrenó el modelo.
        self.input.resize(plane * 3, 0.0);
        self.luma.resize(plane, 0);
        for y in 0..h {
            for x in 0..w {
                let [b, g, r] = color(x, y);
                let i = y * w + x;
                self.input[i] = f32::from(r) / 255.0;
                self.input[plane + i] = f32::from(g) / 255.0;
                self.input[2 * plane + i] = f32::from(b) / 255.0;
                // Luma BT.709 en 8 bits.
                self.luma[i] = ((u32::from(r) * 54 + u32::from(g) * 183 + u32::from(b) * 19) >> 8) as u8;
            }
        }
    }

    fn evaluate(&mut self) -> Result<(&[f32], &[u8]), String> {
        let (w, h) = (self.width, self.height);
        self.model.run(&[1, 3, i64::from(h), i64::from(w)], &self.input, &mut self.output)?;
        let plane = (w * h) as usize;
        if self.output.len() != plane {
            return Err(format!("la máscara mide {} valores en vez de {plane}", self.output.len()));
        }
        Ok((&self.output, &self.luma))
    }

    /// Sube una máscara (0..=255 por punto, de `size()`) a una textura que el
    /// compositor usa como `Draw::person`.
    pub fn upload(&mut self, mask: &[u8]) -> Option<Arc<Texture>> {
        let (w, h) = (self.width, self.height);
        if mask.len() != (w * h) as usize {
            return None;
        }
        self.bgra.clear();
        self.bgra.extend(mask.iter().flat_map(|&v| [v, v, v, 255]));
        let texture = self.masks.next(&self.device, w, h)?;
        texture.write_bgra(&self.bgra, w as usize * 4).then_some(texture)
    }
}

/// El ONNX publicado declara la versión 10 del formato, que el Windows ML de
/// Windows 11 aún no acepta (llega a la 9). Lo único que añade la 10 son tipos
/// de 4 bits que este modelo no usa, así que se declara la 9.
fn model_bytes() -> Cow<'static, [u8]> {
    // El primer campo del archivo es `ir_version` (campo 1, varint).
    match MODEL {
        [0x08, 10, ..] => {
            let mut bytes = MODEL.to_vec();
            bytes[1] = 9;
            Cow::Owned(bytes)
        }
        _ => Cow::Borrowed(MODEL),
    }
}

/// WinRT iniciado en el hilo actual mientras exista. No se puede pasar a otro hilo.
struct Apartment {
    initialized: bool,
    _thread: PhantomData<*const ()>,
}

impl Apartment {
    fn enter() -> Self {
        // SAFETY: se empareja con `RoUninitialize` en `drop`, en este mismo hilo
        // (el tipo no es `Send`). Si ya estaba iniciado de otro modo, no se toca.
        let initialized = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
        Self { initialized, _thread: PhantomData }
    }
}

impl Drop for Apartment {
    fn drop(&mut self) {
        if self.initialized {
            // SAFETY: empareja el `RoInitialize` de `enter`; los objetos de WinRT
            // de este hilo ya se han soltado (es el último campo de su dueño).
            unsafe { RoUninitialize() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_bundled_model_declares_a_format_windows_reads() {
        assert_eq!(&MODEL[..2], &[0x08, 10], "si cambia el modelo, revisar `model_bytes`");
        assert_eq!(&model_bytes()[..2], &[0x08, 9]);
        assert_eq!(model_bytes().len(), MODEL.len());
    }

    /// Una imagen gris, sin nadie, no debe dar máscara, venga de la GPU o de
    /// memoria. Basta con que el modelo cargue y responda.
    #[test]
    fn segments_a_frame_on_this_machine() {
        let Some(device) = Device::shared() else { return };
        let mut segmenter = match PersonSegmenter::new(&device) {
            Ok(segmenter) => segmenter,
            Err(e) => {
                println!("sin Windows ML compatible: {e}");
                return;
            }
        };
        let (w, h) = segmenter.size();
        assert_eq!((w, h), (256, 144));
        let on_gpu = segmenter.on_gpu();
        let gray = Texture::from_bgra(&device, 1280, 720, &[90u8, 90, 90, 255].repeat(1280 * 720), 1280 * 4).unwrap();
        let (mask, luma) = segmenter.segment(&gray).unwrap();
        assert_eq!((mask.len(), luma.len()), (256 * 144, 256 * 144));
        assert!(luma.iter().all(|&l| l.abs_diff(90) <= 1), "luma del gris");
        let covered = mask.iter().filter(|&&m| m > 0.5).count();
        println!("en la GPU: {on_gpu}; {covered} puntos de «persona» en una imagen gris");
        assert!(covered < mask.len() / 20, "no hay nadie: {covered}");
        let from_gpu = mask.to_vec();

        // El mismo gris en memoria, con relleno al final de cada fila.
        let stride = 1283 * 4;
        let mut pixels = vec![0u8; stride * 720];
        for row in pixels.chunks_exact_mut(stride) {
            row[..1280 * 4].copy_from_slice(&[90u8, 90, 90, 255].repeat(1280));
        }
        let (mask, luma) = segmenter.segment_bgra(&pixels, 1280, 720, stride).unwrap();
        assert!(luma.iter().all(|&l| l.abs_diff(90) <= 1), "luma del gris en memoria");
        let worst = mask.iter().zip(&from_gpu).map(|(a, b)| (a - b).abs()).fold(0.0f32, f32::max);
        assert!(worst < 0.05, "la misma imagen da otra máscara: {worst}");
        let bytes: Vec<u8> = mask.iter().map(|m| (m * 255.0) as u8).collect();
        assert!(segmenter.segment_bgra(&pixels[..100], 1280, 720, stride).is_err(), "frame incompleto");
        let texture = segmenter.upload(&bytes).unwrap();
        assert_eq!((texture.width(), texture.height()), (256, 144));
    }
}
