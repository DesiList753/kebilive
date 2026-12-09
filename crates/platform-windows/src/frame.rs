//! Frames de vídeo compartibles entre hilos.
//!
//! De momento viven en memoria principal. Cuando el compositor pase a
//! Direct3D 11 envolverán una textura compartida (captura, composición y
//! codificación sin pasar por la CPU, como los `IOSurface` en macOS); la API
//! de lectura por planos se mantiene.

use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PixelFormat {
    /// 8 bits por canal, B-G-R-A, alfa premultiplicado.
    Bgra,
    /// Luma a resolución completa y croma entrelazado a la mitad (rango vídeo).
    Nv12,
    /// Un canal de 8 bits (máscaras).
    R8,
}

impl PixelFormat {
    /// Planos del formato: (bytes por píxel, divisor de ancho y alto).
    fn planes(self) -> &'static [(usize, usize)] {
        match self {
            PixelFormat::Bgra => &[(4, 1)],
            PixelFormat::Nv12 => &[(1, 1), (2, 2)],
            PixelFormat::R8 => &[(1, 1)],
        }
    }
}

/// Matriz YCbCr con la que se interpreta un frame NV12.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ColorMatrix {
    Bt601,
    #[default]
    Bt709,
}

#[derive(Debug)]
struct Inner {
    width: usize,
    height: usize,
    format: PixelFormat,
    matrix: ColorMatrix,
    /// Los planos seguidos, cada fila sin relleno.
    data: Vec<u8>,
}

impl Inner {
    /// Geometría del plano `index`: (desplazamiento, bytes por fila, ancho, alto).
    fn plane(&self, index: usize) -> Option<(usize, usize, usize, usize)> {
        let mut offset = 0;
        for (i, &(bytes, div)) in self.format.planes().iter().enumerate() {
            let (w, h) = (self.width.div_ceil(div), self.height.div_ceil(div));
            if i == index {
                return Some((offset, w * bytes, w, h));
            }
            offset += w * bytes * h;
        }
        None
    }
}

fn data_len(width: usize, height: usize, format: PixelFormat) -> usize {
    format.planes().iter().map(|&(bytes, div)| width.div_ceil(div) * bytes * height.div_ceil(div)).sum()
}

/// Frame inmutable con conteo de referencias.
#[derive(Clone, Debug)]
pub struct PixelBuffer(Arc<Inner>);

impl PartialEq for PixelBuffer {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for PixelBuffer {}

/// Plano de un frame: `data` cubre `stride * height` bytes.
pub struct Plane<'a> {
    pub data: &'a [u8],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

impl PixelBuffer {
    pub fn width(&self) -> usize {
        self.0.width
    }

    pub fn height(&self) -> usize {
        self.0.height
    }

    pub fn format(&self) -> PixelFormat {
        self.0.format
    }

    pub fn is_planar(&self) -> bool {
        self.0.format == PixelFormat::Nv12
    }

    pub fn is_bt601(&self) -> bool {
        self.0.matrix == ColorMatrix::Bt601
    }

    pub fn plane(&self, index: usize) -> Option<Plane<'_>> {
        let (offset, stride, width, height) = self.0.plane(index)?;
        Some(Plane { data: self.0.data.get(offset..offset + stride * height)?, stride, width, height })
    }
}

/// Frame recién creado, todavía con una sola referencia: se rellena y se
/// convierte en `PixelBuffer` para publicarlo.
pub struct PixelBufferMut(Inner);

impl PixelBufferMut {
    /// Frame a cero. `None` si alguna dimensión es cero o el tamaño no cabe.
    pub fn new(width: u32, height: u32, format: PixelFormat, matrix: ColorMatrix) -> Option<Self> {
        let (width, height) = (width as usize, height as usize);
        if width == 0 || height == 0 || width.checked_mul(height)?.checked_mul(4)? > isize::MAX as usize {
            return None;
        }
        Some(Self(Inner { width, height, format, matrix, data: vec![0; data_len(width, height, format)] }))
    }

    /// El plano `index` para escribir y sus bytes por fila.
    pub fn plane_mut(&mut self, index: usize) -> Option<(&mut [u8], usize)> {
        let (offset, stride, _, height) = self.0.plane(index)?;
        Some((self.0.data.get_mut(offset..offset + stride * height)?, stride))
    }

    pub fn finish(self) -> PixelBuffer {
        PixelBuffer(Arc::new(self.0))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nv12_planes_cover_odd_sizes() {
        let mut frame = PixelBufferMut::new(5, 3, PixelFormat::Nv12, ColorMatrix::Bt709).unwrap();
        let (luma, stride) = frame.plane_mut(0).unwrap();
        assert_eq!((luma.len(), stride), (15, 5));
        let (chroma, stride) = frame.plane_mut(1).unwrap();
        assert_eq!((chroma.len(), stride), (12, 6));
        chroma[11] = 7;
        assert!(frame.plane_mut(2).is_none());
        let frame = frame.finish();
        let chroma = frame.plane(1).unwrap();
        assert_eq!((chroma.width, chroma.height, chroma.data[11]), (3, 2, 7));
    }

    #[test]
    fn rejects_empty_frames() {
        assert!(PixelBufferMut::new(0, 4, PixelFormat::Bgra, ColorMatrix::Bt709).is_none());
    }
}
