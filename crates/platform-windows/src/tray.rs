//! El icono de la app junto al reloj: dice si se está en directo, abre la
//! ventana con un clic y, con el botón derecho, un menú con lo que se puede
//! hacer sin abrirla. Con la ventana oculta es lo único que queda a la vista.
//!
//! Vive en un hilo propio con una ventana que no se ve: es la que recibe los
//! clics del icono, y la que encuentra una segunda copia de la app para pedirle
//! a la primera que se muestre (`show_running`).

use std::cell::Cell;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use windows::Win32::Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CreateBitmap, CreateCompatibleDC, CreateDIBSection, DIB_RGB_COLORS, DeleteDC,
    DeleteObject, GetDIBits,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::GetCurrentProcessId;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_SHOWTIP, NIF_TIP, NIIF_USER, NIM_ADD, NIM_DELETE, NIM_MODIFY, NOTIFY_ICON_MESSAGE,
    NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DispatchMessageW, FindWindowW, GetCursorPos, GetIconInfo, GetMessageW, GetSystemMetrics,
    GetWindowThreadProcessId, HICON, ICONINFO, IDI_APPLICATION, IMAGE_ICON, LR_DEFAULTCOLOR, LoadIconW, LoadImageW,
    MF_CHECKED, MF_SEPARATOR, MF_STRING, MSG, PostMessageW, PostQuitMessage, RegisterClassExW, RegisterWindowMessageW,
    SM_CXSMICON, SetForegroundWindow, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_APP, WM_CLOSE,
    WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONDBLCLK, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSEXW, WS_EX_NOACTIVATE,
    WS_EX_TOOLWINDOW, WS_POPUP,
};
use windows::core::{PCWSTR, w};

/// Lo que pide quien usa el icono.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Mostrar la ventana: un clic en el icono, o la app abierta por segunda vez.
    Open,
    /// Una opción del menú, por su `id`.
    Chosen(u32),
}

/// Una línea del menú del icono.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Item {
    Action { id: u32, label: String, checked: bool },
    Separator,
}

impl Item {
    pub fn action(id: u32, label: impl Into<String>) -> Self {
        Self::Action { id, label: label.into(), checked: false }
    }

    pub fn checked(id: u32, label: impl Into<String>, checked: bool) -> Self {
        Self::Action { id, label: label.into(), checked }
    }
}

/// Lo que enseña el icono.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct State {
    /// Texto al pasar el ratón por encima.
    pub tooltip: String,
    /// En directo o grabando: el icono lleva un punto rojo.
    pub live: bool,
    pub menu: Vec<Item>,
}

/// El icono, mientras viva.
pub struct Tray {
    window: isize,
    shared: Arc<Mutex<Shared>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

#[derive(Default)]
struct Shared {
    state: State,
    /// Avisos pendientes de enseñar (título y texto).
    notices: Vec<(String, String)>,
}

const CLASS: PCWSTR = w!("KebiLiveTray");
/// Clics en el icono.
const WM_ICON: u32 = WM_APP + 1;
/// El estado cambió: hay que volver a pintar el icono.
const WM_REFRESH: u32 = WM_APP + 2;
/// Hay avisos que enseñar.
const WM_NOTICE: u32 = WM_APP + 3;
/// Otra copia de la app pide que se muestre ésta.
const WM_SHOW: u32 = WM_APP + 4;
const ICON_ID: u32 = 1;

/// Lo que necesita el hilo del icono para atender sus mensajes.
struct Local {
    shared: Arc<Mutex<Shared>>,
    on_event: Box<dyn Fn(Event)>,
    idle: HICON,
    live: HICON,
    /// Mensaje con el que el Explorador avisa de que ha vuelto a arrancar.
    taskbar_created: u32,
    added: Cell<bool>,
}

thread_local! {
    static LOCAL: std::cell::RefCell<Option<Local>> = const { std::cell::RefCell::new(None) };
}

impl Tray {
    /// Pone el icono. `on_event` se llama desde el hilo del icono. `None` si
    /// el sistema no deja crear su ventana.
    pub fn start(state: State, on_event: impl Fn(Event) + Send + 'static) -> Option<Self> {
        let shared = Arc::new(Mutex::new(Shared { state, notices: Vec::new() }));
        let (ready, started) = mpsc::channel();
        let for_thread = shared.clone();
        let thread = std::thread::Builder::new()
            .name("kebilive-tray".into())
            .spawn(move || run(for_thread, Box::new(on_event), ready))
            .ok()?;
        let window = started.recv().ok().flatten()?;
        Some(Self { window, shared, thread: Some(thread) })
    }

    /// Cambia lo que enseña (no hace nada si ya lo enseñaba).
    pub fn set(&self, state: State) {
        let mut shared = self.shared.lock().unwrap_or_else(PoisonError::into_inner);
        if shared.state != state {
            shared.state = state;
            drop(shared);
            self.post(WM_REFRESH);
        }
    }

    /// Un aviso del sistema que sale del icono.
    pub fn notify(&self, title: &str, text: &str) {
        self.shared.lock().unwrap_or_else(PoisonError::into_inner).notices.push((title.into(), text.into()));
        self.post(WM_NOTICE);
    }

    fn post(&self, message: u32) {
        // SAFETY: enviar un mensaje a una ventana (aunque ya no exista) es seguro desde cualquier hilo.
        let _ = unsafe { PostMessageW(Some(HWND(self.window as *mut _)), message, WPARAM(0), LPARAM(0)) };
    }
}

impl Drop for Tray {
    fn drop(&mut self) {
        self.post(WM_CLOSE);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Si la app ya está abierta en otro proceso, le pide que muestre su ventana
/// y devuelve `true`: quien llama no tiene que abrirse otra vez.
pub fn show_running() -> bool {
    // SAFETY: la clase es una cadena estática; `owner` vive durante la llamada.
    unsafe {
        let Ok(window) = FindWindowW(CLASS, PCWSTR::null()) else { return false };
        let mut owner = 0u32;
        GetWindowThreadProcessId(window, Some(&mut owner));
        if owner == 0 || owner == GetCurrentProcessId() {
            return false;
        }
        // Quien tiene el foco es esta copia recién abierta: se lo cede a la otra.
        let _ = AllowSetForegroundWindow(owner);
        PostMessageW(Some(window), WM_SHOW, WPARAM(0), LPARAM(0)).is_ok()
    }
}

fn run(shared: Arc<Mutex<Shared>>, on_event: Box<dyn Fn(Event)>, ready: mpsc::Sender<Option<isize>>) {
    // SAFETY: la clase se registra con una función que vive todo el proceso y
    // nombres estáticos; la ventana se crea, se usa y se destruye en este hilo.
    unsafe {
        let Ok(module) = GetModuleHandleW(None) else {
            let _ = ready.send(None);
            return;
        };
        let instance: HINSTANCE = module.into();
        static REGISTERED: std::sync::Once = std::sync::Once::new();
        REGISTERED.call_once(|| {
            let class = WNDCLASSEXW {
                cbSize: size_of::<WNDCLASSEXW>() as u32,
                lpfnWndProc: Some(procedure),
                hInstance: instance,
                lpszClassName: CLASS,
                ..Default::default()
            };
            RegisterClassExW(&class);
        });
        let size = GetSystemMetrics(SM_CXSMICON).max(16);
        // El icono de la app es el recurso 1 del .exe (ver build.rs); en las pruebas no lo hay.
        let idle = LoadImageW(Some(instance), PCWSTR(1 as _), IMAGE_ICON, size, size, LR_DEFAULTCOLOR)
            .map(|icon| HICON(icon.0))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))
            .unwrap_or_default();
        let live = with_dot(idle, size as usize).unwrap_or(idle);
        LOCAL.set(Some(Local {
            shared,
            on_event,
            idle,
            live,
            taskbar_created: RegisterWindowMessageW(w!("TaskbarCreated")),
            added: Cell::new(false),
        }));
        let style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE;
        let window = CreateWindowExW(style, CLASS, w!("KebiLive"), WS_POPUP, 0, 0, 0, 0, None, None, Some(instance), None);
        let Ok(window) = window else {
            LOCAL.set(None);
            let _ = ready.send(None);
            return;
        };
        refresh(window);
        let _ = ready.send(Some(window.0 as isize));
        let mut message = MSG::default();
        while GetMessageW(&mut message, None, 0, 0).0 > 0 {
            DispatchMessageW(&message);
        }
        LOCAL.set(None);
        if live != idle {
            let _ = DestroyIcon(live);
        }
    }
}

extern "system" fn procedure(window: HWND, message: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    let taskbar_created = LOCAL.with_borrow(|local| local.as_ref().map(|l| l.taskbar_created));
    match message {
        WM_ICON => match lparam.0 as u32 {
            WM_LBUTTONUP | WM_LBUTTONDBLCLK => emit(Event::Open),
            WM_RBUTTONUP | WM_CONTEXTMENU => {
                if let Some(id) = choose(window) {
                    emit(Event::Chosen(id));
                }
            }
            _ => {}
        },
        WM_REFRESH => refresh(window),
        WM_NOTICE => show_notices(window),
        WM_SHOW => emit(Event::Open),
        WM_DESTROY => {
            let data = icon_data(window);
            // SAFETY: `data` vive durante la llamada.
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data);
                PostQuitMessage(0);
            }
        }
        // El Explorador se reinició y perdió los iconos: se pone otra vez.
        other if Some(other) == taskbar_created => {
            LOCAL.with_borrow(|local| {
                if let Some(local) = local {
                    local.added.set(false);
                }
            });
            refresh(window);
        }
        // SAFETY: los argumentos son los que entrega el sistema.
        _ => return unsafe { DefWindowProcW(window, message, wparam, lparam) },
    }
    LRESULT(0)
}

fn emit(event: Event) {
    LOCAL.with_borrow(|local| {
        if let Some(local) = local {
            (local.on_event)(event);
        }
    });
}

fn icon_data(window: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW { cbSize: size_of::<NOTIFYICONDATAW>() as u32, hWnd: window, uID: ICON_ID, ..Default::default() }
}

/// Pone el icono (o lo actualiza) con el estado actual.
fn refresh(window: HWND) {
    LOCAL.with_borrow(|local| {
        let Some(local) = local else { return };
        let state = local.shared.lock().unwrap_or_else(PoisonError::into_inner).state.clone();
        let mut data = icon_data(window);
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = WM_ICON;
        data.hIcon = if state.live { local.live } else { local.idle };
        copy_wide(&mut data.szTip, &state.tooltip);
        let action = if local.added.get() { NIM_MODIFY } else { NIM_ADD };
        // Sin Explorador (todavía arrancando, o en una sesión sin escritorio) falla:
        // se reintenta cuando avise con `TaskbarCreated`.
        local.added.set(notify_icon(action, &data) || local.added.get());
    });
}

fn show_notices(window: HWND) {
    LOCAL.with_borrow(|local| {
        let Some(local) = local else { return };
        let (notices, live) = {
            let mut shared = local.shared.lock().unwrap_or_else(PoisonError::into_inner);
            (std::mem::take(&mut shared.notices), shared.state.live)
        };
        for (title, text) in notices {
            let mut data = icon_data(window);
            data.uFlags = NIF_INFO | NIF_ICON;
            data.hIcon = if live { local.live } else { local.idle };
            data.dwInfoFlags = NIIF_USER;
            copy_wide(&mut data.szInfoTitle, &title);
            copy_wide(&mut data.szInfo, &text);
            notify_icon(NIM_MODIFY, &data);
        }
    });
}

fn notify_icon(action: NOTIFY_ICON_MESSAGE, data: &NOTIFYICONDATAW) -> bool {
    // SAFETY: `data` vive durante la llamada y lleva su tamaño.
    unsafe { Shell_NotifyIconW(action, data).as_bool() }
}

/// Abre el menú junto al ratón y devuelve lo que se elige.
fn choose(window: HWND) -> Option<u32> {
    // Sin préstamos abiertos mientras el menú está en pantalla: atiende mensajes.
    let items = LOCAL.with_borrow(|local| {
        local.as_ref().map(|l| l.shared.lock().unwrap_or_else(PoisonError::into_inner).state.menu.clone())
    })?;
    if items.is_empty() {
        return None;
    }
    // SAFETY: el menú se crea y se destruye aquí; las etiquetas viven hasta
    // después de añadirlas (el sistema las copia) y `at` durante su llamada.
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        for item in &items {
            let _ = match item {
                Item::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()),
                Item::Action { id, label, checked } => {
                    let label: Vec<u16> = label.encode_utf16().chain([0]).collect();
                    let flags = if *checked { MF_STRING | MF_CHECKED } else { MF_STRING };
                    AppendMenuW(menu, flags, *id as usize, PCWSTR(label.as_ptr()))
                }
            };
        }
        let mut at = POINT::default();
        let _ = GetCursorPos(&mut at);
        // Sin esto el menú no se cierra al pulsar fuera.
        let _ = SetForegroundWindow(window);
        let chosen = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, at.x, at.y, None, window, None);
        let _ = PostMessageW(Some(window), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        (chosen.0 > 0).then_some(chosen.0 as u32)
    }
}

/// Copia `text` a un campo de tamaño fijo, cortado si no cabe y acabado en cero.
fn copy_wide(field: &mut [u16], text: &str) {
    let Some(room) = field.len().checked_sub(1) else { return };
    let mut used = 0;
    for unit in text.encode_utf16().take(room) {
        field[used] = unit;
        used += 1;
    }
    // Media letra (la mitad de un par) al final no se deja.
    if used > 0 && (0xD800..0xDC00).contains(&field[used - 1]) {
        used -= 1;
    }
    field[used..].fill(0);
}

/// El mismo icono con un punto rojo en la esquina de abajo a la derecha.
fn with_dot(icon: HICON, size: usize) -> Option<HICON> {
    let mut pixels = pixels_of(icon, size)?;
    paint_dot(&mut pixels, size);
    icon_from(&pixels, size)
}

/// Formato de una imagen cuadrada de 32 bits, de arriba abajo.
fn square_format(size: usize) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: size as i32,
            // Negativo: de arriba abajo.
            biHeight: -(size as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// La imagen de un icono de `size` píxeles de lado, en BGRA con la
/// transparencia sin premultiplicar.
fn pixels_of(icon: HICON, size: usize) -> Option<Vec<u8>> {
    if icon.is_invalid() || size == 0 {
        return None;
    }
    let mut pixels = vec![0u8; size * size * 4];
    let mut format = square_format(size);
    // SAFETY: `pixels` tiene sitio para `size` filas de 32 bits; los mapas de
    // bits que da `GetIconInfo` y el contexto se sueltan antes de salir.
    let read = unsafe {
        let mut parts = ICONINFO::default();
        GetIconInfo(icon, &mut parts).ok()?;
        let context = CreateCompatibleDC(None);
        let rows = size as u32;
        let read = GetDIBits(context, parts.hbmColor, 0, rows, Some(pixels.as_mut_ptr().cast()), &mut format, DIB_RGB_COLORS);
        let _ = DeleteObject(parts.hbmColor.into());
        let _ = DeleteObject(parts.hbmMask.into());
        let _ = DeleteDC(context);
        read
    };
    if read != size as i32 {
        return None;
    }
    // Un icono antiguo, sin transparencia propia: todo opaco.
    if pixels.chunks_exact(4).all(|pixel| pixel[3] == 0) {
        pixels.chunks_exact_mut(4).for_each(|pixel| pixel[3] = 255);
    }
    Some(pixels)
}

/// Un icono con esa imagen (como la de `pixels_of`).
fn icon_from(pixels: &[u8], size: usize) -> Option<HICON> {
    if size == 0 || pixels.len() != size * size * 4 {
        return None;
    }
    let format = square_format(size);
    // SAFETY: `bits` apunta a `size * size * 4` bytes mientras viva `color`,
    // los mismos que tiene `pixels`; los mapas de bits se borran antes de salir
    // (el icono se queda con una copia).
    unsafe {
        let mut bits = std::ptr::null_mut();
        let color = CreateDIBSection(None, &format, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
        let mut made = None;
        if !bits.is_null() {
            std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), pixels.len());
            // La máscara (un bit por píxel, filas de 16 en 16) a cero: manda la transparencia del color.
            let empty = vec![0u8; size.div_ceil(16) * 2 * size];
            let mask = CreateBitmap(size as i32, size as i32, 1, 1, Some(empty.as_ptr().cast()));
            let parts = ICONINFO { fIcon: true.into(), xHotspot: 0, yHotspot: 0, hbmMask: mask, hbmColor: color };
            made = CreateIconIndirect(&parts).ok();
            let _ = DeleteObject(mask.into());
        }
        let _ = DeleteObject(color.into());
        made
    }
}

/// Rojo del punto de «en directo» (azul, verde, rojo).
const DOT: [u8; 3] = [0x37, 0x1E, 0xF6];

/// Pinta en una imagen BGRA cuadrada de `size` píxeles de lado (transparencia
/// sin premultiplicar) un punto rojo con un aro blanco, abajo a la derecha.
fn paint_dot(pixels: &mut [u8], size: usize) {
    let radius = size as f32 * 0.25;
    let center = size as f32 - radius;
    for y in 0..size {
        for x in 0..size {
            let distance = ((x as f32 + 0.5 - center).powi(2) + (y as f32 + 0.5 - center).powi(2)).sqrt();
            // Cuánto del píxel cae dentro del aro y, más adentro, del punto.
            let ring = (radius - distance + 0.5).clamp(0., 1.);
            let dot = (radius - size as f32 * 0.07 - distance + 0.5).clamp(0., 1.);
            if ring <= 0. {
                continue;
            }
            let pixel = &mut pixels[(y * size + x) * 4..][..4];
            let below = f32::from(pixel[3]) / 255.;
            let alpha = ring + below * (1. - ring);
            for channel in 0..3 {
                let over = 255. * (1. - dot) + f32::from(DOT[channel]) * dot;
                let mixed = (over * ring + f32::from(pixel[channel]) * below * (1. - ring)) / alpha;
                pixel[channel] = mixed.round() as u8;
            }
            pixel[3] = (alpha * 255.).round() as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_live_dot_goes_in_the_bottom_right_corner() {
        for size in [16usize, 20, 24, 32] {
            // Un icono azul medio transparente.
            let mut pixels = [200u8, 0, 0, 128].repeat(size * size);
            paint_dot(&mut pixels, size);
            let at = |x: usize, y: usize| <[u8; 4]>::try_from(&pixels[(y * size + x) * 4..][..4]).unwrap();
            assert_eq!(at(0, 0), [200, 0, 0, 128], "lo de fuera del punto no cambia ({size})");
            assert_eq!(at(size / 4, size / 4), [200, 0, 0, 128]);
            assert_eq!(at(size - 1, 0), [200, 0, 0, 128]);
            let center = size * 3 / 4;
            assert_eq!(at(center, center), [DOT[0], DOT[1], DOT[2], 255], "el centro, rojo y opaco ({size})");
            // El aro, blanco: justo dentro del borde, a la izquierda del centro.
            let ring = at(size / 2, center);
            assert!(ring[3] > 200 && ring[0] > 180 && ring[1] > 180 && ring[2] > 180, "{ring:?} ({size})");
        }
    }

    #[test]
    fn an_icon_keeps_its_image_and_gains_the_dot() {
        let size = 16;
        // Verde medio transparente, salvo una esquina vacía.
        let mut image = [0u8, 200, 0, 128].repeat(size * size);
        image[..4].fill(0);
        let Some(icon) = icon_from(&image, size) else { return };
        assert_eq!(pixels_of(icon, size).as_deref(), Some(&image[..]), "la imagen vuelve tal cual");
        let live = with_dot(icon, size).expect("con el punto");
        let mut expected = image.clone();
        paint_dot(&mut expected, size);
        assert_eq!(pixels_of(live, size), Some(expected));
        // SAFETY: los dos iconos se crearon aquí y no se usan más.
        unsafe {
            let _ = DestroyIcon(icon);
            let _ = DestroyIcon(live);
        }
        assert_eq!(icon_from(&image, size + 1), None);
        assert_eq!(pixels_of(HICON::default(), size), None);
    }

    /// Diagnóstico: guarda el icono de un .ico con el punto de «en directo», en
    /// BGRA crudo, para verlo. Con `KEBILIVE_ICON` (el .ico), `KEBILIVE_ICON_OUT`
    /// (el archivo) y, si se quiere, `KEBILIVE_ICON_SIZE`.
    #[test]
    #[ignore = "diagnóstico manual"]
    fn dumps_the_live_icon() {
        use windows::Win32::UI::WindowsAndMessaging::LR_LOADFROMFILE;
        let (Ok(source), Ok(out)) = (std::env::var("KEBILIVE_ICON"), std::env::var("KEBILIVE_ICON_OUT")) else { return };
        let size: usize = std::env::var("KEBILIVE_ICON_SIZE").ok().and_then(|s| s.parse().ok()).unwrap_or(32);
        let path: Vec<u16> = source.encode_utf16().chain([0]).collect();
        // SAFETY: `path` acaba en cero y vive durante la llamada.
        let icon = unsafe { LoadImageW(None, PCWSTR(path.as_ptr()), IMAGE_ICON, size as i32, size as i32, LR_LOADFROMFILE) };
        let icon = HICON(icon.expect("el .ico").0);
        let live = with_dot(icon, size).expect("con el punto");
        std::fs::write(out, pixels_of(live, size).unwrap()).unwrap();
    }

    #[test]
    fn text_is_cut_to_fit_a_fixed_field() {
        let mut field = [7u16; 8];
        copy_wide(&mut field, "hola");
        assert_eq!(field, [104, 111, 108, 97, 0, 0, 0, 0]);
        copy_wide(&mut field, "una frase larga");
        assert_eq!(String::from_utf16_lossy(&field[..7]), "una fra");
        assert_eq!(field[7], 0);
        // Un emoji ocupa dos unidades: si sólo cabe la primera, no se deja ninguna.
        copy_wide(&mut field, "123456😀");
        assert_eq!(String::from_utf16_lossy(&field[..6]), "123456");
        assert_eq!(&field[6..], [0, 0]);
        copy_wide(&mut [], "nada");
    }

    #[test]
    fn the_icon_asks_to_open_the_window_and_goes_away() {
        let (tx, rx) = mpsc::channel();
        let state = State { tooltip: "KebiLive (prueba)".into(), live: false, menu: vec![Item::action(1, "Abrir")] };
        let Some(tray) = Tray::start(state.clone(), move |event| {
            let _ = tx.send(event);
        }) else { return };
        // Cambiar el estado (con el punto de «en directo») y repetirlo no rompe nada.
        tray.set(State { live: true, ..state.clone() });
        tray.set(State { live: true, ..state });
        // Lo que manda otra copia de la app al abrirse.
        tray.post(WM_SHOW);
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(Event::Open));
        drop(tray);
        assert!(rx.recv_timeout(std::time::Duration::from_millis(50)).is_err(), "el hilo terminó");
    }
}
