//! Frames de vídeo compartibles entre hilos.
//!
//! Un frame vive en la GPU (lo que entregan la captura y el compositor: una
//! textura BGRA) o en memoria principal (lo que se lee o se genera en la CPU).
//! `to_memory` trae a memoria uno de la GPU cuando hace falta leerlo.

use crate::d3d::Texture;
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
struct Memory {
    width: usize,
    height: usize,
    format: PixelFormat,
    matrix: ColorMatrix,
    /// Los planos seguidos, cada fila sin relleno.
    data: Vec<u8>,
}

impl Memory {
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

#[derive(Clone, Debug)]
enum Storage {
    Memory(Arc<Memory>),
    Gpu(Arc<Texture>),
}

/// Frame inmutable con conteo de referencias.
#[derive(Clone, Debug)]
pub struct PixelBuffer(Storage);

/// Dos `PixelBuffer` son iguales si son el mismo frame (no si se parecen).
impl PartialEq for PixelBuffer {
    fn eq(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Storage::Memory(a), Storage::Memory(b)) => Arc::ptr_eq(a, b),
            (Storage::Gpu(a), Storage::Gpu(b)) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

impl Eq for PixelBuffer {}

impl From<Arc<Texture>> for PixelBuffer {
    fn from(texture: Arc<Texture>) -> Self {
        Self(Storage::Gpu(texture))
    }
}

/// Plano de un frame: `data` cubre `stride * height` bytes.
pub struct Plane<'a> {
    pub data: &'a [u8],
    pub stride: usize,
    pub width: usize,
    pub height: usize,
}

impl PixelBuffer {
    pub fn width(&self) -> usize {
        match &self.0 {
            Storage::Memory(memory) => memory.width,
            Storage::Gpu(texture) => texture.width() as usize,
        }
    }

    pub fn height(&self) -> usize {
        match &self.0 {
            Storage::Memory(memory) => memory.height,
            Storage::Gpu(texture) => texture.height() as usize,
        }
    }

    pub fn format(&self) -> PixelFormat {
        match &self.0 {
            Storage::Memory(memory) => memory.format,
            Storage::Gpu(_) => PixelFormat::Bgra,
        }
    }

    pub fn is_planar(&self) -> bool {
        self.format() == PixelFormat::Nv12
    }

    pub fn is_bt601(&self) -> bool {
        matches!(&self.0, Storage::Memory(memory) if memory.matrix == ColorMatrix::Bt601)
    }

    /// La textura, si el frame vive en la GPU.
    pub fn texture(&self) -> Option<&Arc<Texture>> {
        match &self.0 {
            Storage::Gpu(texture) => Some(texture),
            Storage::Memory(_) => None,
        }
    }

    /// El plano `index`, si el frame vive en memoria (ver `to_memory`).
    pub fn plane(&self, index: usize) -> Option<Plane<'_>> {
        let Storage::Memory(memory) = &self.0 else { return None };
        let (offset, stride, width, height) = memory.plane(index)?;
        Some(Plane { data: memory.data.get(offset..offset + stride * height)?, stride, width, height })
    }

    /// El mismo frame en memoria principal. Uno de la GPU se copia (cuesta
    /// unos milisegundos en 1080p); uno de memoria se devuelve tal cual.
    pub fn to_memory(&self) -> Option<PixelBuffer> {
        let Storage::Gpu(texture) = &self.0 else { return Some(self.clone()) };
        let data = texture.read_bgra()?;
        Some(Self(Storage::Memory(Arc::new(Memory {
            width: texture.width() as usize,
            height: texture.height() as usize,
            format: PixelFormat::Bgra,
            matrix: ColorMatrix::Bt709,
            data,
        }))))
    }

    /// Los bytes del frame, si vive en memoria y nadie más lo retiene.
    pub fn into_bytes(self) -> Option<Vec<u8>> {
        let Storage::Memory(memory) = self.0 else { return None };
        Arc::try_unwrap(memory).ok().map(|memory| memory.data)
    }
}

/// Frame recién creado en memoria, todavía con una sola referencia: se rellena
/// y se convierte en `PixelBuffer` para publicarlo.
pub struct PixelBufferMut(Memory);

impl PixelBufferMut {
    /// Frame a cero. `None` si alguna dimensión es cero o el tamaño no cabe.
    pub fn new(width: u32, height: u32, format: PixelFormat, matrix: ColorMatrix) -> Option<Self> {
        let (width, height) = (width as usize, height as usize);
        if width == 0 || height == 0 || width.checked_mul(height)?.checked_mul(4)? > isize::MAX as usize {
            return None;
        }
        Some(Self(Memory { width, height, format, matrix, data: vec![0; data_len(width, height, format)] }))
    }

    /// El plano `index` para escribir y sus bytes por fila.
    pub fn plane_mut(&mut self, index: usize) -> Option<(&mut [u8], usize)> {
        let (offset, stride, _, height) = self.0.plane(index)?;
        Some((self.0.data.get_mut(offset..offset + stride * height)?, stride))
    }

    pub fn finish(self) -> PixelBuffer {
        PixelBuffer(Storage::Memory(Arc::new(self.0)))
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

    #[test]
    fn gpu_frames_come_back_to_memory() {
        let Some(device) = crate::d3d::Device::shared() else { return };
        let texture = Texture::from_bgra(&device, 2, 1, &[1, 2, 3, 255, 4, 5, 6, 255], 8).unwrap();
        let frame = PixelBuffer::from(Arc::new(texture));
        assert!(frame.plane(0).is_none() && frame.texture().is_some());
        let memory = frame.to_memory().unwrap();
        assert_eq!(memory.plane(0).unwrap().data, &[1, 2, 3, 255, 4, 5, 6, 255]);
        assert_eq!(memory.into_bytes().unwrap().len(), 8);
    }
}
