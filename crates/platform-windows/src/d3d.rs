//! Direct3D 11: el dispositivo que comparten captura y composición, texturas
//! BGRA y el dibujado de capas.
//!
//! Todo va por el contexto inmediato con la protección multihilo activada: la
//! captura copia sus frames desde su hilo mientras el compositor dibuja.

use std::sync::{Arc, Mutex, OnceLock};
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::Fxc::D3DCompile;
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, ID3DBlob,
};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::core::{Interface, PCSTR};

/// Dispositivo de la GPU y su contexto inmediato.
pub struct Device {
    pub(crate) device: ID3D11Device,
    pub(crate) context: ID3D11DeviceContext,
    multithread: ID3D11Multithread,
    name: String,
    vendor_id: u32,
}

// SAFETY: `ID3D11Device` es de hilo libre y el contexto inmediato se crea con
// la protección multihilo (`SetMultithreadProtected`), que serializa su uso.
unsafe impl Send for Device {}
// SAFETY: ver `Send`.
unsafe impl Sync for Device {}

impl Device {
    /// El dispositivo que usa toda la aplicación. `None` si no hay GPU con Direct3D 11.
    pub fn shared() -> Option<Arc<Device>> {
        static SHARED: OnceLock<Option<Arc<Device>>> = OnceLock::new();
        SHARED
            .get_or_init(|| match Self::create() {
                Ok(device) => Some(Arc::new(device)),
                Err(e) => {
                    log::error!("No se pudo crear el dispositivo Direct3D 11: {e}");
                    None
                }
            })
            .clone()
    }

    fn create() -> windows::core::Result<Self> {
        let (mut device, mut context) = (None, None);
        // SAFETY: los punteros de salida apuntan a `Option` locales y la lista de
        // niveles vive durante la llamada.
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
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
        // SAFETY: interfaces válidas; `GetDesc` devuelve la estructura por valor.
        let desc = unsafe { device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()? };
        let len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let name = String::from_utf16_lossy(&desc.Description[..len]);
        Ok(Self { device, context, multithread, name, vendor_id: desc.VendorId })
    }

    /// Nombre comercial de la GPU.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// Fabricante según PCI (0x10de NVIDIA, 0x1002 AMD, 0x8086 Intel).
    pub fn vendor_id(&self) -> u32 {
        self.vendor_id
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
    target: Option<ID3D11RenderTargetView>,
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
        let needed = stride.checked_mul(height as usize - 1)?.checked_add(width as usize * 4)?;
        if stride < width as usize * 4 || bgra.len() < needed {
            return None;
        }
        // SAFETY: `bgra` cubre `height` filas de `stride` bytes (comprobado
        // arriba) y la textura mide `width`×`height`.
        unsafe {
            device.context.UpdateSubresource(&texture.texture, 0, None, bgra.as_ptr().cast(), stride as u32, 0);
        }
        Some(texture)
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
}

fn bgra_desc(width: u32, height: u32, usage: D3D11_USAGE, bind: u32, cpu: u32) -> D3D11_TEXTURE2D_DESC {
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
    float4 params;  // x: usa la textura; y: opacidad
};
struct VertexOut {
    float4 position : SV_Position;
    float2 uv : TEXCOORD0;
};
VertexOut vertex(uint id : SV_VertexID) {
    float2 corner = float2(id & 1, id >> 1);
    VertexOut o;
    o.position = float4(lerp(rect.x, rect.z, corner.x), lerp(rect.y, rect.w, corner.y), 0.0, 1.0);
    o.uv = float2(lerp(region.x, region.z, corner.x), lerp(region.y, region.w, corner.y));
    return o;
}
Texture2D source : register(t0);
SamplerState smooth : register(s0);
float4 pixel(VertexOut i) : SV_Target {
    float4 c = params.x > 0.5 ? source.Sample(smooth, i.uv) : color;
    return c * params.y;
}
";

#[repr(C)]
#[derive(Clone, Copy)]
struct Uniforms {
    rect: [f32; 4],
    region: [f32; 4],
    color: [f32; 4],
    params: [f32; 4],
}

/// Una capa que dibujar: una textura (o un color liso) en un rectángulo.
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
        let vertex_code = compile(c"vertex", c"vs_5_0")?;
        let pixel_code = compile(c"pixel", c"ps_5_0")?;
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
                let uniforms = Uniforms {
                    rect: [x / w * 2.0 - 1.0, 1.0 - y / h * 2.0, (x + dw) / w * 2.0 - 1.0, 1.0 - (y + dh) / h * 2.0],
                    region: draw.region,
                    color: [r * a, g * a, b * a, a],
                    params: [if draw.texture.is_some() { 1.0 } else { 0.0 }, draw.opacity.clamp(0.0, 1.0), 0.0, 0.0],
                };
                context.UpdateSubresource(&self.uniforms, 0, None, (&raw const uniforms).cast(), 0, 0);
                context.PSSetShaderResources(0, Some(&[draw.texture.map(|t| t.view.clone())]));
                context.Draw(4, 0);
            }
            // Una textura no puede quedar enlazada como entrada y salida a la vez.
            context.PSSetShaderResources(0, Some(&[None]));
            context.OMSetRenderTargets(None, None);
            context.Flush();
        }
        Some(output)
    }
}

fn compile(entry: &std::ffi::CStr, profile: &std::ffi::CStr) -> windows::core::Result<ID3DBlob> {
    let (mut code, mut errors) = (None, None);
    // SAFETY: el código fuente y los nombres viven durante la llamada y los
    // punteros de salida apuntan a `Option` locales.
    let result = unsafe {
        D3DCompile(
            SHADERS.as_ptr().cast(),
            SHADERS.len(),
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
unsafe fn blob_bytes(blob: &ID3DBlob) -> &[u8] {
    // SAFETY: el blob es dueño de `GetBufferSize` bytes en `GetBufferPointer`
    // mientras exista.
    unsafe { std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize()) }
}

#[cfg(test)]
mod tests {
    use super::*;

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
                    Draw { texture: None, color: [1.0, 0.0, 0.0, 1.0], rect: [0.0, 0.0, 4.0, 2.0], region: full, opacity: 1.0 },
                    Draw { texture: Some(&blue), color: [0.0; 4], rect: [2.0, 0.0, 2.0, 2.0], region: full, opacity: 1.0 },
                ],
            )
            .unwrap();
        let pixels = output.read_bgra().unwrap();
        assert_eq!(pixels.len(), 4 * 2 * 4);
        assert_eq!(&pixels[..4], &[0, 0, 255, 255], "izquierda: rojo");
        assert_eq!(&pixels[12..16], &[255, 0, 0, 255], "derecha: la textura azul");
    }
}
