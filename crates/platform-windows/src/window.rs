//! La ventana de la app vista desde el sistema: ocultarla (queda el icono
//! junto al reloj), volver a mostrarla y saber si otras la tapan entera.
//!
//! Las funciones reciben el identificador de la ventana (su `HWND` como
//! número). Con uno que ya no existe no hacen nada.
//!
//! Ocultar y mostrar no esperan a la ventana: quien los pide suele estar
//! atendiendo un mensaje suyo, y Windows le entregaría los del cambio (pintar,
//! activarse) en medio, antes de que termine con el que tiene entre manos.

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Dwm::{DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::UI::WindowsAndMessaging::{
    GW_HWNDPREV, GWL_EXSTYLE, GetSystemMetrics, GetWindow, GetWindowLongW, GetWindowRect, IsIconic, IsWindowVisible,
    SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SW_HIDE, SW_RESTORE, SW_SHOW,
    SetForegroundWindow, ShowWindow, ShowWindowAsync, WS_EX_LAYERED, WS_EX_TRANSPARENT,
};

/// Izquierda, arriba, derecha y abajo, en píxeles del escritorio.
type Rect = (i32, i32, i32, i32);

/// Ventanas por encima que se miran como mucho: de sobra para un escritorio real.
const MAX_ABOVE: usize = 512;

fn handle(id: isize) -> HWND {
    HWND(id as *mut _)
}

/// La quita de la pantalla y de la barra de tareas. Sigue abierta.
pub fn hide(id: isize) {
    // SAFETY: con un identificador que no es de una ventana, la llamada falla sin más.
    let _ = unsafe { ShowWindowAsync(handle(id), SW_HIDE) };
}

/// La vuelve a poner en pantalla, delante de las demás.
pub fn show(id: isize) {
    // Traerla delante avisa a la ventana y espera su respuesta: desde otro hilo,
    // le llega cuando vuelve a atender sus mensajes.
    let shown = std::thread::Builder::new().name("kebilive-show".into()).spawn(move || {
        let window = handle(id);
        // SAFETY: como en `hide`.
        unsafe {
            let _ = ShowWindow(window, if IsIconic(window).as_bool() { SW_RESTORE } else { SW_SHOW });
            let _ = SetForegroundWindow(window);
        }
    });
    if shown.is_err() {
        // SAFETY: como en `hide`.
        let _ = unsafe { ShowWindowAsync(handle(id), SW_SHOW) };
    }
}

/// ¿Está en pantalla (ni oculta ni minimizada)?
pub fn is_shown(id: isize) -> bool {
    let window = handle(id);
    // SAFETY: como en `hide`.
    unsafe { IsWindowVisible(window).as_bool() && !IsIconic(window).as_bool() }
}

/// ¿Está oculta con `hide`?
pub fn is_hidden(id: isize) -> bool {
    // SAFETY: como en `hide`.
    !unsafe { IsWindowVisible(handle(id)).as_bool() }
}

/// ¿La tapan por completo otras ventanas? Un juego a pantalla completa
/// delante, por ejemplo. Con la ventana oculta o minimizada, no: no hay nada
/// que tapar. Ante la duda (ventanas transparentes, superposiciones) dice que no.
pub fn is_covered(id: isize) -> bool {
    let window = handle(id);
    if !is_shown(id) {
        return false;
    }
    // SAFETY: llamadas sin punteros propios.
    let desktop = unsafe {
        let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        (x, y, x + GetSystemMetrics(SM_CXVIRTUALSCREEN), y + GetSystemMetrics(SM_CYVIRTUALSCREEN))
    };
    // Lo que sobresale del escritorio (el marco de una ventana maximizada) no se ve.
    let Some(own) = bounds(window).and_then(|own| intersect(own, desktop)) else { return false };
    let mut rest = vec![own];
    let mut current = window;
    for _ in 0..MAX_ABOVE {
        // SAFETY: recorre las ventanas de arriba; termina con un error en la primera.
        let Ok(above) = (unsafe { GetWindow(current, GW_HWNDPREV) }) else { break };
        current = above;
        if let Some(cover) = bounds(above).filter(|_| hides_what_is_below(above)) {
            subtract(&mut rest, cover);
            if rest.is_empty() {
                return true;
            }
        }
    }
    false
}

/// ¿Es una ventana opaca que se ve? Las transparentes (las superposiciones de
/// Discord o de la tarjeta gráfica cubren toda la pantalla) y las que el
/// sistema tiene apartadas no tapan nada.
fn hides_what_is_below(window: HWND) -> bool {
    // SAFETY: `cloaked` vive durante la llamada y tiene el tamaño que se indica.
    unsafe {
        if !IsWindowVisible(window).as_bool() || IsIconic(window).as_bool() {
            return false;
        }
        let style = GetWindowLongW(window, GWL_EXSTYLE) as u32;
        if style & (WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0) != 0 {
            return false;
        }
        let mut cloaked = 0u32;
        let asked = DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut cloaked).cast(), size_of::<u32>() as u32);
        asked.is_err() || cloaked == 0
    }
}

/// Lo que ocupa de verdad en pantalla (sin el margen invisible para
/// redimensionar que cuenta `GetWindowRect`).
fn bounds(window: HWND) -> Option<Rect> {
    let mut rect = RECT::default();
    // SAFETY: `rect` vive durante las llamadas y tiene el tamaño que se indica.
    unsafe {
        let size = size_of::<RECT>() as u32;
        if DwmGetWindowAttribute(window, DWMWA_EXTENDED_FRAME_BOUNDS, (&raw mut rect).cast(), size).is_err() {
            GetWindowRect(window, &mut rect).ok()?;
        }
    }
    (rect.right > rect.left && rect.bottom > rect.top).then_some((rect.left, rect.top, rect.right, rect.bottom))
}

fn intersect(a: Rect, b: Rect) -> Option<Rect> {
    let (left, top, right, bottom) = (a.0.max(b.0), a.1.max(b.1), a.2.min(b.2), a.3.min(b.3));
    (left < right && top < bottom).then_some((left, top, right, bottom))
}

/// Quita `cover` de las zonas de `rest`: lo que queda de cada una, en trozos.
fn subtract(rest: &mut Vec<Rect>, cover: Rect) {
    let mut left_over = Vec::with_capacity(rest.len());
    for &area in rest.iter() {
        let Some((left, top, right, bottom)) = intersect(area, cover) else {
            left_over.push(area);
            continue;
        };
        // Las franjas de arriba y de abajo, a todo lo ancho; a los lados, sólo
        // la altura tapada.
        if area.1 < top {
            left_over.push((area.0, area.1, area.2, top));
        }
        if bottom < area.3 {
            left_over.push((area.0, bottom, area.2, area.3));
        }
        if area.0 < left {
            left_over.push((area.0, top, left, bottom));
        }
        if right < area.2 {
            left_over.push((right, top, area.2, bottom));
        }
    }
    *rest = left_over;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(rest: &[Rect]) -> i64 {
        rest.iter().map(|r| i64::from(r.2 - r.0) * i64::from(r.3 - r.1)).sum()
    }

    #[test]
    fn what_other_windows_leave_uncovered() {
        let window = (0, 0, 100, 100);
        // Una más grande la tapa entera.
        let mut rest = vec![window];
        subtract(&mut rest, (-10, -10, 200, 200));
        assert!(rest.is_empty());
        // Una que no la toca, nada.
        let mut rest = vec![window];
        subtract(&mut rest, (100, 0, 200, 100));
        assert_eq!(rest, [window]);
        // Una en el centro deja un marco de cuatro trozos que no se pisan.
        let mut rest = vec![window];
        subtract(&mut rest, (25, 25, 75, 75));
        assert_eq!(rest.len(), 4);
        assert_eq!(area(&rest), 100 * 100 - 50 * 50);
        // Dos mitades, una tras otra, la tapan entre las dos.
        let mut rest = vec![window];
        subtract(&mut rest, (0, 0, 60, 100));
        assert_eq!(rest, [(60, 0, 100, 100)]);
        subtract(&mut rest, (50, -5, 100, 105));
        assert!(rest.is_empty());
        // Y varias que dejan una esquina libre.
        let mut rest = vec![window];
        subtract(&mut rest, (0, 0, 100, 90));
        subtract(&mut rest, (0, 80, 90, 100));
        assert_eq!(rest, [(90, 90, 100, 100)]);
    }

    #[test]
    fn a_window_under_a_bigger_one_is_covered() {
        use windows::Win32::UI::WindowsAndMessaging::{
            CreateWindowExW, DestroyWindow, SW_SHOWNOACTIVATE, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
        };
        use windows::core::w;
        // SAFETY: dos ventanas de una clase del sistema, creadas y destruidas en este hilo.
        unsafe {
            let make = |extra, (x, y, side)| {
                let style = WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | extra;
                CreateWindowExW(style, w!("STATIC"), w!(""), WS_POPUP, x, y, side, side, None, None, None, None)
            };
            let Ok(below) = make(Default::default(), (300, 300, 40)) else { return };
            let _ = ShowWindow(below, SW_SHOWNOACTIVATE);
            let id = below.0 as isize;
            // Sin escritorio (CI, un servicio) no llega a verse.
            if is_shown(id) {
                // Encima seguro: las ventanas «siempre visibles» van delante de las demás.
                let above = make(WS_EX_TOPMOST, (290, 290, 60)).unwrap();
                let _ = ShowWindow(above, SW_SHOWNOACTIVATE);
                assert!(is_covered(id));
                let _ = DestroyWindow(above);
                let _ = ShowWindow(below, SW_HIDE);
                assert!(is_hidden(id) && !is_covered(id));
            }
            let _ = DestroyWindow(below);
        }
    }

    #[test]
    fn a_window_that_does_not_exist_is_neither_shown_nor_covered() {
        assert!(!is_shown(0));
        assert!(!is_covered(0));
        assert!(is_hidden(0));
        hide(0);
        show(0);
    }
}
