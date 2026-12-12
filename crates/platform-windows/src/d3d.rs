//! Direct3D 11: el dispositivo que comparten captura y composición, texturas
//! BGRA y el dibujado de capas.
//!
//! Todo va por el contexto inmediato con la protección multihilo activada: la
//! captura copia sus frames desde su hilo mientras el compositor dibuja.

use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, DXGI_ADAPTER_FLAG_SOFTWARE, IDXGIAdapter, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1};
use windows::core::{Interface, PCSTR};

/// Dispositivo de la GPU y su contexto inmediato.
pub struct Device {
    pub(crate) device: ID3D11Device,
    pub(crate) context: ID3D11DeviceContext,
    multithread: ID3D11Multithread,
    adapter: Adapter,
}

/// La GPU del dispositivo, como la describe DXGI.
#[derive(Clone, Debug, Default)]
pub struct Adapter {
    /// Nombre comercial.
    pub name: String,
    /// Fabricante según PCI (0x10de NVIDIA, 0x1002 AMD, 0x8086 Intel).
    pub vendor_id: u32,
    /// Modelo según PCI (dentro de su fabricante).
    pub device_id: u32,
    /// Memoria de vídeo propia, en bytes.
    pub dedicated_video_memory: u64,
    /// Memoria del sistema que puede usar, en bytes.
    pub shared_system_memory: u64,
    /// Versión del controlador («32.0.16.2147»), si el sistema la da.
    pub driver_version: Option<String>,
}

// SAFETY: `ID3D11Device` es de hilo libre y el contexto inmediato se crea con
// la protección multihilo (`SetMultithreadProtected`), que serializa su uso.
unsafe impl Send for Device {}
// SAFETY: ver `Send`.
unsafe impl Sync for Device {}

/// GPU elegida en los ajustes (por su nombre). Vacío: la que dé Windows.
static PREFERRED: OnceLock<String> = OnceLock::new();

/// Elige la GPU de `Device::shared` por su nombre (vacío: la de Windows). Sólo
/// cuenta antes de crear el dispositivo, al arrancar.
pub fn prefer_adapter(name: &str) {
    let _ = PREFERRED.set(name.trim().to_string());
}

/// Las GPU con las que se puede componer (sin el adaptador por software), en el
/// orden de Windows: la primera es la que usaría por defecto.
pub fn adapters() -> Vec<Adapter> {
    hardware_adapters().iter().filter_map(|a| describe(a).ok()).collect()
}

fn hardware_adapters() -> Vec<IDXGIAdapter1> {
    // SAFETY: llamadas DXGI sin punteros propios; cada adaptador se pide por índice
    // hasta que no queda ninguno.
    unsafe {
        let Ok(factory) = CreateDXGIFactory1::<IDXGIFactory1>() else { return Vec::new() };
        (0..)
            .map_while(|i| factory.EnumAdapters1(i).ok())
            .filter(|a| a.GetDesc1().is_ok_and(|d| d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 == 0))
            .collect()
    }
}

/// Nombre, fabricante, memoria y controlador de un adaptador.
fn describe(adapter: &IDXGIAdapter) -> windows::core::Result<Adapter> {
    // SAFETY: interfaz válida; `GetDesc` devuelve la estructura por valor.
    let desc = unsafe { adapter.GetDesc()? };
    let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
    // Preguntar por `IDXGIDevice` devuelve la versión del controlador de modo
    // usuario (así la obtiene también OBS).
    // SAFETY: el GUID es una constante que vive durante la llamada.
    let umd = unsafe { adapter.CheckInterfaceSupport(&IDXGIDevice::IID) };
    Ok(Adapter {
        name: String::from_utf16_lossy(&desc.Description[..len]),
        vendor_id: desc.VendorId,
        device_id: desc.DeviceId,
        dedicated_video_memory: desc.DedicatedVideoMemory as u64,
        shared_system_memory: desc.SharedSystemMemory as u64,
        driver_version: umd.ok().map(|umd| driver_version(umd as u64)),
    })
}

/// El dispositivo compartido: se crea la primera vez que se pide y se cambia
/// por otro si se pierde. Genérico para poder probarlo sin GPU.
struct Slot<T> {
    /// `None`: aún no se ha intentado crear; `Some(None)`: no hay GPU.
    current: Mutex<Option<Option<Arc<T>>>>,
}

impl<T> Slot<T> {
    const fn new() -> Self {
        Self { current: Mutex::new(None) }
    }

    fn get(&self, create: impl FnOnce() -> Option<Arc<T>>) -> Option<Arc<T>> {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        current.get_or_insert_with(create).clone()
    }

    /// Cambia `lost` por uno nuevo, salvo que ya lo haya cambiado otro hilo por
    /// uno que funciona. Si no se puede crear, todo sigue igual.
    fn replace(&self, lost: &Arc<T>, is_lost: impl Fn(&T) -> bool, create: impl FnOnce() -> Option<Arc<T>>) -> Option<Arc<T>> {
        let mut current = self.current.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(Some(now)) = current.as_ref()
            && !Arc::ptr_eq(now, lost)
            && !is_lost(now)
        {
            return Some(now.clone());
        }
        let fresh = create()?;
        *current = Some(Some(fresh.clone()));
        Some(fresh)
    }
}

static SHARED: Slot<Device> = Slot::new();

impl Device {
    /// El dispositivo que usa toda la aplicación. `None` si no hay GPU con Direct3D 11.
    pub fn shared() -> Option<Arc<Device>> {
        SHARED.get(Self::create_logged)
    }

    /// Por qué se perdió el dispositivo (la GPU se reinició, se quitó o su
    /// controlador falló), o `None` si sigue bien. Con él perdido, todo lo creado
    /// en él deja de servir: hay que crearlo de nuevo en otro.
    pub fn lost(&self) -> Option<windows::core::Error> {
        // SAFETY: interfaz válida; la consulta no tiene parámetros.
        unsafe { self.device.GetDeviceRemovedReason() }.err()
    }

    /// Tras perder `lost`, otro dispositivo para toda la aplicación (lo que pidan
    /// después `shared` y los demás). Si otro hilo ya lo cambió, ese. `None` si
    /// todavía no se puede crear (la GPU aún se está reiniciando): se reintenta.
    pub fn replace(lost: &Arc<Device>) -> Option<Arc<Device>> {
        SHARED.replace(lost, |device| device.lost().is_some(), Self::create_logged)
    }

    fn create_logged() -> Option<Arc<Device>> {
        match Self::create() {
            Ok(device) => {
                let gpu = &device.adapter;
                log::info!(
                    "GPU: {} · {} MB propios · controlador {}",
                    gpu.name,
                    gpu.dedicated_video_memory >> 20,
                    gpu.driver_version.as_deref().unwrap_or("?"),
                );
                let others: Vec<String> = adapters().into_iter().map(|a| a.name).filter(|name| *name != gpu.name).collect();
                if !others.is_empty() {
                    log::info!("Otras GPU: {}", others.join(", "));
                }
                Some(Arc::new(device))
            }
            Err(e) => {
                log::error!("No se pudo crear el dispositivo Direct3D 11: {e}");
                None
            }
        }
    }

    fn create() -> windows::core::Result<Self> {
        let preferred = PREFERRED.get().filter(|name| !name.is_empty());
        if let Some(name) = preferred {
            match hardware_adapters().into_iter().find(|a| describe(a).is_ok_and(|d| d.name == *name)) {
                Some(adapter) => match Self::create_on(Some(&adapter.cast()?)) {
                    Ok(device) => return Ok(device),
                    Err(e) => log::warn!("No se pudo usar la GPU elegida ({name}): {e}; se usa la de Windows"),
                },
                None => log::warn!("La GPU elegida ({name}) no está; se usa la de Windows"),
            }
        }
        Self::create_on(None)
    }

    /// En `adapter` o, sin él, en la GPU por defecto de Windows.
    pub(crate) fn create_on(adapter: Option<&IDXGIAdapter>) -> windows::core::Result<Self> {
        let (mut device, mut context) = (None, None);
        // Con un adaptador concreto, Direct3D pide el tipo «desconocido».
        let driver = if adapter.is_some() { D3D_DRIVER_TYPE_UNKNOWN } else { D3D_DRIVER_TYPE_HARDWARE };
        // SAFETY: los punteros de salida apuntan a `Option` locales y la lista de
        // niveles vive durante la llamada.
        unsafe {
            D3D11CreateDevice(
                adapter,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        let (Some(device), Some(context)) = (device, context) else {
            return Err(windows::core::Error::empty());
        };
        let multithread = context.cast::<ID3D11Multithread>()?;
        // SAFETY: interfaz válida recién creada.
        let _ = unsafe { multithread.SetMultithreadProtected(true) };
        // SAFETY: interfaz válida recién creada.
        let adapter = describe(&unsafe { device.cast::<IDXGIDevice>()?.GetAdapter()? })?;
        Ok(Self { device, context, multithread, adapter })
    }

    /// Nombre comercial de la GPU.
    pub fn name(&self) -> &str {
        &self.adapter.name
    }

    /// Fabricante según PCI (0x10de NVIDIA, 0x1002 AMD, 0x8086 Intel).
    pub fn vendor_id(&self) -> u32 {
        self.adapter.vendor_id
    }

    /// La GPU con todos sus datos.
    pub fn adapter(&self) -> &Adapter {
        &self.adapter
    }

    /// Memoria de la GPU que usa este proceso: (propia, compartida con el
    /// sistema), en bytes. En una gráfica integrada casi todo es «propia» y sale
    /// de la RAM.
    pub fn video_memory_usage(&self) -> Option<(u64, u64)> {
        use windows::Win32::Graphics::Dxgi::{
            DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3,
        };
        let (mut local, mut shared) = (DXGI_QUERY_VIDEO_MEMORY_INFO::default(), DXGI_QUERY_VIDEO_MEMORY_INFO::default());
        // SAFETY: interfaces válidas del dispositivo; las consultas sólo escriben
        // en las dos estructuras locales.
        unsafe {
            let adapter: IDXGIAdapter3 = self.device.cast::<IDXGIDevice>().ok()?.GetAdapter().ok()?.cast().ok()?;
            adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local).ok()?;
            adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut shared).ok()?;
        }
        Some((local.CurrentUsage, shared.CurrentUsage))
    }

    /// Reserva el contexto para este hilo hasta que se suelte lo devuelto. La
    /// protección multihilo sólo serializa cada llamada: quien deja estado en
    /// el contexto y luego dibuja (o convierte vídeo) necesita la secuencia entera.
    pub(crate) fn lock(&self) -> ContextLock<'_> {
        // SAFETY: interfaz válida; cada `Enter` se empareja con el `Leave` de `Drop`.
        unsafe { self.multithread.Enter() };
        ContextLock(self)
    }
}

/// El contexto reservado para este hilo (ver `Device::lock`).
pub(crate) struct ContextLock<'a>(&'a Device);

impl Drop for ContextLock<'_> {
    fn drop(&mut self) {
        // SAFETY: empareja el `Enter` de `Device::lock`, en este mismo hilo.
        unsafe { self.0.multithread.Leave() };
    }
}

/// Textura BGRA de 8 bits por canal (alfa premultiplicado) en la GPU.
pub struct Texture {
    pub(crate) texture: ID3D11Texture2D,
    view: ID3D11ShaderResourceView,
    pub(crate) target: Option<ID3D11RenderTargetView>,
    width: u32,
    height: u32,
    device: Arc<Device>,
}

// SAFETY: los objetos de Direct3D 11 admiten retain/release desde cualquier
// hilo, y sólo se usan a través del contexto con protección multihilo.
unsafe impl Send for Texture {}
// SAFETY: ver `Send`.
unsafe impl Sync for Texture {}

impl std::fmt::Debug for Texture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Texture({}×{})", self.width, self.height)
    }
}

impl Texture {
    /// Textura sin contenido definido. Con `target`, se puede dibujar en ella.
    pub fn new(device: &Arc<Device>, width: u32, height: u32, target: bool) -> Option<Self> {
        if width == 0 || height == 0 || width > 16384 || height > 16384 {
            return None;
        }
        let mut bind = D3D11_BIND_SHADER_RESOURCE.0;
        if target {
            bind |= D3D11_BIND_RENDER_TARGET.0;
        }
        let desc = bgra_desc(width, height, D3D11_USAGE_DEFAULT, bind as u32, 0);
        let (mut texture, mut view, mut render) = (None, None, None);
        // SAFETY: `desc` describe una textura válida y los punteros de salida
        // apuntan a `Option` locales.
        unsafe {
            device.device.CreateTexture2D(&desc, None, Some(&mut texture)).ok()?;
            let texture = texture.as_ref()?;
            device.device.CreateShaderResourceView(texture, None, Some(&mut view)).ok()?;
            if target {
                device.device.CreateRenderTargetView(texture, None, Some(&mut render)).ok()?;
            }
        }
        Some(Self { texture: texture?, view: view?, target: render, width, height, device: device.clone() })
    }

    /// Textura con los píxeles de `bgra` (filas de `stride` bytes).
    pub fn from_bgra(device: &Arc<Device>, width: u32, height: u32, bgra: &[u8], stride: usize) -> Option<Self> {
        let texture = Self::new(device, width, height, false)?;
        texture.write_bgra(bgra, stride).then_some(texture)
    }

    /// Sustituye el contenido por los píxeles de `bgra` (filas de `stride`
    /// bytes). `false` si no cubren la textura.
    pub(crate) fn write_bgra(&self, bgra: &[u8], stride: usize) -> bool {
        let row = self.width as usize * 4;
        let needed = stride.checked_mul(self.height as usize - 1).and_then(|n| n.checked_add(row));
        if stride < row || needed.is_none_or(|needed| bgra.len() < needed) {
            return false;
        }
        // SAFETY: `bgra` cubre `height` filas de `stride` bytes (comprobado arriba).
        unsafe {
            self.device.context.UpdateSubresource(&self.texture, 0, None, bgra.as_ptr().cast(), stride as u32, 0);
        }
        true
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Copia los píxeles a memoria: filas B-G-R-A seguidas, sin relleno.
    pub fn read_bgra(&self) -> Option<Vec<u8>> {
        let desc = bgra_desc(self.width, self.height, D3D11_USAGE_STAGING, 0, D3D11_CPU_ACCESS_READ.0 as u32);
        let mut staging = None;
        let row = self.width as usize * 4;
        let mut out = vec![0u8; row * self.height as usize];
        let context = &self.device.context;
        // SAFETY: la textura intermedia tiene el mismo tamaño y formato que
        // esta; mientras está mapeada, `pData` apunta a `height` filas de
        // `RowPitch` bytes (≥ `row`), de las que se copian `row`.
        unsafe {
            self.device.device.CreateTexture2D(&desc, None, Some(&mut staging)).ok()?;
            let staging = staging?;
            context.CopyResource(&staging, &self.texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped)).ok()?;
            let pitch = mapped.RowPitch as usize;
            if mapped.pData.is_null() || pitch < row {
                context.Unmap(&staging, 0);
                return None;
            }
            for (y, line) in out.chunks_exact_mut(row).enumerate() {
                let src = mapped.pData.cast::<u8>().add(y * pitch);
                std::ptr::copy_nonoverlapping(src, line.as_mut_ptr(), row);
            }
            context.Unmap(&staging, 0);
        }
        Some(out)
    }

    /// Copia en esta textura el contenido de `source`, del mismo tamaño.
    pub(crate) fn copy_from(&self, source: &ID3D11Texture2D) {
        // SAFETY: quien llama garantiza el mismo tamaño y formato; con otros,
        // Direct3D ignora la copia.
        unsafe { self.device.context.CopyResource(&self.texture, source) };
    }

    /// Copia en esta textura el trozo de `source` que empieza en (`left`,
    /// `top`) y mide lo que ella. `false` si no es BGRA o el trozo se sale.
    pub(crate) fn copy_part_from(&self, source: &ID3D11Texture2D, left: u32, top: u32) -> bool {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` es un local válido; la copia no sale de las dos
        // texturas porque el trozo cabe en ambas (comprobado antes).
        unsafe {
            source.GetDesc(&mut desc);
            let fits = left.checked_add(self.width).is_some_and(|right| right <= desc.Width)
                && top.checked_add(self.height).is_some_and(|bottom| bottom <= desc.Height);
            if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || !fits {
                return false;
            }
            let region =
                D3D11_BOX { left, top, front: 0, right: left + self.width, bottom: top + self.height, back: 1 };
            self.device.context.CopySubresourceRegion(&self.texture, 0, 0, 0, 0, source, 0, Some(&region));
        }
        true
    }

    /// Copia en esta textura la capa `subresource` de `source`, que puede ser
    /// más grande (los descodificadores redondean el tamaño). `false` si no es
    /// BGRA o no la cubre.
    pub(crate) fn copy_region_from(&self, source: &ID3D11Texture2D, subresource: u32) -> bool {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: `desc` es un local válido; la copia no sale de las dos
        // texturas porque el recorte cabe en ambas (comprobado antes).
        unsafe {
            source.GetDesc(&mut desc);
            if desc.Format != DXGI_FORMAT_B8G8R8A8_UNORM || desc.Width < self.width || desc.Height < self.height {
                return false;
            }
            let region = D3D11_BOX { left: 0, top: 0, front: 0, right: self.width, bottom: self.height, back: 1 };
            self.device.context.CopySubresourceRegion(&self.texture, 0, 0, 0, 0, source, subresource, Some(&region));
        }
        true
    }
}

pub(crate) fn bgra_desc(width: u32, height: u32, usage: D3D11_USAGE, bind: u32, cpu: u32) -> D3D11_TEXTURE2D_DESC {
    D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: usage,
        BindFlags: bind,
        CPUAccessFlags: cpu,
        MiscFlags: 0,
    }
}

/// Texturas del mismo tamaño que se reutilizan cuando nadie más las retiene.
pub(crate) struct TexturePool {
    target: bool,
    textures: Vec<Arc<Texture>>,
}

impl TexturePool {
    pub(crate) fn new(target: bool) -> Self {
        Self { target, textures: Vec::new() }
    }

    pub(crate) fn next(&mut self, device: &Arc<Device>, width: u32, height: u32) -> Option<Arc<Texture>> {
        self.textures.retain(|t| t.width == width && t.height == height);
        if let Some(free) = self.textures.iter().find(|t| Arc::strong_count(t) == 1) {
            return Some(free.clone());
        }
        let texture = Arc::new(Texture::new(device, width, height, self.target)?);
        // Con más en vuelo que esto, las de más no se recuerdan.
        if self.textures.len() < 6 {
            self.textures.push(texture.clone());
        }
        Some(texture)
    }

    pub(crate) fn clear(&mut self) {
        self.textures.clear();
    }
}

const SHADERS: &str = r"
cbuffer Uniforms : register(b0) {
    float4 rect;    // x0, y0, x1, y1 en coordenadas de recorte
    float4 region;  // u0, v0, u1, v1
    float4 color;   // premultiplicado
    float4 params;  // x: usa la textura; y: opacidad; z: recortar a la forma; w: capa de sombra
    float4 shape;   // forma en px de destino: ancho, alto, radio de las esquinas, grosor del borde
    float4 quad;    // rectángulo en px de destino: ancho, alto; sombra: desenfoque (px), opacidad
    float4 border;  // color del borde (rgb); w: hay recorte de UV
    float4 fx;      // x: recortar a la persona con la máscara (textura 1)
};
struct VertexOut {
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
    float2 local : TEXCOORD1; // 0..1 dentro del rectángulo
};
VertexOut vertex(uint id : SV_VertexID) {
    float2 corner = float2(id & 1, id >> 1);
    VertexOut o;
    o.position = float4(lerp(rect.x, rect.z, corner.x), lerp(rect.y, rect.w, corner.y), 0.0, 1.0);
    o.uv = float2(lerp(region.x, region.z, corner.x), lerp(region.y, region.w, corner.y));
    o.local = corner;
    return o;
}
Texture2D source : register(t0);
Texture2D person : register(t1);
SamplerState smooth : register(s0);

// Mantiene la muestra dentro del recorte: el filtrado lineal no debe mezclar
// el texel vecino que queda fuera (aparecería como una línea en el borde).
float2 inside(float2 uv, float2 size) {
    if (border.w < 0.5) return uv; // El sampler ya limita la textura completa.
    float2 half_texel = 0.5 / size;
    float2 mid = (region.xy + region.zw) * 0.5;
    float2 lo = min(region.xy + half_texel, mid);
    float2 hi = max(region.zw - half_texel, mid);
    return clamp(uv, lo, hi);
}

// Muestreo nítido para reducciones >1,25× (una pantalla 4K a 1080p, el
// preview): filtro Lanczos-2 separable de 4×4 muestras en píxeles de destino.
float4 sample_filtered(float2 uv) {
    float2 size;
    source.GetDimensions(size.x, size.y);
    float2 dst_step = (region.zw - region.xy) / max(quad.xy, float2(1.0, 1.0));
    float2 scale = abs(dst_step * size);
    if (max(scale.x, scale.y) <= 1.25) {
        return source.SampleLevel(smooth, inside(uv, size), 0);
    }
    static const float off[4] = { -1.25, -0.4167, 0.4167, 1.25 };
    static const float weight[4] = { -0.0704, 0.5704, 0.5704, -0.0704 };
    float4 sum = float4(0.0, 0.0, 0.0, 0.0);
    for (int j = 0; j < 4; j++) {
        float4 row = float4(0.0, 0.0, 0.0, 0.0);
        for (int i = 0; i < 4; i++) {
            row += source.SampleLevel(smooth, inside(uv + float2(off[i], off[j]) * dst_step, size), 0) * weight[i];
        }
        sum += row * weight[j];
    }
    // Los lóbulos negativos del filtro pueden salirse del rango.
    sum = saturate(sum);
    sum.rgb = min(sum.rgb, sum.aaa);
    return sum;
}

// Máscara de la persona con contraste: lo que el modelo ve a
// medias (fondo que asoma, objetos dudosos) desaparece y el borde se afila sin
// perder el antialias. Cubre la imagen entera: se muestrea con sus mismas UV.
float matte(float2 uv) {
    return smoothstep(0.3, 0.7, person.SampleLevel(smooth, uv, 0).r);
}

// Distancia con signo (en px) al rectángulo redondeado centrado: negativa dentro.
float rounded_box(float2 p, float2 half_size, float r) {
    r = clamp(r, 0.0, min(half_size.x, half_size.y));
    float2 q = abs(p) - half_size + r;
    return length(max(q, 0.0)) + min(max(q.x, q.y), 0.0) - r;
}

float4 pixel(VertexOut i) : SV_Target {
    float opacity = params.y;
    float2 p = (i.local - 0.5) * quad.xy;
    // Sombra: negro con la forma (o la silueta de la persona) desenfocada.
    if (params.w > 0.5) {
        float a;
        if (fx.x > 0.5) {
            float2 step = quad.z / max(quad.xy, float2(1.0, 1.0)) * (region.zw - region.xy);
            float sum = 0.0;
            for (int y = -1; y <= 1; y++) {
                for (int x = -1; x <= 1; x++) {
                    sum += matte(i.uv + float2(x, y) * step);
                }
            }
            a = sum / 9.0;
        } else {
            float blur = max(quad.z, 0.5);
            a = 1.0 - smoothstep(-blur, blur, rounded_box(p, shape.xy * 0.5, shape.z));
        }
        return float4(0.0, 0.0, 0.0, a * quad.w * opacity);
    }
    float4 c = (params.x > 0.5 ? sample_filtered(i.uv) : color) * opacity;
    // Quitar el fondo: la máscara deja sólo a la persona.
    if (fx.x > 0.5) {
        c *= matte(i.uv);
    }
    // Máscara redondeada o circular y borde (antialias de 1 px).
    if (params.z > 0.5) {
        float d = rounded_box(p, shape.xy * 0.5, shape.z);
        float outer = saturate(0.5 - d);
        if (shape.w > 0.0) {
            float inner = saturate(0.5 - (d + shape.w));
            float ring = outer - inner;
            c = c * inner + float4(border.rgb, 1.0) * ring * opacity;
        } else {
            c *= outer;
        }
    }
    return c;
}
";

#[repr(C)]
#[derive(Clone, Copy)]
struct Uniforms {
    rect: [f32; 4],
    region: [f32; 4],
    color: [f32; 4],
    params: [f32; 4],
    shape: [f32; 4],
    quad: [f32; 4],
    border: [f32; 4],
    fx: [f32; 4],
}

/// Rectángulo redondeado centrado en el de la capa, en píxeles de destino.
/// Con un radio enorme y lados iguales es un círculo.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Shape {
    pub width: f32,
    pub height: f32,
    pub radius: f32,
    /// Grosor del borde, hacia dentro (0 = sin borde).
    pub border: f32,
    /// Rojo, verde y azul del borde (0..=1).
    pub border_color: [f32; 3],
}

/// Una capa que dibujar: una textura (o un color liso) en un rectángulo.
#[derive(Default)]
pub struct Draw<'a> {
    /// Sin textura se pinta `color`.
    pub texture: Option<&'a Texture>,
    /// Rojo, verde, azul y alfa (0..=1), sin premultiplicar.
    pub color: [f32; 4],
    /// Destino en píxeles: x, y, ancho, alto.
    pub rect: [f32; 4],
    /// Parte de la textura que se dibuja: u0, v0, u1, v1.
    pub region: [f32; 4],
    pub opacity: f32,
    /// Recorta la capa a esta forma (y dibuja su borde).
    pub shape: Option<Shape>,
    /// En vez del contenido, la sombra de `shape`: desenfoque (px) y opacidad.
    pub shadow: Option<(f32, f32)>,
    /// Máscara de la persona (canal rojo, 0..=1) que cubre la textura entera:
    /// deja sólo a la persona y, en una sombra, es la silueta que la proyecta.
    pub person: Option<&'a Texture>,
}

/// Dibuja capas sobre texturas nuevas.
pub struct Renderer {
    device: Arc<Device>,
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    sampler: ID3D11SamplerState,
    blend: ID3D11BlendState,
    raster: ID3D11RasterizerState,
    uniforms: ID3D11Buffer,
    pool: Mutex<TexturePool>,
}

// SAFETY: como `Texture`: objetos de Direct3D 11 usados sólo a través del
// contexto con protección multihilo.
unsafe impl Send for Renderer {}
// SAFETY: ver `Send`.
unsafe impl Sync for Renderer {}

impl Renderer {
    pub fn new(device: &Arc<Device>) -> Option<Self> {
        match Self::create(device) {
            Ok(renderer) => Some(renderer),
            Err(e) => {
                log::error!("No se pudo preparar el compositor Direct3D 11: {e}");
                None
            }
        }
    }

    fn create(device: &Arc<Device>) -> windows::core::Result<Self> {
        let d3d = &device.device;
        let vertex_code = compile(SHADERS, c"vertex", c"vs_5_0")?;
        let pixel_code = compile(SHADERS, c"pixel", c"ps_5_0")?;
        let (mut vertex, mut pixel, mut sampler, mut blend, mut raster, mut uniforms) = (None, None, None, None, None, None);
        let sampler_desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MaxLOD: f32::MAX,
            ..Default::default()
        };
        // Alfa premultiplicado: lo nuevo, más lo que deja ver de lo anterior.
        let mut blend_desc = D3D11_BLEND_DESC::default();
        blend_desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: true.into(),
            SrcBlend: D3D11_BLEND_ONE,
            DestBlend: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOp: D3D11_BLEND_OP_ADD,
            SrcBlendAlpha: D3D11_BLEND_ONE,
            DestBlendAlpha: D3D11_BLEND_INV_SRC_ALPHA,
            BlendOpAlpha: D3D11_BLEND_OP_ADD,
            RenderTargetWriteMask: D3D11_COLOR_WRITE_ENABLE_ALL.0 as u8,
        };
        let raster_desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: D3D11_CULL_NONE,
            DepthClipEnable: true.into(),
            ..Default::default()
        };
        let uniforms_desc = D3D11_BUFFER_DESC {
            ByteWidth: size_of::<Uniforms>() as u32,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_CONSTANT_BUFFER.0 as u32,
            ..Default::default()
        };
        // SAFETY: el código compilado vive durante las llamadas, las
        // descripciones son válidas y los punteros de salida apuntan a `Option` locales.
        unsafe {
            d3d.CreateVertexShader(blob_bytes(&vertex_code), None, Some(&mut vertex))?;
            d3d.CreatePixelShader(blob_bytes(&pixel_code), None, Some(&mut pixel))?;
            d3d.CreateSamplerState(&sampler_desc, Some(&mut sampler))?;
            d3d.CreateBlendState(&blend_desc, Some(&mut blend))?;
            d3d.CreateRasterizerState(&raster_desc, Some(&mut raster))?;
            d3d.CreateBuffer(&uniforms_desc, None, Some(&mut uniforms))?;
        }
        let missing = windows::core::Error::empty;
        Ok(Self {
            device: device.clone(),
            vertex: vertex.ok_or_else(missing)?,
            pixel: pixel.ok_or_else(missing)?,
            sampler: sampler.ok_or_else(missing)?,
            blend: blend.ok_or_else(missing)?,
            raster: raster.ok_or_else(missing)?,
            uniforms: uniforms.ok_or_else(missing)?,
            pool: Mutex::new(TexturePool::new(true)),
        })
    }

    pub fn device(&self) -> &Arc<Device> {
        &self.device
    }

    /// Suelta las texturas de salida que ya nadie usa.
    pub fn release_pool(&self) {
        self.pool.lock().unwrap_or_else(|e| e.into_inner()).clear();
    }

    /// Dibuja `draws` en orden sobre una textura negra de `width`×`height`.
    pub fn render(&self, width: u32, height: u32, draws: &[Draw]) -> Option<Arc<Texture>> {
        let output = self.pool.lock().unwrap_or_else(|e| e.into_inner()).next(&self.device, width, height)?;
        let target = output.target.clone()?;
        let context = &self.device.context;
        let viewport = D3D11_VIEWPORT {
            Width: width as f32,
            Height: height as f32,
            MaxDepth: 1.0,
            ..Default::default()
        };
        let (w, h) = (width as f32, height as f32);
        let _reserved = self.device.lock();
        // SAFETY: todos los objetos pertenecen a `self.device`; los datos que se
        // pasan por puntero (`Uniforms`, vistas, estados) viven durante cada
        // llamada, y el búfer de constantes mide exactamente `Uniforms`.
        unsafe {
            context.OMSetRenderTargets(Some(&[Some(target.clone())]), None);
            context.ClearRenderTargetView(&target, &[0.0, 0.0, 0.0, 1.0]);
            context.RSSetViewports(Some(&[viewport]));
            context.RSSetState(&self.raster);
            context.OMSetBlendState(&self.blend, None, u32::MAX);
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            context.VSSetShader(&self.vertex, None);
            context.PSSetShader(&self.pixel, None);
            context.VSSetConstantBuffers(0, Some(&[Some(self.uniforms.clone())]));
            context.PSSetConstantBuffers(0, Some(&[Some(self.uniforms.clone())]));
            context.PSSetSamplers(0, Some(&[Some(self.sampler.clone())]));
            for draw in draws {
                let [x, y, dw, dh] = draw.rect;
                let [r, g, b, a] = draw.color;
                let flag = |on: bool| if on { 1.0 } else { 0.0 };
                let shape = draw.shape.unwrap_or_default();
                let (blur, shade) = draw.shadow.unwrap_or_default();
                let [br, bg, bb] = shape.border_color;
                let uniforms = Uniforms {
                    rect: [x / w * 2.0 - 1.0, 1.0 - y / h * 2.0, (x + dw) / w * 2.0 - 1.0, 1.0 - (y + dh) / h * 2.0],
                    region: draw.region,
                    color: [r * a, g * a, b * a, a],
                    params: [
                        flag(draw.texture.is_some()),
                        draw.opacity.clamp(0.0, 1.0),
                        flag(draw.shape.is_some() && draw.shadow.is_none()),
                        flag(draw.shadow.is_some()),
                    ],
                    shape: [shape.width, shape.height, shape.radius, shape.border],
                    quad: [dw, dh, blur, shade],
                    border: [br, bg, bb, flag(draw.region != [0.0, 0.0, 1.0, 1.0])],
                    fx: [flag(draw.person.is_some()), 0.0, 0.0, 0.0],
                };
                context.UpdateSubresource(&self.uniforms, 0, None, (&raw const uniforms).cast(), 0, 0);
                let views = [draw.texture.map(|t| t.view.clone()), draw.person.map(|t| t.view.clone())];
                context.PSSetShaderResources(0, Some(&views));
                context.Draw(4, 0);
            }
            // Una textura no puede quedar enlazada como entrada y salida a la vez.
            context.PSSetShaderResources(0, Some(&[None, None]));
            context.OMSetRenderTargets(None, None);
            context.Flush();
        }
        Some(output)
    }
}

/// Convierte en la GPU imágenes B-G-R de 24 bits por píxel (las que dan
/// cámaras virtuales como Iriun) a texturas BGRA. Media Foundation lo hace en
/// la CPU, y en 4K eso es medio núcleo.
pub(crate) struct Bgr24 {
    device: Arc<Device>,
    vertex: ID3D11VertexShader,
    pixel: ID3D11PixelShader,
    /// Textura dinámica de un byte por texel (tres por píxel) a la que se suben
    /// las filas, con su vista y su tamaño en píxeles.
    upload: Option<(ID3D11Texture2D, ID3D11ShaderResourceView, u32, u32)>,
}

// SAFETY: como `Texture`: objetos de Direct3D 11 usados sólo a través del
// contexto con protección multihilo.
unsafe impl Send for Bgr24 {}

impl Bgr24 {
    /// Ancho máximo en píxeles: tres texels por píxel en una textura de 16384.
    pub(crate) const MAX_WIDTH: u32 = 16384 / 3;

    pub(crate) fn new(device: &Arc<Device>) -> Option<Self> {
        let vertex_code = compile(BGR24_SHADERS, c"cover", c"vs_5_0").ok()?;
        let pixel_code = compile(BGR24_SHADERS, c"unpack", c"ps_5_0").ok()?;
        let (mut vertex, mut pixel) = (None, None);
        // SAFETY: el código compilado vive durante las llamadas y los punteros
        // de salida apuntan a `Option` locales.
        unsafe {
            device.device.CreateVertexShader(blob_bytes(&vertex_code), None, Some(&mut vertex)).ok()?;
            device.device.CreatePixelShader(blob_bytes(&pixel_code), None, Some(&mut pixel)).ok()?;
        }
        Some(Self { device: device.clone(), vertex: vertex?, pixel: pixel?, upload: None })
    }

    /// Sube `target.height()` filas de `target.width()`·3 bytes, la de arriba
    /// en `top` y cada una `pitch` bytes después de la anterior (negativo si van
    /// de abajo arriba), y las dibuja en `target`, que debe admitir dibujo.
    /// `false` si no se pudo.
    ///
    /// # Safety
    /// Cada fila `top + y·pitch` debe tener `target.width()`·3 bytes legibles.
    pub(crate) unsafe fn convert(&mut self, top: *const u8, pitch: isize, target: &Texture) -> bool {
        let (width, height) = (target.width, target.height);
        let Some(render) = target.target.clone() else { return false };
        if width > Self::MAX_WIDTH {
            return false;
        }
        if self.upload.as_ref().is_none_or(|u| (u.2, u.3) != (width, height)) {
            self.upload = self.create_upload(width, height);
        }
        let Some((upload, view, ..)) = &self.upload else { return false };
        let row = width as usize * 3;
        let context = &self.device.context;
        // SAFETY: mientras está mapeada, `pData` apunta a `height` filas de
        // `RowPitch` bytes (≥ `row`, comprobado) que nadie más usa; las filas
        // de origen las garantiza quien llama. El resto son llamadas sobre
        // objetos de `self.device` con datos que viven durante cada una.
        unsafe {
            // Se copia sin reservar el contexto: el compositor puede seguir
            // dibujando mientras tanto, porque esta textura no la usa nadie más.
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if context.Map(upload, 0, D3D11_MAP_WRITE_DISCARD, 0, Some(&mut mapped)).is_err() {
                return false;
            }
            let to_pitch = mapped.RowPitch as usize;
            let fits = !mapped.pData.is_null() && to_pitch >= row;
            if fits {
                for y in 0..height as usize {
                    let to = mapped.pData.cast::<u8>().add(y * to_pitch);
                    std::ptr::copy_nonoverlapping(top.offset(y as isize * pitch), to, row);
                }
            }
            context.Unmap(upload, 0);
            if !fits {
                return false;
            }
            let viewport = D3D11_VIEWPORT { Width: width as f32, Height: height as f32, MaxDepth: 1.0, ..Default::default() };
            let _reserved = self.device.lock();
            context.OMSetRenderTargets(Some(&[Some(render)]), None);
            context.RSSetViewports(Some(&[viewport]));
            context.RSSetState(None);
            context.OMSetBlendState(None, None, u32::MAX);
            context.IASetInputLayout(None);
            context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP);
            context.VSSetShader(&self.vertex, None);
            context.PSSetShader(&self.pixel, None);
            context.PSSetShaderResources(0, Some(&[Some(view.clone())]));
            context.Draw(3, 0);
            context.PSSetShaderResources(0, Some(&[None]));
            context.OMSetRenderTargets(None, None);
            context.Flush();
        }
        true
    }

    fn create_upload(&self, width: u32, height: u32) -> Option<(ID3D11Texture2D, ID3D11ShaderResourceView, u32, u32)> {
        let desc = D3D11_TEXTURE2D_DESC {
            Format: DXGI_FORMAT_R8_UNORM,
            ..bgra_desc(
                width * 3,
                height,
                D3D11_USAGE_DYNAMIC,
                D3D11_BIND_SHADER_RESOURCE.0 as u32,
                D3D11_CPU_ACCESS_WRITE.0 as u32,
            )
        };
        let (mut texture, mut view) = (None, None);
        // SAFETY: `desc` describe una textura válida y los punteros de salida
        // apuntan a `Option` locales.
        unsafe {
            self.device.device.CreateTexture2D(&desc, None, Some(&mut texture)).ok()?;
            self.device.device.CreateShaderResourceView(texture.as_ref()?, None, Some(&mut view)).ok()?;
        }
        Some((texture?, view?, width, height))
    }
}

const BGR24_SHADERS: &str = r"
// Un triángulo que cubre el destino entero.
float4 cover(uint id : SV_VertexID) : SV_Position {
    float2 corner = float2((id << 1) & 2, id & 2);
    return float4(corner * float2(2.0, -2.0) + float2(-1.0, 1.0), 0.0, 1.0);
}
// Tres texels por píxel, en el orden de memoria: azul, verde, rojo.
Texture2D<float> packed : register(t0);
float4 unpack(float4 position : SV_Position) : SV_Target {
    int3 at = int3(int(position.x) * 3, int(position.y), 0);
    float b = packed.Load(at);
    float g = packed.Load(at + int3(1, 0, 0));
    float r = packed.Load(at + int3(2, 0, 0));
    return float4(r, g, b, 1.0);
}
";

pub(crate) fn compile(source: &str, entry: &std::ffi::CStr, profile: &std::ffi::CStr) -> windows::core::Result<ID3DBlob> {
    let (mut code, mut errors) = (None, None);
    // SAFETY: el código fuente y los nombres viven durante la llamada y los
    // punteros de salida apuntan a `Option` locales.
    let result = unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            None,
            None,
            None,
            PCSTR(entry.as_ptr().cast()),
            PCSTR(profile.as_ptr().cast()),
            0,
            0,
            &mut code,
            Some(&mut errors),
        )
    };
    if let Err(e) = result {
        if let Some(errors) = &errors {
            // SAFETY: el blob de errores es válido mientras exista `errors`.
            log::error!("Shader {entry:?}: {}", String::from_utf8_lossy(unsafe { blob_bytes(errors) }));
        }
        return Err(e);
    }
    code.ok_or_else(windows::core::Error::empty)
}

/// Los bytes de un blob.
///
/// # Safety
/// El resultado no puede sobrevivir a `blob` (lo garantiza el préstamo).
pub(crate) unsafe fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: el blob es dueño de `GetBufferSize` bytes en `GetBufferPointer`
    // mientras exista.
    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) }
}

/// Versión del controlador tal como la escribe Windows: cuatro números de 16 bits,
/// del más significativo al menos.
fn driver_version(umd: u64) -> String {
    let part = |shift: u32| (umd >> shift) & 0xffff;
    format!("{}.{}.{}.{}", part(48), part(32), part(16), part(0))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_lost_device_is_replaced_once() {
        use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
        // (número, perdido)
        let slot: Slot<(u32, AtomicBool)> = Slot::new();
        let made = AtomicU32::new(0);
        let create = || Some(Arc::new((made.fetch_add(1, Ordering::Relaxed), AtomicBool::new(false))));
        let is_lost = |d: &(u32, AtomicBool)| d.1.load(Ordering::Relaxed);
        let first = slot.get(create).unwrap();
        assert_eq!(first.0, 0);
        assert!(Arc::ptr_eq(&first, &slot.get(create).unwrap()), "se crea una sola vez");
        first.1.store(true, Ordering::Relaxed);
        let second = slot.replace(&first, is_lost, create).unwrap();
        assert_eq!(second.0, 1);
        // Otro hilo que también vio perderse el primero recibe el mismo nuevo.
        assert!(Arc::ptr_eq(&second, &slot.replace(&first, is_lost, create).unwrap()));
        assert!(Arc::ptr_eq(&second, &slot.get(create).unwrap()));
        // Si el nuevo no se puede crear todavía, se queda el que había.
        second.1.store(true, Ordering::Relaxed);
        assert!(slot.replace(&second, is_lost, || None).is_none());
        assert!(Arc::ptr_eq(&second, &slot.get(create).unwrap()));
        assert_eq!(made.load(Ordering::Relaxed), 2);
    }

    #[test]
    fn every_listed_adapter_can_host_the_device() {
        let listed = adapters();
        let Some(shared) = Device::shared() else { return };
        assert!(listed.iter().any(|a| a.name == shared.name()), "{} en {listed:?}", shared.name());
        for adapter in hardware_adapters() {
            let device = match Device::create_on(Some(&adapter.cast().unwrap())) {
                Ok(device) => device,
                // El adaptador de pantalla de una máquina virtual (el CI) aparece en
                // la lista sin poder con Direct3D 11; al elegirlo, la app usa la de Windows.
                Err(e) if e.code() == windows::Win32::Graphics::Dxgi::DXGI_ERROR_UNSUPPORTED => continue,
                Err(e) => panic!("dispositivo: {e}"),
            };
            assert!(listed.iter().any(|a| a.name == device.name()));
        }
    }

    #[test]
    fn describes_the_adapter_with_its_driver_version() {
        assert_eq!(driver_version((32 << 48) | (16 << 16) | 2147), "32.0.16.2147");
        let Some(device) = Device::shared() else { return };
        let adapter = device.adapter();
        assert!(adapter.vendor_id != 0 && adapter.device_id != 0, "{adapter:?}");
        assert!(!adapter.name.is_empty());
        let version = adapter.driver_version.as_deref().expect("versión del controlador");
        assert_eq!(version.split('.').filter(|n| n.parse::<u16>().is_ok()).count(), 4, "{version}");
    }

    #[test]
    fn draws_colors_and_textures_and_reads_them_back() {
        let Some(device) = Device::shared() else { return };
        let renderer = Renderer::new(&device).expect("compositor");
        // Un punto azul opaco (B, G, R, A).
        let blue = Texture::from_bgra(&device, 1, 1, &[255, 0, 0, 255], 4).unwrap();
        let full = [0.0, 0.0, 1.0, 1.0];
        let output = renderer
            .render(
                4,
                2,
                &[
                    Draw { color: [1.0, 0.0, 0.0, 1.0], rect: [0.0, 0.0, 4.0, 2.0], region: full, opacity: 1.0, ..Draw::default() },
                    Draw { texture: Some(&blue), rect: [2.0, 0.0, 2.0, 2.0], region: full, opacity: 1.0, ..Draw::default() },
                ],
            )
            .unwrap();
        let pixels = output.read_bgra().unwrap();
        assert_eq!(pixels.len(), 4 * 2 * 4);
        assert_eq!(&pixels[..4], &[0, 0, 255, 255], "izquierda: rojo");
        assert_eq!(&pixels[12..16], &[255, 0, 0, 255], "derecha: la textura azul");
    }

    #[test]
    fn clips_to_shapes_with_border_and_shadow() {
        let Some(device) = Device::shared() else { return };
        let renderer = Renderer::new(&device).expect("compositor");
        let full = [0.0, 0.0, 1.0, 1.0];
        let white = Draw { color: [1.0; 4], rect: [0.0, 0.0, 64.0, 64.0], region: full, opacity: 1.0, ..Draw::default() };
        let pixel = |pixels: &[u8], x: usize, y: usize| -> [u8; 4] { pixels[(y * 64 + x) * 4..][..4].try_into().unwrap() };

        // Un círculo rojo con borde azul de 4 px sobre blanco.
        let circle = Shape { width: 40.0, height: 40.0, radius: 1.0e6, border: 4.0, border_color: [0.0, 0.0, 1.0] };
        let red = Draw {
            color: [1.0, 0.0, 0.0, 1.0],
            rect: [12.0, 12.0, 40.0, 40.0],
            region: full,
            opacity: 1.0,
            shape: Some(circle),
            ..Draw::default()
        };
        let pixels = renderer.render(64, 64, &[white, red]).unwrap().read_bgra().unwrap();
        assert_eq!(pixel(&pixels, 32, 32), [0, 0, 255, 255], "centro: rojo");
        assert_eq!(pixel(&pixels, 32, 14), [255, 0, 0, 255], "arriba, dentro del círculo: el borde azul");
        assert_eq!(pixel(&pixels, 13, 13), [255, 255, 255, 255], "la esquina del rectángulo queda fuera del círculo");

        // La sombra de un cuadrado: negra en el centro, se desvanece hacia fuera.
        let white = Draw { color: [1.0; 4], rect: [0.0, 0.0, 64.0, 64.0], region: full, opacity: 1.0, ..Draw::default() };
        let square = Shape { width: 24.0, height: 24.0, ..Shape::default() };
        let shadow = Draw { rect: [8.0, 8.0, 48.0, 48.0], region: full, opacity: 1.0, shape: Some(square), shadow: Some((8.0, 0.5)), ..Draw::default() };
        let pixels = renderer.render(64, 64, &[white, shadow]).unwrap().read_bgra().unwrap();
        let (center, edge, far) = (pixel(&pixels, 32, 32)[0], pixel(&pixels, 32, 20)[0], pixel(&pixels, 32, 9)[0]);
        assert!((126..=130).contains(&center), "centro al 50 %: {center}");
        assert!(center < edge && edge < far, "se aclara hacia fuera: {center} {edge} {far}");
        assert!(far >= 250, "lejos no hay sombra: {far}");
    }

    #[test]
    fn cuts_out_the_person_with_its_mask() {
        let Some(device) = Device::shared() else { return };
        let renderer = Renderer::new(&device).expect("compositor");
        let full = [0.0, 0.0, 1.0, 1.0];
        let pixel = |pixels: &[u8], x: usize, y: usize| -> [u8; 4] { pixels[(y * 64 + x) * 4..][..4].try_into().unwrap() };
        let red = Texture::from_bgra(&device, 64, 64, &[0u8, 0, 255, 255].repeat(64 * 64), 64 * 4).unwrap();
        // La persona ocupa la mitad izquierda; la máscara tiene otra resolución.
        let mask: Vec<u8> = (0..16 * 9).flat_map(|i| if i % 16 < 8 { [255u8; 4] } else { [0, 0, 0, 255] }).collect();
        let mask = Texture::from_bgra(&device, 16, 9, &mask, 16 * 4).unwrap();
        let white = Draw { color: [1.0; 4], rect: [0.0, 0.0, 64.0, 64.0], region: full, opacity: 1.0, ..Draw::default() };

        let cut = Draw { texture: Some(&red), rect: [0.0, 0.0, 64.0, 64.0], region: full, opacity: 1.0, person: Some(&mask), ..Draw::default() };
        let pixels = renderer.render(64, 64, &[white, cut]).unwrap().read_bgra().unwrap();
        assert_eq!(pixel(&pixels, 8, 32), [0, 0, 255, 255], "la persona se ve");
        assert_eq!(pixel(&pixels, 56, 32), [255, 255, 255, 255], "el fondo desaparece");

        // Su sombra: la silueta, no el rectángulo.
        let white = Draw { color: [1.0; 4], rect: [0.0, 0.0, 64.0, 64.0], region: full, opacity: 1.0, ..Draw::default() };
        let shadow = Draw {
            rect: [0.0, 0.0, 64.0, 64.0],
            region: full,
            opacity: 1.0,
            shape: Some(Shape { width: 64.0, height: 64.0, ..Shape::default() }),
            shadow: Some((4.0, 0.5)),
            person: Some(&mask),
            ..Draw::default()
        };
        let pixels = renderer.render(64, 64, &[white, shadow]).unwrap().read_bgra().unwrap();
        let (under, beside) = (pixel(&pixels, 8, 32)[0], pixel(&pixels, 56, 32)[0]);
        assert!((126..=130).contains(&under), "bajo la persona, al 50 %: {under}");
        assert!(beside >= 250, "junto a ella no hay sombra: {beside}");
    }

    #[test]
    fn filtered_downscales_keep_flat_colors_and_blend_fine_detail() {
        let Some(device) = Device::shared() else { return };
        let renderer = Renderer::new(&device).expect("compositor");
        // Un color liso sale idéntico: los pesos del filtro suman 1.
        let flat = Texture::from_bgra(&device, 90, 90, &[40u8, 120, 200, 255].repeat(90 * 90), 90 * 4).unwrap();
        let draw = Draw { texture: Some(&flat), rect: [0.0, 0.0, 32.0, 32.0], region: [0.0, 0.0, 1.0, 1.0], opacity: 1.0, ..Draw::default() };
        let pixels = renderer.render(32, 32, &[draw]).unwrap().read_bgra().unwrap();
        for p in pixels.chunks_exact(4) {
            assert!(p[0].abs_diff(40) <= 1 && p[1].abs_diff(120) <= 1 && p[2].abs_diff(200) <= 1 && p[3] == 255, "{p:?}");
        }
        // Rayas verticales de 1 px, blancas y negras: reducidas a la mitad deben dar gris.
        let stripes: Vec<u8> = (0..64 * 64).flat_map(|i| if i % 2 == 0 { [255, 255, 255, 255] } else { [0, 0, 0, 255] }).collect();
        let texture = Texture::from_bgra(&device, 64, 64, &stripes, 64 * 4).unwrap();
        let draw = Draw { texture: Some(&texture), rect: [0.0, 0.0, 32.0, 32.0], region: [0.0, 0.0, 1.0, 1.0], opacity: 1.0, ..Draw::default() };
        let pixels = renderer.render(32, 32, &[draw]).unwrap().read_bgra().unwrap();
        for x in 8..24 {
            let value = pixels[(16 * 32 + x) * 4];
            assert!((100..=155).contains(&value), "x={x}: {value}");
        }
    }

    #[test]
    fn converts_bgr24_rows_on_the_gpu() {
        let Some(device) = Device::shared() else { return };
        let mut bgr24 = Bgr24::new(&device).expect("conversor");
        // 3×2 píxeles B-G-R con filas de 12 bytes (relleno hasta múltiplo de 4).
        let top = [1u8, 2, 3, 4, 5, 6, 7, 8, 9, 0, 0, 0];
        let bottom = [11u8, 12, 13, 14, 15, 16, 17, 18, 19, 0, 0, 0];
        let expected = [1u8, 2, 3, 255, 4, 5, 6, 255, 7, 8, 9, 255, 11, 12, 13, 255, 14, 15, 16, 255, 17, 18, 19, 255];
        let target = Texture::new(&device, 3, 2, true).unwrap();

        let top_down = [top, bottom].concat();
        // SAFETY: dos filas de 12 bytes desde el principio.
        assert!(unsafe { bgr24.convert(top_down.as_ptr(), 12, &target) });
        assert_eq!(target.read_bgra().unwrap(), expected);

        // De abajo arriba (como RGB24 en memoria): la fila de arriba es la última.
        let bottom_up = [bottom, top].concat();
        // SAFETY: la fila de arriba empieza en el byte 12 y la siguiente, 12 antes.
        assert!(unsafe { bgr24.convert(bottom_up.as_ptr().add(12), -12, &target) });
        assert_eq!(target.read_bgra().unwrap(), expected);

        // Sin poder dibujar en el destino, no hace nada.
        let plain = Texture::new(&device, 3, 2, false).unwrap();
        // SAFETY: como arriba.
        assert!(!unsafe { bgr24.convert(top_down.as_ptr(), 12, &plain) });
    }
}
