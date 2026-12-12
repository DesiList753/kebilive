pub mod audio;
pub mod capture;
pub mod core;
pub mod encoding;
pub mod enhanced;
pub mod flv;
pub mod gpu;
pub mod output;
pub mod recorder;
pub mod replay;
pub mod rtmp;
pub mod sys;
pub mod voice;

// Las piezas que usan directamente las APIs de Windows.
#[path = "windows/browser.rs"]
pub mod browser;
#[path = "windows/compositor.rs"]
pub mod compositor;
#[path = "windows/devices.rs"]
pub mod devices;
#[path = "windows/media.rs"]
pub mod media;
#[path = "windows/process_audio.rs"]
pub mod process_audio;
#[path = "windows/segment.rs"]
pub mod segment;
#[path = "windows/spout.rs"]
pub mod spout;
#[path = "windows/video_encoder.rs"]
pub mod video_encoder;

pub use self::core::{DestStats, Engine, FrameHealth, Stats};
pub use self::output::DestState;

use self::audio::AudioInput;
use self::capture::{CaptureKey, FrameSlot};
use crate::config::VideoSettings;
use std::any::Any;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

pub(super) fn frame_timings_enabled() -> bool {
    std::env::var_os("KEBILIVE_FRAME_TIMINGS").is_some_and(|v| v == "1")
}

/// Arranca la captura de vídeo para `key`. La sesión se detiene al soltar el valor devuelto.
/// `control` sólo se usa con vídeos: su audio y si se repite. `consuming` indica
/// si alguien usa los frames (las páginas web no se capturan si no).
pub fn start_capture(
    key: &CaptureKey,
    slot: Arc<FrameSlot>,
    video: &VideoSettings,
    control: Option<Arc<media::VideoControl>>,
    consuming: &Arc<AtomicBool>,
) -> Arc<dyn Any + Send + Sync> {
    use devices::{AvCapture, ScreenCapture, ScreenTarget};
    match key {
        CaptureKey::Display { display, cursor } => {
            let target = ScreenTarget::Display { display: display.clone(), cursor: *cursor };
            Arc::new(ScreenCapture::start(target, Some(slot), None, video, Some(consuming.clone())))
        }
        CaptureKey::Window { id, cursor, copy, whole, title, app } => {
            let (title, app) = (title.clone(), app.clone());
            let target = ScreenTarget::Window { id: *id, cursor: *cursor, copy: *copy, whole: *whole, title, app };
            Arc::new(ScreenCapture::start(target, Some(slot), None, video, Some(consuming.clone())))
        }
        CaptureKey::Camera(device) => {
            Arc::new(AvCapture::camera(device, slot, (video.height.min(video.width), video.fps), consuming.clone()))
        }
        CaptureKey::Video(path) => {
            Arc::new(media::VideoPlayer::start(path, slot, control.unwrap_or_default(), consuming.clone(), video.fps))
        }
        CaptureKey::Browser(source) => Arc::new(browser::BrowserCapture::start(source, slot, consuming.clone())),
        CaptureKey::Spout(source) => Arc::new(spout::SpoutCapture::start(source, slot, consuming.clone(), video.fps)),
    }
}

pub fn start_mic(device: Option<&str>, input: Arc<AudioInput>) -> Option<Arc<dyn Any + Send + Sync>> {
    Some(Arc::new(devices::AvCapture::microphone(device, input)))
}

pub fn start_system_audio(input: Arc<AudioInput>) -> Option<Arc<dyn Any + Send + Sync>> {
    let video = VideoSettings::default();
    Some(Arc::new(devices::ScreenCapture::start(devices::ScreenTarget::SystemAudio, None, Some(input), &video, None)))
}
