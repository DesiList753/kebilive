//! Botones extra del ratón capturados en todo el sistema, también con la app en
//! segundo plano (en directo se está en el editor o en el navegador).
//!
//! Un gancho de bajo nivel (`WH_MOUSE_LL`) se queda con las pulsaciones de los
//! botones asignados: si sólo escuchara, el navegador también iría atrás o
//! adelante. Por el gancho pasa todo el ratón del sistema, así que sólo está
//! puesto mientras hay botones asignados o se está aprendiendo uno.
//!
//! Los botones se numeran como en macOS para que la configuración sirva en los
//! dos sistemas: 2 es la rueda, 3 el lateral de atrás y 4 el de adelante. El
//! izquierdo y el derecho nunca se capturan.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Mutex, Once};
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, HHOOK, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW,
    PostThreadMessageW, SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_MOUSE_LL, WM_MBUTTONDOWN,
    WM_MBUTTONUP, WM_NULL, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

/// Primer botón que se puede asignar (la rueda). Los anteriores son los principales.
pub const FIRST_EXTRA_BUTTON: i64 = 2;

// El gancho es del proceso entero: su estado también.
/// Bit `n`: el botón `n` se captura.
static BUTTONS: AtomicU64 = AtomicU64::new(0);
/// Se captura el siguiente botón extra que se pulse, sea cual sea.
static LEARNING: AtomicBool = AtomicBool::new(false);
/// A quién se avisa de cada pulsación capturada.
static ON_PRESS: Mutex<Option<Box<dyn Fn(i64) + Send>>> = Mutex::new(None);
/// El hilo del gancho (0 hasta que puede recibir mensajes).
static THREAD_ID: AtomicU32 = AtomicU32::new(0);
static THREAD: Once = Once::new();
/// El gancho está puesto.
static HOOKED: AtomicBool = AtomicBool::new(false);

/// Captura de los botones extra del ratón. El hilo del gancho vive lo que la
/// app: sin botones asignados (ni aprendiendo) el gancho se quita.
pub struct MouseButtonHook;

impl MouseButtonHook {
    /// `on_press` recibe el número de cada botón capturado al pulsarlo, en el
    /// hilo del gancho: debe volver enseguida o Windows quita el gancho.
    pub fn start(on_press: impl Fn(i64) + Send + 'static) -> Self {
        *ON_PRESS.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(on_press));
        THREAD.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("midulive-mouse".into()).spawn(run) {
                log::warn!("No se pudo crear el hilo del ratón: {e}");
            }
        });
        Self
    }

    /// Botones que se capturan. Los principales y los que no caben en la
    /// máscara se ignoran.
    pub fn set_buttons(&self, buttons: impl IntoIterator<Item = i64>) {
        let mask = buttons
            .into_iter()
            .filter(|b| (FIRST_EXTRA_BUTTON..64).contains(b))
            .fold(0u64, |mask, b| mask | 1 << b);
        BUTTONS.store(mask, Ordering::SeqCst);
        wake();
    }

    /// Mientras aprende, cualquier botón extra se captura y se notifica.
    pub fn set_learning(&self, on: bool) {
        LEARNING.store(on, Ordering::SeqCst);
        wake();
    }
}

/// Windows no pide permiso para observar el ratón.
pub fn has_permission() -> bool {
    true
}

/// No hay permiso que pedir (ver [`has_permission`]): Ajustes nunca ofrece ir a
/// su panel. Se deja la página de privacidad por si se llega a abrir.
pub const PERMISSION_SETTINGS_URL: &str = "ms-settings:privacy";

/// Sin permiso que pedir, no hace nada.
pub fn request_permission() {}

/// Despierta al hilo del gancho para que lo ponga o lo quite. Si aún no puede
/// recibir mensajes, leerá lo que se pide al empezar.
fn wake() {
    let thread = THREAD_ID.load(Ordering::SeqCst);
    if thread != 0 {
        // SAFETY: enviar un mensaje a un hilo es seguro aunque ya no exista.
        let _ = unsafe { PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

fn captures(button: i64) -> bool {
    (FIRST_EXTRA_BUTTON..64).contains(&button)
        && (LEARNING.load(Ordering::Relaxed) || BUTTONS.load(Ordering::Relaxed) & 1 << button != 0)
}

/// El botón de un mensaje del ratón y si es su pulsación (o su soltar).
/// `data` es el `mouseData` del gancho: en los laterales dice cuál es.
fn button_of(message: u32, data: u32) -> Option<(i64, bool)> {
    let pressed = matches!(message, WM_MBUTTONDOWN | WM_XBUTTONDOWN);
    match message {
        WM_MBUTTONDOWN | WM_MBUTTONUP => Some((2, pressed)),
        // XBUTTON1 (atrás) es 1 y XBUTTON2 (adelante) es 2; algún ratón manda más.
        WM_XBUTTONDOWN | WM_XBUTTONUP => match i64::from(data >> 16) {
            side @ 1..=61 => Some((side + 2, pressed)),
            _ => None,
        },
        _ => None,
    }
}

fn run() {
    let mut message = MSG::default();
    // SAFETY: llamadas sobre el propio hilo; `message` es válido. Pedir un
    // mensaje crea la cola del hilo, y desde entonces se le puede despertar.
    unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
        THREAD_ID.store(GetCurrentThreadId(), Ordering::SeqCst);
    }
    let mut hook = None::<HHOOK>;
    loop {
        let wanted = LEARNING.load(Ordering::SeqCst) || BUTTONS.load(Ordering::SeqCst) != 0;
        if wanted && hook.is_none() {
            // SAFETY: `on_mouse` cumple el contrato de un gancho de bajo nivel y
            // vive todo el proceso; el módulo es el de este ejecutable.
            let installed = unsafe {
                GetModuleHandleW(None)
                    .and_then(|module| SetWindowsHookExW(WH_MOUSE_LL, Some(on_mouse), Some(HINSTANCE::from(module)), 0))
            };
            match installed {
                Ok(installed) => {
                    log::info!("Botones del ratón: capturando");
                    hook = Some(installed);
                }
                Err(e) => log::warn!("Botones del ratón: no se pudo poner el gancho: {e}"),
            }
        } else if !wanted && let Some(installed) = hook.take() {
            // SAFETY: el gancho lo puso este hilo y no se usa después.
            let _ = unsafe { UnhookWindowsHookEx(installed) };
        }
        HOOKED.store(hook.is_some(), Ordering::SeqCst);
        // Los avisos del gancho llegan mientras el hilo espera mensajes.
        // SAFETY: `message` es válido y los mensajes son de este hilo.
        unsafe {
            if GetMessageW(&mut message, None, 0, 0).0 <= 0 {
                break;
            }
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }
}

/// SAFETY: Windows la llama en el hilo de `run`; con `HC_ACTION`, `lparam`
/// apunta a un `MSLLHOOKSTRUCT` válido mientras dure la llamada.
unsafe extern "system" fn on_mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: ver el comentario de la función.
        let data = unsafe { (*(lparam.0 as *const MSLLHOOKSTRUCT)).mouseData };
        if let Some((button, pressed)) = button_of(wparam.0 as u32, data)
            && captures(button)
        {
            if pressed {
                // Un pánico no puede atravesar el marco del sistema.
                let _ = std::panic::catch_unwind(|| {
                    if let Some(on_press) = ON_PRESS.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                        on_press(button);
                    }
                });
            }
            // Ni la pulsación ni su soltar llegan a otras apps.
            return LRESULT(1);
        }
    }
    // SAFETY: se pasan los mismos argumentos que entregó el sistema.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

    #[test]
    fn numbers_buttons_like_macos() {
        assert_eq!(button_of(WM_MBUTTONDOWN, 0), Some((2, true)));
        assert_eq!(button_of(WM_MBUTTONUP, 0), Some((2, false)));
        assert_eq!(button_of(WM_XBUTTONDOWN, 1 << 16), Some((3, true)));
        assert_eq!(button_of(WM_XBUTTONUP, 2 << 16), Some((4, false)));
        assert_eq!(button_of(WM_XBUTTONDOWN, 0), None);
        // El izquierdo (WM_LBUTTONDOWN) nunca se captura.
        assert_eq!(button_of(0x0201, 0), None);
    }

    #[test]
    fn hooks_only_while_buttons_are_wanted() {
        let hooked_becomes = |wanted: bool| {
            let deadline = Instant::now() + Duration::from_secs(3);
            while HOOKED.load(Ordering::SeqCst) != wanted && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(10));
            }
            HOOKED.load(Ordering::SeqCst) == wanted
        };
        // Sólo se aprende un botón que nadie tiene: la rueda y los laterales
        // de quien ejecuta las pruebas siguen funcionando.
        let hook = MouseButtonHook::start(|_| {});
        hook.set_buttons([0, 1, 40, 99]);
        assert!(captures(40) && !captures(2) && !captures(0) && !captures(1));
        // Sin sesión interactiva (CI, servicio) el gancho no se puede poner.
        if !hooked_becomes(true) {
            return;
        }
        hook.set_buttons([]);
        assert!(hooked_becomes(false));
        assert!(!captures(40));
    }
}
