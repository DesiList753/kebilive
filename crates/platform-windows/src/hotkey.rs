//! Atajos de teclado que funcionan en todo el sistema, también con un juego
//! delante.
//!
//! Se registran con `RegisterHotKey`: Windows entrega la combinación a
//! KebiLive y a nadie más (el juego no la ve). No hay gancho de teclado: nada
//! lee lo que se escribe en otras apps.
//!
//! Para elegir una combinación («aprender») se mira qué teclas están pulsadas
//! unas cuantas veces por segundo, sólo mientras Ajustes la espera.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Mutex, Once};
use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::System::Threading::GetCurrentThreadId;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyNameTextW, HOT_KEY_MODIFIERS, MAPVK_VK_TO_VSC, MOD_NOREPEAT, MapVirtualKeyW, RegisterHotKey,
    UnregisterHotKey,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetMessageW, KillTimer, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, SetTimer, WM_HOTKEY, WM_NULL, WM_TIMER,
};

/// Modificadores de una combinación (los bits de `RegisterHotKey`).
pub const ALT: u8 = 1;
pub const CTRL: u8 = 2;
pub const SHIFT: u8 = 4;
pub const WIN: u8 = 8;

const VK_ESCAPE: u32 = 0x1B;

/// Una combinación: modificadores y el código de tecla virtual de Windows.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Combo {
    pub mods: u8,
    pub key: u32,
}

impl Combo {
    /// ¿Vale como atajo? Una tecla que se usa para escribir necesita Ctrl, Alt
    /// o Windows: registrada sola, dejaría de escribirse en todas las apps.
    /// Las de función, las del teclado numérico y las multimedia valen solas.
    pub fn allowed(self) -> bool {
        let alone = matches!(self.key, 0x70..=0x87 | 0x60..=0x6F | 0x13 | 0x91 | 0xA6..=0xB7);
        let typed = matches!(self.key, 0x08 | 0x09 | 0x0D | 0x20..=0x2F | 0x30..=0x39 | 0x41..=0x5A | 0xBA..=0xE2);
        // Alt+F4 y Alt+Tab son de Windows: nadie debe quedárselas.
        let system = self.mods & ALT != 0 && self.mods & (CTRL | WIN) == 0 && matches!(self.key, 0x73 | 0x09);
        self.mods & !(ALT | CTRL | SHIFT | WIN) == 0
            && !system
            && (alone || (typed && self.mods & (ALT | CTRL | WIN) != 0))
    }

    /// Escape sin modificadores: en Ajustes, dejar de esperar la combinación.
    pub fn is_cancel(self) -> bool {
        self == Combo { mods: 0, key: VK_ESCAPE }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// Se ha pulsado un atajo registrado.
    Pressed(Combo),
    /// La combinación elegida mientras se aprendía (o Escape: ver `Combo::is_cancel`).
    Learned(Combo),
    /// Los atajos pedidos ya están registrados (o rechazados: ver `rejected`).
    Applied,
}

// Los atajos son del proceso entero: su estado también.
static WANTED: Mutex<Vec<Combo>> = Mutex::new(Vec::new());
/// Las combinaciones que Windows no dejó registrar.
static REJECTED: Mutex<Vec<Combo>> = Mutex::new(Vec::new());
static LEARNING: AtomicBool = AtomicBool::new(false);
static ON_EVENT: Mutex<Option<Box<dyn Fn(Event) + Send>>> = Mutex::new(None);
/// El hilo de los atajos (0 hasta que puede recibir mensajes).
static THREAD_ID: AtomicU32 = AtomicU32::new(0);
static THREAD: Once = Once::new();

/// Los atajos globales. El hilo que los recibe vive lo que la app.
pub struct Hotkeys;

impl Hotkeys {
    /// `on_event` se llama en el hilo de los atajos: debe volver enseguida.
    pub fn start(on_event: impl Fn(Event) + Send + 'static) -> Self {
        *ON_EVENT.lock().unwrap_or_else(|e| e.into_inner()) = Some(Box::new(on_event));
        THREAD.call_once(|| {
            if let Err(e) = std::thread::Builder::new().name("kebilive-hotkeys".into()).spawn(run) {
                log::warn!("No se pudo crear el hilo de los atajos: {e}");
            }
        });
        Self
    }

    /// Las combinaciones que se registran (las que no valen se ignoran).
    /// Cuando están puestas llega `Event::Applied`.
    pub fn set(&self, combos: impl IntoIterator<Item = Combo>) {
        let mut wanted: Vec<Combo> = Vec::new();
        for combo in combos {
            if combo.allowed() && !wanted.contains(&combo) {
                wanted.push(combo);
            }
        }
        *WANTED.lock().unwrap_or_else(|e| e.into_inner()) = wanted;
        wake();
    }

    /// Mientras aprende no hay atajos registrados, y la siguiente combinación
    /// válida que se pulse llega como `Event::Learned`.
    pub fn set_learning(&self, on: bool) {
        LEARNING.store(on, Ordering::SeqCst);
        wake();
    }
}

/// Las combinaciones pedidas que Windows no ha dejado registrar: las tiene
/// otra aplicación o el sistema.
pub fn rejected() -> Vec<Combo> {
    REJECTED.lock().unwrap_or_else(|e| e.into_inner()).clone()
}

/// Nombre de una tecla, como lo da la distribución del teclado («F5»,
/// «ESPACIO», «NUM 5»).
pub fn key_name(key: u32) -> String {
    match key {
        0x30..=0x39 | 0x41..=0x5A => char::from(key as u8).to_string(),
        0x70..=0x87 => format!("F{}", key - 0x6F),
        0xB0 => "Next track".into(),
        0xB1 => "Previous track".into(),
        0xB2 => "Stop".into(),
        0xB3 => "Play/Pause".into(),
        _ => {
            // Las de flechas, Insert, Supr… comparten código con las del
            // teclado numérico y se distinguen con el bit de «extendida».
            let extended = matches!(key, 0x21..=0x28 | 0x2D | 0x2E | 0x6F | 0x90);
            // SAFETY: consultas sin punteros salvo `text`, que es local y lleva su tamaño.
            let name = unsafe {
                let scan = MapVirtualKeyW(key, MAPVK_VK_TO_VSC);
                let mut text = [0u16; 64];
                let len = GetKeyNameTextW(((scan << 16) | (u32::from(extended) << 24)) as i32, &mut text);
                String::from_utf16_lossy(&text[..len.clamp(0, 64) as usize])
            };
            if name.trim().is_empty() { format!("0x{key:02X}") } else { name }
        }
    }
}

fn emit(event: Event) {
    // Un pánico de quien escucha no debe tumbar el hilo de los atajos.
    let _ = std::panic::catch_unwind(|| {
        if let Some(on_event) = ON_EVENT.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            on_event(event);
        }
    });
}

/// Despierta al hilo para que registre lo que se pide ahora.
fn wake() {
    let thread = THREAD_ID.load(Ordering::SeqCst);
    if thread != 0 {
        // SAFETY: enviar un mensaje a un hilo es seguro aunque ya no exista.
        let _ = unsafe { PostThreadMessageW(thread, WM_NULL, WPARAM(0), LPARAM(0)) };
    }
}

fn is_down(key: u32) -> bool {
    // SAFETY: consulta sin punteros.
    unsafe { GetAsyncKeyState(key as i32) < 0 }
}

fn held_mods() -> u8 {
    let bit = |keys: &[u32], bit: u8| if keys.iter().any(|&key| is_down(key)) { bit } else { 0 };
    bit(&[0x12], ALT) | bit(&[0x11], CTRL) | bit(&[0x10], SHIFT) | bit(&[0x5B, 0x5C], WIN)
}

/// ¿Es `key` un modificador o un botón del ratón? No son la tecla de un atajo.
fn is_modifier(key: u32) -> bool {
    matches!(key, 0x01..=0x06 | 0x10..=0x12 | 0x5B | 0x5C | 0xA0..=0xA5)
}

/// Qué teclas estaban pulsadas en la última mirada, para ver sólo las que se
/// pulsan desde que se empezó a aprender.
struct Learner {
    down: [bool; 256],
}

impl Learner {
    fn start() -> Self {
        let mut down = [false; 256];
        (0..256u32).for_each(|key| down[key as usize] = is_down(key));
        Self { down }
    }

    /// La combinación recién pulsada, si la hay y vale.
    fn poll(&mut self) -> Option<Combo> {
        let mut found = None;
        for key in 8..=0xFEu32 {
            let now = is_down(key);
            let pressed = now && !self.down[key as usize];
            self.down[key as usize] = now;
            if pressed && !is_modifier(key) && found.is_none() {
                let combo = Combo { mods: held_mods(), key };
                found = (combo.allowed() || combo.is_cancel()).then_some(combo);
            }
        }
        found
    }
}

fn run() {
    let mut message = MSG::default();
    // SAFETY: pedir un mensaje crea la cola del hilo; desde entonces se le puede despertar.
    unsafe {
        let _ = PeekMessageW(&mut message, None, 0, 0, PM_NOREMOVE);
        THREAD_ID.store(GetCurrentThreadId(), Ordering::SeqCst);
    }
    // Lo registrado: el identificador de cada atajo es su posición más uno.
    let mut registered: Vec<Combo> = Vec::new();
    let mut applied: Option<Vec<Combo>> = None;
    let mut learner: Option<Learner> = None;
    let mut timer = 0usize;
    loop {
        let learning = LEARNING.load(Ordering::SeqCst);
        let wanted = if learning { Vec::new() } else { WANTED.lock().unwrap_or_else(|e| e.into_inner()).clone() };
        if applied.as_ref() != Some(&wanted) {
            for id in 1..=registered.len() {
                // SAFETY: atajos que registró este hilo.
                let _ = unsafe { UnregisterHotKey(None, id as i32) };
            }
            registered.clear();
            let mut rejected = Vec::new();
            for combo in &wanted {
                let modifiers = HOT_KEY_MODIFIERS(u32::from(combo.mods)) | MOD_NOREPEAT;
                // SAFETY: registro sin ventana: los avisos llegan a la cola de este hilo.
                match unsafe { RegisterHotKey(None, registered.len() as i32 + 1, modifiers, combo.key) } {
                    Ok(()) => registered.push(*combo),
                    Err(e) => {
                        log::info!("Atajos: Windows no deja registrar {combo:?}: {e}");
                        rejected.push(*combo);
                    }
                }
            }
            if !learning {
                *REJECTED.lock().unwrap_or_else(|e| e.into_inner()) = rejected;
            }
            applied = Some(wanted);
            emit(Event::Applied);
        }
        if learning && learner.is_none() {
            learner = Some(Learner::start());
            // SAFETY: temporizador sin ventana, de este hilo.
            timer = unsafe { SetTimer(None, 0, 25, None) };
        } else if !learning && learner.take().is_some() {
            // SAFETY: el temporizador lo puso este hilo.
            let _ = unsafe { KillTimer(None, timer) };
        }
        // SAFETY: `message` es válido y los mensajes son de este hilo.
        if unsafe { GetMessageW(&mut message, None, 0, 0) }.0 <= 0 {
            break;
        }
        match message.message {
            WM_HOTKEY => {
                if let Some(combo) = message.wParam.0.checked_sub(1).and_then(|ix| registered.get(ix)) {
                    emit(Event::Pressed(*combo));
                }
            }
            WM_TIMER => {
                if let Some(combo) = learner.as_mut().and_then(Learner::poll) {
                    LEARNING.store(false, Ordering::SeqCst);
                    emit(Event::Learned(combo));
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;

    #[test]
    fn typing_keys_need_a_strong_modifier() {
        let combo = |mods, key| Combo { mods, key };
        // F5, Num 5 y Play/Pausa valen solas.
        assert!(combo(0, 0x74).allowed() && combo(0, 0x65).allowed() && combo(0, 0xB3).allowed());
        assert!(combo(SHIFT, 0x74).allowed());
        // Una letra, un número o el espacio, sólo con Ctrl, Alt o Windows.
        assert!(!combo(0, 0x41).allowed() && !combo(SHIFT, 0x41).allowed() && !combo(0, 0x20).allowed());
        assert!(combo(CTRL, 0x41).allowed() && combo(ALT | SHIFT, 0x31).allowed() && combo(WIN, 0x20).allowed());
        // Ni un modificador suelto, ni Escape, ni un botón del ratón.
        assert!(!combo(CTRL, 0x10).allowed() && !combo(CTRL, VK_ESCAPE).allowed() && !combo(CTRL, 0x01).allowed());
        assert!(!combo(ALT, 0x73).allowed() && !combo(ALT | SHIFT, 0x09).allowed() && combo(CTRL | ALT, 0x73).allowed());
        assert!(combo(0, VK_ESCAPE).is_cancel() && !combo(CTRL, VK_ESCAPE).is_cancel());
        assert!(is_modifier(0xA2) && is_modifier(0x5B) && !is_modifier(0x74));
    }

    #[test]
    fn names_the_keys() {
        assert_eq!(key_name(0x74), "F5");
        assert_eq!(key_name(0x87), "F24");
        assert_eq!(key_name(0x41), "A");
        assert_eq!(key_name(0x39), "9");
        assert_eq!(key_name(0xB3), "Play/Pause");
        // Las demás las nombra el teclado: algo dice siempre.
        assert!(!key_name(0x20).is_empty() && !key_name(0x65).is_empty() && !key_name(0xFF).is_empty());
    }

    #[test]
    fn registers_what_is_asked_and_reports_what_it_cannot() {
        // Combinaciones que nadie usa (F22 y F23 no están en los teclados).
        let free = Combo { mods: CTRL | ALT | SHIFT, key: 0x85 };
        let taken = Combo { mods: CTRL | ALT | SHIFT, key: 0x86 };
        let register = |combo: Combo, id: i32| {
            // SAFETY: registro y baja en el hilo de la prueba.
            unsafe { RegisterHotKey(None, id, HOT_KEY_MODIFIERS(u32::from(combo.mods)), combo.key) }.is_ok()
        };
        let unregister = |id: i32| {
            // SAFETY: ver `register`.
            let _ = unsafe { UnregisterHotKey(None, id) };
        };
        // Sin sesión interactiva no se pueden registrar atajos: nada que probar.
        if !register(taken, 1) {
            return;
        }
        let (tx, rx) = mpsc::channel();
        let hotkeys = Hotkeys::start(move |event| {
            let _ = tx.send(event);
        });
        let wait_for = |wanted: Event| {
            let until = std::time::Instant::now() + Duration::from_secs(5);
            loop {
                match rx.recv_timeout(until.saturating_duration_since(std::time::Instant::now())) {
                    Ok(event) if event == wanted => return true,
                    Ok(_) => {}
                    Err(_) => return false,
                }
            }
        };
        // Una letra sola no vale y se ignora; la que ya tiene otro se rechaza.
        hotkeys.set([free, taken, free, Combo { mods: 0, key: 0x41 }]);
        assert!(wait_for(Event::Applied));
        let until = std::time::Instant::now() + Duration::from_secs(5);
        while rejected() != [taken] && std::time::Instant::now() < until {
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(rejected(), [taken]);
        assert!(!register(free, 2), "la libre la tiene ahora el hilo de los atajos");
        // El aviso de Windows llega como una pulsación de esa combinación.
        let thread = THREAD_ID.load(Ordering::SeqCst);
        // SAFETY: mensaje a un hilo de este proceso.
        unsafe { PostThreadMessageW(thread, WM_HOTKEY, WPARAM(1), LPARAM(0)) }.unwrap();
        assert!(wait_for(Event::Pressed(free)));
        // Mientras se aprende, los atajos se sueltan; después vuelven.
        hotkeys.set_learning(true);
        assert!(wait_for(Event::Applied));
        assert!(register(free, 2), "aprendiendo no hay atajos registrados");
        unregister(2);
        hotkeys.set_learning(false);
        assert!(wait_for(Event::Applied));
        assert!(!register(free, 2));
        // Sin atajos pedidos no queda ninguno.
        hotkeys.set([]);
        assert!(wait_for(Event::Applied));
        assert!(register(free, 2));
        unregister(2);
        unregister(1);
        assert!(rejected().is_empty());
    }
}
