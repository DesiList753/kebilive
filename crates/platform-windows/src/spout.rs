//! Spout2: imagen que otro programa (VSeeFace, VTube Studio, Warudo…) comparte
//! en la GPU, con su transparencia, sin capturar ninguna ventana.
//!
//! Cada emisor publica en memoria compartida el handle de una textura D3D11
//! compartida, su tamaño y su formato; la lista de emisores está en otra
//! («SpoutSenderNames»). La textura se abre en nuestro dispositivo y se copia,
//! con un mutex con nombre que la protege mientras el emisor escribe, a una
//! textura BGRA con alfa premultiplicado como las demás fuentes.
//!
//! La textura sólo se puede abrir desde la misma GPU en la que la creó el emisor.

use crate::d3d::{Device, Texture, TexturePool, blob_bytes, compile};
use std::ffi::CString;
use std::sync::Arc;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::System::Memory::{
    FILE_MAP_READ, MEMORY_BASIC_INFORMATION, MEMORY_MAPPED_VIEW_ADDRESS, MapViewOfFile, OpenFileMappingA, UnmapViewOfFile,
    VirtualQuery,
};
use windows::Win32::System::Threading::{
    OpenMutexW, OpenSemaphoreW, ReleaseMutex, ReleaseSemaphore, SEMAPHORE_MODIFY_STATE, SYNCHRONIZATION_SYNCHRONIZE,
    WaitForSingleObject,
};
use windows::core::{HSTRING, PCSTR};

/// Lo que mide cada nombre en la lista de emisores (con su cero final).
const NAME_LEN: usize = 256;

/// Cuánto se espera a que el emisor suelte la textura antes de dejar el frame.
const LOCK_WAIT_MS: u32 = 8;

/// Memoria compartida de solo lectura, mapeada mientras exista.
struct Mapping {
    handle: HANDLE,
    view: MEMORY_MAPPED_VIEW_ADDRESS,
    len: usize,
}

impl Mapping {
    fn open(name: &str) -> Option<Self> {
        let name = CString::new(name).ok()?;
        // SAFETY: el nombre es una cadena C válida durante la llamada.
        let handle = unsafe { OpenFileMappingA(FILE_MAP_READ.0, false, PCSTR(name.as_ptr().cast())) }.ok()?;
        // SAFETY: handle válido recién abierto; se mapea entero para leer.
        let view = unsafe { MapViewOfFile(handle, FILE_MAP_READ, 0, 0, 0) };
        if view.Value.is_null() {
            // SAFETY: handle propio, abierto arriba.
            let _ = unsafe { CloseHandle(handle) };
            return None;
        }
        let mut info = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: `view` es una vista válida y `info` es la estructura del tamaño indicado.
        let queried = unsafe { VirtualQuery(Some(view.Value), &mut info, size_of::<MEMORY_BASIC_INFORMATION>()) };
        let len = if queried == 0 { 0 } else { info.RegionSize };
        Some(Self { handle, view, len })
    }

    fn bytes(&self) -> &[u8] {
        // SAFETY: la vista cubre `len` bytes legibles (lo dice `VirtualQuery`)
        // mientras exista `self`. Otro proceso puede escribirlos a la vez: sólo
        // se leen como bytes sueltos, nunca como referencias a tipos con invariantes.
        unsafe { std::slice::from_raw_parts(self.view.Value.cast::<u8>(), self.len) }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: vista y handle propios, abiertos en `open`.
        unsafe {
            let _ = UnmapViewOfFile(self.view);
            let _ = CloseHandle(self.handle);
        }
    }
}

/// Handle de un objeto de sincronización con nombre; se cierra al soltarlo.
struct Owned(HANDLE);

impl Drop for Owned {
    fn drop(&mut self) {
        // SAFETY: handle propio, abierto con `OpenMutexA` u `OpenSemaphoreA`.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// Los emisores de Spout2 abiertos ahora, en el orden en que empezaron.
pub fn senders() -> Vec<String> {
    Mapping::open("SpoutSenderNames").map(|names| parse_names(names.bytes())).unwrap_or_default()
}

/// El emisor que eligió la última vez quien use Spout (el «activo»), si sigue.
pub fn active_sender() -> Option<String> {
    let active = Mapping::open("ActiveSenderName")?;
    parse_names(active.bytes()).into_iter().next()
}

fn parse_names(bytes: &[u8]) -> Vec<String> {
    bytes
        .chunks(NAME_LEN)
        .map(|slot| &slot[..slot.iter().position(|&b| b == 0).unwrap_or(slot.len())])
        .take_while(|name| !name.is_empty())
        .map(|name| String::from_utf8_lossy(name).into_owned())
        .collect()
}

/// Lo que publica un emisor sobre su textura.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SenderInfo {
    handle: u32,
    width: u32,
    height: u32,
}

fn parse_info(bytes: &[u8]) -> Option<SenderInfo> {
    let word = |at: usize| Some(u32::from_le_bytes(bytes.get(at..at + 4)?.try_into().ok()?));
    let info = SenderInfo { handle: word(0)?, width: word(4)?, height: word(8)? };
    (info.handle != 0 && info.width > 0 && info.height > 0).then_some(info)
}

/// Cómo viene el alfa de la imagen del emisor.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alpha {
    /// Se ignora: la imagen es opaca.
    Opaque,
    /// Sin premultiplicar (lo normal en Spout): se premultiplica al copiar.
    Straight,
    /// Ya premultiplicado.
    Premultiplied,
}

/// Por qué no llega imagen de un emisor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Problem {
    /// No hay ningún emisor con ese nombre (el programa está cerrado o no comparte).
    Missing,
    /// La textura existe pero no se puede abrir aquí: casi siempre, porque el
    /// emisor usa otra GPU.
    OtherGpu,
    /// Formato que no se sabe leer.
    Format(i32),
}

/// La textura abierta de un emisor.
struct Opened {
    info: SenderInfo,
    view: ID3D11ShaderResourceView,
    _texture: ID3D11Texture2D,
}

/// Recibe la imagen de un emisor de Spout2 en el dispositivo compartido.
pub struct Receiver {
    device: Arc<Device>,
    name: String,
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    pool: TexturePool,
    opened: Option<Opened>,
    access: Option<Owned>,
    frames: Option<Owned>,
    last_count: Option<i32>,
}

// SAFETY: los objetos de Direct3D 11 admiten retain/release desde cualquier
// hilo y sólo se usan a través del contexto con protección multihilo; los
// handles de Win32 se pueden usar desde cualquier hilo.
unsafe impl Send for Receiver {}

impl Receiver {
    /// `None` si no se pudieron preparar los shaders.
    pub fn new(device: &Arc<Device>, name: &str, alpha: Alpha) -> Option<Self> {
        let entry = match alpha {
            Alpha::Opaque => c"opaque",
            Alpha::Straight => c"premultiply",
            Alpha::Premultiplied => c"keep",
        };
        let vertex_code = compile(SHADERS, c"cover", c"vs_5_0").ok()?;
        let pixel_code = compile(SHADERS, entry, c"ps_5_0").ok()?;
        let (mut vertex, mut pixel) = (None, None);
        // SAFETY: el código compilado vive durante las llamadas y los punteros
        // de salida apuntan a `Option` locales.
        unsafe {
            device.device.CreateVertexShader(blob_bytes(&vertex_code), None, Some(&mut vertex)).ok()?;
            device.device.CreatePixelShader(blob_bytes(&pixel_code), None, Some(&mut pixel)).ok()?;
        }
        Some(Self {
            device: device.clone(),
            name: name.to_string(),
            vertex: vertex?,
            pixel: pixel?,
            pool: TexturePool::new(true),
            opened: None,
            access: None,
            frames: None,
            last_count: None,
        })
    }

    /// Tamaño de la imagen del emisor, si está abierta.
    pub fn size(&self) -> Option<(u32, u32)> {
        self.opened.as_ref().map(|o| (o.info.width, o.info.height))
    }

    /// La imagen nueva del emisor, si la hay (`Ok(None)`: no cambió desde la
    /// anterior). Si el emisor cambió de textura (otro tamaño, se reinició), la
    /// vuelve a abrir.
    pub fn receive(&mut self) -> Result<Option<Arc<Texture>>, Problem> {
        let info = Mapping::open(&self.name).and_then(|m| parse_info(m.bytes()));
        let Some(info) = info else {
            self.close();
            return Err(Problem::Missing);
        };
        if self.opened.as_ref().is_none_or(|o| o.info != info) {
            self.close();
            self.opened = Some(self.open(info)?);
            self.access = open_named(&format!("{}_SpoutAccessMutex", self.name), false);
            self.frames = open_named(&format!("{}_Count_Semaphore", self.name), true);
        } else if !self.new_frame() {
            return Ok(None);
        }
        let Some(opened) = &self.opened else { return Ok(None) };
        let (width, height) = (info.width, info.height);
        let Some(target) = self.pool.next(&self.device, width, height) else { return Ok(None) };
        let Some(render) = target.target.clone() else { return Ok(None) };
        // Mientras el emisor escribe, la textura está a medias: se espera un poco
        // y, si no la suelta, este frame se salta.
        if let Some(access) = &self.access {
            // SAFETY: handle válido del mutex del emisor.
            let wait = unsafe { WaitForSingleObject(access.0, LOCK_WAIT_MS) };
            if wait != WAIT_OBJECT_0 && wait != WAIT_ABANDONED {
                return Ok(None);
            }
        }
        let context = &self.device.context;
        let viewport = D3D11_VIEWPORT { Width: width as f32, Height: height as f32, MaxDepth: 1.0, ..Default::default() };
        // SAFETY: todos los objetos pertenecen a `self.device` (la textura del
        // emisor se abrió en él) y los datos que se pasan viven durante cada llamada.
        unsafe {
            let _reserved = self.device.lock();
            context.OMSetRenderTargets(Some(&[Some(render)]), None);
            context.RSSetViewports(Some(&[viewport]));
            context.RSSetState(None);
            context.OMSetBlendState(None, None, u32::MAX);
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
            context.VSSetShader(&self.vertex, None);
            context.PSSetShader(&self.pixel, None);
            context.PSSetShaderResources(0, Some(&[Some(opened.view.clone())]));
            context.Draw(3, 0);
            context.PSSetShaderResources(0, Some(&[None]));
            context.OMSetRenderTargets(None, None);
            // La copia tiene que llegar a la GPU antes de devolverle la textura al emisor.
            context.Flush();
        }
        if let Some(access) = &self.access {
            // SAFETY: este hilo tiene el mutex (lo esperó arriba).
            let _ = unsafe { ReleaseMutex(access.0) };
        }
        Ok(Some(target))
    }

    /// ¿Dibujó el emisor otro frame desde la última vez? Sin su contador
    /// (emisores antiguos), siempre se copia.
    fn new_frame(&mut self) -> bool {
        let Some(frames) = &self.frames else { return true };
        let mut count = 0i32;
        // SAFETY: handle válido del semáforo del emisor. Se suma uno para leer
        // la cuenta y se quita enseguida: así lee Spout el número de frame.
        let read = unsafe {
            let read = ReleaseSemaphore(frames.0, 1, Some(&mut count)).is_ok();
            if read {
                let _ = WaitForSingleObject(frames.0, 0);
            }
            read
        };
        if !read {
            return true;
        }
        let fresh = self.last_count != Some(count);
        self.last_count = Some(count);
        fresh
    }

    fn open(&self, info: SenderInfo) -> Result<Opened, Problem> {
        let mut texture: Option<ID3D11Texture2D> = None;
        // SAFETY: el handle es el que publica el emisor de una textura compartida
        // (heredado de Spout: 32 bits, no un handle NT). Si ya no es válido, la
        // llamada falla.
        unsafe { self.device.device.OpenSharedResource(HANDLE(info.handle as usize as *mut _), &mut texture) }
            .map_err(|_| Problem::OtherGpu)?;
        let texture = texture.ok_or(Problem::OtherGpu)?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: textura válida; sólo escribe la descripción.
        unsafe { texture.GetDesc(&mut desc) };
        let format = readable(desc.Format).ok_or(Problem::Format(desc.Format.0))?;
        let view_desc = D3D11_SHADER_RESOURCE_VIEW_DESC {
            Format: format,
            ViewDimension: windows::Win32::Graphics::Direct3D::D3D11_SRV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_SHADER_RESOURCE_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_SRV { MostDetailedMip: 0, MipLevels: 1 } },
        };
        let mut view = None;
        // SAFETY: la descripción vive durante la llamada y la salida es un `Option` local.
        unsafe { self.device.device.CreateShaderResourceView(&texture, Some(&view_desc), Some(&mut view)) }
            .map_err(|_| Problem::Format(desc.Format.0))?;
        let view = view.ok_or(Problem::Format(desc.Format.0))?;
        Ok(Opened { info, view, _texture: texture })
    }

    fn close(&mut self) {
        self.opened = None;
        self.access = None;
        self.frames = None;
        self.last_count = None;
    }
}

fn open_named(name: &str, semaphore: bool) -> Option<Owned> {
    let name = HSTRING::from(name);
    // SAFETY: el nombre es una cadena válida durante la llamada.
    let handle = unsafe {
        if semaphore {
            OpenSemaphoreW(SYNCHRONIZATION_SYNCHRONIZE | SEMAPHORE_MODIFY_STATE, false, &name)
        } else {
            OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, &name)
        }
    };
    handle.ok().map(Owned)
}

/// Formato con el que leer una textura del emisor como color sin corrección
/// sRGB (los valores tal cual, como los guarda), o `None` si no es de color.
fn readable(format: DXGI_FORMAT) -> Option<DXGI_FORMAT> {
    Some(match format {
        DXGI_FORMAT_B8G8R8A8_TYPELESS | DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB => DXGI_FORMAT_B8G8R8A8_UNORM,
        DXGI_FORMAT_B8G8R8X8_TYPELESS | DXGI_FORMAT_B8G8R8X8_UNORM | DXGI_FORMAT_B8G8R8X8_UNORM_SRGB => DXGI_FORMAT_B8G8R8X8_UNORM,
        DXGI_FORMAT_R8G8B8A8_TYPELESS | DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB => DXGI_FORMAT_R8G8B8A8_UNORM,
        DXGI_FORMAT_R10G10B10A2_TYPELESS | DXGI_FORMAT_R10G10B10A2_UNORM => DXGI_FORMAT_R10G10B10A2_UNORM,
        DXGI_FORMAT_R16G16B16A16_TYPELESS | DXGI_FORMAT_R16G16B16A16_FLOAT => DXGI_FORMAT_R16G16B16A16_FLOAT,
        DXGI_FORMAT_R16G16B16A16_UNORM => DXGI_FORMAT_R16G16B16A16_UNORM,
        DXGI_FORMAT_R32G32B32A32_TYPELESS | DXGI_FORMAT_R32G32B32A32_FLOAT => DXGI_FORMAT_R32G32B32A32_FLOAT,
        _ => return None,
    })
}

const SHADERS: &str = r"
// Un triángulo que cubre el destino entero.
float4 cover(uint id : SV_VertexID) : SV_Position {
    float2 corner = float2((id << 1) & 2, id & 2);
    return float4(corner * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
}
Texture2D<float4> sender : register(t0);
float4 read(float4 at) { return saturate(sender.Load(int3(at.xy, 0))); }
float4 opaque(float4 at : SV_Position) : SV_Target { return float4(read(at).rgb, 1.0); }
float4 premultiply(float4 at : SV_Position) : SV_Target { float4 c = read(at); return float4(c.rgb * c.a, c.a); }
float4 keep(float4 at : SV_Position) : SV_Target { return read(at); }
";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_sender_list_up_to_the_first_empty_slot() {
        let mut bytes = vec![0u8; NAME_LEN * 4];
        bytes[..8].copy_from_slice(b"VSeeFace");
        bytes[NAME_LEN..NAME_LEN + 11].copy_from_slice(b"VTubeStudio");
        bytes[NAME_LEN * 3..NAME_LEN * 3 + 4].copy_from_slice(b"Otro");
        assert_eq!(parse_names(&bytes), ["VSeeFace", "VTubeStudio"]);
        assert!(parse_names(&[]).is_empty());
    }

    #[test]
    fn sender_info_needs_a_handle_and_a_size() {
        let mut bytes = vec![0u8; 280];
        bytes[0..4].copy_from_slice(&0x4000_0a42u32.to_le_bytes());
        bytes[4..8].copy_from_slice(&1920u32.to_le_bytes());
        bytes[8..12].copy_from_slice(&1080u32.to_le_bytes());
        assert_eq!(parse_info(&bytes), Some(SenderInfo { handle: 0x4000_0a42, width: 1920, height: 1080 }));
        bytes[4..8].copy_from_slice(&0u32.to_le_bytes());
        assert_eq!(parse_info(&bytes), None);
        assert_eq!(parse_info(&bytes[..6]), None);
    }

    #[test]
    fn srgb_and_typeless_textures_are_read_as_stored() {
        assert_eq!(readable(DXGI_FORMAT_R8G8B8A8_UNORM_SRGB), Some(DXGI_FORMAT_R8G8B8A8_UNORM));
        assert_eq!(readable(DXGI_FORMAT_B8G8R8A8_TYPELESS), Some(DXGI_FORMAT_B8G8R8A8_UNORM));
        assert_eq!(readable(DXGI_FORMAT_D24_UNORM_S8_UINT), None);
    }

    /// Un emisor de verdad en este proceso: una textura compartida con alfa sin
    /// premultiplicar, publicada como lo hace Spout.
    #[test]
    fn receives_a_shared_texture_with_its_transparency() {
        use windows::Win32::System::Memory::{CreateFileMappingA, FILE_MAP_ALL_ACCESS, PAGE_READWRITE};
        use windows::core::Interface;
        let Some(device) = Device::shared() else { return };
        let name = format!("KebiLivePrueba{}", std::process::id());
        // Media transparencia roja, sin premultiplicar (RGBA).
        let (width, height) = (8u32, 4u32);
        let pixels = [255u8, 0, 0, 128].repeat((width * height) as usize);
        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: (D3D11_BIND_SHADER_RESOURCE.0 | D3D11_BIND_RENDER_TARGET.0) as u32,
            CPUAccessFlags: 0,
            MiscFlags: D3D11_RESOURCE_MISC_SHARED.0 as u32,
        };
        let data = D3D11_SUBRESOURCE_DATA { pSysMem: pixels.as_ptr().cast(), SysMemPitch: width * 4, SysMemSlicePitch: 0 };
        let mut texture = None;
        // SAFETY: descripción y datos válidos durante la llamada.
        // El emisor es otro dispositivo, como lo sería otro programa.
        let sender = Device::create_on(None).unwrap();
        unsafe { sender.device.CreateTexture2D(&desc, Some(&data), Some(&mut texture)) }.unwrap();
        let texture = texture.unwrap();
        // SAFETY: contexto propio del emisor.
        unsafe { sender.context.Flush() };
        // SAFETY: textura creada como compartida.
        let shared = unsafe { texture.cast::<windows::Win32::Graphics::Dxgi::IDXGIResource>().unwrap().GetSharedHandle() }.unwrap();
        let c_name = CString::new(name.clone()).unwrap();
        // SAFETY: nombre válido; memoria de 280 bytes respaldada por el sistema.
        let mapping = unsafe {
            CreateFileMappingA(windows::Win32::Foundation::INVALID_HANDLE_VALUE, None, PAGE_READWRITE, 0, 280, PCSTR(c_name.as_ptr().cast()))
        }
        .unwrap();
        // SAFETY: vista de escritura de la memoria recién creada, de 280 bytes.
        let view = unsafe { MapViewOfFile(mapping, FILE_MAP_ALL_ACCESS, 0, 0, 280) };
        let mut info = [0u8; 280];
        info[0..4].copy_from_slice(&(shared.0 as usize as u32).to_le_bytes());
        info[4..8].copy_from_slice(&width.to_le_bytes());
        info[8..12].copy_from_slice(&height.to_le_bytes());
        info[12..16].copy_from_slice(&(DXGI_FORMAT_R8G8B8A8_UNORM.0 as u32).to_le_bytes());
        // SAFETY: la vista mide al menos 280 bytes.
        unsafe { std::ptr::copy_nonoverlapping(info.as_ptr(), view.Value.cast::<u8>(), info.len()) };

        let mut receiver = Receiver::new(&device, &name, Alpha::Straight).unwrap();
        let frame = receiver.receive().unwrap().expect("primer frame");
        assert_eq!((frame.width(), frame.height()), (width, height));
        let bgra = frame.read_bgra().unwrap();
        // Premultiplicado y en BGRA: azul 0, verde 0, rojo ≈ 128, alfa 128.
        assert_eq!(&bgra[..2], &[0, 0]);
        assert!((127..=129).contains(&bgra[2]), "{:?}", &bgra[..4]);
        assert_eq!(bgra[3], 128);
        assert_eq!(receiver.size(), Some((width, height)));

        let mut missing = Receiver::new(&device, "KebiLiveNoExiste", Alpha::Straight).unwrap();
        assert_eq!(missing.receive().err(), Some(Problem::Missing));
        // SAFETY: vista y handle propios.
        unsafe {
            let _ = UnmapViewOfFile(view);
            let _ = CloseHandle(mapping);
        }
    }
}
