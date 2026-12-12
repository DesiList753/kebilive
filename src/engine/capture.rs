//! Tipos comunes de captura de vídeo.

use super::sys::PixelBuffer;
use crate::config::{BrowserSource, SourceKind, SpoutSource};
use parking_lot::{Condvar, Mutex};
use std::sync::atomic::{AtomicU64, Ordering};
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Pantalla que se captura.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum DisplayRef {
    /// Fuentes antiguas, sin UUID: el `CGDirectDisplayID`.
    Id(u32),
    /// Se busca por su UUID cada vez que se abre: su id cambia si se apaga y
    /// vuelve, y otra pantalla puede quedarse con el anterior.
    Uuid(String),
}

impl DisplayRef {
    pub fn of(display_id: u32, uuid: Option<&str>) -> Self {
        match uuid {
            Some(uuid) if !uuid.is_empty() => DisplayRef::Uuid(uuid.to_string()),
            _ => DisplayRef::Id(display_id),
        }
    }

    /// El id que tiene ahora entre `ids`, si está.
    pub fn resolve(&self, ids: impl IntoIterator<Item = u32>, uuid_of: impl Fn(u32) -> String) -> Option<u32> {
        let mut ids = ids.into_iter();
        match self {
            DisplayRef::Id(id) => ids.find(|candidate| candidate == id),
            DisplayRef::Uuid(uuid) => ids.find(|id| uuid_of(*id).eq_ignore_ascii_case(uuid)),
        }
    }
}

/// Identifica una sesión de captura; varias fuentes pueden compartir la misma.
#[derive(Clone, PartialEq, Eq, Hash, Debug)]
pub enum CaptureKey {
    Display { display: DisplayRef, cursor: bool },
    /// `copy`: copiando su imagen (ver `SourceKind::Window::borderless`).
    /// `whole`: con su barra de título y su marco (ver `whole_window`).
    /// `title` y `app`: con qué reencontrarla si `id` ya no existe.
    Window { id: u32, cursor: bool, copy: bool, whole: bool, title: String, app: String },
    Camera(String),
    /// Archivo de vídeo (las fuentes con la misma ruta comparten reproducción).
    Video(String),
    /// Página web: las fuentes con la misma URL, tamaño, fps y CSS comparten página.
    Browser(BrowserSource),
    /// Emisor de Spout2: las fuentes con el mismo emisor y ajustes comparten recepción.
    Spout(SpoutSource),
}

/// Entre `windows` (título y aplicación de cada una), la que se guardó con
/// ese título y esa aplicación: la de la aplicación `app` con ese título o, si
/// no, otra de la misma. Sin aplicación guardada, sólo vale el título.
pub fn best_window<'a>(windows: impl Iterator<Item = (&'a str, &'a str)>, title: &str, app: &str) -> Option<usize> {
    let app = app.to_ascii_lowercase();
    let app = app.strip_suffix(".exe").unwrap_or(&app);
    let mut same_app = None;
    for (index, (found_title, found_app)) in windows.enumerate() {
        let from_app = !app.is_empty() && found_app.eq_ignore_ascii_case(app);
        if found_title == title && (from_app || app.is_empty()) {
            return Some(index);
        }
        if from_app && same_app.is_none() {
            same_app = Some(index);
        }
    }
    same_app
}

/// La ventana que hay que capturar ahora: la guardada (`id`) si sigue
/// existiendo y es de la misma aplicación (`current_app` es la de `id` ahora,
/// `None` si ya no existe); si no, la que mejor case entre las abiertas
/// (`open`: id, título y aplicación). Así una fuente sigue a su aplicación
/// cuando se cierra y se vuelve a abrir, y no captura otra ventana que haya
/// heredado el mismo identificador.
pub fn resolve_window(id: u32, current_app: Option<&str>, title: &str, app: &str, open: &[(u32, String, String)]) -> Option<u32> {
    if current_app.is_some_and(|current| app.is_empty() || current.eq_ignore_ascii_case(app)) {
        return Some(id);
    }
    if title.is_empty() && app.is_empty() {
        return None;
    }
    best_window(open.iter().map(|(_, title, app)| (title.as_str(), app.as_str())), title, app).map(|at| open[at].0)
}

impl CaptureKey {
    pub fn for_source(kind: &SourceKind) -> Option<Self> {
        match kind {
            SourceKind::Display { display_id, show_cursor, uuid } => {
                Some(CaptureKey::Display { display: DisplayRef::of(*display_id, uuid.as_deref()), cursor: *show_cursor })
            }
            SourceKind::Window { window_id, show_cursor, borderless, whole_window, title, app } => Some(CaptureKey::Window {
                id: *window_id,
                cursor: *show_cursor,
                copy: *borderless,
                whole: *whole_window,
                title: title.clone(),
                app: app.clone(),
            }),
            SourceKind::Camera { device_id } => Some(CaptureKey::Camera(device_id.clone())),
            SourceKind::Video { path, .. } => Some(CaptureKey::Video(path.clone())),
            SourceKind::Browser(browser) => Some(CaptureKey::Browser(browser.clone())),
            SourceKind::Spout(spout) => Some(CaptureKey::Spout(spout.clone())),
            _ => None,
        }
    }
}

/// Frames con PTS futuro que se retienen como mucho por captura.
const MAX_SCHEDULED: usize = 12;

/// Último frame de una captura. La generación permite saltarse la
/// composición cuando nada ha cambiado.
#[derive(Default)]
pub struct FrameSlot {
    frame: Mutex<Option<PixelBuffer>>,
    scheduled: Mutex<VecDeque<(Instant, PixelBuffer)>>,
    generation: AtomicU64,
    fresh: Condvar,
}

impl FrameSlot {
    pub fn publish(&self, frame: PixelBuffer) {
        let previous = self.frame.lock().replace(frame);
        self.generation.fetch_add(1, Ordering::Release);
        self.fresh.notify_all();
        // Soltar un frame puede liberar su textura (una llamada a Direct3D): fuera del cerrojo.
        drop(previous);
    }

    /// El compositor elige la imagen por su PTS en el mismo tick para ambos lienzos.
    pub fn schedule(&self, at: Instant, frame: PixelBuffer) {
        let mut queue = self.scheduled.lock();
        // Un dispositivo puede reiniciar su reloj al reconectarse.
        while queue.back().is_some_and(|(time, _)| *time >= at) {
            queue.pop_back();
        }
        // Aun con la ventana oculta hay que devolver superficies a la captura.
        let now = Instant::now();
        let expired = queue.partition_point(|(time, _)| *time <= now);
        queue.drain(..expired.saturating_sub(1));
        if queue.len() == MAX_SCHEDULED {
            queue.pop_front();
        }
        queue.push_back((at, frame));
    }

    pub fn present_through(&self, at: Instant) {
        // Los frames vencidos se sueltan sin el cerrojo, que la captura necesita para entregar.
        let mut stale = arrayvec::ArrayVec::<PixelBuffer, MAX_SCHEDULED>::new();
        let mut latest = None;
        {
            let mut queue = self.scheduled.lock();
            let due = queue.partition_point(|(time, _)| *time <= at);
            for (_, frame) in queue.drain(..due) {
                if let Some(previous) = latest.replace(frame) {
                    stale.push(previous);
                }
            }
        }
        if let Some(frame) = latest {
            self.publish(frame);
        }
        drop(stale);
    }

    pub fn get(&self) -> Option<PixelBuffer> {
        self.frame.lock().clone()
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }

    /// Espera (como mucho `timeout`) a un frame posterior a la generación `after`.
    /// Devuelve el frame y su generación.
    pub fn wait_newer(&self, after: u64, timeout: Duration) -> Option<(PixelBuffer, u64)> {
        let mut frame = self.frame.lock();
        if self.generation() == after {
            self.fresh.wait_for(&mut frame, timeout);
        }
        let generation = self.generation();
        if generation == after {
            return None;
        }
        frame.clone().map(|f| (f, generation))
    }
}

/// Frame con la máscara de la persona calculada sobre él (quitar el fondo).
#[derive(Default)]
pub struct MaskedSlot {
    pair: Mutex<Option<(PixelBuffer, PixelBuffer)>>,
    generation: AtomicU64,
}

impl MaskedSlot {
    pub fn publish(&self, frame: PixelBuffer, mask: PixelBuffer) {
        *self.pair.lock() = Some((frame, mask));
        self.generation.fetch_add(1, Ordering::Release);
    }

    pub fn get(&self) -> Option<(PixelBuffer, PixelBuffer)> {
        self.pair.lock().clone()
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Acquire)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn displays_are_found_again_by_uuid_after_their_id_changes() {
        let uuid_of = |id: u32| match id {
            9 => "AAAA-MSI".to_string(),
            3 => "BBBB-MSI".to_string(),
            _ => String::new(),
        };
        // Se apagó (era la 2) y volvió como la 9.
        let screen = DisplayRef::of(2, Some("aaaa-msi"));
        assert_eq!(screen.resolve([1, 3, 9], uuid_of), Some(9));
        assert_eq!(screen.resolve([1, 3], uuid_of), None, "si no está, no se captura otra");
        // Sin UUID sólo vale su id.
        assert_eq!(DisplayRef::of(2, None).resolve([1, 9], uuid_of), None);
        assert_eq!(DisplayRef::of(3, Some("")).resolve([1, 3], uuid_of), Some(3));
    }

    #[test]
    fn presentation_uses_the_frame_due_at_the_shared_tick() {
        use crate::engine::sys::test_frame;
        let slot = FrameSlot::default();
        let start = Instant::now() + Duration::from_secs(1);
        let frames = std::array::from_fn::<_, 3, _>(|_| test_frame::bgra(16, 16));
        for (i, frame) in frames.iter().enumerate() {
            slot.schedule(start + Duration::from_millis(16 * i as u64), frame.clone());
        }
        slot.present_through(start - Duration::from_nanos(1));
        assert!(slot.get().is_none());
        slot.present_through(start);
        assert_eq!(slot.get().unwrap(), frames[0]);
        slot.present_through(start + Duration::from_millis(40));
        assert_eq!(slot.get().unwrap(), frames[2]);
        assert_eq!(slot.generation(), 2);
    }

    #[test]
    fn wait_newer_times_out_without_frames() {
        let slot = FrameSlot::default();
        assert!(slot.wait_newer(0, Duration::from_millis(5)).is_none());
    }
}

#[cfg(test)]
mod window_tests {
    use super::resolve_window;

    #[test]
    fn a_window_source_follows_its_app_when_it_reopens() {
        let open = |list: &[(u32, &str, &str)]| -> Vec<(u32, String, String)> {
            list.iter().map(|(id, title, app)| (*id, title.to_string(), app.to_string())).collect()
        };
        let now = open(&[(10, "Notas", "editor"), (20, "League of Legends", "LeagueClientUx"), (30, "Otra cosa", "LeagueClientUx")]);
        // Sigue abierta: la guardada, sin mirar las demás.
        assert_eq!(resolve_window(7, Some("leagueclientux"), "League of Legends", "LeagueClientUx", &now), Some(7));
        // El cliente se cerró y se abrió de nuevo: la ventana de ahora, por aplicación y título.
        assert_eq!(resolve_window(7, None, "League of Legends", "LeagueClientUx", &now), Some(20));
        // Con otro título, otra ventana de la misma aplicación.
        assert_eq!(resolve_window(7, None, "Inicio", "LeagueClientUx", &now), Some(20));
        // Windows reutilizó el identificador para una ventana de otra aplicación: no se captura esa.
        assert_eq!(resolve_window(10, Some("editor"), "League of Legends", "LeagueClientUx", &now), Some(20));
        // Sin aplicación guardada (fuentes antiguas renombradas) sólo vale el título exacto.
        assert_eq!(resolve_window(7, None, "Notas", "", &now), Some(10));
        assert_eq!(resolve_window(7, None, "Nota", "", &now), None);
        assert_eq!(resolve_window(7, Some("lo que sea"), "Notas", "", &now), Some(7));
        // Cerrada y sin nada con que buscarla, o con la aplicación cerrada: nada todavía.
        assert_eq!(resolve_window(7, None, "", "", &now), None);
        assert_eq!(resolve_window(7, None, "League of Legends", "LeagueClientUx", &open(&[(10, "Notas", "editor")])), None);
    }
}
