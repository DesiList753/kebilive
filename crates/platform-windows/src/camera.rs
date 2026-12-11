//! Cámaras con Media Foundation: un lector de origen entrega cada frame ya
//! descomprimido en BGRA (las cámaras USB suelen dar MJPEG o YUY2). Con el
//! dispositivo de la GPU, la conversión se hace allí y el frame se copia de
//! textura a textura; si no, se sube desde la memoria. El BGR de 24 bits de
//! cámaras virtuales como Iriun se sube tal cual y se convierte con un shader.

use crate::d3d::{Bgr24, Device, Texture, TexturePool};
use crate::media::copy_from_gpu;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::core::{BOOL, GUID, HSTRING, Interface, PWSTR};

/// Cámara conectada.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Camera {
    /// Enlace simbólico del dispositivo: estable mientras siga en el mismo puerto.
    pub id: String,
    pub name: String,
}

/// Cámaras conectadas, en el orden del sistema.
pub fn cameras() -> Vec<Camera> {
    if !crate::mf::startup() {
        return Vec::new();
    }
    // SAFETY: la lista la reserva Media Foundation; se vacía y se libera aquí.
    unsafe {
        let Some(attributes) = video_capture_attributes(None) else { return Vec::new() };
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        if MFEnumDeviceSources(&attributes, &mut list, &mut count).is_err() || list.is_null() {
            return Vec::new();
        }
        let found: Vec<IMFActivate> = (0..count as usize).filter_map(|i| (*list.add(i)).take()).collect();
        CoTaskMemFree(Some(list.cast()));
        found
            .iter()
            .filter_map(|activate| {
                let id = string_of(activate, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK)?;
                let name = string_of(activate, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME).unwrap_or_else(|| "Cámara".into());
                Some(Camera { id, name })
            })
            .collect()
    }
}

/// Atributos que piden dispositivos de captura de vídeo; con `id`, ése en concreto.
unsafe fn video_capture_attributes(id: Option<&str>) -> Option<IMFAttributes> {
    let mut attributes = None;
    // SAFETY: el puntero de salida apunta a un `Option` local y las cadenas
    // viven durante la llamada, que las copia.
    unsafe {
        MFCreateAttributes(&mut attributes, 2).ok()?;
        let attributes = attributes?;
        attributes.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID).ok()?;
        if let Some(id) = id {
            attributes.SetString(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK, &HSTRING::from(id)).ok()?;
        }
        Some(attributes)
    }
}

unsafe fn string_of(activate: &IMFActivate, key: &GUID) -> Option<String> {
    let mut text = PWSTR::null();
    let mut len = 0u32;
    // SAFETY: la cadena la reserva Media Foundation; se copia y se libera aquí.
    unsafe {
        activate.GetAllocatedString(key, &mut text, &mut len).ok()?;
        if text.is_null() {
            return None;
        }
        let value = String::from_utf16_lossy(std::slice::from_raw_parts(text.0, len as usize));
        CoTaskMemFree(Some(text.0.cast()));
        Some(value)
    }
}

/// Captura de una cámara mientras existe; al soltarla se detiene.
pub struct CameraCapture {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// La cámara dejó de entregar (desconectada o en uso por otro programa).
    closed: Arc<AtomicBool>,
}

impl CameraCapture {
    /// Abre la cámara `id` en el modo más cercano a `height` líneas y `fps`.
    /// Con cada frame se pregunta a `wanted`; si lo quiere, se sube a una
    /// textura y se entrega a `on_frame` (desde el hilo de la cámara).
    /// Devuelve `None` si no se pudo abrir (el motivo queda en el registro).
    pub fn start(
        device: &Arc<Device>,
        id: &str,
        height: u32,
        fps: u32,
        wanted: impl Fn() -> bool + Send + 'static,
        on_frame: impl Fn(Arc<Texture>) + Send + 'static,
    ) -> Option<Self> {
        if !crate::mf::startup() {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let closed = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<bool>();
        let (device, id, stop_flag, closed_flag) = (device.clone(), id.to_string(), stop.clone(), closed.clone());
        let thread = std::thread::Builder::new()
            .name("kebilive-camera".into())
            .spawn(move || {
                // SAFETY: se empareja con `CoUninitialize` al salir si tuvo éxito.
                let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
                // En la GPU si se puede: Media Foundation (o `Bgr24`) convierte allí
                // cada frame a BGRA y sólo se copia de textura a textura. Si no, por memoria.
                let mut bgr24 = Bgr24::new(&device);
                // SAFETY: Media Foundation está iniciado y COM también en este hilo.
                let opened = unsafe { Reader::open(&id, height, fps, Some(&device), bgr24.is_some()) }.or_else(|e| {
                    log::info!("Cámara sin la GPU ({e}): se lee por memoria");
                    // SAFETY: como arriba.
                    unsafe { Reader::open(&id, height, fps, None, false) }
                });
                if let Err(e) = &opened {
                    log::warn!("No se pudo abrir la cámara {id}: {e}");
                }
                let _ = ready_tx.send(opened.is_ok());
                if let Ok(mut reader) = opened {
                    log::info!("Cámara abierta: {}×{} {}", reader.width, reader.height, reader.mode);
                    // Texturas que se reutilizan cuando nadie retiene ya su frame:
                    // en 4K, crear una por frame son 33 MB de la GPU 30 veces por segundo.
                    let mut textures = TexturePool::new(true);
                    let mut pixels = Vec::new();
                    let (mut reported, mut failed) = (false, false);
                    while !stop_flag.load(Ordering::Relaxed) {
                        // SAFETY: el lector vive en este hilo.
                        match unsafe { reader.read(&wanted) } {
                            Ok(Some(sample)) => {
                                let Some(texture) = textures.next(&device, reader.width, reader.height) else { continue };
                                // SAFETY: muestra del lector de este hilo, del tamaño de `texture`.
                                match unsafe { reader.upload(&sample, &texture, bgr24.as_mut(), &mut pixels) } {
                                    Some(how) => {
                                        if !std::mem::replace(&mut reported, true) {
                                            log::info!("Cámara: frames {how}");
                                        }
                                        on_frame(texture);
                                    }
                                    None if !std::mem::replace(&mut failed, true) => {
                                        log::warn!("Cámara: un frame no se pudo llevar a la GPU");
                                    }
                                    None => {}
                                }
                            }
                            Ok(None) => {}
                            Err(e) => {
                                log::warn!("La cámara dejó de entregar: {e}");
                                break;
                            }
                        }
                    }
                    closed_flag.store(true, Ordering::Relaxed);
                    drop(reader);
                }
                if initialized {
                    // SAFETY: empareja el `CoInitializeEx` de este hilo; los
                    // objetos COM creados aquí ya se han soltado.
                    unsafe { CoUninitialize() };
                }
            })
            .ok()?;
        let capture = Self { stop, thread: Some(thread), closed };
        ready_rx.recv().ok().filter(|&started| started).map(|_| capture)
    }

    /// ¿Dejó de entregar la cámara? Hay que abrir otra captura para seguir.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

impl Drop for CameraCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        // El hilo sale con el siguiente frame (o al fallar la lectura).
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Modo nativo de una cámara.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Mode {
    width: u32,
    height: u32,
    fps: f64,
    /// Comprimido (MJPEG, H.264): cuesta CPU descomprimirlo.
    compressed: bool,
}

/// Orden de preferencia de un modo (menor es mejor): el alto justo por encima
/// del pedido (o el mayor por debajo), luego los fps más cercanos sin quedarse
/// corto, y a igualdad sin comprimir.
fn rank(mode: &Mode, height: u32, fps: u32) -> (u8, u32, u8, u32, bool) {
    let (short, distance) = if mode.height >= height { (0, mode.height - height) } else { (1, height - mode.height) };
    let wanted = f64::from(fps);
    let (slow, off) = if mode.fps + 0.5 >= wanted { (0, mode.fps - wanted) } else { (1, wanted - mode.fps) };
    (short, distance, slow, (off.max(0.0) * 100.0) as u32, mode.compressed)
}

fn pick(modes: &[Mode], height: u32, fps: u32) -> Option<usize> {
    (0..modes.len()).min_by_key(|&i| rank(&modes[i], height, fps))
}

const VIDEO_STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

struct Reader {
    source: IMFMediaSource,
    reader: IMFSourceReader,
    width: u32,
    height: u32,
    /// Bytes por fila del búfer; negativo si la imagen llega de abajo arriba.
    stride: i32,
    /// Los frames llegan en B-G-R de 24 bits, para convertirlos con `Bgr24`.
    packed: bool,
    mode: String,
}

impl Reader {
    /// Con `gpu`, los frames salen en texturas de ese dispositivo; con
    /// `bgr24`, los de 24 bits llegan tal cual, para convertirlos con `Bgr24`.
    unsafe fn open(id: &str, height: u32, fps: u32, gpu: Option<&Device>, bgr24: bool) -> Result<Self, String> {
        // SAFETY: llamadas COM con punteros a locales válidos durante cada una.
        unsafe {
            let attributes = video_capture_attributes(Some(id)).ok_or("sin atributos")?;
            let source = MFCreateDeviceSource(&attributes).map_err(|e| format!("no se abre el dispositivo: {e}"))?;
            let opened = Self::read_from(source.clone(), height, fps, gpu, bgr24);
            if opened.is_err() {
                let _ = source.Shutdown();
            }
            opened
        }
    }

    unsafe fn read_from(
        source: IMFMediaSource,
        height: u32,
        fps: u32,
        gpu: Option<&Device>,
        bgr24: bool,
    ) -> Result<Self, String> {
        // SAFETY: ver `open`.
        unsafe {
            let mut types = Vec::new();
            let mut modes = Vec::new();
            for native in native_types(&source)? {
                let Ok(size) = native.GetUINT64(&MF_MT_FRAME_SIZE) else { continue };
                let rate = native.GetUINT64(&MF_MT_FRAME_RATE).unwrap_or((30 << 32) | 1);
                let (num, den) = ((rate >> 32) as u32, rate as u32);
                let subtype = native.GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
                modes.push(Mode {
                    width: (size >> 32) as u32,
                    height: size as u32,
                    fps: if den == 0 { 30.0 } else { f64::from(num) / f64::from(den) },
                    compressed: subtype == MFVideoFormat_MJPG || subtype == MFVideoFormat_H264,
                });
                types.push(native);
            }
            let chosen = pick(&modes, height, fps).ok_or("la cámara no ofrece ningún modo de vídeo")?;
            let m = modes[chosen];
            // Las cámaras virtuales como Iriun dan B-G-R de 24 bits sin comprimir.
            // Media Foundation lo convierte en la CPU (en 4K, medio núcleo); la
            // GPU lo hace casi gratis, así que llega tal cual.
            let native = types[chosen].GetGUID(&MF_MT_SUBTYPE).unwrap_or_default();
            let packed = bgr24 && native == MFVideoFormat_RGB24 && m.width <= Bgr24::MAX_WIDTH;

            let mut options = None;
            MFCreateAttributes(&mut options, 3).map_err(|e| e.to_string())?;
            let options = options.ok_or("sin atributos")?;
            // Deja que el lector descomprima y convierta a BGRA.
            options.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1).map_err(|e| e.to_string())?;
            options.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 0).map_err(|e| e.to_string())?;
            // Con el gestor, el lector sólo entrega formatos de textura: no 24 bits.
            if let Some(gpu) = gpu.filter(|_| !packed) {
                let (mut token, mut manager) = (0u32, None);
                MFCreateDXGIDeviceManager(&mut token, &mut manager).map_err(|e| e.to_string())?;
                let manager = manager.ok_or("sin gestor de dispositivo")?;
                manager.ResetDevice(&gpu.device, token).map_err(|e| e.to_string())?;
                options.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &manager).map_err(|e| e.to_string())?;
            }
            let reader = MFCreateSourceReaderFromMediaSource(&source, &options).map_err(|e| format!("sin lector: {e}"))?;
            reader.SetCurrentMediaType(VIDEO_STREAM, None, &types[chosen]).map_err(|e| format!("modo rechazado: {e}"))?;

            let output = MFCreateMediaType().map_err(|e| e.to_string())?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
            // En la GPU, con alfa: el relleno de RGB32 no se puede copiar a una textura BGRA.
            let subtype = match (packed, gpu.is_some()) {
                (true, _) => MFVideoFormat_RGB24,
                (false, true) => MFVideoFormat_ARGB32,
                (false, false) => MFVideoFormat_RGB32,
            };
            output.SetGUID(&MF_MT_SUBTYPE, &subtype).map_err(|e| e.to_string())?;
            reader.SetCurrentMediaType(VIDEO_STREAM, None, &output).map_err(|e| format!("no se puede convertir a BGRA: {e}"))?;

            let format = if m.compressed { " (comprimido)" } else if packed { " (BGR de 24 bits)" } else { "" };
            let mode = format!("a {:.0} fps{format}", m.fps);
            let mut this = Self { source, reader, width: 0, height: 0, stride: 0, packed, mode };
            this.refresh_format()?;
            Ok(this)
        }
    }

    /// Lee el tamaño y la orientación de lo que entrega el lector.
    unsafe fn refresh_format(&mut self) -> Result<(), String> {
        // SAFETY: llamadas COM sobre el lector de este hilo.
        (self.width, self.height, self.stride) = unsafe { video_format(&self.reader, VIDEO_STREAM) }?;
        Ok(())
    }

    /// Espera el siguiente frame, en el formato que se pidió al lector.
    /// `Ok(None)` si no había frame o nadie lo quería.
    unsafe fn read(&mut self, wanted: &impl Fn() -> bool) -> Result<Option<IMFSample>, String> {
        // SAFETY: los punteros de salida apuntan a locales.
        unsafe {
            let mut flags = 0u32;
            let mut sample = None;
            self.reader
                .ReadSample(VIDEO_STREAM, 0, None, Some(&mut flags), None, Some(&mut sample))
                .map_err(|e| e.to_string())?;
            if flags & (MF_SOURCE_READERF_ERROR.0 | MF_SOURCE_READERF_ENDOFSTREAM.0) as u32 != 0 {
                return Err("fin del flujo".into());
            }
            if flags & (MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 | MF_SOURCE_READERF_NATIVEMEDIATYPECHANGED.0) as u32 != 0 {
                self.refresh_format()?;
            }
            Ok(sample.filter(|_| wanted()))
        }
    }

    /// Lleva a `texture` (del tamaño del vídeo, en la que se puede dibujar) el
    /// frame de `sample`. Devuelve cómo, para el registro, o `None` si no se pudo.
    ///
    /// # Safety
    /// `sample` tiene que venir de `read`, en este mismo hilo.
    unsafe fn upload(
        &self,
        sample: &IMFSample,
        texture: &Texture,
        bgr24: Option<&mut Bgr24>,
        pixels: &mut Vec<u8>,
    ) -> Option<&'static str> {
        let (width, height) = (self.width as usize, self.height as usize);
        // SAFETY: la muestra está en el formato que se pidió al lector (BGR de
        // 24 bits si `packed`; si no, BGRA en la GPU o RGB32 en memoria) y
        // `with_rows` garantiza las filas que recibe la conversión.
        unsafe {
            if self.packed {
                let bgr24 = bgr24?;
                let convert = |top, pitch| bgr24.convert(top, pitch, texture);
                let converted = with_rows(sample, width * 3, height, self.stride, convert).ok()?;
                return converted.then_some("BGR de 24 bits convertidos en la GPU");
            }
            if copy_from_gpu(sample, texture) {
                return Some("en la GPU");
            }
            let copied = copy_rgb32(sample, self.width, self.height, self.stride, pixels).ok()?;
            (copied && texture.write_bgra(pixels, width * 4)).then_some("por memoria")
        }
    }
}

/// Modos nativos del primer flujo de vídeo de `source`, sin abrir un lector:
/// según el que se elija, el lector se crea con el gestor de la GPU o sin él.
unsafe fn native_types(source: &IMFMediaSource) -> Result<Vec<IMFMediaType>, String> {
    // SAFETY: llamadas COM sobre un origen válido; los punteros de salida
    // apuntan a locales.
    unsafe {
        let presentation = source.CreatePresentationDescriptor().map_err(|e| e.to_string())?;
        for index in 0..presentation.GetStreamDescriptorCount().map_err(|e| e.to_string())? {
            let (mut selected, mut stream) = (BOOL(0), None);
            presentation.GetStreamDescriptorByIndex(index, &mut selected, &mut stream).map_err(|e| e.to_string())?;
            let Some(handler) = stream.and_then(|s| s.GetMediaTypeHandler().ok()) else { continue };
            if handler.GetMajorType().ok() != Some(MFMediaType_Video) {
                continue;
            }
            let count = handler.GetMediaTypeCount().map_err(|e| e.to_string())?;
            return Ok((0..count).filter_map(|i| handler.GetMediaTypeByIndex(i).ok()).collect());
        }
        Err("la cámara no tiene vídeo".into())
    }
}

/// Tamaño y paso por fila (negativo: de abajo arriba) del vídeo RGB (de 32 o
/// 24 bits) que entrega `reader` en `stream`.
///
/// # Safety
/// Hay que llamarla desde el hilo que usa el lector.
pub(crate) unsafe fn video_format(reader: &IMFSourceReader, stream: u32) -> Result<(u32, u32, i32), String> {
    // SAFETY: llamadas COM sobre un lector válido.
    unsafe {
        let current = reader.GetCurrentMediaType(stream).map_err(|e| e.to_string())?;
        let size = current.GetUINT64(&MF_MT_FRAME_SIZE).map_err(|e| e.to_string())?;
        let (width, height) = ((size >> 32) as u32, size as u32);
        if width == 0 || height == 0 || width > 16384 || height > 16384 {
            return Err(format!("tamaño de vídeo no válido: {width}×{height}"));
        }
        // Sin el dato, RGB en memoria va de abajo arriba, en filas múltiplo de 4 bytes.
        let bytes = if current.GetGUID(&MF_MT_SUBTYPE) == Ok(MFVideoFormat_RGB24) { 3 } else { 4 };
        let row = (width as i32 * bytes + 3) & !3;
        let stride = current.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(-row, |s| s as i32);
        Ok((width, height, stride))
    }
}

/// Copia la imagen RGB32 de `sample` (de `width`×`height`) a `pixels`: filas
/// B-G-R-A de arriba abajo con el alfa opaco. `Ok(false)` si el búfer no
/// tiene el tamaño esperado.
///
/// # Safety
/// `sample` debe ser una muestra de vídeo RGB32 en memoria del tamaño indicado.
pub(crate) unsafe fn copy_rgb32(sample: &IMFSample, width: u32, height: u32, stride: i32, pixels: &mut Vec<u8>) -> Result<bool, String> {
    let (width, height) = (width as usize, height as usize);
    pixels.resize(width * height * 4, 0);
    // SAFETY: `with_rows` garantiza las filas que lee `copy_rows`.
    unsafe {
        with_rows(sample, width * 4, height, stride, |first, pitch| {
            copy_rows(first, pitch, width, height, pixels);
            true
        })
    }
}

/// Bloquea la imagen de `sample` y llama a `f` con su fila de arriba y el paso
/// entre filas (negativo si van de abajo arriba): hay `height` filas de al
/// menos `row` bytes legibles mientras dura la llamada. Devuelve lo que
/// devuelve `f`, o `Ok(false)` si el búfer no tiene ese tamaño.
///
/// # Safety
/// `sample` debe ser una muestra de vídeo en memoria con filas de `stride` bytes.
unsafe fn with_rows(
    sample: &IMFSample,
    row: usize,
    height: usize,
    stride: i32,
    f: impl FnOnce(*const u8, isize) -> bool,
) -> Result<bool, String> {
    // SAFETY: el búfer sólo se lee mientras está bloqueado y dentro de sus
    // límites (comprobados antes de llamar a `f`).
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().map_err(|e| e.to_string())?;
        if let Ok(planar) = buffer.cast::<IMF2DBuffer>() {
            let mut first: *mut u8 = std::ptr::null_mut();
            let mut pitch = 0i32;
            planar.Lock2D(&mut first, &mut pitch).map_err(|e| e.to_string())?;
            // `first` es la fila de arriba; con paso negativo las siguientes
            // quedan antes en memoria, dentro del búfer.
            let done = !first.is_null() && pitch.unsigned_abs() as usize >= row && f(first, pitch as isize);
            let _ = planar.Unlock2D();
            return Ok(done);
        }

        let mut data: *mut u8 = std::ptr::null_mut();
        let mut len = 0u32;
        buffer.Lock(&mut data, None, Some(&mut len)).map_err(|e| e.to_string())?;
        let pitch = stride.unsigned_abs() as usize;
        let fits = !data.is_null() && pitch >= row && len as usize >= pitch * (height - 1) + row;
        // De abajo arriba, la fila de arriba es la última del búfer.
        let done = fits && f(if stride < 0 { data.add(pitch * (height - 1)) } else { data }, stride as isize);
        let _ = buffer.Unlock();
        Ok(done)
    }
}

/// Copia `height` filas de `width` píxeles desde `first` (avanzando `pitch`
/// bytes por fila) a `out`, con el alfa opaco: RGB32 no define ese byte.
///
/// # Safety
/// Cada fila `first + y·pitch` debe tener `width·4` bytes legibles.
unsafe fn copy_rows(first: *const u8, pitch: isize, width: usize, height: usize, out: &mut [u8]) {
    for (y, line) in out.chunks_exact_mut(width * 4).take(height).enumerate() {
        // SAFETY: garantizado por quien llama.
        let row = unsafe { std::slice::from_raw_parts(first.offset(y as isize * pitch), width * 4) };
        for (to, from) in line.chunks_exact_mut(4).zip(row.chunks_exact(4)) {
            to[0] = from[0];
            to[1] = from[1];
            to[2] = from[2];
            to[3] = 0xFF;
        }
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        // SAFETY: apaga el origen para soltar la cámara (se apaga su luz).
        unsafe {
            let _ = self.source.Shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(height: u32, fps: f64, compressed: bool) -> Mode {
        Mode { width: height * 16 / 9, height, fps, compressed }
    }

    #[test]
    fn picks_the_mode_closest_to_the_canvas() {
        let modes = [
            mode(2160, 30.0, true),
            mode(1080, 30.0, true),
            mode(1080, 60.0, true),
            mode(1080, 5.0, false),
            mode(720, 30.0, false),
            mode(720, 30.0, true),
            mode(480, 30.0, false),
        ];
        // El alto del lienzo a sus fps; mejor comprimido a 30 que sin comprimir a 5.
        assert_eq!(pick(&modes, 1080, 30), Some(1));
        assert_eq!(pick(&modes, 1080, 60), Some(2));
        // A igualdad, sin comprimir.
        assert_eq!(pick(&modes, 720, 30), Some(4));
        // Sin modo tan alto, el mayor; sin modo tan bajo, el menor por encima.
        assert_eq!(pick(&modes[4..], 1080, 30), Some(0));
        assert_eq!(pick(&modes, 360, 30), Some(6));
        assert_eq!(pick(&[], 1080, 30), None);
    }

    #[test]
    fn copies_rows_top_down_with_opaque_alpha() {
        // 2×2 de abajo arriba: en memoria primero la fila de abajo.
        let bottom_up = [1u8, 2, 3, 0, 4, 5, 6, 0, 7, 8, 9, 0, 10, 11, 12, 0];
        let mut out = vec![0u8; 16];
        // SAFETY: la fila de arriba empieza en el byte 8 y el paso es -8.
        unsafe { copy_rows(bottom_up.as_ptr().add(8), -8, 2, 2, &mut out) };
        assert_eq!(out, [7, 8, 9, 255, 10, 11, 12, 255, 1, 2, 3, 255, 4, 5, 6, 255]);
    }

    #[test]
    fn lists_cameras_without_failing() {
        for camera in cameras() {
            assert!(!camera.id.is_empty());
            println!("{camera:?}");
        }
    }

    /// Con `KEBILIVE_TEST_CAMERA=<id>` (o `1` para la primera), la abre y
    /// comprueba que entrega frames opacos sin crear una textura por frame.
    #[test]
    fn captures_frames_from_a_camera() {
        let Ok(wanted) = std::env::var("KEBILIVE_TEST_CAMERA") else { return };
        let id = if wanted == "1" { cameras().first().expect("sin cámaras").id.clone() } else { wanted };
        let device = Device::shared().expect("sin GPU");
        let (tx, rx) = std::sync::mpsc::channel::<Arc<Texture>>();
        let tx = std::sync::Mutex::new(tx);
        let capture = CameraCapture::start(&device, &id, 1080, 30, || true, move |frame| {
            let _ = tx.lock().unwrap().send(frame);
        })
        .expect("no se abrió la cámara");
        let start = std::time::Instant::now();
        let mut frames = Vec::new();
        while start.elapsed() < std::time::Duration::from_secs(3) {
            if let Ok(frame) = rx.recv_timeout(std::time::Duration::from_secs(1)) {
                // Se sueltan enseguida, como hace el motor: las texturas vuelven al grupo.
                frames.push(Arc::as_ptr(&frame) as usize);
            }
        }
        let last = rx.recv_timeout(std::time::Duration::from_secs(1)).expect("sin frames");
        drop(capture);
        let pixels = last.read_bgra().expect("no se lee el frame");
        assert!(pixels.chunks_exact(4).all(|p| p[3] == 255), "alfa no opaco");
        let mean = pixels.iter().map(|&b| b as u64).sum::<u64>() as f64 / pixels.len() as f64;
        let count = frames.len();
        frames.sort_unstable();
        frames.dedup();
        let (width, height, textures) = (last.width(), last.height(), frames.len());
        println!("{count} frames de {width}×{height} en 3 s, media {mean:.0}, texturas distintas: {textures}");
        assert!(count > 10, "pocos frames");
        assert!(frames.len() <= 6, "una textura nueva por frame");
    }
}
