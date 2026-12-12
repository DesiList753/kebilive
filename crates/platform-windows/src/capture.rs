//! Captura de pantallas y ventanas con Windows.Graphics.Capture: cada frame
//! llega como textura de la GPU, sin pasar por memoria principal.

use crate::d3d::{Device, Texture, TexturePool};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use windows::Foundation::Metadata::ApiInformation;
use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{
    ClientToScreen, EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetClientRect, GetWindowLongW, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, IsWindow, IsWindowVisible, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, Interface, PWSTR};

const MONITORINFOF_PRIMARY: u32 = 1;

/// Pantalla conectada.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Monitor {
    /// El `HMONITOR`: vale mientras la pantalla siga conectada.
    pub id: u32,
    /// Nombre del dispositivo (`\\.\DISPLAY1`): el mismo tras apagarla y encenderla.
    pub device: String,
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// Pantallas conectadas, la principal primero.
pub fn monitors() -> Vec<Monitor> {
    unsafe extern "system" fn each(monitor: HMONITOR, _: HDC, _: *mut RECT, list: LPARAM) -> BOOL {
        // SAFETY: `list` es el `Vec` que pasa `monitors`, vivo durante la enumeración.
        let list = unsafe { &mut *(list.0 as *mut Vec<Monitor>) };
        let mut info = MONITORINFOEXW::default();
        info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
        // SAFETY: `info` lleva su tamaño y empieza por un MONITORINFO.
        if unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast::<MONITORINFO>()) }.as_bool() {
            let area = info.monitorInfo.rcMonitor;
            list.push(Monitor {
                id: monitor.0 as usize as u32,
                device: utf16_until_nul(&info.szDevice),
                width: (area.right - area.left).max(0) as u32,
                height: (area.bottom - area.top).max(0) as u32,
                primary: info.monitorInfo.dwFlags & MONITORINFOF_PRIMARY != 0,
            });
        }
        true.into()
    }
    let mut list: Vec<Monitor> = Vec::new();
    // SAFETY: la función sólo se llama durante esta llamada, con el puntero a `list`.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(each), LPARAM(&raw mut list as isize)) };
    list.sort_by_key(|m| !m.primary);
    list
}

/// Ventana que se puede capturar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Window {
    /// El `HWND`.
    pub id: u32,
    pub title: String,
    /// Nombre del ejecutable, sin ruta ni extensión.
    pub app: String,
    pub width: u32,
    pub height: u32,
}

/// Ventanas visibles con título, salvo las de esta aplicación.
pub fn windows() -> Vec<Window> {
    unsafe extern "system" fn each(window: HWND, list: LPARAM) -> BOOL {
        // SAFETY: `list` es el `Vec` que pasa `windows`, vivo durante la enumeración.
        let list = unsafe { &mut *(list.0 as *mut Vec<Window>) };
        if let Some(found) = describe(window) {
            list.push(found);
        }
        true.into()
    }
    let mut list: Vec<Window> = Vec::new();
    // SAFETY: la función sólo se llama durante esta llamada, con el puntero a `list`.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut list as isize)) };
    list
}

fn describe(window: HWND) -> Option<Window> {
    // SAFETY: las consultas de una ventana aceptan cualquier `HWND` (fallan si
    // ya no existe) y los búferes llevan su tamaño.
    unsafe {
        if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
            return None;
        }
        if GetWindowLongW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0 {
            return None;
        }
        // Las ventanas «ocultas» de otros escritorios virtuales y de apps suspendidas.
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size_of::<u32>() as u32);
        if cloaked != 0 {
            return None;
        }
        let mut process = 0u32;
        GetWindowThreadProcessId(window, Some(&mut process));
        if process == 0 || process == GetCurrentProcessId() {
            return None;
        }
        let length = GetWindowTextLengthW(window);
        if length <= 0 {
            return None;
        }
        let mut title = vec![0u16; length as usize + 1];
        let copied = GetWindowTextW(window, &mut title).max(0) as usize;
        let title = String::from_utf16_lossy(&title[..copied.min(title.len())]);
        let mut rect = RECT::default();
        GetClientRect(window, &mut rect).ok()?;
        let (width, height) = ((rect.right - rect.left).max(0) as u32, (rect.bottom - rect.top).max(0) as u32);
        if title.trim().is_empty() || width < 16 || height < 16 {
            return None;
        }
        Some(Window { id: window.0 as usize as u32, title, app: process_name(process).unwrap_or_default(), width, height })
    }
}

/// El ejecutable (sin ruta ni extensión) de la ventana `id`, si existe.
pub fn window_app(id: u32) -> Option<String> {
    let mut process = 0u32;
    // SAFETY: la consulta acepta cualquier `HWND` (devuelve 0 si ya no existe).
    unsafe { GetWindowThreadProcessId(HWND(id as usize as *mut _), Some(&mut process)) };
    (process != 0).then(|| process_name(process)).flatten()
}

fn process_name(process: u32) -> Option<String> {
    // SAFETY: el handle se cierra antes de salir y el búfer lleva su tamaño.
    let path = unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let result = QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len);
        let _ = CloseHandle(handle);
        result.ok()?;
        String::from_utf16_lossy(&buf[..(len as usize).min(buf.len())])
    };
    let file = path.rsplit(['\\', '/']).next()?;
    Some(file.strip_suffix(".exe").unwrap_or(file).to_string())
}

pub(crate) fn utf16_until_nul(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Lo que se captura.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// `Monitor::id`.
    Monitor(u32),
    /// Una ventana (`Window::id`) entera, con su barra de título y su marco.
    Window(u32),
    /// Sólo el contenido de una ventana (`Window::id`): sin barra de título
    /// ni marco, como se ve un juego en modo ventana.
    WindowContent(u32),
    /// El contenido de una ventana (`Window::id`) copiando su imagen: sin el
    /// borde que Windows 10 dibuja al capturar ni barra de título, pero más
    /// despacio (ver `window_copy`).
    WindowCopy(u32),
}

/// ¿Deja este Windows capturar sin marcar lo capturado con un borde amarillo?
/// Windows 11 sí; Windows 10, no.
pub fn can_hide_border() -> bool {
    static KNOWN: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *KNOWN.get_or_init(|| {
        let session = windows::core::h!("Windows.Graphics.Capture.GraphicsCaptureSession");
        ApiInformation::IsPropertyPresent(session, windows::core::h!("IsBorderRequired")).unwrap_or(false)
    })
}

/// Lo más rápido que se copia la imagen de una ventana (30 veces por segundo).
const COPY_INTERVAL: std::time::Duration = std::time::Duration::from_millis(33);

/// ¿Sigue existiendo lo que se captura?
pub fn target_exists(target: Target) -> bool {
    match target {
        Target::Monitor(id) => monitors().iter().any(|m| m.id == id),
        // SAFETY: `IsWindow` acepta cualquier valor.
        Target::Window(id) | Target::WindowContent(id) | Target::WindowCopy(id) => {
            unsafe { IsWindow(Some(HWND(id as usize as *mut _))) }.as_bool()
        }
    }
}

/// Dónde cae el contenido de una ventana dentro de su imagen capturada, de
/// `frame` píxeles: (izquierda, arriba, ancho, alto). `bounds` es lo que se
/// captura (la ventana como se ve, en la pantalla), `origin` la esquina del
/// contenido en la pantalla y `client` su tamaño. `None` si no hay contenido
/// o no cae dentro (la ventana está cambiando de tamaño).
fn content_box(frame: (u32, u32), bounds: (i32, i32), origin: (i32, i32), client: (i32, i32)) -> Option<(u32, u32, u32, u32)> {
    let left = u32::try_from(origin.0.saturating_sub(bounds.0)).unwrap_or(0);
    let top = u32::try_from(origin.1.saturating_sub(bounds.1)).unwrap_or(0);
    let width = u32::try_from(client.0).ok()?.min(frame.0.checked_sub(left)?);
    let height = u32::try_from(client.1).ok()?.min(frame.1.checked_sub(top)?);
    (width > 0 && height > 0).then_some((left, top, width, height))
}

/// El contenido de la ventana `id` dentro de su imagen capturada (ver `content_box`).
fn window_content(id: isize, frame: (u32, u32)) -> Option<(u32, u32, u32, u32)> {
    let window = HWND(id as *mut _);
    let (mut client, mut bounds, mut origin) = (RECT::default(), RECT::default(), POINT::default());
    // SAFETY: los punteros son a locales válidos, con su tamaño; con un
    // identificador que ya no es de una ventana, las llamadas fallan sin más.
    unsafe {
        if IsIconic(window).as_bool() {
            return None;
        }
        GetClientRect(window, &mut client).ok()?;
        DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut bounds).cast(), size_of::<RECT>() as u32).ok()?;
        if !ClientToScreen(window, &mut origin).as_bool() {
            return None;
        }
    }
    content_box(frame, (bounds.left, bounds.top), (origin.x, origin.y), (client.right, client.bottom))
}

/// Captura en marcha: entrega cada frame hasta que se suelta.
pub struct CaptureSession {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
    /// El sistema cerró la captura (ventana cerrada, pantalla desconectada).
    closed: Arc<AtomicBool>,
}

impl CaptureSession {
    /// Empieza a capturar `target` con `device`. Con cada frame nuevo se pregunta
    /// a `wanted`; si lo quiere, se copia y se entrega a `on_frame` (desde un
    /// hilo del sistema). Devuelve `None` si no se pudo
    /// arrancar (el motivo queda en el registro).
    pub fn start(
        device: &Arc<Device>,
        target: Target,
        cursor: bool,
        wanted: impl Fn() -> bool + Send + Sync + 'static,
        on_frame: impl Fn(Arc<Texture>) + Send + Sync + 'static,
    ) -> Option<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let closed = Arc::new(AtomicBool::new(false));
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<bool>();
        let (device, stop_flag, closed_flag) = (device.clone(), stop.clone(), closed.clone());
        if let Target::WindowCopy(id) = target {
            if !target_exists(target) {
                return None;
            }
            let thread = std::thread::Builder::new()
                .name("kebilive-capture".into())
                .spawn(move || copy_window(&device, id, cursor, wanted, on_frame, &stop_flag, &closed_flag))
                .ok()?;
            return Some(Self { stop, thread: Some(thread), closed });
        }
        // Un hilo propio mantiene el apartamento de WinRT y la sesión mientras dura.
        let thread = std::thread::Builder::new()
            .name("kebilive-capture".into())
            .spawn(move || {
                // SAFETY: se empareja con `RoUninitialize` al salir si tuvo éxito.
                let initialized = unsafe { RoInitialize(RO_INIT_MULTITHREADED) }.is_ok();
                let running = run(&device, target, cursor, Arc::new(wanted), Arc::new(on_frame), closed_flag);
                if let Err(e) = &running {
                    log::warn!("No se pudo capturar {target:?}: {e}");
                }
                let _ = ready_tx.send(running.is_ok());
                if let Ok(running) = running {
                    while !stop_flag.load(Ordering::Relaxed) {
                        std::thread::park_timeout(std::time::Duration::from_millis(200));
                    }
                    running.close();
                }
                if initialized {
                    // SAFETY: empareja el `RoInitialize` de este hilo; los objetos
                    // de WinRT creados aquí ya se han soltado.
                    unsafe { RoUninitialize() };
                }
            })
            .ok()?;
        let session = Self { stop, thread: Some(thread), closed };
        ready_rx.recv().ok().filter(|&started| started).map(|_| session)
    }

    /// ¿Cerró el sistema la captura? Hay que crear otra para seguir.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }
}

impl Drop for CaptureSession {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

/// Copia la imagen de la ventana `id` cada vez que `wanted` la pide, hasta
/// que `stop` o hasta que la ventana se cierra.
fn copy_window(
    device: &Arc<Device>,
    id: u32,
    cursor: bool,
    wanted: impl Fn() -> bool,
    on_frame: impl Fn(Arc<Texture>),
    stop: &AtomicBool,
    closed: &AtomicBool,
) {
    let window = HWND(id as usize as *mut _);
    let mut copier = crate::window_copy::Copier::new(window);
    let mut textures = TexturePool::new(false);
    let mut next = std::time::Instant::now();
    while !stop.load(Ordering::Relaxed) {
        // SAFETY: `IsWindow` acepta cualquier valor.
        if !unsafe { IsWindow(Some(window)) }.as_bool() {
            closed.store(true, Ordering::Relaxed);
            break;
        }
        let now = std::time::Instant::now();
        if now < next {
            std::thread::park_timeout((next - now).min(std::time::Duration::from_millis(50)));
            continue;
        }
        if !wanted() {
            std::thread::park_timeout(std::time::Duration::from_millis(4));
            continue;
        }
        next = now + COPY_INTERVAL;
        if let Some((width, height, pixels)) = copier.capture(cursor)
            && let Some(texture) = textures.next(device, width, height)
            && texture.write_bgra(pixels, width as usize * 4)
        {
            on_frame(texture);
        }
    }
}

/// Los objetos de una captura en marcha.
pub(crate) struct Running {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
}

impl Running {
    pub(crate) fn close(self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// Estado del manejador de frames.
struct Frames {
    device: Arc<Device>,
    d3d: IDirect3DDevice,
    size: SizeInt32,
    textures: TexturePool,
    /// La ventana de la que sólo se quiere el contenido.
    content_of: Option<isize>,
}

// SAFETY: `IDirect3DDevice` es ágil (de hilo libre) y el resto ya es `Send`;
// sólo lo usa el manejador, tras un `Mutex`.
unsafe impl Send for Frames {}

fn run(
    device: &Arc<Device>,
    target: Target,
    cursor: bool,
    wanted: Arc<dyn Fn() -> bool + Send + Sync>,
    on_frame: Arc<dyn Fn(Arc<Texture>) + Send + Sync>,
    closed: Arc<AtomicBool>,
) -> windows::core::Result<Running> {
    let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
    // SAFETY: los handles pueden no ser válidos ya: la función falla sin más.
    let item: GraphicsCaptureItem = unsafe {
        match target {
            Target::Monitor(id) => interop.CreateForMonitor(HMONITOR(id as usize as *mut _))?,
            Target::Window(id) | Target::WindowContent(id) | Target::WindowCopy(id) => {
                interop.CreateForWindow(HWND(id as usize as *mut _))?
            }
        }
    };
    let content_of = match target {
        Target::WindowContent(id) => Some(id as usize as isize),
        _ => None,
    };
    run_item(device, &item, cursor, content_of, wanted, on_frame, closed)
}

/// Captura `item` (una pantalla, una ventana o un visual de composición).
/// `content_of`: la ventana de la que sólo se entrega el contenido.
pub(crate) fn run_item(
    device: &Arc<Device>,
    item: &GraphicsCaptureItem,
    cursor: bool,
    content_of: Option<isize>,
    wanted: Arc<dyn Fn() -> bool + Send + Sync>,
    on_frame: Arc<dyn Fn(Arc<Texture>) + Send + Sync>,
    closed: Arc<AtomicBool>,
) -> windows::core::Result<Running> {
    let dxgi: IDXGIDevice = device.device.cast()?;
    // SAFETY: `dxgi` es un dispositivo válido.
    let d3d: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;
    let size = item.Size()?;
    let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size)?;
    let session = pool.CreateCaptureSession(item)?;
    // Versiones antiguas de Windows 10 no dejan elegirlo: se sigue con lo que haya.
    let _ = session.SetIsCursorCaptureEnabled(cursor);
    let _ = session.SetIsBorderRequired(false);

    let frames =
        std::sync::Mutex::new(Frames { device: device.clone(), d3d, size, textures: TexturePool::new(false), content_of });
    pool.FrameArrived(&TypedEventHandler::new(move |pool: windows::core::Ref<Direct3D11CaptureFramePool>, _| {
        let Some(pool) = pool.as_ref() else { return Ok(()) };
        // Un pánico no puede atravesar el marco del sistema.
        let delivered = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| -> windows::core::Result<()> {
            let frame = pool.TryGetNextFrame()?;
            let mut frames = frames.lock().unwrap_or_else(|e| e.into_inner());
            let content = frame.ContentSize()?;
            if content.Width != frames.size.Width || content.Height != frames.size.Height {
                // La ventana cambió de tamaño: los siguientes frames ya llegan con el nuevo.
                frames.size = content;
                if content.Width > 0 && content.Height > 0 {
                    pool.Recreate(&frames.d3d, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, content)?;
                }
                return frame.Close();
            }
            if !wanted() {
                return frame.Close();
            }
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
            // SAFETY: la superficie de un frame de captura es una textura 2D.
            let source: ID3D11Texture2D = unsafe { access.GetInterface()? };
            let (device, width, height) = (frames.device.clone(), content.Width as u32, content.Height as u32);
            // Sin la barra de título ni el marco, si se pide (y mientras se pueda saber dónde están).
            let part = frames.content_of.and_then(|window| window_content(window, (width, height)));
            let (left, top, width, height) = part.unwrap_or((0, 0, width, height));
            // El frame vuelve al sistema al cerrarlo: se copia a una textura propia.
            if let Some(texture) = frames.textures.next(&device, width, height) {
                let copied = match part {
                    Some(_) => texture.copy_part_from(&source, left, top),
                    None => {
                        texture.copy_from(&source);
                        true
                    }
                };
                drop(frames);
                if copied {
                    on_frame(texture);
                }
            }
            frame.Close()
        }));
        match delivered {
            Ok(result) => result,
            Err(_) => Ok(()),
        }
    }))?;
    item.Closed(&TypedEventHandler::new(move |_, _| {
        closed.store(true, Ordering::Relaxed);
        Ok(())
    }))?;
    session.StartCapture()?;
    Ok(Running { pool, session })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_monitors_with_the_primary_first() {
        let list = monitors();
        // En una sesión sin pantalla (CI) no hay ninguna.
        if let Some(first) = list.first() {
            assert!(first.primary && first.width > 0 && first.height > 0 && !first.device.is_empty());
            assert!(target_exists(Target::Monitor(first.id)));
        }
        assert!(!target_exists(Target::Window(0)));
        assert!(!target_exists(Target::WindowContent(0)));
        assert!(!target_exists(Target::WindowCopy(0)));
    }

    #[test]
    fn finds_the_content_inside_the_captured_window() {
        // Una ventana de 1280×751 en (100, 50) con una barra de título de 31 px y 1 px de marco.
        assert_eq!(content_box((1282, 753), (100, 50), (101, 82), (1280, 720)), Some((1, 32, 1280, 720)));
        // Una ventana sin marco (un juego sin bordes): el contenido es la imagen entera.
        assert_eq!(content_box((1920, 1080), (0, 0), (0, 0), (1920, 1080)), Some((0, 0, 1920, 1080)));
        // Cambiando de tamaño, la imagen aún es la de antes: se recorta a lo que hay.
        assert_eq!(content_box((800, 600), (0, 0), (1, 32), (1280, 720)), Some((1, 32, 799, 568)));
        // El contenido nunca empieza fuera de la imagen por arriba o por la izquierda.
        assert_eq!(content_box((800, 600), (10, 10), (5, 5), (800, 600)), Some((0, 0, 800, 600)));
        // Sin contenido (minimizada, o la imagen es más pequeña que la barra) no hay recorte.
        assert_eq!(content_box((800, 600), (0, 0), (1, 32), (0, 0)), None);
        assert_eq!(content_box((800, 20), (0, 0), (1, 32), (798, 500)), None);
    }

    /// Capturar sólo el contenido entrega una imagen del tamaño del área de la
    /// ventana, sin su barra de título.
    #[test]
    fn captures_only_the_content_of_a_window() {
        let Some(device) = Device::shared() else { return };
        let window = windows()
            .into_iter()
            // SAFETY: `IsIconic` acepta cualquier valor.
            .filter(|w| !unsafe { IsIconic(HWND(w.id as usize as *mut _)) }.as_bool())
            .max_by_key(|w| w.width * w.height);
        let Some(window) = window else { return };
        let capture = |target: Target| {
            let (tx, rx) = std::sync::mpsc::channel();
            let session = CaptureSession::start(&device, target, false, || true, move |frame| {
                let _ = tx.send(frame);
            })?;
            let frame = rx.recv_timeout(std::time::Duration::from_secs(5)).ok()?;
            drop(session);
            Some((frame.width(), frame.height()))
        };
        // Sin sesión interactiva (CI) o con una ventana que no se deja, no hay captura.
        let (Some(whole), Some(content)) = (capture(Target::Window(window.id)), capture(Target::WindowContent(window.id)))
        else {
            return;
        };
        let mut client = RECT::default();
        // SAFETY: `client` es un local válido.
        let _ = unsafe { GetClientRect(HWND(window.id as usize as *mut _), &mut client) };
        eprintln!("«{}»: entera {whole:?}, contenido {content:?}, área {}×{}", window.app, client.right, client.bottom);
        assert!(content.0 <= whole.0 && content.1 <= whole.1);
        assert!(content.0 <= client.right as u32 && content.1 <= client.bottom as u32);
    }

    /// Copiar la imagen de una ventana entrega su contenido, opaco, sin pasar
    /// por la captura del sistema (la que Windows 10 marca con un borde).
    #[test]
    fn copies_the_contents_of_a_window() {
        let Some(device) = Device::shared() else { return };
        // La ventana visible más grande que no esté minimizada.
        let window = windows()
            .into_iter()
            // SAFETY: `IsIconic` acepta cualquier valor.
            .filter(|w| !unsafe { IsIconic(HWND(w.id as usize as *mut _)) }.as_bool())
            .max_by_key(|w| w.width * w.height);
        let Some(window) = window else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        let session = CaptureSession::start(&device, Target::WindowCopy(window.id), false, || true, move |frame| {
            let _ = tx.send(frame);
        })
        .expect("la ventana existe");
        let Ok(frame) = rx.recv_timeout(std::time::Duration::from_secs(5)) else {
            // Hay ventanas que no se dejan copiar (protegidas, de otro escritorio).
            eprintln!("«{}» no entregó imagen", window.app);
            return;
        };
        let pixels = frame.read_bgra().unwrap();
        eprintln!("«{}»: {}×{} copiados (ventana de {}×{})", window.app, frame.width(), frame.height(), window.width, window.height);
        assert!(frame.width() > 0 && frame.width() <= window.width + 16 && frame.height() <= window.height + 16);
        assert!(pixels.chunks_exact(4).all(|pixel| pixel[3] == 255), "la imagen llega opaca");
        let lit = pixels.chunks_exact(4).filter(|pixel| pixel[..3].iter().any(|&c| c > 16)).count();
        eprintln!("con imagen: {} % de los píxeles", lit * 100 / (pixels.len() / 4).max(1));
        // Sigue entregando, a no más de 30 por segundo.
        let started = std::time::Instant::now();
        let mut frames = 0;
        while started.elapsed() < std::time::Duration::from_millis(500) {
            frames += rx.recv_timeout(std::time::Duration::from_millis(100)).is_ok() as u32;
        }
        assert!((1..=17).contains(&frames), "{frames} imágenes en medio segundo");
        assert!(!session.is_closed());
        assert!(!target_exists(Target::WindowCopy(0)));
        // Lo que tarda cada copia (marca el ritmo máximo que puede dar).
        let mut copier = crate::window_copy::Copier::new(HWND(window.id as usize as *mut _));
        let mut times: Vec<f32> = (0..30)
            .filter_map(|_| {
                let begin = std::time::Instant::now();
                copier.capture(true).map(|_| begin.elapsed().as_secs_f32() * 1000.0)
            })
            .collect();
        times.sort_by(f32::total_cmp);
        if let (Some(best), Some(worst)) = (times.first(), times.last()) {
            eprintln!("cada copia: {best:.1}-{worst:.1} ms (mediana {:.1})", times[times.len() / 2]);
        }
        eprintln!("¿este Windows captura sin borde? {}", can_hide_border());
    }

    #[test]
    fn captures_frames_of_the_primary_monitor() {
        let (Some(device), Some(monitor)) = (Device::shared(), monitors().into_iter().next()) else { return };
        let (tx, rx) = std::sync::mpsc::channel();
        let session = CaptureSession::start(&device, Target::Monitor(monitor.id), true, || true, move |frame| {
            let _ = tx.send(frame);
        });
        // Sin sesión interactiva (CI, servicio) la captura no arranca.
        let Some(session) = session else { return };
        let frame = rx.recv_timeout(std::time::Duration::from_secs(5)).expect("un frame");
        assert_eq!((frame.width(), frame.height()), (monitor.width, monitor.height));
        assert_eq!(frame.read_bgra().unwrap().len(), (monitor.width * monitor.height * 4) as usize);
        assert!(!session.is_closed());
    }
}
