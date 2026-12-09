//! Cámaras con Media Foundation: un lector de origen entrega cada frame ya
//! descomprimido en BGRA (las cámaras USB suelen dar MJPEG o YUY2) y se sube
//! a una textura de la GPU.

use crate::d3d::{Device, Texture};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree, CoUninitialize};
use windows::core::{GUID, HSTRING, Interface, PWSTR};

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
            .name("midulive-camera".into())
            .spawn(move || {
                // SAFETY: se empareja con `CoUninitialize` al salir si tuvo éxito.
                let initialized = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
                // SAFETY: Media Foundation está iniciado y COM también en este hilo.
                let opened = unsafe { Reader::open(&id, height, fps) };
                if let Err(e) = &opened {
                    log::warn!("No se pudo abrir la cámara {id}: {e}");
                }
                let _ = ready_tx.send(opened.is_ok());
                if let Ok(mut reader) = opened {
                    log::info!("Cámara abierta: {}×{} {}", reader.width, reader.height, reader.mode);
                    let mut pixels = Vec::new();
                    while !stop_flag.load(Ordering::Relaxed) {
                        // SAFETY: el lector vive en este hilo y `pixels` es suyo.
                        match unsafe { reader.read(&mut pixels, &wanted) } {
                            Ok(true) => {
                                let (w, h) = (reader.width, reader.height);
                                if let Some(texture) = Texture::from_bgra(&device, w, h, &pixels, w as usize * 4) {
                                    on_frame(Arc::new(texture));
                                }
                            }
                            Ok(false) => {}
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
    mode: String,
}

impl Reader {
    unsafe fn open(id: &str, height: u32, fps: u32) -> Result<Self, String> {
        // SAFETY: llamadas COM con punteros a locales válidos durante cada una.
        unsafe {
            let attributes = video_capture_attributes(Some(id)).ok_or("sin atributos")?;
            let source = MFCreateDeviceSource(&attributes).map_err(|e| format!("no se abre el dispositivo: {e}"))?;
            let opened = Self::read_from(source.clone(), height, fps);
            if opened.is_err() {
                let _ = source.Shutdown();
            }
            opened
        }
    }

    unsafe fn read_from(source: IMFMediaSource, height: u32, fps: u32) -> Result<Self, String> {
        // SAFETY: ver `open`.
        unsafe {
            let mut options = None;
            MFCreateAttributes(&mut options, 2).map_err(|e| e.to_string())?;
            let options = options.ok_or("sin atributos")?;
            // Deja que el lector descomprima y convierta a BGRA.
            options.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1).map_err(|e| e.to_string())?;
            options.SetUINT32(&MF_READWRITE_DISABLE_CONVERTERS, 0).map_err(|e| e.to_string())?;
            let reader = MFCreateSourceReaderFromMediaSource(&source, &options).map_err(|e| format!("sin lector: {e}"))?;

            let mut types = Vec::new();
            let mut modes = Vec::new();
            for index in 0.. {
                let Ok(native) = reader.GetNativeMediaType(VIDEO_STREAM, index) else { break };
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
            reader.SetCurrentMediaType(VIDEO_STREAM, None, &types[chosen]).map_err(|e| format!("modo rechazado: {e}"))?;

            let output = MFCreateMediaType().map_err(|e| e.to_string())?;
            output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
            output.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32).map_err(|e| e.to_string())?;
            reader.SetCurrentMediaType(VIDEO_STREAM, None, &output).map_err(|e| format!("no se puede convertir a BGRA: {e}"))?;

            let m = modes[chosen];
            let mode = format!("a {:.0} fps{}", m.fps, if m.compressed { " (comprimido)" } else { "" });
            let mut this = Self { source, reader, width: 0, height: 0, stride: 0, mode };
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

    /// Espera el siguiente frame. `Ok(true)` si dejó en `pixels` sus filas
    /// B-G-R-A de arriba abajo; `Ok(false)` si no había frame o nadie lo quería.
    unsafe fn read(&mut self, pixels: &mut Vec<u8>, wanted: &impl Fn() -> bool) -> Result<bool, String> {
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
            let Some(sample) = sample else { return Ok(false) };
            if !wanted() {
                return Ok(false);
            }
            copy_rgb32(&sample, self.width, self.height, self.stride, pixels)
        }
    }
}

/// Tamaño y paso por fila (negativo: de abajo arriba) del vídeo RGB32 que
/// entrega `reader` en `stream`.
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
        // Sin el dato, RGB32 en memoria va de abajo arriba.
        let stride = current.GetUINT32(&MF_MT_DEFAULT_STRIDE).map_or(-(width as i32 * 4), |s| s as i32);
        Ok((width, height, stride))
    }
}

/// Copia la imagen RGB32 de `sample` (de `width`×`height`) a `pixels`: filas
/// B-G-R-A de arriba abajo con el alfa opaco. `Ok(false)` si el búfer no
/// tiene el tamaño esperado.
///
/// # Safety
/// `sample` debe ser una muestra de vídeo RGB32 del tamaño indicado.
pub(crate) unsafe fn copy_rgb32(sample: &IMFSample, width: u32, height: u32, stride: i32, pixels: &mut Vec<u8>) -> Result<bool, String> {
    // SAFETY: el búfer sólo se lee mientras está bloqueado y dentro de sus
    // límites (ver `copy_rows`).
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer().map_err(|e| e.to_string())?;
        let (width, height) = (width as usize, height as usize);
        pixels.resize(width * height * 4, 0);

        if let Ok(planar) = buffer.cast::<IMF2DBuffer>() {
            let mut first: *mut u8 = std::ptr::null_mut();
            let mut pitch = 0i32;
            planar.Lock2D(&mut first, &mut pitch).map_err(|e| e.to_string())?;
            let copied = !first.is_null() && pitch.unsigned_abs() as usize >= width * 4;
            if copied {
                // `first` es la fila de arriba; con paso negativo las
                // siguientes quedan antes en memoria, dentro del búfer.
                copy_rows(first, pitch as isize, width, height, pixels);
            }
            let _ = planar.Unlock2D();
            return Ok(copied);
        }

        let mut data: *mut u8 = std::ptr::null_mut();
        let mut len = 0u32;
        buffer.Lock(&mut data, None, Some(&mut len)).map_err(|e| e.to_string())?;
        let pitch = stride.unsigned_abs() as usize;
        let copied = !data.is_null() && pitch >= width * 4 && len as usize >= pitch * (height - 1) + width * 4;
        if copied {
            // De abajo arriba, la fila de arriba es la última del búfer.
            let first = if stride < 0 { data.add(pitch * (height - 1)) } else { data };
            copy_rows(first, stride as isize, width, height, pixels);
        }
        let _ = buffer.Unlock();
        Ok(copied)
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
}
