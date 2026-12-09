//! Codificador AAC-LC (el de Media Foundation, incluido en Windows).
//!
//! Sólo codifica a la frecuencia de entrada y a 96, 128, 160 o 192 kbps: otra
//! frecuencia de salida se consigue remuestreando antes, y el bitrate pedido se
//! ajusta al más cercano de los que admite.

use std::collections::VecDeque;
use std::mem::ManuallyDrop;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::core::HRESULT;

/// `E_FAIL`: Media Foundation no arranca o falta algo que no da su propio error.
const FAILED: i32 = 0x8000_4005_u32 as i32;
/// `E_INVALIDARG`.
const INVALID: i32 = 0x8007_0057_u32 as i32;

/// Bitrates (bps) que admite el codificador para mono y estéreo.
const BITRATES: [u32; 4] = [96_000, 128_000, 160_000, 192_000];
/// Frames por paquete AAC-LC, y también los que retiene el codificador.
const PACKET_FRAMES: u32 = 1024;

pub struct AacEncoder {
    transform: IMFTransform,
    channels: usize,
    frames: usize,
    rate: u32,
    resampler: Option<Resampler>,
    /// El bloque en curso, ya remuestreado.
    resampled: Vec<f32>,
    /// Frames entregados al codificador (reloj de sus muestras).
    fed: u64,
    /// Paquetes ya codificados que aún no se han devuelto.
    queue: VecDeque<Vec<u8>>,
    current: Vec<u8>,
}

// SAFETY: el codificador AAC de Media Foundation es de hilo libre y aquí sólo
// se usa con `&mut self`, así que nunca desde dos hilos a la vez.
unsafe impl Send for AacEncoder {}

fn code(e: windows::core::Error) -> i32 {
    e.code().0
}

impl AacEncoder {
    /// `frames_per_packet` es el tamaño de bloque de `encode` (1024 en AAC-LC).
    /// Si `output_rate` no es `sample_rate`, se remuestrea antes de codificar.
    /// El error es el `HRESULT` de Media Foundation.
    pub fn new(
        sample_rate: u32,
        output_rate: u32,
        channels: u32,
        frames_per_packet: u32,
        bitrate_bps: u32,
    ) -> Result<Self, i32> {
        if !matches!(channels, 1 | 2) || !matches!(output_rate, 44_100 | 48_000) || sample_rate == 0 || frames_per_packet == 0 {
            return Err(INVALID);
        }
        if !crate::mf::startup() {
            return Err(FAILED);
        }
        let bitrate = BITRATES.into_iter().min_by_key(|b| b.abs_diff(bitrate_bps)).unwrap_or(BITRATES[2]);
        // SAFETY: llamadas COM con punteros a valores locales que viven durante cada una.
        let transform = unsafe { Self::open(output_rate, channels, bitrate) }.map_err(code)?;
        Ok(Self {
            transform,
            channels: channels as usize,
            frames: frames_per_packet as usize,
            rate: output_rate,
            resampler: (sample_rate != output_rate).then(|| Resampler::new(sample_rate, output_rate, channels as usize)),
            resampled: Vec::new(),
            fed: 0,
            queue: VecDeque::new(),
            current: Vec::new(),
        })
    }

    unsafe fn open(rate: u32, channels: u32, bitrate: u32) -> windows::core::Result<IMFTransform> {
        // SAFETY: COM y Media Foundation están iniciados (lo garantiza quien llama) y los tipos de medio son
        // locales.
        unsafe {
            let transform: IMFTransform = CoCreateInstance(&AACMFTEncoder, None, CLSCTX_INPROC_SERVER)?;
            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            input.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
            input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
            input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, channels * 2)?;
            input.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, rate * channels * 2)?;
            input.SetUINT32(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
            transform.SetInputType(0, &input, 0)?;

            let output = MFCreateMediaType()?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            output.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            output.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, rate)?;
            output.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
            output.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bitrate / 8)?;
            // AAC crudo (sin ADTS) y perfil AAC-LC.
            output.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?;
            output.SetUINT32(&MF_MT_AAC_AUDIO_PROFILE_LEVEL_INDICATION, 0x29)?;
            transform.SetOutputType(0, &output, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(transform)
        }
    }

    /// Frames de retardo del codificador.
    pub fn leading_frames(&self) -> u32 {
        PACKET_FRAMES + self.resampler.as_ref().map_or(0, Resampler::delay)
    }

    /// Codifica exactamente un bloque (`frames_per_packet` frames intercalados).
    /// Devuelve el paquete AAC crudo, o `None` si el codificador aún lo retiene.
    pub fn encode(&mut self, pcm: &[f32]) -> Result<Option<&[u8]>, i32> {
        if pcm.len() != self.frames * self.channels {
            return Err(INVALID);
        }
        let mut resampled = std::mem::take(&mut self.resampled);
        let samples: &[f32] = match &mut self.resampler {
            Some(resampler) => {
                resampled.clear();
                resampler.process(pcm, &mut resampled);
                &resampled
            }
            None => pcm,
        };
        let fed = if samples.is_empty() {
            Ok(())
        } else {
            // SAFETY: el búfer se crea con el tamaño de `samples` en 16 bits y
            // sólo se escribe mientras está bloqueado.
            unsafe { self.feed(samples) }
        };
        self.fed += (samples.len() / self.channels) as u64;
        self.resampled = resampled;
        fed.map_err(code)?;
        // SAFETY: interfaz válida; `drain` gestiona sus propios búferes.
        unsafe { self.drain() }.map_err(code)?;
        Ok(match self.queue.pop_front() {
            Some(packet) => {
                self.current = packet;
                Some(&self.current)
            }
            None => None,
        })
    }

    unsafe fn feed(&mut self, samples: &[f32]) -> windows::core::Result<()> {
        let bytes = samples.len() * 2;
        let frames = (samples.len() / self.channels) as i64;
        let ticks = |frames: i64| frames * 10_000_000 / i64::from(self.rate);
        // SAFETY: el búfer mide 2 bytes por muestra y, mientras está bloqueado, se escriben exactamente
        // `samples.len()` valores de 16 bits.
        unsafe {
            let buffer = MFCreateMemoryBuffer(bytes as u32)?;
            let mut data = std::ptr::null_mut();
            buffer.Lock(&mut data, None, None)?;
            for (i, sample) in samples.iter().enumerate() {
                let value = (sample.clamp(-1.0, 1.0) * 32767.0).round() as i16;
                data.add(i * 2).cast::<i16>().write_unaligned(value);
            }
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(ticks(self.fed as i64))?;
            sample.SetSampleDuration(ticks(frames))?;
            self.transform.ProcessInput(0, &sample, 0)
        }
    }

    /// Pasa a `queue` todos los paquetes que el codificador tenga listos.
    unsafe fn drain(&mut self) -> windows::core::Result<()> {
        // SAFETY: la salida es un local cuya muestra se recupera (`ManuallyDrop::take`) antes de soltarlo.
        // Mientras `buffer` está bloqueado, `data` apunta a `len` bytes válidos.
        unsafe {
            loop {
                let info = self.transform.GetOutputStreamInfo(0)?;
                let sample = MFCreateSample()?;
                sample.AddBuffer(&MFCreateMemoryBuffer(info.cbSize.max(4096))?)?;
                let mut output = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(Some(sample)),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let result = self.transform.ProcessOutput(0, &mut output, &mut status);
                let sample = ManuallyDrop::take(&mut output[0].pSample);
                drop(ManuallyDrop::take(&mut output[0].pEvents));
                match result {
                    Ok(()) => {}
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    Err(e) => return Err(e),
                }
                let Some(sample) = sample else { continue };
                let buffer = sample.ConvertToContiguousBuffer()?;
                let mut data = std::ptr::null_mut();
                let mut len = 0u32;
                buffer.Lock(&mut data, None, Some(&mut len))?;
                if !data.is_null() && len > 0 {
                    // Mientras está bloqueado, `data` apunta a `len` bytes válidos.
                    self.queue.push_back(std::slice::from_raw_parts(data, len as usize).to_vec());
                }
                let _ = buffer.Unlock();
            }
        }
    }

    /// Descarta lo que retiene el codificador (tras una discontinuidad).
    pub fn reset(&mut self) {
        // SAFETY: interfaz válida; vaciar no tiene más argumentos.
        let flushed: Result<(), HRESULT> =
            unsafe { self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0) }.map_err(|e| e.code());
        if let Err(e) = flushed {
            log::warn!("El codificador AAC no se pudo vaciar: {e:?}");
        }
        self.queue.clear();
        if let Some(resampler) = &mut self.resampler {
            resampler.reset();
        }
    }
}

/// Muestras a cada lado del punto que se interpola.
const HALF_TAPS: usize = 12;

/// Cambio de frecuencia por interpolación con un seno cardinal enventanado.
struct Resampler {
    channels: usize,
    /// Frames de entrada que avanza cada frame de salida.
    step: f64,
    /// Corte del filtro respecto a la frecuencia de Nyquist de la entrada.
    cutoff: f64,
    /// Entrada aún necesaria (intercalada): el final del bloque anterior y lo nuevo.
    input: Vec<f32>,
    /// Posición del siguiente frame de salida, en frames desde el inicio de `input`.
    position: f64,
    delay: u32,
}

impl Resampler {
    fn new(from: u32, to: u32, channels: usize) -> Self {
        let step = f64::from(from) / f64::from(to);
        let mut resampler = Self {
            channels,
            step,
            // Al bajar de frecuencia se filtra lo que la salida no puede representar.
            cutoff: (1.0 / step).min(1.0) * 0.94,
            input: Vec::new(),
            position: 0.0,
            delay: (HALF_TAPS as f64 / step).ceil() as u32,
        };
        resampler.reset();
        resampler
    }

    /// Frames de retardo, a la frecuencia de salida.
    fn delay(&self) -> u32 {
        self.delay
    }

    fn reset(&mut self) {
        self.input.clear();
        self.input.resize(HALF_TAPS * self.channels, 0.0);
        self.position = 0.0;
    }

    /// Añade a `out` los frames de salida que se pueden calcular con `pcm`.
    fn process(&mut self, pcm: &[f32], out: &mut Vec<f32>) {
        self.input.extend_from_slice(pcm);
        let frames = self.input.len() / self.channels;
        // Cada salida usa `HALF_TAPS` frames a cada lado de su posición.
        while self.position as usize + 2 * HALF_TAPS < frames {
            let first = self.position as usize;
            let fraction = self.position - first as f64;
            let mut sum = [0.0f64; 2];
            let mut weight = 0.0;
            for tap in 0..2 * HALF_TAPS {
                // Distancia (en frames de entrada) al punto, centrado en `first + HALF_TAPS`.
                let distance = tap as f64 - HALF_TAPS as f64 - fraction;
                let x = std::f64::consts::PI * distance * self.cutoff;
                let sinc = if x.abs() < 1e-9 { 1.0 } else { x.sin() / x };
                let window = 0.5 * (1.0 + (std::f64::consts::PI * distance / HALF_TAPS as f64).cos());
                let w = sinc * window;
                weight += w;
                let at = (first + tap) * self.channels;
                for (channel, total) in sum.iter_mut().enumerate().take(self.channels) {
                    *total += w * f64::from(self.input[at + channel]);
                }
            }
            out.extend(sum.iter().take(self.channels).map(|total| (total / weight) as f32));
            self.position += self.step;
        }
        // Se conserva sólo lo que aún hace falta.
        let done = (self.position as usize).min(frames);
        self.input.drain(..done * self.channels);
        self.position -= done as f64;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resampler_keeps_level_and_length() {
        let mut resampler = Resampler::new(48_000, 44_100, 2);
        let mut out = Vec::new();
        // Un tono de 1 kHz a 48 kHz durante un segundo, en bloques de 1024 frames.
        let tone: Vec<f32> = (0..48_000)
            .flat_map(|i| {
                let v = (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / 48_000.0).sin() * 0.5;
                [v, v]
            })
            .collect();
        for block in tone.chunks(2048) {
            resampler.process(block, &mut out);
        }
        let frames = out.len() / 2;
        assert!((44_050..=44_100).contains(&frames), "{frames} frames");
        let peak = out[2000..].iter().fold(0.0f32, |m, v| m.max(v.abs()));
        assert!((0.48..0.52).contains(&peak), "pico {peak}");
    }

    #[test]
    fn encodes_aac_at_both_rates() {
        for rate in [48_000, 44_100] {
            let mut encoder = AacEncoder::new(48_000, rate, 2, 1024, 160_000).expect("codificador AAC");
            let (mut packets, mut bytes) = (0, 0);
            for block in 0..100 {
                let pcm: Vec<f32> = (0..1024)
                    .flat_map(|i| {
                        let t = (block * 1024 + i) as f32 / 48_000.0;
                        let v = (2.0 * std::f32::consts::PI * 440.0 * t).sin() * 0.4;
                        [v, v]
                    })
                    .collect();
                if let Some(packet) = encoder.encode(&pcm).unwrap() {
                    packets += 1;
                    bytes += packet.len();
                }
            }
            // A 44,1 kHz salen 1024 frames por cada ~1115 de entrada.
            let expected = 100 * rate / 48_000;
            assert!(packets + 3 >= expected && packets <= expected, "{rate} Hz: {packets} paquetes");
            assert!(bytes / packets as usize > 100, "{rate} Hz: paquetes vacíos");
            encoder.reset();
            assert!(encoder.encode(&vec![0.0; 2048]).is_ok());
        }
    }
}
