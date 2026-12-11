//! Fuente Spout2: la imagen que comparte otro programa (VSeeFace, VTube Studio,
//! Warudo…) en la GPU, con su transparencia.
//!
//! Un hilo la recoge a los fps del lienzo mientras alguien consume frames, y
//! sólo publica cuando el emisor dibujó otra. Si el programa se cierra o aún no
//! comparte, lo vuelve a buscar cada segundo.

use crate::config::SpoutSource;
use crate::engine::capture::FrameSlot;
use platform::d3d::Device;
use platform::spout::{self, Alpha, Problem, Receiver};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

/// Entre dos búsquedas del emisor cuando no está.
const RETRY: Duration = Duration::from_secs(1);

/// Recepción de un emisor. Al soltarla se deja de recibir.
pub struct SpoutCapture {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl SpoutCapture {
    /// `active`: hay alguien consumiendo frames (preview visible o emisión).
    pub fn start(source: &SpoutSource, slot: Arc<FrameSlot>, active: Arc<AtomicBool>, fps: u32) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let (source, stopped) = (source.clone(), stop.clone());
        let thread = std::thread::Builder::new()
            .name("kebilive-spout".into())
            .spawn(move || watch(&source, &slot, &active, &stopped, fps));
        if let Err(e) = &thread {
            log::warn!("No se pudo crear el hilo de Spout2: {e}");
        }
        Self { stop, thread: thread.ok() }
    }
}

impl Drop for SpoutCapture {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            platform::process::spawn_detached("kebilive-spout-stop", move || {
                let _ = thread.join();
            });
        }
    }
}

/// El emisor elegido o, sin elegir, el activo (el último que eligió alguien en
/// Spout) o el primero que haya.
fn sender_for(source: &SpoutSource) -> Option<String> {
    let chosen = source.sender.trim();
    if !chosen.is_empty() {
        return Some(chosen.to_string());
    }
    let senders = spout::senders();
    spout::active_sender().filter(|active| senders.contains(active)).or_else(|| senders.into_iter().next())
}

/// El emisor de Spout2 que parece ser del programa de la ventana `title`, si
/// alguno: los programas llaman a su emisor como a sí mismos («VSeeFace»,
/// «VTubeStudioSpout» para la ventana «VTube Studio»).
pub fn sender_of_window(title: &str, senders: &[String]) -> Option<String> {
    let plain = |text: &str| text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect::<String>();
    let title = plain(title);
    senders
        .iter()
        .find(|sender| {
            let sender = plain(sender);
            sender.len().min(title.len()) >= 4 && (sender.contains(&title) || title.contains(&sender))
        })
        .cloned()
}

fn alpha_of(source: &SpoutSource) -> Alpha {
    match (source.transparency, source.premultiplied) {
        (false, _) => Alpha::Opaque,
        (true, false) => Alpha::Straight,
        (true, true) => Alpha::Premultiplied,
    }
}

fn watch(source: &SpoutSource, slot: &FrameSlot, active: &AtomicBool, stop: &AtomicBool, fps: u32) {
    let Some(device) = Device::shared() else { return };
    let interval = Duration::from_nanos(1_000_000_000 / u64::from(fps.clamp(1, 120)));
    let alpha = alpha_of(source);
    let mut receiver: Option<Receiver> = None;
    let mut receiving: Option<String> = None;
    // Lo último que se anotó en el registro, para no repetirlo en cada frame.
    let mut noted: Option<Result<(String, (u32, u32)), Problem>> = None;
    let mut next = Instant::now();
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if next > now {
            std::thread::park_timeout(next - now);
            continue;
        }
        next = (next + interval).max(now);
        if !active.load(Ordering::Relaxed) {
            continue;
        }
        let Some(name) = sender_for(source) else {
            note(&mut noted, Err(Problem::Missing), "");
            next = now + RETRY;
            continue;
        };
        if receiving.as_deref() != Some(name.as_str()) {
            receiver = Receiver::new(&device, &name, alpha);
            receiving = Some(name.clone());
        }
        let Some(receiver) = receiver.as_mut() else { return };
        match receiver.receive() {
            Ok(Some(frame)) => {
                note(&mut noted, Ok((name, (frame.width(), frame.height()))), "");
                slot.publish(frame.into());
            }
            Ok(None) => {}
            Err(problem) => {
                note(&mut noted, Err(problem), &name);
                next = now + RETRY;
            }
        }
    }
}

/// Anota en el registro cada cambio de estado (no cada frame).
fn note(noted: &mut Option<Result<(String, (u32, u32)), Problem>>, now: Result<(String, (u32, u32)), Problem>, name: &str) {
    if noted.as_ref() == Some(&now) {
        return;
    }
    match &now {
        Ok((name, (w, h))) => log::info!("Spout2: recibiendo «{name}» ({w}×{h})"),
        Err(Problem::Missing) if name.is_empty() => {
            log::info!("Spout2: no hay ningún programa compartiendo imagen (activa Spout2 en el programa)")
        }
        Err(Problem::Missing) => log::info!("Spout2: «{name}» no está compartiendo imagen"),
        Err(Problem::OtherGpu) => log::warn!(
            "Spout2: no se puede abrir la imagen de «{name}»: casi siempre es porque usa otra tarjeta gráfica que \
             KebiLive (elige la misma en Ajustes → Vídeo → Tarjeta gráfica)"
        ),
        Err(Problem::Format(format)) => log::warn!("Spout2: «{name}» comparte en un formato que no se sabe leer ({format})"),
    }
    *noted = Some(now);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transparency_options_choose_how_to_read_alpha() {
        let source = |transparency, premultiplied| SpoutSource { transparency, premultiplied, ..SpoutSource::default() };
        assert_eq!(alpha_of(&SpoutSource::default()), Alpha::Straight, "por defecto, con transparencia");
        assert_eq!(alpha_of(&source(false, true)), Alpha::Opaque);
        assert_eq!(alpha_of(&source(true, true)), Alpha::Premultiplied);
    }

    #[test]
    fn finds_the_sender_of_a_window_by_its_name() {
        let senders = ["OBS".to_string(), "VTubeStudioSpout".to_string(), "VSeeFace".to_string()];
        assert_eq!(sender_of_window("VTube Studio", &senders).as_deref(), Some("VTubeStudioSpout"));
        assert_eq!(sender_of_window("VSeeFace v1.13.38", &senders).as_deref(), Some("VSeeFace"));
        assert_eq!(sender_of_window("Bloc de notas", &senders), None);
        // Un nombre de tres letras coincidiría con cualquier cosa.
        assert_eq!(sender_of_window("Jobs en OBS Studio", &senders), None);
    }

    #[test]
    fn a_chosen_sender_is_used_as_is() {
        let source = SpoutSource { sender: " VSeeFace ".into(), ..SpoutSource::default() };
        assert_eq!(sender_for(&source).as_deref(), Some("VSeeFace"));
    }
}
