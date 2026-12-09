//! Codificador AAC-LC (Media Foundation). Pendiente: crear uno falla.

/// `E_NOTIMPL`: lo que devuelve `new` hasta que exista el codificador.
const NOT_IMPLEMENTED: i32 = 0x8000_4001_u32 as i32;

pub struct AacEncoder {
    never: std::convert::Infallible,
}

impl AacEncoder {
    /// `frames_per_packet` es el tamaño de bloque de `encode` (1024 en AAC-LC).
    /// El error es el `HRESULT` de Media Foundation.
    pub fn new(
        _sample_rate: u32,
        _output_rate: u32,
        _channels: u32,
        _frames_per_packet: u32,
        _bitrate_bps: u32,
    ) -> Result<Self, i32> {
        Err(NOT_IMPLEMENTED)
    }

    /// Frames de retardo del codificador.
    pub fn leading_frames(&self) -> u32 {
        match self.never {}
    }

    /// Codifica exactamente un bloque (`frames_per_packet` frames intercalados).
    /// Devuelve el paquete AAC crudo, o `None` si el codificador aún lo retiene.
    pub fn encode(&mut self, _pcm: &[f32]) -> Result<Option<&[u8]>, i32> {
        match self.never {}
    }

    /// Descarta lo que retiene el codificador (tras una discontinuidad).
    pub fn reset(&mut self) {
        match self.never {}
    }
}
