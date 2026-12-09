//! Archivos de vídeo con Media Foundation: un lector de origen descodifica la
//! imagen (a BGRA, en una textura) y el sonido (a PCM float intercalado), cada
//! pista a su ritmo.
//!
//! La imagen se descodifica y se convierte en la GPU del compositor (DXVA)
//! siempre que el códec lo permite; si no, por software y se sube a la textura.

use crate::camera::{copy_rgb32, video_format};
use crate::d3d::{Device, Texture, TexturePool};
use std::cell::{Cell, RefCell};
use std::sync::Arc;
use std::time::Duration;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Media::MediaFoundation::*;
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, HSTRING, Interface};

const VIDEO_STREAM: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO_STREAM: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const ALL_STREAMS: u32 = MF_SOURCE_READER_ALL_STREAMS.0 as u32;
const MEDIA_SOURCE: u32 = MF_SOURCE_READER_MEDIASOURCE.0 as u32;

/// Un archivo de vídeo: lo que se sabe de él sin reproducirlo.
pub struct Asset {
    path: String,
    duration: f64,
    audio: bool,
}

impl Asset {
    /// Abre `path` lo justo para conocer su duración y si trae sonido. Si no
    /// se puede leer, la duración es 0 y fallará al pedir un lector.
    pub fn open(path: &str) -> Self {
        let mut asset = Self { path: path.to_string(), duration: 0.0, audio: false };
        // SAFETY: llamadas COM con punteros a locales.
        unsafe {
            if let Ok(reader) = open_reader(path, None) {
                asset.audio = reader.GetNativeMediaType(AUDIO_STREAM, 0).is_ok();
                let ticks = reader.GetPresentationAttribute(MEDIA_SOURCE, &MF_PD_DURATION).ok().and_then(|v| u64::try_from(&v).ok());
                asset.duration = ticks.map_or(0.0, |ticks| ticks as f64 / 1.0e7);
            }
        }
        asset
    }

    /// Duración en segundos (0 si no se conoce).
    pub fn duration_secs(&self) -> f64 {
        self.duration
    }

    pub fn has_audio(&self) -> bool {
        self.audio
    }

    /// Ancho y alto de la imagen tal y como se reproduce. `None` si no trae
    /// vídeo o no se puede descodificar.
    pub fn video_size(&self) -> Option<(u32, u32)> {
        // SAFETY: como en `reader`.
        let reader = unsafe { Reader::open(&self.path, Duration::ZERO, true, false, 48_000, 2) }.ok()?;
        let (width, height, _) = reader.format.get();
        (width > 0 && height > 0).then_some((width, height))
    }

    /// Lector desde `start`, con imagen sólo si `with_video`. El sonido sale
    /// en PCM float intercalado a `sample_rate` Hz y `channels` canales.
    ///
    /// El lector arranca en el fotograma clave anterior a `start`, y en algunos
    /// contenedores (MKV, WMV) el sonido también: lo que quede antes de `start`
    /// lo descarta quien reproduce, por su hora.
    pub fn reader(&self, start: Duration, with_video: bool, sample_rate: u32, channels: u32) -> Result<Reader, String> {
        // SAFETY: Media Foundation se inicia en `open_reader`; el lector se
        // usa sólo desde este hilo.
        unsafe { Reader::open(&self.path, start, with_video, self.audio, sample_rate, channels) }
            .map_err(|e| format!("No se pudo leer el vídeo {}: {e}", self.path))
    }
}

/// Abre el archivo. Con `gpu`, la imagen se descodifica y se convierte en ese
/// dispositivo, y cada fotograma sale ya como textura.
unsafe fn open_reader(path: &str, gpu: Option<&Device>) -> Result<IMFSourceReader, String> {
    if !crate::mf::startup() {
        return Err("Media Foundation no está disponible".into());
    }
    // SAFETY: los punteros de salida apuntan a locales y la ruta vive durante la llamada.
    unsafe {
        let mut options = None;
        MFCreateAttributes(&mut options, 2).map_err(|e| e.to_string())?;
        let options = options.ok_or("sin atributos")?;
        // Deja que el lector convierta la imagen a BGRA (y la desentrelace).
        options.SetUINT32(&MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, 1).map_err(|e| e.to_string())?;
        if let Some(gpu) = gpu {
            let (mut token, mut manager) = (0u32, None);
            MFCreateDXGIDeviceManager(&mut token, &mut manager).map_err(|e| e.to_string())?;
            let manager = manager.ok_or("sin gestor de dispositivo")?;
            manager.ResetDevice(&gpu.device, token).map_err(|e| e.to_string())?;
            options.SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &manager).map_err(|e| e.to_string())?;
        }
        MFCreateSourceReaderFromURL(&HSTRING::from(path), &options).map_err(|e| e.to_string())
    }
}

/// Abre el archivo con sólo la pista de imagen elegida, que saldrá en BGRA:
/// en texturas de `gpu` o, sin él, en memoria. Devuelve también el ancho, el
/// alto y el paso por fila.
unsafe fn open_video(path: &str, gpu: Option<&Device>) -> Result<(IMFSourceReader, (u32, u32, i32)), String> {
    // SAFETY: llamadas COM con punteros a locales válidos durante cada una.
    unsafe {
        let reader = open_reader(path, gpu)?;
        reader.SetStreamSelection(ALL_STREAMS, false).map_err(|e| e.to_string())?;
        reader.SetStreamSelection(VIDEO_STREAM, true).map_err(|e| format!("sin pista de vídeo: {e}"))?;
        let output = MFCreateMediaType().map_err(|e| e.to_string())?;
        output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).map_err(|e| e.to_string())?;
        // En la GPU, con alfa: el relleno de RGB32 no se puede copiar a una textura BGRA.
        let subtype = if gpu.is_some() { MFVideoFormat_ARGB32 } else { MFVideoFormat_RGB32 };
        output.SetGUID(&MF_MT_SUBTYPE, &subtype).map_err(|e| e.to_string())?;
        reader.SetCurrentMediaType(VIDEO_STREAM, None, &output).map_err(|e| format!("códec de vídeo no admitido: {e}"))?;
        if keep_every_frame(&reader) {
            // El procesador ya estaba configurado: se le vuelve a dar el formato.
            reader.SetCurrentMediaType(VIDEO_STREAM, None, &output).map_err(|e| format!("códec de vídeo no admitido: {e}"))?;
        }
        let format = video_format(&reader, VIDEO_STREAM)?;
        Ok((reader, format))
    }
}

/// Impide que el procesador de vídeo del lector iguale los fotogramas por
/// segundo a los que declara el contenedor: el origen MKV de Windows declara
/// la mitad de los reales y se perdería un fotograma de cada dos. Devuelve si
/// había procesador.
unsafe fn keep_every_frame(reader: &IMFSourceReader) -> bool {
    let Ok(reader) = reader.cast::<IMFSourceReaderEx>() else { return false };
    let mut found = false;
    for index in 0.. {
        let (mut category, mut transform) = (GUID::zeroed(), None);
        // SAFETY: los punteros de salida apuntan a locales. Falla al acabarse la cadena.
        if unsafe { reader.GetTransformForStream(VIDEO_STREAM, index, Some(&mut category), &mut transform) }.is_err() {
            break;
        }
        if category == MFT_CATEGORY_VIDEO_PROCESSOR
            // SAFETY: interfaz válida recién entregada.
            && let Some(Ok(attributes)) = transform.map(|transform| unsafe { transform.GetAttributes() })
        {
            // SAFETY: interfaz válida.
            found |= unsafe { attributes.SetUINT32(&MF_XVP_DISABLE_FRC, 1) }.is_ok();
        }
    }
    found
}

/// Fotograma descodificado con su hora de presentación en el archivo.
pub struct VideoSample {
    pub pts: Duration,
    pub texture: Arc<Texture>,
}

/// Bloque de sonido (PCM float intercalado) con la hora de su primer frame.
pub struct AudioSample {
    pub pts: Duration,
    pub samples: Vec<f32>,
}

/// Una pasada por el archivo. Se usa desde el hilo que la crea.
pub struct Reader {
    reader: IMFSourceReader,
    device: Option<Arc<Device>>,
    pool: RefCell<TexturePool>,
    /// Ancho, alto y paso por fila de la imagen que entrega el lector.
    format: Cell<(u32, u32, i32)>,
    pixels: RefCell<Vec<u8>>,
    video: Cell<bool>,
    audio: Cell<bool>,
    channels: usize,
    error: RefCell<Option<String>>,
    /// El último fotograma llegó ya en una textura (no pasó por memoria).
    on_gpu: Cell<Option<bool>>,
}

impl Reader {
    unsafe fn open(path: &str, start: Duration, with_video: bool, with_audio: bool, sample_rate: u32, channels: u32) -> Result<Self, String> {
        // SAFETY: llamadas COM con punteros a locales válidos durante cada una.
        unsafe {
            let mut format = (0, 0, 0);
            let mut device = None;
            let reader = if with_video {
                let gpu = Device::shared().ok_or("sin dispositivo Direct3D")?;
                // Primero en la GPU; si el códec o el controlador no lo admiten, por software.
                let (reader, opened) = match open_video(path, Some(&gpu)) {
                    Ok(opened) => opened,
                    Err(e) => {
                        log::debug!("El vídeo {path} no se descodifica en la GPU ({e}): por software");
                        open_video(path, None)?
                    }
                };
                format = opened;
                device = Some(gpu);
                reader
            } else {
                let reader = open_reader(path, None)?;
                reader.SetStreamSelection(ALL_STREAMS, false).map_err(|e| e.to_string())?;
                reader
            };
            let with_audio = with_audio && reader.SetStreamSelection(AUDIO_STREAM, true).is_ok();
            if with_audio {
                let (bytes, channels) = (4u32, channels.max(1));
                let output = MFCreateMediaType().map_err(|e| e.to_string())?;
                let set = |key: &GUID, value: u32| output.SetUINT32(key, value).map_err(|e| e.to_string());
                output.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio).map_err(|e| e.to_string())?;
                output.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_Float).map_err(|e| e.to_string())?;
                set(&MF_MT_AUDIO_NUM_CHANNELS, channels)?;
                set(&MF_MT_AUDIO_SAMPLES_PER_SECOND, sample_rate)?;
                set(&MF_MT_AUDIO_BITS_PER_SAMPLE, bytes * 8)?;
                set(&MF_MT_AUDIO_BLOCK_ALIGNMENT, bytes * channels)?;
                set(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, bytes * channels * sample_rate)?;
                set(&MF_MT_ALL_SAMPLES_INDEPENDENT, 1)?;
                reader.SetCurrentMediaType(AUDIO_STREAM, None, &output).map_err(|e| format!("códec de audio no admitido: {e}"))?;
            }
            if !with_video && !with_audio {
                return Err("no hay nada que reproducir".into());
            }
            if !start.is_zero() {
                let position = PROPVARIANT::from((start.as_nanos() / 100) as i64);
                reader.SetCurrentPosition(&GUID::zeroed(), &position).map_err(|e| format!("no se puede saltar: {e}"))?;
            }
            Ok(Self {
                reader,
                device,
                pool: RefCell::new(TexturePool::new(false)),
                format: Cell::new(format),
                pixels: RefCell::new(Vec::new()),
                video: Cell::new(with_video),
                audio: Cell::new(with_audio),
                channels: channels.max(1) as usize,
                error: RefCell::new(None),
                on_gpu: Cell::new(None),
            })
        }
    }

    pub fn has_audio(&self) -> bool {
        self.audio.get()
    }

    /// ¿Llegó el último fotograma ya en una textura de la GPU, sin pasar por
    /// memoria? `None` hasta que se lee alguno.
    pub fn on_gpu(&self) -> Option<bool> {
        self.on_gpu.get()
    }

    /// Lee la siguiente muestra de `stream`. `None` al acabar la pista (o si falla).
    unsafe fn read(&self, stream: u32, live: &Cell<bool>) -> Option<(IMFSample, Duration)> {
        while live.get() {
            let (mut flags, mut ticks, mut sample) = (0u32, 0i64, None);
            // SAFETY: los punteros de salida apuntan a locales.
            let read = unsafe { self.reader.ReadSample(stream, 0, None, Some(&mut flags), Some(&mut ticks), Some(&mut sample)) };
            if let Err(e) = read {
                self.error.borrow_mut().get_or_insert(e.to_string());
                live.set(false);
                return None;
            }
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                self.error.borrow_mut().get_or_insert("el lector se detuvo".into());
                live.set(false);
                return None;
            }
            if stream == VIDEO_STREAM && flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                // SAFETY: el lector es de este hilo.
                match unsafe { video_format(&self.reader, VIDEO_STREAM) } {
                    Ok(format) => self.format.set(format),
                    Err(e) => {
                        self.error.borrow_mut().get_or_insert(e);
                        live.set(false);
                        return None;
                    }
                }
            }
            if let Some(sample) = sample {
                return Some((sample, Duration::from_nanos(ticks.max(0) as u64 * 100)));
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                live.set(false);
            }
            // Sin muestra y sin final: un hueco en la pista; se sigue leyendo.
        }
        None
    }

    /// El siguiente fotograma, ya en la GPU. `None` al acabar la imagen.
    pub fn next_video(&self) -> Option<VideoSample> {
        let device = self.device.as_ref()?;
        loop {
            // SAFETY: muestra de vídeo BGRA del tamaño de `self.format`.
            let (sample, pts) = unsafe { self.read(VIDEO_STREAM, &self.video) }?;
            let (width, height, stride) = self.format.get();
            let Some(texture) = self.pool.borrow_mut().next(device, width, height) else { continue };
            // SAFETY: ver arriba; la textura es del mismo dispositivo que el lector.
            let on_gpu = unsafe { copy_from_gpu(&sample, &texture) };
            self.on_gpu.set(Some(on_gpu));
            if on_gpu {
                return Some(VideoSample { pts, texture });
            }
            // Descodificado por software (o en un formato que no se puede
            // copiar entre texturas): pasa por memoria.
            let mut pixels = self.pixels.borrow_mut();
            // SAFETY: ver arriba.
            let copied = unsafe { copy_rgb32(&sample, width, height, stride, &mut pixels) }.unwrap_or(false);
            if copied && texture.write_bgra(&pixels, width as usize * 4) {
                return Some(VideoSample { pts, texture });
            }
            // Un fotograma ilegible se salta; la reproducción sigue.
        }
    }

    /// El siguiente bloque de sonido. `None` al acabar la pista.
    pub fn next_audio(&self) -> Option<AudioSample> {
        loop {
            // SAFETY: muestra de audio PCM float de este lector.
            let (sample, pts) = unsafe { self.read(AUDIO_STREAM, &self.audio) }?;
            // SAFETY: el búfer se lee sólo mientras está bloqueado y dentro de `len`.
            let samples = unsafe {
                let Ok(buffer) = sample.ConvertToContiguousBuffer() else { continue };
                let (mut data, mut len) = (std::ptr::null_mut::<u8>(), 0u32);
                if buffer.Lock(&mut data, None, Some(&mut len)).is_err() {
                    continue;
                }
                let count = (len as usize / 4) / self.channels * self.channels;
                let mut samples = vec![0f32; if data.is_null() { 0 } else { count }];
                // Byte a byte: el búfer no promete estar alineado a 4.
                std::ptr::copy_nonoverlapping(data, samples.as_mut_ptr().cast::<u8>(), samples.len() * 4);
                let _ = buffer.Unlock();
                samples
            };
            if !samples.is_empty() {
                return Some(AudioSample { pts, samples });
            }
        }
    }

    /// El error que cortó la lectura, si lo hubo.
    pub fn finish(&self) -> Option<String> {
        self.error.borrow_mut().take()
    }
}

/// Copia a `texture` el fotograma de `sample` si está en una textura BGRA de
/// la GPU. `false` si está en memoria o en otro formato.
pub(crate) unsafe fn copy_from_gpu(sample: &IMFSample, texture: &Texture) -> bool {
    // SAFETY: interfaces válidas de la muestra; `GetResource` escribe una
    // interfaz del tipo pedido en `source`.
    unsafe {
        let Ok(buffer) = sample.GetBufferByIndex(0) else { return false };
        let Ok(buffer) = buffer.cast::<IMFDXGIBuffer>() else { return false };
        let mut source = None::<ID3D11Texture2D>;
        if buffer.GetResource(&ID3D11Texture2D::IID, (&raw mut source).cast()).is_err() {
            return false;
        }
        let (Some(source), Ok(index)) = (source, buffer.GetSubresourceIndex()) else { return false };
        texture.copy_region_from(&source, index)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Con `MIDULIVE_TEST_VIDEO=/ruta.mp4`, lo abre y lee imagen y sonido.
    #[test]
    fn reads_frames_and_audio_from_a_file() {
        let Ok(path) = std::env::var("MIDULIVE_TEST_VIDEO") else { return };
        let asset = Asset::open(&path);
        println!("duración {:.2} s, audio: {}", asset.duration_secs(), asset.has_audio());
        assert!(asset.duration_secs() > 0.0);
        let reader = asset.reader(Duration::ZERO, true, 48_000, 2).unwrap();
        let first = reader.next_video().expect("primer fotograma");
        println!("fotograma {}×{} en {:?}, en la GPU: {:?}", first.texture.width(), first.texture.height(), first.pts, reader.on_gpu());
        assert_eq!(asset.video_size(), Some((first.texture.width(), first.texture.height())));
        let pixels = first.texture.read_bgra().unwrap();
        assert!(pixels.chunks_exact(4).all(|p| p[3] == 255), "alfa opaco");
        assert!(pixels.chunks_exact(4).any(|p| p[0] > 16 || p[1] > 16 || p[2] > 16), "no es negro entero");
        let mut frames = 1;
        let mut last = first.pts;
        while let Some(frame) = reader.next_video() {
            assert!(frame.pts >= last, "en orden de presentación");
            last = frame.pts;
            frames += 1;
        }
        println!("{frames} fotogramas, el último en {last:?}");
        assert!(frames > 1 && last.as_secs_f64() <= asset.duration_secs() + 0.5);
        if asset.has_audio() {
            let mut total = 0usize;
            let mut loud = false;
            while let Some(block) = reader.next_audio() {
                assert_eq!(block.samples.len() % 2, 0);
                loud |= block.samples.iter().any(|s| s.abs() > 0.01);
                total += block.samples.len() / 2;
            }
            let secs = total as f64 / 48_000.0;
            println!("{secs:.2} s de sonido");
            assert!(loud && (secs - asset.duration_secs()).abs() < 0.5, "{secs}");
        }
        assert_eq!(reader.finish(), None);

        // Desde la mitad: sólo sonido, empezando ahí o en el fotograma clave anterior.
        if asset.has_audio() {
            let half = Duration::from_secs_f64(asset.duration_secs() / 2.0);
            let reader = asset.reader(half, false, 48_000, 2).unwrap();
            let block = reader.next_audio().expect("sonido");
            assert!(block.pts < half + Duration::from_secs(1), "{:?}", block.pts);
        }
    }
}
