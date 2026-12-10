//! Codificador de vídeo con Media Foundation: H.264 o HEVC con el chip de la
//! GPU (NVENC, AMF, Quick Sync) o, si no hay, con el codificador por software
//! de Windows.
//!
//! Cada codificador vive en su hilo. Los frames llegan como texturas BGRA; el
//! procesador de vídeo de Direct3D los escala y los pasa a NV12 en la GPU, y de
//! ahí se bajan a memoria para el codificador. Sin procesador de vídeo (Direct3D
//! sin GPU, como en máquinas virtuales), la conversión se hace en la CPU. La
//! salida es Annex B.

use crate::d3d::{Device, Texture};
use std::mem::ManuallyDrop;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIFactory1};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{GUID, Interface, PWSTR};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Codec {
    H264,
    Hevc,
}

impl Codec {
    fn subtype(self) -> GUID {
        match self {
            Codec::H264 => MFVideoFormat_H264,
            Codec::Hevc => MFVideoFormat_HEVC,
        }
    }
}

/// ¿Hay algún codificador de `codec` instalado, en la GPU o por software? De HEVC
/// no siempre: GPU antiguas, máquinas virtuales o equipos sin GPU.
pub fn has_encoder(codec: Codec) -> bool {
    startup()
        && [MFT_ENUM_FLAG_HARDWARE.0, MFT_ENUM_FLAG_SYNCMFT.0].into_iter().any(|flags| {
            // SAFETY: sólo consulta qué codificadores hay; los candidatos se sueltan sin activarlos.
            !unsafe { enumerate(flags, codec.subtype()) }.is_empty()
        })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Profile {
    Baseline,
    Main,
    High,
}

#[derive(Clone, Debug)]
pub struct EncoderConfig {
    /// Tamaño de salida (se redondea a par). Los frames de otro tamaño se escalan.
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate_bps: u32,
    pub codec: Codec,
    pub profile: Profile,
    /// Bitrate constante; si no, medio con picos limitados.
    pub cbr: bool,
    /// Sin frames B ni retardo (directo).
    pub low_latency: bool,
    /// Calidad constante (0..=100) en vez de un bitrate.
    pub quality: Option<u32>,
    /// Frames entre keyframes. Los pide quien codifica (ver `VideoEncoder::encode`):
    /// el codificador sólo pone los suyos mucho más espaciados, como red de seguridad.
    pub gop_frames: u32,
    /// Fabricante (id PCI) de la GPU cuyo codificador se prefiere; `None`, la que compone.
    pub vendor: Option<u32>,
    /// Probar primero los codificadores de la GPU.
    pub hardware: bool,
}

/// Un frame codificado.
pub struct Packet<'a> {
    /// Unidades NAL en Annex B (separadas por códigos de inicio).
    pub data: &'a [u8],
    /// SPS/PPS (y VPS) en Annex B según el codificador, por si no van en `data`.
    pub parameter_sets: &'a [u8],
    pub pts_ms: i64,
    pub dts_ms: i64,
    pub keyframe: bool,
}

pub type PacketHandler = Box<dyn FnMut(Packet<'_>) + Send>;

struct Job {
    texture: Arc<Texture>,
    pts_ms: u64,
    duration_ms: u64,
    keyframe: bool,
}

/// Lo que se espera a que un codificador termine de cerrarse.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);

struct Shared {
    stop: AtomicBool,
    bitrate_bps: AtomicU32,
}

pub struct VideoEncoder {
    jobs: Option<SyncSender<Job>>,
    thread: Option<JoinHandle<()>>,
    shared: Arc<Shared>,
    name: String,
    hardware: bool,
}

impl VideoEncoder {
    /// Abre el codificador. El error es un texto para el registro.
    pub fn new(device: &Arc<Device>, cfg: &EncoderConfig, on_packet: PacketHandler) -> Result<Self, String> {
        let shared = Arc::new(Shared { stop: AtomicBool::new(false), bitrate_bps: AtomicU32::new(cfg.bitrate_bps) });
        let (jobs, queue) = sync_channel::<Job>(4);
        let (ready, opened) = sync_channel(1);
        let (device, cfg, state) = (device.clone(), cfg.clone(), shared.clone());
        let thread = std::thread::Builder::new()
            .name("midulive-encoder".into())
            .spawn(move || run(&device, &cfg, on_packet, &queue, &state, &ready))
            .map_err(|e| e.to_string())?;
        match opened.recv() {
            Ok(Ok((name, hardware))) => Ok(Self { jobs: Some(jobs), thread: Some(thread), shared, name, hardware }),
            Ok(Err(e)) => Err(e),
            Err(_) => Err("el hilo del codificador terminó sin responder".into()),
        }
    }

    /// Nombre del codificador que se está usando.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// ¿Codifica el chip de la GPU?
    pub fn hardware(&self) -> bool {
        self.hardware
    }

    /// Encola un frame. `false` si el codificador va con retraso y lo descarta.
    pub fn encode(&self, texture: Arc<Texture>, pts_ms: u64, duration_ms: u64, keyframe: bool) -> bool {
        let job = Job { texture, pts_ms, duration_ms, keyframe };
        self.jobs.as_ref().is_some_and(|jobs| jobs.try_send(job).is_ok())
    }

    /// Cambia el bitrate sin reiniciar (se aplica antes del siguiente frame).
    pub fn set_bitrate(&self, bps: u32) {
        self.shared.bitrate_bps.store(bps, Ordering::Relaxed);
    }
}

impl Drop for VideoEncoder {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        self.jobs = None;
        let Some(thread) = self.thread.take() else { return };
        // El cierre depende del controlador de la GPU: si se cuelga, no puede
        // dejar colgado a quien suelta el codificador (parar la emisión).
        let deadline = Instant::now() + CLOSE_TIMEOUT;
        while !thread.is_finished() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(2));
        }
        if thread.is_finished() {
            let _ = thread.join();
        } else {
            log::warn!("El codificador «{}» no termina de cerrarse: se deja atrás", self.name);
        }
    }
}

/// Inicia Media Foundation (una vez por proceso). `false` si no se puede.
pub(crate) fn startup() -> bool {
    static STARTED: OnceLock<bool> = OnceLock::new();
    *STARTED.get_or_init(|| {
        // Mantiene vivo el apartamento multihilo de COM: los hilos que no
        // inician COM por su cuenta (el mezclador de audio) quedan dentro.
        // SAFETY: llamada sin punteros de entrada; el identificador devuelto
        // no se libera porque dura todo el proceso.
        let _ = unsafe { windows::Win32::System::Com::CoIncrementMTAUsage() };
        // SAFETY: llamada sin punteros; Media Foundation queda iniciado para todo el proceso.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.is_ok()
    })
}

type Opened = Result<(String, bool), String>;

fn run(
    device: &Arc<Device>,
    cfg: &EncoderConfig,
    mut on_packet: PacketHandler,
    jobs: &Receiver<Job>,
    shared: &Shared,
    ready: &SyncSender<Opened>,
) {
    // SAFETY: inicia COM en este hilo; se cierra al final si se llegó a iniciar.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
    if !startup() {
        let _ = ready.send(Err("no se pudo iniciar Media Foundation".into()));
    } else {
        // SAFETY: `Session::open` sólo usa objetos COM que crea en este hilo.
        match unsafe { Session::open(device, cfg) } {
            Ok(mut session) => {
                let _ = ready.send(Ok((session.name.clone(), session.hardware)));
                // SAFETY: la sesión se usa sólo desde este hilo.
                unsafe { session.run(jobs, shared, &mut on_packet) };
            }
            Err(e) => {
                let _ = ready.send(Err(e));
            }
        }
    }
    if com {
        // SAFETY: empareja el `CoInitializeEx` de arriba; la sesión ya se soltó.
        unsafe { CoUninitialize() };
    }
}

/// De los frames BGRA al NV12 (con escalado) que espera el codificador, en memoria.
enum Converter {
    Gpu(GpuConverter),
    Cpu(CpuConverter),
}

impl Converter {
    unsafe fn new(device: &Arc<Device>, size: (u32, u32), fps: u32) -> windows::core::Result<Self> {
        // SAFETY: mismas condiciones que `GpuConverter::new`.
        match unsafe { GpuConverter::new(device, size, fps) } {
            Ok(gpu) => Ok(Self::Gpu(gpu)),
            Err(e) => {
                // Direct3D sin GPU (WARP: máquinas virtuales, escritorio remoto, servidores) no
                // tiene procesador de vídeo; sin esto no arrancaría ni el codificador por software.
                log::info!("Sin procesador de vídeo en Direct3D ({e}): el NV12 se prepara en la CPU");
                Ok(Self::Cpu(CpuConverter { device: device.clone(), size, staging: None }))
            }
        }
    }

    unsafe fn convert(&mut self, texture: &Texture, buffer: &IMFMediaBuffer) -> windows::core::Result<()> {
        // SAFETY: las de cada conversión (ver ahí).
        unsafe {
            match self {
                Self::Gpu(gpu) => gpu.convert(texture, buffer),
                Self::Cpu(cpu) => cpu.convert(texture, buffer),
            }
        }
    }
}

/// Conversión de BGRA a NV12 (con escalado) en la GPU y bajada a memoria.
struct GpuConverter {
    device: Arc<Device>,
    video_device: ID3D11VideoDevice,
    video_context: ID3D11VideoContext,
    size: (u32, u32),
    fps: u32,
    /// Procesador para frames de este tamaño de entrada.
    processor: Option<((u32, u32), ID3D11VideoProcessorEnumerator, ID3D11VideoProcessor, ID3D11VideoProcessorOutputView)>,
    nv12: ID3D11Texture2D,
    staging: ID3D11Texture2D,
    /// Copia del frame para cuando su textura no sirve de entrada al procesador.
    scratch: Option<Texture>,
}

fn nv12_desc(width: u32, height: u32, usage: D3D11_USAGE, bind: u32, cpu: u32) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_NV12,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    }
}

impl GpuConverter {
    unsafe fn new(device: &Arc<Device>, size: (u32, u32), fps: u32) -> windows::core::Result<Self> {
        // SAFETY: `device` es válido y las texturas se crean con descriptores locales que viven durante cada
        // llamada.
        unsafe {
            let video_device: ID3D11VideoDevice = device.device.cast()?;
            let video_context: ID3D11VideoContext = device.context.cast()?;
            let (mut nv12, mut staging) = (None, None);
            let target = nv12_desc(size.0, size.1, D3D11_USAGE_DEFAULT, D3D11_BIND_RENDER_TARGET.0 as u32, 0);
            device.device.CreateTexture2D(&target, None, Some(&mut nv12))?;
            let read = nv12_desc(size.0, size.1, D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32);
            device.device.CreateTexture2D(&read, None, Some(&mut staging))?;
            let missing = windows::core::Error::empty;
            Ok(Self {
                device: device.clone(),
                video_device,
                video_context,
                size,
                fps,
                processor: None,
                nv12: nv12.ok_or_else(missing)?,
                staging: staging.ok_or_else(missing)?,
                scratch: None,
            })
        }
    }

    unsafe fn prepare(&mut self, input: (u32, u32)) -> windows::core::Result<()> {
        if self.processor.as_ref().is_some_and(|(size, ..)| *size == input) {
            return Ok(());
        }
        self.processor = None;
        let rate = DXGI_RATIONAL { Numerator: self.fps.max(1), Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: input.0,
            InputHeight: input.1,
            OutputFrameRate: rate,
            OutputWidth: self.size.0,
            OutputHeight: self.size.1,
            Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
        };
        // SAFETY: los descriptores son locales que viven durante cada llamada y todo es del mismo dispositivo
        // de vídeo; `convert`, que es quien llama, tiene el contexto reservado.
        unsafe {
            let enumerator = self.video_device.CreateVideoProcessorEnumerator(&desc)?;
            let processor = self.video_device.CreateVideoProcessor(&enumerator, 0)?;
            let view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let mut view = None;
            self.video_device.CreateVideoProcessorOutputView(&self.nv12, &enumerator, &view_desc, Some(&mut view))?;
            let view = view.ok_or_else(windows::core::Error::empty)?;
            let context = &self.video_context;
            context.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            // Entrada: RGB de rango completo. Salida: BT.709 de rango limitado
            // (bit 2: matriz BT.709; bits 4-5 = 1: 16-235).
            context.VideoProcessorSetStreamColorSpace(&processor, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 });
            context.VideoProcessorSetOutputColorSpace(&processor, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0x14 });
            self.processor = Some((input, enumerator, processor, view));
        }
        Ok(())
    }

    unsafe fn input_view(&self, texture: &ID3D11Texture2D) -> windows::core::Result<ID3D11VideoProcessorInputView> {
        let Some((_, enumerator, ..)) = &self.processor else { return Err(windows::core::Error::empty()) };
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
        };
        let mut view = None;
        // SAFETY: `desc` y `view` son locales que viven durante la llamada; `texture` y `enumerator` son del
        // mismo dispositivo.
        unsafe { self.video_device.CreateVideoProcessorInputView(texture, enumerator, &desc, Some(&mut view))? };
        view.ok_or_else(windows::core::Error::empty)
    }

    /// Convierte `texture` y deja el NV12 (Y y luego UV, filas sin relleno) en `buffer`.
    unsafe fn convert(&mut self, texture: &Texture, buffer: &IMFMediaBuffer) -> windows::core::Result<()> {
        let input = (texture.width(), texture.height());
        // El procesador de vídeo deja estado en el contexto que comparte con el compositor.
        let device = self.device.clone();
        let _reserved = device.lock();
        // SAFETY: el contexto está reservado para este hilo y texturas, vistas y procesador son de
        // `self.device`. Mientras `buffer` está bloqueado, `data` apunta a `capacity` bytes, y sólo se escribe
        // si caben los planos Y y UV.
        unsafe {
            self.prepare(input)?;
            let view = match self.input_view(&texture.texture) {
                Ok(view) => view,
                Err(_) => {
                    // Hay controladores que sólo aceptan texturas en las que se puede dibujar.
                    if !self.scratch.as_ref().is_some_and(|s| (s.width(), s.height()) == input) {
                        self.scratch = Texture::new(&self.device, input.0, input.1, true);
                    }
                    let scratch = self.scratch.as_ref().ok_or_else(windows::core::Error::empty)?;
                    scratch.copy_from(&texture.texture);
                    self.input_view(&scratch.texture)?
                }
            };
            let Some((_, _, processor, output)) = &self.processor else { return Err(windows::core::Error::empty()) };
            let mut streams = [D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: ManuallyDrop::new(Some(view)),
                ..Default::default()
            }];
            let blt = self.video_context.VideoProcessorBlt(processor, output, 0, &streams);
            ManuallyDrop::drop(&mut streams[0].pInputSurface);
            blt?;

            let context = &self.device.context;
            context.CopyResource(&self.staging, &self.nv12);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let (width, height) = (self.size.0 as usize, self.size.1 as usize);
            let pitch = mapped.RowPitch as usize;
            let mut data = std::ptr::null_mut();
            let mut capacity = 0u32;
            let locked = buffer.Lock(&mut data, Some(&mut capacity), None);
            let fits = locked.is_ok() && !mapped.pData.is_null() && pitch >= width && capacity as usize >= width * height * 3 / 2;
            if fits {
                // El plano UV va detrás del Y con el mismo paso de fila y la mitad de filas.
                let source = mapped.pData.cast::<u8>();
                for row in 0..height * 3 / 2 {
                    std::ptr::copy_nonoverlapping(source.add(row * pitch), data.add(row * width), width);
                }
            }
            if locked.is_ok() {
                let _ = buffer.Unlock();
            }
            context.Unmap(&self.staging, 0);
            locked?;
            if !fits {
                return Err(windows::core::Error::empty());
            }
            buffer.SetCurrentLength((width * height * 3 / 2) as u32)
        }
    }
}

/// Conversión en la CPU, para cuando Direct3D no tiene procesador de vídeo.
struct CpuConverter {
    device: Arc<Device>,
    size: (u32, u32),
    /// Copia legible del frame, con su tamaño.
    staging: Option<((u32, u32), ID3D11Texture2D)>,
}

impl CpuConverter {
    /// Convierte `texture` y deja el NV12 (Y y luego UV, filas sin relleno) en `buffer`.
    unsafe fn convert(&mut self, texture: &Texture, buffer: &IMFMediaBuffer) -> windows::core::Result<()> {
        let input = (texture.width(), texture.height());
        let device = self.device.clone();
        // SAFETY: la copia intermedia es BGRA del tamaño de `texture` y del mismo dispositivo. Mientras está
        // mapeada, `pData` cubre `height - 1` filas de `RowPitch` bytes más una de `width * 4`; mientras `buffer`
        // está bloqueado, `data` apunta a `capacity` bytes, y sólo se escribe si cabe el frame NV12.
        unsafe {
            if !self.staging.as_ref().is_some_and(|(size, _)| *size == input) {
                self.staging = None;
                let desc = crate::d3d::bgra_desc(input.0, input.1, D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32);
                let mut staging = None;
                device.device.CreateTexture2D(&desc, None, Some(&mut staging))?;
                self.staging = Some((input, staging.ok_or_else(windows::core::Error::empty)?));
            }
            let Some((_, staging)) = &self.staging else { return Err(windows::core::Error::empty()) };
            let context = &device.context;
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            {
                // Sólo la copia y el mapeo reservan el contexto: la conversión no lo usa.
                let _reserved = device.lock();
                context.CopyResource(staging, &texture.texture);
                context.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            }
            let (pitch, row) = (mapped.RowPitch as usize, input.0 as usize * 4);
            let length = self.size.0 as usize * self.size.1 as usize * 3 / 2;
            let mut data = std::ptr::null_mut();
            let mut capacity = 0u32;
            let locked = buffer.Lock(&mut data, Some(&mut capacity), None);
            let fits = locked.is_ok() && !mapped.pData.is_null() && !data.is_null() && pitch >= row && capacity as usize >= length;
            if fits {
                let source = std::slice::from_raw_parts(mapped.pData.cast::<u8>(), pitch * (input.1 as usize - 1) + row);
                let target = std::slice::from_raw_parts_mut(data, length);
                bgra_to_nv12(source, pitch, input, target, self.size);
            }
            if locked.is_ok() {
                let _ = buffer.Unlock();
            }
            context.Unmap(staging, 0);
            locked?;
            if !fits {
                return Err(windows::core::Error::empty());
            }
            buffer.SetCurrentLength(length as u32)
        }
    }
}

/// Pasa `source` (BGRA de tamaño `from`, filas de `pitch` bytes) a NV12 de tamaño `to` (par) en `target`:
/// escalado bilineal y BT.709 de rango limitado, como el procesador de vídeo.
fn bgra_to_nv12(source: &[u8], pitch: usize, from: (u32, u32), target: &mut [u8], to: (u32, u32)) {
    let (width, height) = (to.0 as usize & !1, to.1 as usize & !1);
    let needed = pitch.saturating_mul((from.1 as usize).saturating_sub(1)) + from.0 as usize * 4;
    if from.0 == 0 || from.1 == 0 || pitch < from.0 as usize * 4 || source.len() < needed || target.len() < width * height * 3 / 2 {
        return;
    }
    // Por cada columna (o fila) de la salida: los dos píxeles de la entrada que la rodean y
    // el peso del segundo (sobre 256), con los centros alineados.
    let axis = |from: u32, to: usize| -> Vec<(usize, usize, u32)> {
        let last = from as usize - 1;
        let scale = from as f32 / to as f32;
        (0..to)
            .map(|i| {
                let at = ((i as f32 + 0.5) * scale - 0.5).max(0.0);
                let first = (at as usize).min(last);
                let weight = ((at - first as f32) * 256.0).round().min(256.0) as u32;
                (first, (first + 1).min(last), weight)
            })
            .collect()
    };
    let (columns, rows) = (axis(from.0, width), axis(from.1, height));
    let rgb = |x: usize, y: usize| -> [u32; 3] {
        let ((x0, x1, fx), (y0, y1, fy)) = (columns[x], rows[y]);
        let at = |px: usize, py: usize, channel: usize| u32::from(source[py * pitch + px * 4 + channel]);
        // De B-G-R a R-G-B.
        [2, 1, 0].map(|channel| {
            let top = at(x0, y0, channel) * (256 - fx) + at(x1, y0, channel) * fx;
            let bottom = at(x0, y1, channel) * (256 - fx) + at(x1, y1, channel) * fx;
            (top * (256 - fy) + bottom * fy + (1 << 15)) >> 16
        })
    };
    let (luma, chroma) = target.split_at_mut(width * height);
    for by in 0..height / 2 {
        for bx in 0..width / 2 {
            let mut sum = [0u32; 3];
            for (dx, dy) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
                let (x, y) = (bx * 2 + dx, by * 2 + dy);
                let [r, g, b] = rgb(x, y);
                luma[y * width + x] = (((47 * r + 157 * g + 16 * b + 128) >> 8) + 16) as u8;
                sum = [sum[0] + r, sum[1] + g, sum[2] + b];
            }
            // El croma de cada bloque de 2×2, con su color medio.
            let [r, g, b] = sum.map(|total| ((total + 2) / 4) as i32);
            chroma[by * width + bx * 2] = (((-26 * r - 87 * g + 112 * b + 128) >> 8) + 128) as u8;
            chroma[by * width + bx * 2 + 1] = (((112 * r - 102 * g - 10 * b + 128) >> 8) + 128) as u8;
        }
    }
}

struct Session {
    activate: IMFActivate,
    transform: IMFTransform,
    codec_api: Option<ICodecAPI>,
    /// Los codificadores de la GPU son asíncronos: piden y ofrecen con eventos.
    events: Option<IMFMediaEventGenerator>,
    converter: Converter,
    size: (u32, u32),
    name: String,
    hardware: bool,
    applied_bitrate: u32,
    parameter_sets: Vec<u8>,
    /// Dispositivo Direct3D propio del codificador, si lo exige (ver `gpu_for`).
    _gpu: Option<(IMFDXGIDeviceManager, ID3D11Device)>,
    /// Ya ha entrado algún frame.
    started: bool,
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: objetos válidos de este hilo; se avisa del final y se libera el codificador.
        unsafe {
            // Lo que quede a medias se descarta antes: con frames pendientes, el
            // codificador de AMD a veces no vuelve nunca de `END_STREAMING`.
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
            let _ = self.activate.ShutdownObject();
        }
    }
}

unsafe fn enumerate(flags: i32, subtype: GUID) -> Vec<IMFActivate> {
    let input = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_NV12 };
    let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: subtype };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0u32;
    // SAFETY: `MFTEnumEx` deja en `list` `count` elementos que reserva él: se recorren dentro de ese número y
    // la lista se libera una vez.
    unsafe {
        let found = MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG(flags | MFT_ENUM_FLAG_SORTANDFILTER.0),
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        );
        if found.is_err() || list.is_null() {
            return Vec::new();
        }
        // La lista la reserva Media Foundation: se vacía y se libera aquí.
        let activates = (0..count as usize).filter_map(|i| (*list.add(i)).take()).collect();
        CoTaskMemFree(Some(list.cast()));
        activates
    }
}

unsafe fn friendly_name(activate: &IMFActivate) -> String {
    let mut text = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: Media Foundation reserva `text` con `len` caracteres: se copia y se libera una vez.
    unsafe {
        if activate.GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut text, &mut len).is_err() || text.is_null() {
            return "Media Foundation".into();
        }
        let name = String::from_utf16_lossy(std::slice::from_raw_parts(text.0, len as usize));
        CoTaskMemFree(Some(text.0.cast()));
        name
    }
}

/// Fabricante (id PCI) de la GPU de un codificador por hardware.
unsafe fn vendor_of(activate: &IMFActivate) -> Option<u32> {
    let mut text = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: la cadena la reserva Media Foundation; se copia y se libera aquí.
    let id = unsafe {
        activate.GetAllocatedString(&MFT_ENUM_HARDWARE_VENDOR_ID_Attribute, &mut text, &mut len).ok()?;
        if text.is_null() {
            return None;
        }
        let id = String::from_utf16_lossy(std::slice::from_raw_parts(text.0, len as usize));
        CoTaskMemFree(Some(text.0.cast()));
        id
    };
    // Tiene la forma «VEN_10DE».
    u32::from_str_radix(id.trim().trim_start_matches("VEN_"), 16).ok()
}

/// Un dispositivo Direct3D 11 en la GPU de `vendor` (o en la primera), con su
/// gestor para dárselo a un codificador.
unsafe fn gpu_for(vendor: Option<u32>) -> windows::core::Result<(IMFDXGIDeviceManager, ID3D11Device)> {
    // SAFETY: objetos COM de este hilo; los punteros de salida apuntan a locales.
    unsafe {
        let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
        let mut index = 0;
        let adapter = loop {
            // Al acabarse los adaptadores, `EnumAdapters1` devuelve el error.
            let adapter = factory.EnumAdapters1(index)?;
            let desc = adapter.GetDesc1()?;
            let software = desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
            if !software && vendor.is_none_or(|v| v == desc.VendorId) {
                break adapter;
            }
            index += 1;
        };
        let mut device = None;
        D3D11CreateDevice(
            &adapter,
            D3D_DRIVER_TYPE_UNKNOWN,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&mut device),
            None,
            None,
        )?;
        let device = device.ok_or_else(windows::core::Error::empty)?;
        if let Ok(multithread) = device.cast::<ID3D11Multithread>() {
            let _ = multithread.SetMultithreadProtected(true);
        }
        let mut token = 0u32;
        let mut manager = None;
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = manager.ok_or_else(windows::core::Error::empty)?;
        manager.ResetDevice(&device, token)?;
        Ok((manager, device))
    }
}

fn pack(high: u32, low: u32) -> u64 {
    u64::from(high) << 32 | u64::from(low)
}

impl Session {
    unsafe fn open(device: &Arc<Device>, cfg: &EncoderConfig) -> Result<Self, String> {
        let subtype = cfg.codec.subtype();
        let mut candidates = Vec::new();
        // SAFETY: sólo consulta qué codificadores hay instalados.
        unsafe {
            if cfg.hardware {
                candidates.extend(enumerate(MFT_ENUM_FLAG_HARDWARE.0, subtype).into_iter().map(|a| (a, true)));
            }
            candidates.extend(enumerate(MFT_ENUM_FLAG_SYNCMFT.0, subtype).into_iter().map(|a| (a, false)));
        }
        // Primero el de la GPU que compone: el frame ya está en ella.
        // SAFETY: lee un atributo de cada candidato.
        let vendors: Vec<Option<u32>> = candidates.iter().map(|(activate, _)| unsafe { vendor_of(activate) }).collect();
        let mut order: Vec<usize> = (0..candidates.len()).collect();
        let preferred = cfg.vendor.unwrap_or(device.vendor_id());
        order.sort_by_key(|&i| !(candidates[i].1 && vendors[i] == Some(preferred)));
        let mut last = "no hay ningún codificador instalado".to_string();
        for index in order {
            let (activate, hardware) = &candidates[index];
            // SAFETY: cada candidato se configura con objetos de este hilo.
            let name = unsafe { friendly_name(activate) };
            // SAFETY: como el nombre, se configura con objetos de este hilo.
            let mut result = unsafe { Self::configure(device, cfg, subtype, activate, None, *hardware, name.clone()) };
            if result.is_err() && *hardware {
                // Hay codificadores (AMD) que sólo arrancan con un dispositivo
                // Direct3D de su GPU, aunque reciban los frames en memoria.
                // SAFETY: como arriba; el intento fallido se suelta antes de repetir.
                result = unsafe {
                    let _ = activate.ShutdownObject();
                    gpu_for(vendors[index]).and_then(|gpu| Self::configure(device, cfg, subtype, activate, Some(gpu), true, name.clone()))
                };
            }
            match result {
                Ok(session) => return Ok(session),
                Err(e) => {
                    // SAFETY: suelta el intento fallido.
                    let _ = unsafe { activate.ShutdownObject() };
                    log::debug!("El codificador «{name}» no sirve: {e}");
                    last = format!("{name}: {e}");
                }
            }
        }
        Err(last)
    }

    unsafe fn configure(
        device: &Arc<Device>,
        cfg: &EncoderConfig,
        subtype: GUID,
        activate: &IMFActivate,
        gpu: Option<(IMFDXGIDeviceManager, ID3D11Device)>,
        hardware: bool,
        name: String,
    ) -> windows::core::Result<Self> {
        let size = ((cfg.width & !1).max(16), (cfg.height & !1).max(16));
        let fps = cfg.fps.max(1);
        // SAFETY: `activate` es un candidato válido y todo se configura en este hilo. El gestor de D3D que se
        // pasa en crudo se guarda en la sesión, así que vive tanto como el codificador.
        unsafe {
            let transform: IMFTransform = activate.ActivateObject()?;
            let attributes = transform.GetAttributes().ok();
            let is_async = attributes.as_ref().is_some_and(|a| a.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0);
            if let Some(attributes) = &attributes {
                if is_async {
                    attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
                }
                if cfg.low_latency {
                    let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
                }
            }
            if let Some((manager, _)) = &gpu {
                transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
            }

            // Los ajustes son «a poder ser»: cada codificador admite los suyos.
            let codec_api = transform.cast::<ICodecAPI>().ok();
            if let Some(api) = &codec_api {
                let set = |key: &GUID, value: VARIANT| {
                    let _ = api.SetValue(key, &value);
                };
                let mode = match (cfg.quality, cfg.cbr) {
                    (Some(_), _) => eAVEncCommonRateControlMode_Quality,
                    (None, true) => eAVEncCommonRateControlMode_CBR,
                    (None, false) => eAVEncCommonRateControlMode_PeakConstrainedVBR,
                };
                set(&CODECAPI_AVEncCommonRateControlMode, VARIANT::from(mode.0 as u32));
                if let Some(quality) = cfg.quality {
                    set(&CODECAPI_AVEncCommonQuality, VARIANT::from(quality.min(100)));
                }
                set(&CODECAPI_AVEncCommonMeanBitRate, VARIANT::from(cfg.bitrate_bps));
                if !cfg.cbr {
                    set(&CODECAPI_AVEncCommonMaxBitRate, VARIANT::from(cfg.bitrate_bps.saturating_add(cfg.bitrate_bps / 2)));
                }
                // Un GOP propio del codificador que coincida con un keyframe
                // pedido lo duplica (el pedido pasa al frame siguiente).
                set(&CODECAPI_AVEncMPVGOPSize, VARIANT::from(cfg.gop_frames.max(1).saturating_mul(1000)));
                set(&CODECAPI_AVEncMPVDefaultBPictureCount, VARIANT::from(0u32));
                if cfg.low_latency {
                    set(&CODECAPI_AVLowLatencyMode, VARIANT::from(true));
                }
                if cfg.codec == Codec::H264 && cfg.profile != Profile::Baseline {
                    set(&CODECAPI_AVEncH264CABACEnable, VARIANT::from(true));
                }
            }

            let output = MFCreateMediaType()?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            output.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, cfg.bitrate_bps)?;
            output.SetUINT64(&MF_MT_FRAME_SIZE, pack(size.0, size.1))?;
            output.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            output.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            output.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            let profile = match (cfg.codec, cfg.profile) {
                (Codec::Hevc, _) => eAVEncH265VProfile_Main_420_8.0,
                (Codec::H264, Profile::Baseline) => eAVEncH264VProfile_Base.0,
                (Codec::H264, Profile::Main) => eAVEncH264VProfile_Main.0,
                (Codec::H264, Profile::High) => eAVEncH264VProfile_High.0,
            };
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, profile as u32)?;
            let _ = output.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
            let _ = output.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
            let _ = output.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32);
            let _ = output.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32);
            transform.SetOutputType(0, &output, 0)?;

            let input = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_NV12)?;
            input.SetUINT64(&MF_MT_FRAME_SIZE, pack(size.0, size.1))?;
            input.SetUINT64(&MF_MT_FRAME_RATE, pack(fps, 1))?;
            input.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pack(1, 1))?;
            input.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
            let _ = input.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32);
            let _ = input.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32);
            transform.SetInputType(0, &input, 0)?;

            let events = if is_async { Some(transform.cast::<IMFMediaEventGenerator>()?) } else { None };
            let converter = Converter::new(device, size, fps)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self {
                activate: activate.clone(),
                _gpu: gpu,
                transform,
                codec_api,
                events,
                converter,
                size,
                name,
                hardware,
                applied_bitrate: cfg.bitrate_bps,
                parameter_sets: Vec::new(),
                started: false,
            })
        }
    }

    unsafe fn run(&mut self, jobs: &Receiver<Job>, shared: &Shared, on_packet: &mut PacketHandler) {
        // Frames que el codificador asíncrono ha pedido y aún no se le han dado.
        let mut wanted = 0u32;
        let mut warned = false;
        let mut report = |what: &str, e: windows::core::Error| {
            if !std::mem::replace(&mut warned, true) {
                log::warn!("El codificador de vídeo falló al {what}: {e}");
            }
        };
        while !shared.stop.load(Ordering::Relaxed) {
            let Some(events) = self.events.clone() else {
                // Síncrono: un frame entra y se recoge todo lo que salga.
                match jobs.recv_timeout(Duration::from_millis(100)) {
                    // SAFETY: el codificador es de este hilo.
                    Ok(job) => unsafe {
                        if let Err(e) = self.push(&job, shared) {
                            report("recibir un frame", e);
                        }
                        loop {
                            match self.pull(on_packet) {
                                Ok(true) => {}
                                Ok(false) => break,
                                Err(e) => {
                                    report("entregar un frame", e);
                                    break;
                                }
                            }
                        }
                    },
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
                continue;
            };
            let mut idle = true;
            // SAFETY: interfaces válidas de este hilo.
            while let Ok(event) = unsafe { events.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                idle = false;
                // SAFETY: evento válido recién recibido.
                match unsafe { event.GetType() } {
                    Ok(kind) if kind == METransformNeedInput.0 as u32 => wanted += 1,
                    Ok(kind) if kind == METransformHaveOutput.0 as u32 => {
                        // SAFETY: el codificador es de este hilo y ha avisado de que tiene salida.
                        if let Err(e) = unsafe { self.pull(on_packet) } {
                            report("entregar un frame", e);
                        }
                    }
                    _ => {}
                }
            }
            if wanted > 0 {
                match jobs.recv_timeout(Duration::from_millis(2)) {
                    // SAFETY: el codificador es de este hilo y ha pedido entrada.
                    Ok(job) => match unsafe { self.push(&job, shared) } {
                        Ok(()) => wanted -= 1,
                        Err(e) => report("recibir un frame", e),
                    },
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            } else if idle {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }

    unsafe fn set(&self, key: &GUID, value: u32) {
        if let Some(api) = &self.codec_api {
            // SAFETY: `key` y el valor viven durante la llamada.
            let _ = unsafe { api.SetValue(key, &VARIANT::from(value)) };
        }
    }

    /// Da un frame al codificador.
    unsafe fn push(&mut self, job: &Job, shared: &Shared) -> windows::core::Result<()> {
        // SAFETY: el codificador y las muestras son de este hilo; `convert` sólo escribe dentro de la capacidad
        // del búfer, que mide un frame NV12.
        unsafe {
            let bitrate = shared.bitrate_bps.load(Ordering::Relaxed);
            if bitrate != self.applied_bitrate {
                self.applied_bitrate = bitrate;
                self.set(&CODECAPI_AVEncCommonMeanBitRate, bitrate);
            }
            let buffer = MFCreateMemoryBuffer(self.size.0 * self.size.1 * 3 / 2)?;
            self.converter.convert(&job.texture, &buffer)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(job.pts_ms as i64 * 10_000)?;
            sample.SetSampleDuration(job.duration_ms.max(1) as i64 * 10_000)?;
            // El primer frame ya es un keyframe: pedirlo lo dejaría pendiente
            // para el segundo (así lo hace NVENC).
            if job.keyframe && self.started {
                self.set(&CODECAPI_AVEncVideoForceKeyFrame, 1);
            }
            self.transform.ProcessInput(0, &sample, 0)?;
            self.started = true;
            Ok(())
        }
    }

    /// Recoge un frame codificado, si lo hay, y lo entrega. `false`: no había.
    unsafe fn pull(&mut self, on_packet: &mut PacketHandler) -> windows::core::Result<bool> {
        // SAFETY: el codificador es de este hilo. La salida es un local cuya muestra se recupera
        // (`ManuallyDrop::take`) antes de soltarlo.
        unsafe {
            for _ in 0..2 {
                let info = self.transform.GetOutputStreamInfo(0)?;
                let provides = info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0;
                let sample = if provides {
                    None
                } else {
                    let sample = MFCreateSample()?;
                    let fallback = self.size.0 * self.size.1 * 2;
                    sample.AddBuffer(&MFCreateMemoryBuffer(if info.cbSize > 0 { info.cbSize } else { fallback })?)?;
                    Some(sample)
                };
                let mut output = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: ManuallyDrop::new(sample),
                    dwStatus: 0,
                    pEvents: ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let result = self.transform.ProcessOutput(0, &mut output, &mut status);
                let sample = ManuallyDrop::take(&mut output[0].pSample);
                drop(ManuallyDrop::take(&mut output[0].pEvents));
                match result {
                    Ok(()) => {}
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(false),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                        let kind = self.transform.GetOutputAvailableType(0, 0)?;
                        self.transform.SetOutputType(0, &kind, 0)?;
                        self.parameter_sets.clear();
                        continue;
                    }
                    Err(e) => return Err(e),
                }
                let Some(sample) = sample else { return Ok(true) };
                self.deliver(&sample, on_packet)?;
                return Ok(true);
            }
            Ok(false)
        }
    }

    unsafe fn deliver(&mut self, sample: &IMFSample, on_packet: &mut PacketHandler) -> windows::core::Result<()> {
        // SAFETY: `blob` lo reserva Media Foundation con `len` bytes: se copia y se libera una vez. Mientras
        // `buffer` está bloqueado, `data` apunta a `len` bytes válidos.
        unsafe {
            let pts_ms = sample.GetSampleTime().unwrap_or(0) / 10_000;
            let dts_ms = sample.GetUINT64(&MFSampleExtension_DecodeTimestamp).map_or(pts_ms, |t| t as i64 / 10_000);
            let keyframe = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            if self.parameter_sets.is_empty()
                && let Ok(kind) = self.transform.GetOutputCurrentType(0)
            {
                let mut blob = std::ptr::null_mut();
                let mut len = 0u32;
                if kind.GetAllocatedBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut blob, &mut len).is_ok() && !blob.is_null() {
                    self.parameter_sets = std::slice::from_raw_parts(blob, len as usize).to_vec();
                    CoTaskMemFree(Some(blob.cast()));
                }
            }
            let buffer = sample.ConvertToContiguousBuffer()?;
            let mut data = std::ptr::null_mut();
            let mut len = 0u32;
            buffer.Lock(&mut data, None, Some(&mut len))?;
            if !data.is_null() && len > 0 {
                // Mientras está bloqueado, `data` apunta a `len` bytes válidos.
                let data = std::slice::from_raw_parts(data, len as usize);
                on_packet(Packet { data, parameter_sets: &self.parameter_sets, pts_ms, dts_ms, keyframe });
            }
            let _ = buffer.Unlock();
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    #[test]
    fn encodes_bgra_textures_into_annex_b() {
        let Some(device) = Device::shared() else { return };
        let pixels: Vec<u8> = (0..320 * 240).flat_map(|i| [(i % 251) as u8, (i / 320) as u8, 128, 255]).collect();
        let texture = Arc::new(Texture::from_bgra(&device, 320, 240, &pixels, 320 * 4).unwrap());
        // Software, la GPU que compone y, si están, las de AMD e Intel.
        for (hardware, vendor) in [(false, None), (true, None), (true, Some(0x1002)), (true, Some(0x8086))] {
            let cfg = EncoderConfig {
                width: 320,
                height: 240,
                fps: 30,
                bitrate_bps: 800_000,
                codec: Codec::H264,
                profile: Profile::High,
                cbr: true,
                low_latency: true,
                quality: None,
                gop_frames: 60,
                hardware,
                vendor,
            };
            let packets = Arc::new(Mutex::new(Vec::<(usize, bool, bool)>::new()));
            let seen = packets.clone();
            let encoder = VideoEncoder::new(
                &device,
                &cfg,
                Box::new(move |p| {
                    let starts = p.data.starts_with(&[0, 0, 1]) || p.data.starts_with(&[0, 0, 0, 1]);
                    seen.lock().unwrap().push((p.data.len(), p.keyframe, starts));
                }),
            );
            let encoder = match encoder {
                Ok(encoder) => encoder,
                Err(e) if hardware => {
                    eprintln!("sin codificador por hardware: {e}");
                    continue;
                }
                Err(e) => panic!("sin codificador por software: {e}"),
            };
            eprintln!("codificador: {} (hardware: {})", encoder.name(), encoder.hardware());
            for i in 0..30u64 {
                // El codificador puede ir más lento que el bucle: se reintenta.
                let mut tries = 0;
                while !encoder.encode(texture.clone(), i * 33, 33, i == 0 || i == 20) {
                    std::thread::sleep(Duration::from_millis(5));
                    tries += 1;
                    assert!(tries < 400, "el codificador no acepta frames");
                }
            }
            for _ in 0..200 {
                if packets.lock().unwrap().len() >= 25 {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            drop(encoder);
            let packets = packets.lock().unwrap();
            assert!(packets.len() >= 25, "salieron {} paquetes", packets.len());
            assert!(packets[0].1, "el primero es un keyframe");
            assert!(packets.iter().all(|p| p.0 > 0 && p.2), "todos en Annex B");
            assert!(packets.iter().filter(|p| p.1).count() >= 2, "el keyframe pedido a mitad");
        }
    }

    #[test]
    fn cpu_conversion_uses_bt709_limited_range_and_scales() {
        // Mitad izquierda negra y derecha blanca, arriba; abajo, rojo puro. De 8×4 a 4×2.
        let mut bgra = Vec::new();
        for y in 0..4 {
            for x in 0..8 {
                bgra.extend_from_slice(match (y < 2, x < 4) {
                    (true, true) => &[0, 0, 0, 255],
                    (true, false) => &[255, 255, 255, 255],
                    (false, _) => &[0, 0, 255, 255],
                });
            }
        }
        let mut nv12 = vec![0u8; 4 * 2 * 3 / 2];
        bgra_to_nv12(&bgra, 8 * 4, (8, 4), &mut nv12, (4, 2));
        assert_eq!(&nv12[..8], &[16, 16, 235, 235, 63, 63, 63, 63], "luma");
        // Cada bloque de 2×2 mezcla una fila de blanco o negro con una de rojo.
        assert_eq!(&nv12[8..], &[115, 184, 115, 184], "croma");

        // Con el tamaño justo no hay mezcla; una salida pequeña no rompe nada.
        let mut same = vec![0u8; 8 * 4 * 3 / 2];
        bgra_to_nv12(&bgra, 8 * 4, (8, 4), &mut same, (8, 4));
        assert_eq!(&same[..8], &[16, 16, 16, 16, 235, 235, 235, 235]);
        assert_eq!(&same[32..36], &[128, 128, 128, 128], "negro y blanco no tienen color");
        bgra_to_nv12(&bgra, 8 * 4, (8, 4), &mut [0u8; 4], (8, 4));
    }

    #[test]
    fn cpu_conversion_matches_the_video_processor() {
        let Some(device) = Device::shared() else { return };
        assert!(startup());
        let (width, height) = (320u32, 240u32);
        // Degradados suaves: el filtro de escalado de cada controlador apenas cambia nada.
        let pixels: Vec<u8> = (0..width * height)
            .flat_map(|i| {
                let (x, y) = (i % width, i / width);
                [(x * 255 / width) as u8, (y * 255 / height) as u8, ((x + y) * 255 / (width + height)) as u8, 255]
            })
            .collect();
        let texture = Texture::from_bgra(&device, width, height, &pixels, width as usize * 4).unwrap();
        for size in [(width, height), (160, 120)] {
            let frame = |converter: &mut Converter| {
                let length = size.0 * size.1 * 3 / 2;
                // SAFETY: búfer y conversión de este hilo, del tamaño de un frame NV12 de `size`.
                unsafe {
                    let buffer = MFCreateMemoryBuffer(length).unwrap();
                    converter.convert(&texture, &buffer).unwrap();
                    let (mut data, mut current) = (std::ptr::null_mut(), 0u32);
                    buffer.Lock(&mut data, None, Some(&mut current)).unwrap();
                    let out = std::slice::from_raw_parts(data, current as usize).to_vec();
                    buffer.Unlock().unwrap();
                    out
                }
            };
            // SAFETY: dispositivo válido; los conversores se usan sólo en este hilo.
            let gpu = match unsafe { GpuConverter::new(&device, size, 30) } {
                Ok(gpu) => frame(&mut Converter::Gpu(gpu)),
                Err(e) => {
                    eprintln!("sin procesador de vídeo: {e}");
                    return;
                }
            };
            let cpu = frame(&mut Converter::Cpu(CpuConverter { device: device.clone(), size, staging: None }));
            assert_eq!(gpu.len(), cpu.len());
            let luma = (size.0 * size.1) as usize;
            let mean = |range: std::ops::Range<usize>| {
                range.clone().map(|i| (i32::from(gpu[i]) - i32::from(cpu[i])).abs()).sum::<i32>() as f32 / range.len() as f32
            };
            let (y, uv) = (mean(0..luma), mean(luma..gpu.len()));
            eprintln!("{size:?}: diferencia media Y {y:.2}, UV {uv:.2}");
            assert!(y < 2.0 && uv < 2.0, "{size:?}: Y {y:.2}, UV {uv:.2}");
        }
    }
}
