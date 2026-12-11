//! Captura de audio con WASAPI: micrófonos, lo que suena por los altavoces
//! (el dispositivo de salida predeterminado, en bucle) y lo que suena un
//! proceso con los que ha lanzado (Windows 10 2004 o posterior).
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
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Media::Audio::*;
use windows::Win32::Media::Multimedia::WAVE_FORMAT_IEEE_FLOAT;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::Win32::System::Com::{BLOB, CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::Win32::System::Variant::VT_BLOB;
use windows::core::{GUID, HRESULT, Interface, PCWSTR, PWSTR, Ref, implement};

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
    /// Lo que suenan el proceso con este identificador y los que ha lanzado,
    /// salga por el dispositivo que salga.
    Process(u32),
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

/// Identificadores de los procesos que tienen abierta una salida de sonido en
/// algún dispositivo (suenen ahora o no), sin repetir y sin este proceso.
pub fn processes_with_sound() -> Vec<u32> {
    let mut found = Vec::new();
    // SAFETY: interfaces COM válidas durante el bloque.
    unsafe {
        let Ok(devices) = enumerator().and_then(|e| e.EnumAudioEndpoints(eRender, DEVICE_STATE_ACTIVE)) else {
            return found;
        };
        for i in 0..devices.GetCount().unwrap_or(0) {
            let sessions = devices
                .Item(i)
                .and_then(|device| device.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None))
                .and_then(|manager| manager.GetSessionEnumerator());
            let Ok(sessions) = sessions else { continue };
            for j in 0..sessions.GetCount().unwrap_or(0) {
                let process = sessions
                    .GetSession(j)
                    .and_then(|session| session.cast::<IAudioSessionControl2>())
                    .and_then(|session| session.GetProcessId());
                // El de los sonidos del sistema no es de ningún proceso (0).
                if let Ok(process) = process
                    && process != 0
                    && process != std::process::id()
                    && !found.contains(&process)
                {
                    found.push(process);
                }
            }
        }
    }
    found
}

/// Avisa de que terminó la activación asíncrona de un cliente de audio.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(std::sync::mpsc::SyncSender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(&self, _: Ref<IActivateAudioInterfaceAsyncOperation>) -> windows::core::Result<()> {
        let _ = self.0.try_send(());
        Ok(())
    }
}

/// El cliente de audio del dispositivo virtual que entrega lo que suenan
/// `process` y sus hijos. Falla en un Windows anterior al 10 2004.
unsafe fn process_client(process: u32) -> windows::core::Result<IAudioClient> {
    crate::mf::startup();
    let mut params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: process,
                ProcessLoopbackMode: PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE,
            },
        },
    };
    let (done, wait) = sync_channel(1);
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(done).into();
    // SAFETY: el `PROPVARIANT` apunta a `params`, que vive hasta que termina la
    // activación. No se suelta: al hacerlo liberaría `params` como memoria de COM.
    unsafe {
        let mut variant = std::mem::ManuallyDrop::new(PROPVARIANT::default());
        let inner = &mut *variant.Anonymous.Anonymous;
        inner.vt = VT_BLOB;
        inner.Anonymous.blob =
            BLOB { cbSize: size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32, pBlobData: (&raw mut params).cast() };
        let operation =
            ActivateAudioInterfaceAsync(VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK, &IAudioClient::IID, Some(&*variant), &handler)?;
        if wait.recv_timeout(Duration::from_secs(5)).is_err() {
            return Err(windows::core::Error::empty());
        }
        let (mut result, mut client) = (HRESULT(0), None);
        operation.GetActivateResult(&mut result, &mut client)?;
        result.ok()?;
        client.ok_or_else(windows::core::Error::empty)?.cast()
    }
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
            .name("kebilive-audio".into())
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
    /// Con el audio de un proceso, Windows avisa aquí de cada paquete.
    event: Option<HANDLE>,
}

impl Drop for Session {
    fn drop(&mut self) {
        if let Some(event) = self.event.take() {
            // SAFETY: el evento es de esta sesión y nadie más lo usa ya.
            let _ = unsafe { CloseHandle(event) };
        }
    }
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
            if let Source::Process(process) = source {
                return Self::open_process(*process);
            }
            let enumerator = enumerator()?;
            let device = match source {
                Source::Process(_) => unreachable!("se abre arriba"),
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
            Ok(Self { client, capture, endpoint, channels, rate, event: None })
        }
    }

    unsafe fn open_process(process: u32) -> windows::core::Result<Self> {
        // Este cliente no tiene formato de mezcla: se le pide estéreo float a
        // 48 kHz y Windows convierte. Sólo funciona avisando por evento.
        let wanted = WAVEFORMATEX {
            wFormatTag: WAVE_FORMAT_IEEE_FLOAT as u16,
            nChannels: 2,
            nSamplesPerSec: 48_000,
            nAvgBytesPerSec: 48_000 * 8,
            nBlockAlign: 8,
            wBitsPerSample: 32,
            cbSize: 0,
        };
        let flags = AUDCLNT_STREAMFLAGS_LOOPBACK | AUDCLNT_STREAMFLAGS_EVENTCALLBACK;
        let convert = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        // SAFETY: interfaces COM de este hilo; `wanted` vive durante las llamadas
        // y el evento se cierra con la sesión.
        unsafe {
            let mut client = process_client(process)?;
            if client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags | convert, 2_000_000, 0, &wanted, None).is_err() {
                client = process_client(process)?;
                client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 2_000_000, 0, &wanted, None)?;
            }
            let event = CreateEventW(None, false, false, None)?;
            let endpoint = Endpoint { id: format!("process:{process}"), name: format!("proceso {process}") };
            let mut session = Self {
                capture: client.GetService()?,
                client,
                endpoint,
                channels: 2,
                rate: 48_000,
                event: Some(event),
            };
            if let Err(e) = session.client.SetEventHandle(event) {
                session.event = None;
                let _ = CloseHandle(event);
                return Err(e);
            }
            Ok(session)
        }
    }

    unsafe fn run(&self, stop: &AtomicBool, mut on_audio: impl FnMut(Block<'_>)) -> windows::core::Result<()> {
        let mut silence = Vec::new();
        // SAFETY: interfaces de este hilo; cada búfer de `GetBuffer` se lee
        // sólo hasta su `ReleaseBuffer` y mide `frames * channels` muestras.
        unsafe {
            self.client.Start()?;
            while !stop.load(Ordering::Relaxed) {
                match self.event {
                    // Sin sonido no hay avisos: se despierta igual para ver si hay que parar.
                    Some(event) => {
                        WaitForSingleObject(event, 50);
                    }
                    None => std::thread::sleep(Duration::from_millis(10)),
                }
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

    /// Hace sonar un tono flojo desde este proceso durante un segundo.
    unsafe fn play_tone() -> windows::core::Result<IAudioClient> {
        // SAFETY: interfaces COM de este hilo; el búfer de `GetBuffer` mide
        // `frames * canales` muestras float y se suelta enseguida.
        unsafe {
            let device = enumerator()?.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let mix = client.GetMixFormat()?;
            let format = *mix;
            let result = client.Initialize(AUDCLNT_SHAREMODE_SHARED, 0, 10_000_000, 0, mix, None);
            CoTaskMemFree(Some(mix.cast()));
            result?;
            if format.wBitsPerSample != 32 {
                return Err(windows::core::Error::empty());
            }
            let render: IAudioRenderClient = client.GetService()?;
            let frames = client.GetBufferSize()?;
            let channels = usize::from(format.nChannels);
            let data = render.GetBuffer(frames)?;
            let samples = std::slice::from_raw_parts_mut(data.cast::<f32>(), frames as usize * channels);
            for (i, frame) in samples.chunks_mut(channels).enumerate() {
                let t = i as f32 / format.nSamplesPerSec as f32;
                frame.fill(0.05 * (t * 440.0 * std::f32::consts::TAU).sin());
            }
            render.ReleaseBuffer(frames, 0)?;
            client.Start()?;
            Ok(client)
        }
    }

    #[test]
    fn captures_only_what_one_process_plays() {
        if default_render_endpoint().is_none() {
            return;
        }
        let peak = Arc::new(AtomicUsize::new(0));
        let loudest = peak.clone();
        // Frames recibidos y lo más tarde (en ms) que llegó un paquete.
        let (frames, latest) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (seen, late) = (frames.clone(), latest.clone());
        let Some(capture) = AudioCapture::start(Source::Process(std::process::id()), move |block| {
            assert_eq!((block.channels, block.rate), (2, 48_000));
            let top = block.samples.iter().fold(0.0f32, |m, v| m.max(v.abs()));
            loudest.fetch_max((top * 1_000_000.0) as usize, Ordering::Relaxed);
            seen.fetch_add(block.samples.len() / block.channels, Ordering::Relaxed);
            late.fetch_max((-block.offset_ns).max(0) as usize / 1_000_000, Ordering::Relaxed);
        }) else {
            // Un Windows anterior al 10 2004 no lo ofrece.
            eprintln!("sin captura de audio por proceso en este Windows");
            return;
        };
        assert_eq!(capture.endpoint().id, format!("process:{}", std::process::id()));
        // SAFETY: el tono se crea y se suelta en este hilo.
        let Ok(tone) = (unsafe { play_tone() }) else { return };
        std::thread::sleep(Duration::from_millis(700));
        assert!(capture.is_running());
        drop(capture);
        drop(tone);
        let peak = peak.load(Ordering::Relaxed) as f32 / 1_000_000.0;
        let (frames, latest) = (frames.load(Ordering::Relaxed), latest.load(Ordering::Relaxed));
        eprintln!("tono propio capturado con pico {peak}: {frames} frames en 700 ms, hasta {latest} ms tarde");
        assert!((0.02..0.2).contains(&peak), "el tono de este proceso llegó con pico {peak}");
        // Llega seguido (también el silencio de antes del tono) y con su hora:
        // un paquete sin ella caería en el tope de 500 ms.
        assert!(frames > 24_000, "sólo llegaron {frames} frames");
        assert!(latest < 200, "los paquetes llegan {latest} ms tarde");
        // Este proceso tiene ahora (o tuvo) una salida abierta, pero no se lista a sí mismo.
        assert!(!processes_with_sound().contains(&std::process::id()));
    }
}
