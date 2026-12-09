//! Fuente de navegador en Windows: una página web (WebView2) que se dibuja
//! fuera de pantalla y llega al compositor como textura de la GPU, con su
//! transparencia.
//!
//! Sólo existe mientras alguna escena que se ve la usa (la sesión de captura se
//! crea y se suelta como las demás) y se duerme mientras nada consume frames:
//! el preview está oculto y no hay emisión ni grabación. La página sólo entrega
//! imagen cuando cambia: una quieta no hace recomponer nada.

use crate::config::BrowserSource;
use crate::engine::capture::FrameSlot;
use parking_lot::Mutex;
use platform::d3d::{Device, Texture};
use platform::web::{PageSetup, WebPage};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Entre dos aperturas de la misma página; si la nueva tampoco llega a
/// dibujarse, cada vez se espera el doble (hasta `REOPEN_MAX`).
const REOPEN_EVERY: Duration = Duration::from_secs(2);
const REOPEN_MAX: Duration = Duration::from_secs(300);

/// Sesión de captura de una página. Al soltarla se cierra la página.
pub struct BrowserCapture {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl BrowserCapture {
    /// `active`: hay alguien consumiendo frames (preview visible o emisión).
    pub fn start(source: &BrowserSource, slot: Arc<FrameSlot>, active: Arc<AtomicBool>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (source, stopped) = (source.clone(), stop.clone());
        // WebView2 tarda en arrancar: la página se abre y se vigila en su hilo.
        let thread = std::thread::Builder::new()
            .name("midulive-browser".into())
            .spawn(move || watch(&source, &slot, &active, &stopped));
        if let Err(e) = &thread {
            log::warn!("No se pudo crear el hilo de la fuente de navegador: {e}");
        }
        Self { stop, thread: thread.ok() }
    }
}

impl Drop for BrowserCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            // Cerrar el navegador tarda: no se hace esperar a quien suelta la captura.
            platform::process::spawn_detached("midulive-browser-stop", move || {
                let _ = thread.join();
            });
        }
    }
}

/// Mantiene la página abierta hasta `stop` y publica su imagen a los fps de la
/// fuente. Si su proceso muere o deja de responder, la vuelve a abrir.
fn watch(source: &BrowserSource, slot: &FrameSlot, active: &Arc<AtomicBool>, stop: &AtomicBool) {
    let Some(url) = source.resolved_url() else { return };
    let host = match host_of(&url) {
        "" => "un archivo local",
        host => host,
    }
    .to_string();
    let Some(device) = Device::shared() else { return };
    let setup = PageSetup {
        url,
        width: source.width.clamp(16, 4096),
        height: source.height.clamp(16, 4096),
        user_script: (!source.css.trim().is_empty()).then(|| css_script(&source.css)),
        data_dir: dirs::data_local_dir().unwrap_or_else(std::env::temp_dir).join("Midulive").join("WebView2"),
    };
    let interval = Duration::from_nanos(1_000_000_000 / u64::from(source.fps.clamp(1, 60)));
    // La última imagen que entregó la página, a la espera de su turno: la
    // pantalla puede refrescar más deprisa que los fps de la fuente, y el
    // último cambio de una animación tiene que llegar aunque no haya otro detrás.
    let latest = Arc::new(Mutex::new(None::<Arc<Texture>>));

    let mut page = None::<WebPage>;
    let (mut awake, mut opened_at, mut reopen_wait) = (true, None::<Instant>, REOPEN_EVERY);
    let (mut drawn, mut drawn_then) = (0u64, 0u64);
    let mut next = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        if page.as_ref().is_some_and(WebPage::has_failed) {
            log::warn!("La fuente de navegador de {host} dejó de responder: se vuelve a abrir");
            page = None;
        }
        if page.is_none() && opened_at.is_none_or(|at| at.elapsed() >= reopen_wait) {
            reopen_wait = if opened_at.is_some() && drawn == drawn_then {
                (reopen_wait * 2).min(REOPEN_MAX)
            } else {
                REOPEN_EVERY
            };
            (opened_at, drawn_then, awake) = (Some(Instant::now()), drawn, true);
            let (wanted, sink) = (active.clone(), latest.clone());
            page = WebPage::open(&device, setup.clone(), move || wanted.load(Ordering::Relaxed), move |frame| {
                *sink.lock() = Some(frame);
            });
            if page.is_some() {
                log::info!("Fuente de navegador abierta: {host}");
            }
            next = Instant::now();
        }

        next += interval;
        let now = Instant::now();
        if next > now {
            std::thread::park_timeout(next - now);
        } else {
            next = now;
        }
        // Sin consumidores (ventana oculta y sin emisión) la página se duerme.
        let consuming = active.load(Ordering::Relaxed);
        if consuming != awake
            && let Some(page) = &page
        {
            awake = consuming;
            page.set_awake(consuming);
        }
        if consuming && let Some(frame) = latest.lock().take() {
            drawn += 1;
            slot.publish(frame.into());
        }
    }
}

/// Sólo el servidor de una URL: las de los overlays llevan su clave en la ruta
/// o en los parámetros, y el registro no debe guardarla.
fn host_of(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or_default()
}

/// JavaScript que añade `css` a la página como hoja de estilos.
fn css_script(css: &str) -> String {
    let literal = serde_json::to_string(css).unwrap_or_else(|_| "\"\"".into());
    format!(
        "(function(){{var s=document.createElement('style');s.textContent={literal};\
         (document.head||document.documentElement).appendChild(s);}})();"
    )
}

#[cfg(test)]
mod tests {
    use super::{css_script, host_of};

    #[test]
    fn logs_never_keep_an_overlay_key() {
        assert_eq!(host_of("https://streamlabs.com/alert-box/v3/SECRET?x=1"), "streamlabs.com");
        assert_eq!(host_of("file:///C:/Users/me/chat.html"), "");
        assert_eq!(host_of("localhost:3000/overlay#k"), "localhost:3000");
    }

    #[test]
    fn css_is_escaped_as_a_js_string() {
        let js = css_script("body { content: \"</style>\" }\n");
        assert!(js.contains(r#"s.textContent="body { content: \"</style>\" }\n""#), "{js}");
    }
}
