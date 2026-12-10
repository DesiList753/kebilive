//! Captura de audio con WASAPI: micrófonos y lo que suena por los altavoces
//! (el dispositivo de salida predeterminado, en bucle).
//!
//! Cada captura vive en su hilo y entrega float32 intercalado. Se pide a
//! Windows estéreo a 48 kHz (lo convierte él); si el dispositivo no lo admite,
//! llega en su formato de mezcla y quien lo recibe adapta frecuencia y canales.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::thread::JoinHandle;
use std::time::Duration;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::core::{GUID, PCWSTR, PWSTR};

/// Subformato «float IEEE» de `WAVEFORMATEXTENSIBLE`.
const SUBTYPE_IEEE_FLOAT: GUID = GUID::from_u128(0x00000003_0000_0010_8000_00aa00389b71);
/// `WAVE_FORMAT_EXTENSIBLE`.
const FORMAT_EXTENSIBLE: u16 = 0xFFFE;

/// Un dispositivo de audio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    /// Identificador estable de Windows.
    pub id: String,
    pub name: String,
}

/// Qué capturar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    /// Un micrófono por su id; `None`, el predeterminado.
    Microphone(Option<String>),
    /// Lo que suena por el dispositivo de salida predeterminado.
    Loopback,
}

/// Un bloque de audio capturado.
pub struct Block<'a> {
    /// Muestras intercaladas (`channels` por frame).
    pub samples: &'a [f32],
    pub channels: usize,
    pub rate: u32,
    /// Cuándo se capturó el primer frame respecto a ahora, en nanosegundos
    /// (negativo: en el pasado). El bucle de la salida lo da algo adelantado.
    pub offset_ns: i64,
}

unsafe fn take_string(text: PWSTR) -> String {
    if text.is_null() {
        return String::new();
    }
    // SAFETY: quien llama entrega una cadena de COM terminada en cero, que se libera aquí.
    unsafe {
        let value = text.to_string().unwrap_or_default();
        CoTaskMemFree(Some(text.0.cast()));
        value
    }
}

unsafe fn enumerator() -> windows::core::Result<IMMDeviceEnumerator> {
    crate::mf::startup();
    // SAFETY: crea un objeto COM del sistema; no hay punteros de entrada.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

unsafe fn endpoint(device: &IMMDevice) -> Option<Endpoint> {
    // SAFETY: `device` es válido; las cadenas y propiedades devueltas se copian y liberan.
    unsafe {
        let id = take_string(device.GetId().ok()?);
        let name = device
            .OpenPropertyStore(STGM_READ)
            .and_then(|store| store.GetValue(&PKEY_Device_FriendlyName))
            .map(|value| value.to_string())
            .unwrap_or_default();
        Some(Endpoint { name: if name.is_empty() { id.clone() } else { name }, id })
    }
}

/// Micrófonos (y otras entradas) conectados.
pub fn capture_endpoints() -> Vec<Endpoint> {
    // SAFETY: interfaces COM válidas durante el bloque.
    unsafe {
        let Ok(devices) = enumerator().and_then(|e| e.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)) else {
            return Vec::new();
        };
        let count = devices.GetCount().unwrap_or(0);
        (0..count).filter_map(|i| endpoint(&devices.Item(i).ok()?)).collect()
    }
}

fn default_endpoint(flow: EDataFlow) -> Option<Endpoint> {
    // SAFETY: interfaces COM válidas durante el bloque.
    unsafe { endpoint(&enumerator().ok()?.GetDefaultAudioEndpoint(flow, eConsole).ok()?) }
}

/// El micrófono predeterminado del sistema.
pub fn default_capture_endpoint() -> Option<Endpoint> {
    default_endpoint(eCapture)
}

/// El dispositivo de salida predeterminado (el que captura `Source::Loopback`).
pub fn default_render_endpoint() -> Option<Endpoint> {
    default_endpoint(eRender)
}

/// Captura en marcha; al soltarla se detiene.
pub struct AudioCapture {
    stop: Arc<AtomicBool>,
    running: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    endpoint: Endpoint,
}

impl AudioCapture {
    /// Abre el dispositivo y empieza a entregar bloques desde su propio hilo.
    /// `None` si no existe o no se puede abrir.
    pub fn start(source: Source, on_audio: impl FnMut(Block<'_>) + Send + 'static) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let running = Arc::new(AtomicBool::new(true));
        let (ready, opened) = sync_channel(1);
        let (stopping, alive) = (stop.clone(), running.clone());
        let thread = std::thread::Builder::new()
            .name("midulive-audio".into())
            .spawn(move || {
                // Como el mezclador: con la GUI, la cámara y el codificador ocupados,
                // recoger tarde un paquete lo deja fuera de su bloque.
                crate::process::set_thread_qos(crate::process::ThreadQos::UserInteractive);
                // SAFETY: la sesión se crea, se usa y se suelta en este hilo.
                match unsafe { Session::open(&source) } {
                    Ok(session) => {
                        let _ = ready.send(Some(session.endpoint.clone()));
                        // SAFETY: ver arriba.
                        if let Err(e) = unsafe { session.run(&stopping, on_audio) } {
                            log::warn!("La captura de audio de «{}» se cortó: {e}", session.endpoint.name);
                        }
                    }
                    Err(e) => {
                        log::warn!("No se pudo abrir el audio ({source:?}): {e}");
                        let _ = ready.send(None);
                    }
                }
                alive.store(false, Ordering::Relaxed);
            })
            .ok()?;
        let endpoint = opened.recv().ok().flatten()?;
        Some(Self { stop, running, thread: Some(thread), endpoint })
    }

    /// El dispositivo abierto.
    pub fn endpoint(&self) -> &Endpoint {
        &self.endpoint
    }

    /// `false` cuando la captura terminó sola (dispositivo desconectado).
    pub fn is_running(&self) -> bool {
        self.running.load(Ordering::Relaxed)
    }
}

impl Drop for AudioCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Session {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    endpoint: Endpoint,
    channels: usize,
    rate: u32,
}

/// Tiempo del contador de alto rendimiento, en unidades de 100 ns (como WASAPI).
fn qpc_ticks() -> u64 {
    let (mut count, mut frequency) = (0i64, 0i64);
    // SAFETY: punteros a enteros locales.
    unsafe {
        let _ = QueryPerformanceCounter(&mut count);
        let _ = QueryPerformanceFrequency(&mut frequency);
    }
    (count as u128 * 10_000_000 / frequency.max(1) as u128) as u64
}

impl Session {
    unsafe fn open(source: &Source) -> windows::core::Result<Self> {
        // SAFETY: interfaces COM de este hilo; los formatos apuntan a memoria
        // local o a la que devuelve `GetMixFormat`, que se libera al acabar.
        unsafe {
            let enumerator = enumerator()?;
            let device = match source {
                Source::Loopback => enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?,
                Source::Microphone(None) => enumerator.GetDefaultAudioEndpoint(eCapture, eConsole)?,
                Source::Microphone(Some(id)) => {
                    let wide: Vec<u16> = id.encode_utf16().chain([0]).collect();
                    enumerator.GetDevice(PCWSTR(wide.as_ptr()))?
                }
            };
            let endpoint = endpoint(&device).ok_or_else(windows::core::Error::empty)?;
            let loopback = if *source == Source::Loopback { AUDCLNT_STREAMFLAGS_LOOPBACK } else { 0 };
            // 200 ms de margen: el hilo recoge cada 10 ms.
            let buffer = 2_000_000;

            // Primero, estéreo float a 48 kHz convertido por Windows.
            let wanted = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
                nChannels: 2,
                nSamplesPerSec: 48_000,
                nAvgBytesPerSec: 48_000 * 8,
                nBlockAlign: 8,
                wBitsPerSample: 32,
                cbSize: 0,
            };
            let convert = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
            let mut client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let (mut channels, mut rate) = (2usize, 48_000u32);
            if client.Initialize(AUDCLNT_SHAREMODE_SHARED, loopback | convert, buffer, 0, &wanted, None).is_err() {
                // Si no, en el formato de mezcla del dispositivo (siempre float de 32 bits).
                client = device.Activate(CLSCTX_ALL, None)?;
                let mix = client.GetMixFormat()?;
                let format = *mix;
                let float = format.wFormatTag == WAVE_FORMAT_IEEE_FLOAT as u16
                    || (format.wFormatTag == FORMAT_EXTENSIBLE && {
                        let extensible = mix.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned();
                        let subformat = extensible.SubFormat;
                        subformat == SUBTYPE_IEEE_FLOAT
                    });
                let result = if float && format.wBitsPerSample == 32 && format.nChannels > 0 {
                    client.Initialize(AUDCLNT_SHAREMODE_SHARED, loopback, buffer, 0, mix, None)
                } else {
                    Err(windows::core::Error::empty())
                };
                CoTaskMemFree(Some(mix.cast()));
                result?;
                (channels, rate) = (usize::from(format.nChannels), format.nSamplesPerSec);
            }
            let capture: IAudioCaptureClient = client.GetService()?;
            Ok(Self { client, capture, endpoint, channels, rate })
        }
    }

    unsafe fn run(&self, stop: &AtomicBool, mut on_audio: impl FnMut(Block<'_>)) -> windows::core::Result<()> {
        let mut silence = Vec::new();
        // SAFETY: interfaces de este hilo; cada búfer de `GetBuffer` se lee
        // sólo hasta su `ReleaseBuffer` y mide `frames * channels` muestras.
        unsafe {
            self.client.Start()?;
            while !stop.load(Ordering::Relaxed) {
                std::thread::sleep(Duration::from_millis(10));
                while self.capture.GetNextPacketSize()? > 0 {
                    let mut data = std::ptr::null_mut();
                    let (mut frames, mut flags, mut captured_at) = (0u32, 0u32, 0u64);
                    self.capture.GetBuffer(&mut data, &mut frames, &mut flags, None, Some(&mut captured_at))?;
                    let count = frames as usize * self.channels;
                    let offset = (captured_at as i64 - qpc_ticks() as i64).clamp(-5_000_000, 5_000_000);
                    let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null();
                    let samples: &[f32] = if silent {
                        silence.clear();
                        silence.resize(count, 0.0);
                        &silence
                    } else {
                        std::slice::from_raw_parts(data.cast::<f32>(), count)
                    };
                    if count > 0 {
                        on_audio(Block { samples, channels: self.channels, rate: self.rate, offset_ns: offset * 100 });
                    }
                    self.capture.ReleaseBuffer(frames)?;
                }
            }
            let _ = self.client.Stop();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn lists_endpoints_and_captures_the_speakers() {
        for endpoint in capture_endpoints() {
            assert!(!endpoint.id.is_empty() && !endpoint.name.is_empty());
        }
        // Un micrófono entrega muestras siempre, aunque sean silencio.
        if default_capture_endpoint().is_some() {
            let frames = Arc::new(AtomicUsize::new(0));
            let peak = Arc::new(AtomicUsize::new(0));
            let (seen, loudest) = (frames.clone(), peak.clone());
            let capture = AudioCapture::start(Source::Microphone(None), move |block| {
                seen.fetch_add(block.samples.len() / block.channels, Ordering::Relaxed);
                let top = block.samples.iter().fold(0.0f32, |m, v| m.max(v.abs()));
                loudest.fetch_max((top * 1_000_000.0) as usize, Ordering::Relaxed);
            });
            if let Some(capture) = capture {
                std::thread::sleep(Duration::from_millis(400));
                let name = capture.endpoint().name.clone();
                drop(capture);
                let frames = frames.load(Ordering::Relaxed);
                eprintln!("{name}: {frames} frames en 400 ms, pico {}e-6", peak.load(Ordering::Relaxed));
                assert!(frames > 4_800, "el micrófono sólo entregó {frames} frames");
            }
        }
        // Sin dispositivo de salida (un servidor sin tarjeta de sonido) no hay nada que capturar.
        let Some(output) = default_render_endpoint() else { return };
        let frames = Arc::new(AtomicUsize::new(0));
        let seen = frames.clone();
        let Some(capture) = AudioCapture::start(Source::Loopback, move |block| {
            assert!(block.channels > 0 && block.rate > 0);
            seen.fetch_add(block.samples.len() / block.channels, Ordering::Relaxed);
        }) else {
            return;
        };
        assert_eq!(capture.endpoint(), &output);
        std::thread::sleep(Duration::from_millis(300));
        assert!(capture.is_running());
        drop(capture);
        // Si no suena nada, el bucle no entrega bloques: basta con que no falle.
        eprintln!("{}: {} frames en 300 ms", output.name, frames.load(Ordering::Relaxed));
    }
}
