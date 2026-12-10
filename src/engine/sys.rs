//! Utilidades comunes sobre los frames de vídeo.

pub use platform::frame::PixelBuffer;

/// Pantallas conectadas y su identificador estable.
pub use platform::display::{active_displays, display_uuid};

/// Rejilla común de presentación. Calcula cada límite desde el origen para que
/// 60 fotogramas duren exactamente un segundo, también tras horas de emisión.
pub fn video_ticks(at: std::time::Instant, fps: u32) -> (u64, std::time::Instant, std::time::Instant) {
    use std::sync::OnceLock;
    use std::time::{Duration, Instant};
    static ORIGIN: OnceLock<Instant> = OnceLock::new();
    let origin = *ORIGIN.get_or_init(|| at);
    let fps = u128::from(fps.max(1));
    let index = at.saturating_duration_since(origin).as_nanos() * fps / 1_000_000_000;
    let boundary = |i: u128| origin + Duration::from_nanos((i * 1_000_000_000).div_ceil(fps) as u64);
    (index as u64, boundary(index), boundary(index + 1))
}

/// Tiempo monotónico en nanosegundos.
pub fn now_ns() -> u64 {
    use std::sync::OnceLock;
    use std::time::Instant;
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_nanos() as u64
}

/// ¿La imagen es negra (o casi)? Muestrea una rejilla de 48×27 puntos del plano
/// de luma (NV12) o de los colores (BGRA): barato, sólo para avisos.
pub fn is_black(frame: &PixelBuffer) -> bool {
    let planar = frame.is_planar();
    if !planar && frame.format() != platform::frame::PixelFormat::Bgra {
        return false;
    }
    let Some(plane) = frame.plane(0) else { return false };
    grid_is_black(plane.data, plane.stride, frame.width(), frame.height(), planar)
}

/// La rejilla de `is_black` sobre el primer plano de un frame de `w`×`h`:
/// luma si es `planar`, B-G-R-A si no.
fn grid_is_black(data: &[u8], stride: usize, w: usize, h: usize, planar: bool) -> bool {
    if w == 0 || h == 0 {
        return false;
    }
    let bytes_per_pixel = if planar { 1 } else { 4 };
    for gy in 0..27 {
        let y = (gy * 2 + 1) * h / 54;
        for gx in 0..48 {
            let x = (gx * 2 + 1) * w / 96;
            let at = y * stride + x * bytes_per_pixel;
            let value = if planar { data.get(at).copied() } else { data.get(at..at + 3).map(|px| px[0].max(px[1]).max(px[2])) };
            let Some(value) = value else { return false };
            // Negro en rango vídeo es 16; se deja margen para el ruido.
            if value > 30 {
                return false;
            }
        }
    }
    true
}

/// Frames en blanco para las pruebas.
#[cfg(test)]
pub mod test_frame {
    use super::PixelBuffer;

    pub fn bgra(width: u32, height: u32) -> PixelBuffer {
        blank(width, height, platform::frame::PixelFormat::Bgra)
    }

    pub fn nv12(width: u32, height: u32) -> PixelBuffer {
        blank(width, height, platform::frame::PixelFormat::Nv12)
    }

    fn blank(width: u32, height: u32, format: platform::frame::PixelFormat) -> PixelBuffer {
        use platform::frame::{ColorMatrix, PixelBufferMut};
        PixelBufferMut::new(width, height, format, ColorMatrix::Bt709).unwrap().finish()
    }
}
