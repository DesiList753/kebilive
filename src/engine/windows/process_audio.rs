//! Sonido de una aplicación (o de las páginas web de KebiLive) como canal
//! propio del mezclador.
//!
//! Windows entrega aparte lo que suenan un proceso y los que ha lanzado (el
//! navegador WebView2 de una aplicación va por separado: ver
//! `platform::process::sound_roots`). Un
//! hilo vigila qué procesos tocan (la aplicación puede no estar abierta
//! todavía, cerrarse y volver a abrirse) y mantiene una captura por cada uno;
//! cada captura es una entrada más de la mezcla, con el volumen del canal.

use super::audio::{AudioInput, Mixer};
use super::devices::push_block;
use parking_lot::Mutex;
use platform::audio::{AudioCapture, Source};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Cada cuánto se mira qué procesos hay.
const POLL: Duration = Duration::from_secs(2);
/// Arranques distintos de una misma aplicación que se capturan a la vez.
const MAX_TAPS: usize = 8;
/// Lo más que se espera para reintentar una captura que no abre.
const MAX_RETRY: Duration = Duration::from_secs(300);

/// Captura de un proceso (con sus hijos) y su entrada en la mezcla.
struct Tap {
    process: u32,
    input: Arc<AudioInput>,
    capture: AudioCapture,
}

struct Shared {
    volume: AtomicU32,
    muted: AtomicBool,
    taps: Mutex<Vec<Tap>>,
}

impl Shared {
    fn apply(&self, input: &AudioInput) {
        input.set_volume(f32::from_bits(self.volume.load(Ordering::Relaxed)));
        input.set_muted(self.muted.load(Ordering::Relaxed));
    }
}

/// Espera antes de reintentar tras `failures` aperturas fallidas seguidas.
fn retry_after(failures: u32) -> Duration {
    POLL.saturating_mul(1u32 << failures.min(16)).min(MAX_RETRY)
}

/// Canal en marcha; al soltarlo deja de sonar.
pub struct ProcessAudio {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    shared: Arc<Shared>,
}

impl ProcessAudio {
    /// `processes` dice en cada momento qué procesos hay que capturar (vacío:
    /// ninguno por ahora). `label` sólo sirve para el registro.
    pub fn start(label: String, mixer: &Arc<Mixer>, processes: impl Fn() -> Vec<u32> + Send + 'static) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Shared {
            volume: AtomicU32::new(1f32.to_bits()),
            muted: AtomicBool::new(false),
            taps: Mutex::default(),
        });
        let (stopping, state, mixer) = (stop.clone(), shared.clone(), Arc::downgrade(mixer));
        let spawned = std::thread::Builder::new()
            .name("kebilive-app-audio".into())
            .spawn(move || watch(&label, &stopping, &state, &mixer, processes));
        if let Err(e) = &spawned {
            log::warn!("No se pudo arrancar el hilo del audio de aplicaciones: {e}");
        }
        Self { stop, thread: spawned.ok(), shared }
    }

    pub fn set_volume(&self, volume: f32) {
        self.shared.volume.store(volume.to_bits(), Ordering::Relaxed);
        self.shared.taps.lock().iter().for_each(|tap| self.shared.apply(&tap.input));
    }

    pub fn set_muted(&self, muted: bool) {
        self.shared.muted.store(muted, Ordering::Relaxed);
        self.shared.taps.lock().iter().for_each(|tap| self.shared.apply(&tap.input));
    }

    /// Pico desde la última lectura (el mayor de sus procesos).
    pub fn take_peak(&self) -> (f32, f32) {
        self.shared.taps.lock().iter().map(|tap| tap.input.take_peak()).fold((0.0, 0.0), |a: (f32, f32), b| (a.0.max(b.0), a.1.max(b.1)))
    }

    /// ¿Llega señal ahora? Con la aplicación abierta Windows la entrega
    /// siempre, aunque sea silencio.
    pub fn is_live(&self) -> bool {
        self.shared.taps.lock().iter().any(|tap| tap.input.is_live())
    }

    /// ¿Hay algún proceso capturado (la aplicación está abierta)?
    pub fn is_open(&self) -> bool {
        !self.shared.taps.lock().is_empty()
    }
}

impl Drop for ProcessAudio {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

fn watch(label: &str, stop: &AtomicBool, shared: &Shared, mixer: &Weak<Mixer>, processes: impl Fn() -> Vec<u32>) {
    let (mut failures, mut retry_at) = (0u32, Instant::now());
    while !stop.load(Ordering::Relaxed) {
        let mut wanted = processes();
        wanted.truncate(MAX_TAPS);
        // Las capturas se cierran fuera del cerrojo: esperan a su hilo.
        let closed: Vec<Tap> = {
            let mut taps = shared.taps.lock();
            let (keep, closed) = std::mem::take(&mut *taps)
                .into_iter()
                .partition(|tap| wanted.contains(&tap.process) && tap.capture.is_running());
            *taps = keep;
            closed
        };
        if !closed.is_empty() {
            log::info!("Audio de {label}: {} proceso(s) cerrado(s)", closed.len());
        }
        drop(closed);
        let open: Vec<u32> = shared.taps.lock().iter().map(|tap| tap.process).collect();
        for process in wanted.into_iter().filter(|process| !open.contains(process)) {
            if Instant::now() < retry_at {
                break;
            }
            let input = Arc::new(AudioInput::default());
            shared.apply(&input);
            let sink = input.clone();
            match AudioCapture::start(Source::Process(process), move |block| push_block(&sink, &block)) {
                Some(capture) => {
                    let Some(mixer) = mixer.upgrade() else { return };
                    mixer.add_input(&input);
                    shared.taps.lock().push(Tap { process, input: input.clone(), capture });
                    // Por si el volumen cambió mientras se abría.
                    shared.apply(&input);
                    failures = 0;
                    log::info!("Audio de {label}: capturando el proceso {process}");
                }
                None => {
                    failures += 1;
                    retry_at = Instant::now() + retry_after(failures);
                }
            }
        }
        std::thread::park_timeout(POLL);
    }
}

/// Un programa cuyo sonido se puede añadir al mezclador.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AudioApp {
    /// El ejecutable con el que arranca: con él se captura el programa entero.
    pub app: String,
    /// Otros nombres con los que se le ve (la partida, la ventana del cliente).
    pub also: Vec<String>,
}

impl AudioApp {
    /// «LeagueClient (League of Legends, LeagueClientUx)».
    pub fn label(&self) -> String {
        if self.also.is_empty() { self.app.clone() } else { format!("{} ({})", self.app, self.also.join(", ")) }
    }

    /// ¿Es de este programa el canal guardado como `name`?
    pub fn is(&self, name: &str) -> bool {
        self.app.eq_ignore_ascii_case(name) || self.also.iter().any(|other| other.eq_ignore_ascii_case(name))
    }
}

/// Programas cuyo sonido se puede capturar: primero los que tienen una
/// salida de sonido abierta, luego los demás con ventana. Sin repetir.
pub fn audio_apps() -> Vec<AudioApp> {
    let windows: Vec<String> = platform::capture::windows().into_iter().map(|w| w.app).collect();
    group_apps(&platform::process::running(), &platform::audio::processes_with_sound(), &windows)
}

/// Agrupa por programa (ver `platform::process::program_root`) las
/// aplicaciones que suenan (`sounding`) y las que tienen ventana (`windows`).
fn group_apps(running: &[platform::process::Running], sounding: &[u32], windows: &[String]) -> Vec<AudioApp> {
    let own = |name: &str| name.is_empty() || name.eq_ignore_ascii_case("kebilive") || name.eq_ignore_ascii_case("msedgewebview2");
    let mut with_sound: Vec<&str> = running.iter().filter(|p| sounding.contains(&p.pid)).map(|p| p.name.as_str()).collect();
    with_sound.sort_by_key(|name| name.to_lowercase());
    let mut with_window: Vec<&str> = windows.iter().map(String::as_str).collect();
    with_window.sort_by_key(|name| name.to_lowercase());
    let mut apps: Vec<AudioApp> = Vec::new();
    for name in with_sound.into_iter().chain(with_window) {
        let program = platform::process::program_name(running, name).unwrap_or_else(|| name.to_string());
        if own(name) || own(&program) {
            continue;
        }
        match apps.iter_mut().find(|known| known.app.eq_ignore_ascii_case(&program)) {
            Some(known) if known.is(name) => {}
            Some(known) => known.also.push(name.to_string()),
            None => {
                let also = if program.eq_ignore_ascii_case(name) { Vec::new() } else { vec![name.to_string()] };
                apps.push(AudioApp { app: program, also });
            }
        }
    }
    apps
}

/// Los procesos con los que se captura el canal de `name`, sin los que ya
/// captura un canal anterior (`earlier`): dos canales del mismo programa (el
/// cliente y la partida, guardados aparte) sonarían dos veces.
pub fn own_roots(running: &[platform::process::Running], name: &str, earlier: &[String]) -> Vec<u32> {
    let mut roots = platform::process::sound_roots(running, name);
    for other in earlier {
        let taken = platform::process::sound_roots(running, other);
        roots.retain(|pid| !taken.contains(pid));
    }
    roots
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_capture_that_does_not_open_is_retried_less_and_less() {
        assert_eq!(retry_after(1), POLL * 2);
        assert_eq!(retry_after(3), POLL * 8);
        assert_eq!(retry_after(12), MAX_RETRY);
        assert_eq!(retry_after(u32::MAX), MAX_RETRY);
    }

    /// Diagnóstico manual: qué nivel llega de cada aplicación que tiene una
    /// salida de sonido abierta ahora mismo.
    #[test]
    #[ignore = "escucha las aplicaciones abiertas en este PC"]
    fn probe_apps_with_sound() {
        let mixer = Mixer::start();
        let apps = audio_apps();
        eprintln!("aplicaciones: {apps:?}");
        let running = platform::process::running();
        let sounding = platform::audio::processes_with_sound();
        let _ = sounding;
        for app in &apps {
            let roots = platform::process::sound_roots(&running, &app.app);
            let name = app.app.clone();
            let channel = ProcessAudio::start(name.clone(), &mixer, move || platform::process::sound_roots(&platform::process::running(), &name));
            std::thread::sleep(Duration::from_millis(2500));
            eprintln!("{}: raíces {roots:?}, abierta {}, pico {:?}", app.label(), channel.is_open(), channel.take_peak());
        }
        mixer.shutdown();
    }

    /// Diagnóstico manual: qué nivel llega a la vez de cada proceso de
    /// `KEBILIVE_PROBE_PIDS` (separados por comas), cada uno con sus hijos.
    #[test]
    #[ignore = "escucha los procesos que se le digan"]
    fn probe_processes_at_once() {
        let pids: Vec<u32> =
            std::env::var("KEBILIVE_PROBE_PIDS").unwrap_or_default().split(',').filter_map(|pid| pid.trim().parse().ok()).collect();
        let mixer = Mixer::start();
        let channels: Vec<(u32, ProcessAudio)> =
            pids.iter().map(|&pid| (pid, ProcessAudio::start(pid.to_string(), &mixer, move || vec![pid]))).collect();
        std::thread::sleep(Duration::from_millis(1500));
        for (_, channel) in &channels {
            let _ = channel.take_peak();
        }
        for round in 0..4 {
            std::thread::sleep(Duration::from_millis(1000));
            let peaks: Vec<String> =
                channels.iter().map(|(pid, channel)| format!("{pid}: {} {:.4}", channel.is_open(), channel.take_peak().0)).collect();
            eprintln!("ronda {round}: {}", peaks.join(" | "));
        }
        drop(channels);
        mixer.shutdown();
    }

    #[test]
    fn the_list_offers_a_game_and_its_client_as_one_program() {
        let p = |pid, parent, name: &str| platform::process::Running { pid, parent, name: name.into() };
        let running = [
            p(10, 1, "explorer"),
            p(30, 10, "LeagueClient"),
            p(31, 30, "LeagueClientUx"),
            p(32, 31, "LeagueClientUxRender"),
            p(40, 30, "League of Legends"),
            p(50, 10, "Spotify"),
            p(51, 50, "Spotify"),
            p(60, 10, "KebiLive"),
            p(61, 60, "msedgewebview2"),
            p(70, 10, "notepad"),
        ];
        let windows = ["notepad".to_string(), "LeagueClientUx".into(), "KebiLive".into(), "cerrada".into()];
        // Suenan la partida y Spotify (un proceso hijo); el cliente sólo tiene ventana.
        let apps = group_apps(&running, &[40, 51, 61], &windows);
        let labels: Vec<String> = apps.iter().map(AudioApp::label).collect();
        assert_eq!(labels, ["LeagueClient (League of Legends, LeagueClientUx)", "Spotify", "cerrada", "notepad"]);
        // Un canal guardado con cualquiera de sus nombres es de ese programa.
        assert!(apps[0].is("leagueclient") && apps[0].is("League of Legends") && !apps[0].is("Spotify"));

        // Guardados aparte, el segundo no repite lo que ya trae el primero.
        assert_eq!(own_roots(&running, "League of Legends", &[]), [30]);
        assert_eq!(own_roots(&running, "LeagueClientUx", &["League of Legends".into()]), [] as [u32; 0]);
        assert_eq!(own_roots(&running, "Spotify", &["League of Legends".into()]), [50]);
    }

    #[test]
    fn follows_the_processes_it_is_told_and_stops_with_them() {
        if platform::audio::default_render_endpoint().is_none() {
            return;
        }
        let mixer = Mixer::start();
        let wanted = Arc::new(Mutex::new(vec![std::process::id()]));
        let list = wanted.clone();
        let channel = ProcessAudio::start("prueba".into(), &mixer, move || list.lock().clone());
        channel.set_volume(0.5);
        channel.set_muted(true);
        let until = Instant::now() + Duration::from_secs(4);
        while !channel.is_open() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        if !channel.is_open() {
            // Un Windows anterior al 10 2004 no captura por proceso.
            mixer.shutdown();
            return;
        }
        // Nada suena en este proceso: Windows entrega silencio.
        assert_eq!(channel.take_peak(), (0.0, 0.0));
        // Sin procesos (la aplicación se cerró), la captura se suelta.
        wanted.lock().clear();
        let until = Instant::now() + POLL + Duration::from_secs(3);
        while channel.is_open() && Instant::now() < until {
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(!channel.is_open());
        drop(channel);
        mixer.shutdown();
    }
}
