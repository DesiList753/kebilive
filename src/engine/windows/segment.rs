//! Quitar el fondo de la cámara sin croma en Windows: el modelo de personas de
//! MediaPipe, en Windows ML y en la tarjeta gráfica, calcula una máscara para
//! cada frame nuevo, que se suaviza en el tiempo donde la imagen está quieta.
//! Sólo hay hilo (y consumo) mientras alguna fuente visible lo pide.

use crate::engine::capture::{FrameSlot, MaskedSlot};
use crate::engine::sys::PixelBuffer;
use platform::d3d::Device;
use platform::frame::PixelFormat;
use platform::segment::PersonSegmenter;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

pub struct Segmenter {
    pub output: Arc<MaskedSlot>,
    /// Calidad «rápida» (menos CPU) en vez de «equilibrada». En Windows hay un
    /// solo modelo, ligero, así que da igual.
    pub fast: bool,
    stop: Arc<AtomicBool>,
}

impl Segmenter {
    /// `active`: si alguien usa los frames. Mientras no (ventana oculta y sin
    /// emisión ni grabación) no se calcula la máscara, que es lo caro.
    pub fn start(input: Arc<FrameSlot>, fast: bool, active: Arc<AtomicBool>) -> Self {
        let output = Arc::new(MaskedSlot::default());
        let stop = Arc::new(AtomicBool::new(false));
        let (out, flag) = (output.clone(), stop.clone());
        if let Err(e) = std::thread::Builder::new()
            .name("midulive-segment".into())
            .spawn(move || {
                platform::process::set_thread_qos(platform::process::ThreadQos::UserInitiated);
                run(input, out, flag, active)
            })
        {
            log::warn!("No se pudo iniciar la segmentación: {e}");
        }
        Self { output, fast, stop }
    }
}

impl Drop for Segmenter {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
    }
}

fn run(input: Arc<FrameSlot>, output: Arc<MaskedSlot>, stop: Arc<AtomicBool>, active: Arc<AtomicBool>) {
    let Some(device) = Device::shared() else {
        log::warn!("Sin Direct3D no se puede quitar el fondo");
        return;
    };
    // Se crea y se usa sólo en este hilo. Si este Windows no tiene un Windows ML
    // que entienda el modelo, la cámara se sigue viendo entera.
    let mut segmenter = match PersonSegmenter::new(&device) {
        Ok(segmenter) => segmenter,
        Err(e) => {
            log::warn!("Este Windows no puede quitar el fondo de la cámara (hace falta Windows 11 al día): {e}");
            return;
        }
    };
    log::info!("Quitar el fondo: Windows ML en la {}", if segmenter.on_gpu() { "GPU" } else { "CPU" });
    let mut matte = Matte::default();
    let mut generation = 0u64;
    let mut warned = false;
    while !stop.load(Ordering::Relaxed) {
        let Some((frame, next)) = input.wait_newer(generation, Duration::from_millis(200)) else { continue };
        generation = next;
        if !active.load(Ordering::Relaxed) {
            continue;
        }
        match person_of(&mut segmenter, &mut matte, &frame) {
            Ok(mask) => output.publish(frame, mask),
            Err(error) => {
                if !warned {
                    warned = true;
                    log::warn!("No se pudo recortar a la persona: {error}");
                }
            }
        }
    }
}

/// La máscara suavizada de la persona en `frame`, como textura para el compositor.
fn person_of(segmenter: &mut PersonSegmenter, matte: &mut Matte, frame: &PixelBuffer) -> Result<PixelBuffer, String> {
    let (mask, luma) = match frame.texture() {
        Some(texture) => segmenter.segment(texture)?,
        // En memoria (cámaras que no entregan en la GPU): se muestrea sin subirlo.
        None if frame.format() == PixelFormat::Bgra => {
            let plane = frame.plane(0).ok_or("frame sin datos")?;
            segmenter.segment_bgra(plane.data, plane.width, plane.height, plane.stride)?
        }
        None => return Err("formato de la cámara sin soporte".into()),
    };
    let mask = matte.update(mask, luma);
    segmenter.upload(mask).map(PixelBuffer::from).ok_or_else(|| "no se pudo subir la máscara".into())
}

/// Peso de la máscara nueva donde la imagen está quieta: el modelo duda frame a
/// frame en lo ambiguo (el micro, un objeto con cara) y eso se ve como parpadeo.
const STILL_WEIGHT: f32 = 0.2;
/// Diferencia de luma (0-255) que se considera ruido del sensor…
const LUMA_NOISE: f32 = 6.0;
/// …y a partir de la que es movimiento real: ahí manda la máscara nueva, sin estela.
const LUMA_MOTION: f32 = 30.0;

/// Suavizado temporal de la máscara, a su resolución (256×144).
#[derive(Default)]
struct Matte {
    /// Máscara suavizada (0..1).
    value: Vec<f32>,
    /// Luma del frame anterior, en la rejilla de la máscara.
    luma: Vec<u8>,
    /// `value` en 8 bits, para subirla.
    bytes: Vec<u8>,
}

impl Matte {
    /// Mezcla la máscara nueva (0..1) con la acumulada según cuánto cambia la
    /// imagen y la devuelve en 8 bits.
    fn update(&mut self, mask: &[f32], luma: &[u8]) -> &[u8] {
        if self.value.len() != mask.len() || self.luma.len() != luma.len() {
            // Primer frame (o cambio de tamaño): sin historia que suavizar.
            self.value = mask.iter().map(|m| m.clamp(0.0, 1.0)).collect();
            self.luma = luma.to_vec();
        } else {
            smooth(&mut self.value, &mut self.luma, mask, luma);
        }
        self.bytes.clear();
        self.bytes.extend(self.value.iter().map(|v| (v.clamp(0.0, 1.0) * 255.0 + 0.5) as u8));
        &self.bytes
    }
}

/// Mezcla la máscara nueva con la acumulada: mucho donde la imagen está quieta
/// (quita el parpadeo) y nada donde se mueve (sin estela).
fn smooth(value: &mut [f32], prev_luma: &mut [u8], mask: &[f32], luma: &[u8]) {
    for (((value, prev), &mask), &luma) in value.iter_mut().zip(prev_luma.iter_mut()).zip(mask).zip(luma) {
        let delta = luma.abs_diff(*prev) as f32;
        *prev = luma;
        let motion = ((delta - LUMA_NOISE) / (LUMA_MOTION - LUMA_NOISE)).clamp(0.0, 1.0);
        let weight = STILL_WEIGHT + (1.0 - STILL_WEIGHT) * motion;
        *value += (mask.clamp(0.0, 1.0) - *value) * weight;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// El micro aparece y desaparece en frames alternos con la imagen quieta.
    #[test]
    fn still_flicker_settles_instead_of_blinking() {
        let (mut value, mut luma) = (vec![1.0], vec![100]);
        let mut seen = Vec::new();
        for i in 0..40 {
            let mask = if i % 2 == 0 { 0.0 } else { 1.0 };
            smooth(&mut value, &mut luma, &[mask], &[102]);
            seen.push(value[0]);
        }
        let tail = &seen[20..];
        let (lo, hi) = tail.iter().fold((1.0f32, 0.0f32), |(lo, hi), &v| (lo.min(v), hi.max(v)));
        assert!(hi - lo < 0.25, "oscila entre {lo} y {hi}");
    }

    #[test]
    fn motion_follows_the_new_mask_at_once() {
        let (mut value, mut luma) = (vec![1.0], vec![40]);
        smooth(&mut value, &mut luma, &[0.0], &[160]);
        assert!(value[0] < 0.01, "estela: {}", value[0]);
        assert_eq!(luma[0], 160);
    }

    #[test]
    fn sensor_noise_counts_as_still() {
        let (mut value, mut luma) = (vec![0.0], vec![50]);
        smooth(&mut value, &mut luma, &[1.0], &[54]);
        assert!((value[0] - STILL_WEIGHT).abs() < 1e-6);
    }

    #[test]
    fn the_first_mask_is_taken_as_is() {
        let mut matte = Matte::default();
        assert_eq!(matte.update(&[0.0, 0.5, 1.0, 1.7], &[10, 20, 30, 40]), &[0, 128, 255, 255]);
        // Imagen quieta: la máscara nueva sólo pesa `STILL_WEIGHT`.
        assert_eq!(matte.update(&[1.0, 0.5, 0.0, 1.0], &[10, 20, 30, 40]), &[51, 128, 204, 255]);
    }
}
