//! Importación desde OBS Studio: lienzo, codificación, grabación, destinos (con
//! sus claves), audio, escenas y fuentes.
//!
//! Se leen el perfil y la colección de escenas activos (`user.ini`), el servicio
//! principal (`service.json`) y las salidas extra de Aitum Multistream. Lo que
//! KebiLive no sabe representar (lienzos secundarios, filtros, escenas anidadas…)
//! no se importa y queda explicado en las notas del informe.

use crate::config::{
    AUDIO_BITRATES, COUNTDOWN_MAX_SECS, Config, Countdown, CountdownFont, CountdownFormat, CountdownWeight,
    Crop, Destination, EncoderKind, H264Profile, Platform, RateControl, Rect, Scene, Source,
    SourceKind,
};
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::HashMap;
use std::path::{Path, PathBuf};

/// UUID fijo del lienzo principal de OBS (empieza por «libobs» en hexadecimal).
const MAIN_CANVAS: &str = "6c69626f-6273-4c00-9d88-c5136d61696e";

// Alineación de libobs (OBS_ALIGN_*). Sin bits horizontales/verticales = centrado.
const ALIGN_LEFT: u64 = 1;
const ALIGN_RIGHT: u64 = 2;
const ALIGN_TOP: u64 = 4;
const ALIGN_BOTTOM: u64 = 8;

/// Estilo del contador de cd.twitch-countdown.com: 65 px, centrado, tras el
/// margen de 8 px del <body>.
const COUNTDOWN_PAGE_FONT: f32 = 65.0;
const COUNTDOWN_PAGE_TEXT_CENTER_Y: f32 = 8.0 + COUNTDOWN_PAGE_FONT * 1.15 / 2.0;

/// Pantalla conectada.
#[derive(Clone, Debug, PartialEq)]
pub struct ObsDisplay {
    pub id: u32,
    pub uuid: String,
    /// Cómo la guarda OBS para Windows: la ruta de interfaz de su monitor.
    /// Vacía en macOS, donde OBS guarda el mismo `uuid`.
    pub monitor: String,
    /// Resolución en píxeles reales (la que captura OBS).
    pub pixels: (u32, u32),
}

/// Ventana abierta.
#[derive(Clone, Debug, PartialEq)]
pub struct ObsWindow {
    pub id: u32,
    pub title: String,
    pub pixels: (u32, u32),
}

/// Lo que el importador necesita consultar del equipo.
pub trait Machine {
    /// Pantallas conectadas; la principal, primero.
    fn displays(&self) -> Vec<ObsDisplay>;
    fn microphones(&self) -> Vec<String>;
    fn cameras(&self) -> Vec<String>;
    /// Cámaras conectadas con su nombre: (id, nombre).
    fn camera_names(&self) -> Vec<(String, String)> {
        Vec::new()
    }
    /// Ventana abierta ahora de la aplicación `app` (su ejecutable, sin
    /// extensión): la de título `title` o, si no hay, otra de la misma.
    fn window(&self, _title: &str, _app: &str) -> Option<ObsWindow> {
        None
    }
    fn image_size(&self, path: &str) -> Option<(f32, f32)>;
    /// Tamaño de la imagen de un vídeo, ya girado según su orientación.
    fn video_size(&self, path: &str) -> Option<(f32, f32)>;
    /// Tamaño en lienzo de la caja de una cuenta atrás.
    fn countdown_size(&self, countdown: &Countdown) -> Option<(f32, f32)>;
}

/// El equipo real.
pub struct System;

impl Machine for System {
    fn displays(&self) -> Vec<ObsDisplay> {
        system_displays()
    }
    fn microphones(&self) -> Vec<String> {
        crate::engine::devices::list_microphones().into_iter().map(|d| d.id).collect()
    }
    fn cameras(&self) -> Vec<String> {
        crate::engine::devices::list_cameras().into_iter().map(|d| d.id).collect()
    }
    fn camera_names(&self) -> Vec<(String, String)> {
        crate::engine::devices::list_cameras().into_iter().map(|d| (d.id, d.name)).collect()
    }
    fn window(&self, title: &str, app: &str) -> Option<ObsWindow> {
        let windows = platform::capture::windows();
        let found = &windows[best_window(windows.iter().map(|w| (w.title.as_str(), w.app.as_str())), title, app)?];
        Some(ObsWindow { id: found.id, title: found.title.clone(), pixels: (found.width, found.height) })
    }
    fn image_size(&self, path: &str) -> Option<(f32, f32)> {
        crate::engine::compositor::image_size(path)
    }
    fn video_size(&self, path: &str) -> Option<(f32, f32)> {
        if !Path::new(path).is_file() {
            return None;
        }
        platform::media::Asset::open(path).video_size().map(|(w, h)| (w as f32, h as f32))
    }
    fn countdown_size(&self, countdown: &Countdown) -> Option<(f32, f32)> {
        crate::engine::compositor::countdown_size(countdown)
    }
}

fn system_displays() -> Vec<ObsDisplay> {
    platform::capture::monitors()
        .into_iter()
        .map(|m| ObsDisplay {
            id: m.id,
            monitor: platform::display::display_interface(m.id),
            uuid: m.device,
            pixels: (m.width, m.height),
        })
        .collect()
}

/// Carpeta de configuración de OBS.
pub fn default_dir() -> PathBuf {
    dirs::config_dir().unwrap_or_else(|| PathBuf::from(".")).join("obs-studio")
}

/// Resultado de la importación.
#[derive(Debug)]
pub struct Import {
    pub config: Config,
    pub profile: PathBuf,
    pub collection: PathBuf,
    /// Lo que no se ha podido importar tal cual.
    pub notes: Vec<String>,
}

// ---------- INI ----------

#[derive(Default)]
struct Ini(HashMap<String, HashMap<String, String>>);

impl Ini {
    fn read(path: &Path) -> Self {
        std::fs::read_to_string(path).map(|text| Self::parse(&text)).unwrap_or_default()
    }

    fn parse(text: &str) -> Self {
        let mut ini = Ini::default();
        let mut section = String::new();
        for line in text.trim_start_matches('\u{feff}').lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with(';') || line.starts_with('#') {
                continue;
            }
            if let Some(name) = line.strip_prefix('[').and_then(|l| l.strip_suffix(']')) {
                section = name.to_string();
            } else if let Some((key, value)) = line.split_once('=') {
                ini.0.entry(section.clone()).or_default().insert(key.trim().to_string(), unescape(value.trim()));
            }
        }
        ini
    }

    fn get(&self, section: &str, key: &str) -> Option<&str> {
        self.0.get(section)?.get(key).map(String::as_str).filter(|v| !v.is_empty())
    }

    fn num(&self, section: &str, key: &str) -> Option<f64> {
        self.get(section, key)?.parse().ok()
    }

    fn flag(&self, section: &str, key: &str) -> Option<bool> {
        match self.get(section, key)? {
            "true" | "1" => Some(true),
            "false" | "0" => Some(false),
            _ => None,
        }
    }
}

/// Deshace el escapado con que OBS guarda los valores (`\\`, `\n` y `\r`): sin
/// él, las rutas de Windows salen con las barras dobladas.
fn unescape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    let mut chars = value.chars().peekable();
    while let Some(c) = chars.next() {
        let escaped = match (c, chars.peek()) {
            ('\\', Some('\\')) => '\\',
            ('\\', Some('n')) => '\n',
            ('\\', Some('r')) => '\r',
            _ => {
                out.push(c);
                continue;
            }
        };
        chars.next();
        out.push(escaped);
    }
    out
}

fn read_json(path: &Path) -> Value {
    std::fs::read(path).ok().and_then(|bytes| serde_json::from_slice(&bytes).ok()).unwrap_or(Value::Null)
}

fn first_entry(dir: &Path, keep: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    let mut entries: Vec<PathBuf> =
        std::fs::read_dir(dir).ok()?.flatten().map(|e| e.path()).filter(|p| keep(p)).collect();
    entries.sort();
    entries.into_iter().next()
}

/// Perfil y colección de escenas activos.
fn locate(dir: &Path) -> Result<(PathBuf, PathBuf)> {
    let global = Ini::read(&dir.join("global.ini"));
    // OBS 31+ guarda la selección en user.ini; las versiones anteriores, en global.ini.
    let user = Ini::read(&dir.join("user.ini"));
    let basic = |key: &str| user.get("Basic", key).or_else(|| global.get("Basic", key)).map(str::to_string);
    // OBS permite mover perfiles y colecciones a otra carpeta.
    let root = |key: &str| {
        global.get("Locations", key).map(|p| Path::new(p).join("obs-studio")).unwrap_or_else(|| dir.to_path_buf())
    };
    let profiles = root("Profiles").join("basic").join("profiles");
    let scenes = root("SceneCollections").join("basic").join("scenes");

    let profile = basic("ProfileDir")
        .map(|d| profiles.join(d))
        .filter(|p| p.join("basic.ini").is_file())
        .or_else(|| first_entry(&profiles, |p| p.join("basic.ini").is_file()))
        .with_context(|| format!("No hay perfiles de OBS en {}", profiles.display()))?;
    let collection = basic("SceneCollectionFile")
        .map(|f| if f.ends_with(".json") { f } else { format!("{f}.json") })
        .map(|f| scenes.join(f))
        .filter(|p| p.is_file())
        .or_else(|| first_entry(&scenes, |p| p.extension().is_some_and(|e| e == "json")))
        .with_context(|| format!("No hay colecciones de escenas de OBS en {}", scenes.display()))?;
    Ok((profile, collection))
}

// ---------- Utilidades ----------

/// El ejecutable (sin extensión) de una ventana guardada por OBS como
/// «título:clase:ejecutable», con los dos puntos de cada parte escritos «#3A».
fn obs_window_app(window: &str) -> Option<String> {
    let file = window.rsplit(':').next()?.replace("#3A", ":").replace("#22", "#");
    let file = file.trim();
    let stem = match file.len().checked_sub(4) {
        Some(cut) if file.is_char_boundary(cut) && file[cut..].eq_ignore_ascii_case(".exe") => &file[..cut],
        _ => file,
    };
    (!stem.is_empty()).then(|| stem.to_string())
}

fn f32_of(v: &Value) -> Option<f32> {
    v.as_f64().map(|n| n as f32)
}

fn pair(v: &Value) -> Option<(f32, f32)> {
    Some((f32_of(&v["x"])?, f32_of(&v["y"])?))
}

/// Colores de OBS: 0xAABBGGRR. Devuelve (0xRRGGBB, opacidad).
fn obs_color(v: &Value) -> Option<(u32, f32)> {
    let c = v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))? as u32;
    let (r, g, b, a) = (c & 0xFF, (c >> 8) & 0xFF, (c >> 16) & 0xFF, c >> 24);
    Some(((r << 16) | (g << 8) | b, a as f32 / 255.0))
}

/// "fff", "#ffffff"…
fn hex_color(text: &str) -> Option<u32> {
    let hex = text.trim().trim_start_matches('#');
    let hex = match hex.len() {
        3 => hex.chars().flat_map(|c| [c, c]).collect(),
        6 => hex.to_string(),
        _ => return None,
    };
    u32::from_str_radix(&hex, 16).ok()
}

fn percent_decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < bytes.len() => {
                match u8::from_str_radix(std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap_or(""), 16) {
                    Ok(b) => {
                        out.push(b);
                        i += 2;
                    }
                    Err(_) => out.push(b'%'),
                }
            }
            b => out.push(b),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query_params(url: &str) -> HashMap<String, String> {
    let query = url.split_once('?').map_or("", |(_, q)| q);
    let query = query.split('#').next().unwrap_or("");
    query
        .split('&')
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (percent_decode(k), percent_decode(v)))
        .collect()
}

fn host_of(server: &str) -> String {
    let rest = server.split_once("://").map_or(server, |(_, r)| r);
    rest.split(['/', ':']).next().unwrap_or("").to_ascii_lowercase()
}

fn decode_base64(text: &str) -> Option<Vec<u8>> {
    let value = |c: u8| match c {
        b'A'..=b'Z' => Some(c - b'A'),
        b'a'..=b'z' => Some(c - b'a' + 26),
        b'0'..=b'9' => Some(c - b'0' + 52),
        b'+' | b'-' => Some(62),
        b'/' | b'_' => Some(63),
        _ => None,
    };
    let mut out = Vec::new();
    let (mut acc, mut bits) = (0u32, 0);
    for c in text.bytes().filter(|c| *c != b'=' && !c.is_ascii_whitespace()) {
        acc = (acc << 6) | value(c)? as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// "3840x2160…" → (3840, 2160).
fn parse_size(text: &str) -> Option<(f32, f32)> {
    let digits = text.trim_start_matches(|c: char| !c.is_ascii_digit());
    let (w, rest) = digits.split_once(['x', '×'])?;
    let h: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    Some((w.parse().ok()?, h.parse().ok()?))
}

fn platform_for(hint: &str, server: &str) -> Platform {
    let host = host_of(server);
    let hint = hint.to_ascii_lowercase();
    let words: Vec<&str> = hint.split(|c: char| !c.is_alphanumeric()).collect();
    if host.contains("youtube") || hint.contains("youtube") {
        Platform::YouTube
    } else if host == host_of(Platform::Kick.default_server()) || hint.contains("kick") {
        Platform::Kick
    } else if host.ends_with("twitch.tv") || host.ends_with("live-video.net") || hint.contains("twitch") {
        Platform::Twitch
    } else if host.contains("instagram") || hint.contains("instagram") {
        Platform::Instagram
    } else if host.contains("tiktok") || hint.contains("tiktok") {
        Platform::TikTok
    } else if host.ends_with("facebook.com") || hint.contains("facebook") {
        Platform::Facebook
    } else if host.ends_with("pscp.tv") || hint.contains("twitter") || words.contains(&"x") {
        Platform::X
    } else {
        Platform::Custom
    }
}

/// Algunos paneles dan la URL sin la aplicación RTMP (p. ej. Kick): se completa
/// con la predeterminada de la plataforma cuando apunta al mismo servidor.
fn normalize_server(platform: Platform, server: &str) -> String {
    use crate::engine::rtmp::parse_url;
    let server = server.trim();
    let default = platform.default_server();
    if let (Ok(given), Ok(known)) = (parse_url(server), parse_url(default))
        && given.app.is_empty()
        && given.host.eq_ignore_ascii_case(&known.host)
    {
        return default.to_string();
    }
    server.to_string()
}

fn encoder_kind(id: &str) -> Option<EncoderKind> {
    let id = id.to_ascii_lowercase();
    // En Windows los de la tarjeta gráfica se llaman por su marca y, si no dicen otra cosa, son H.264.
    let graphics_card = ["nvenc", "amf", "amd", "qsv"].iter().any(|brand| id.contains(brand));
    if id.contains("av1") {
        None
    } else if id.contains("hevc") || id.contains("h265") {
        Some(EncoderKind::HevcHardware)
    } else if id.contains("x264") || id == "com.apple.videotoolbox.videoencoder.h264" {
        Some(EncoderKind::H264Software)
    } else if id.contains("h264") || id.contains("avc") || graphics_card {
        Some(EncoderKind::H264Hardware)
    } else {
        None
    }
}

/// «título:clase:ejecutable», como guarda OBS para Windows la ventana de una
/// captura → (título, ejecutable).
fn obs_window(saved: &str) -> (String, String) {
    let mut parts = saved.split(':').map(obs_unquote);
    let title = parts.next().unwrap_or_default();
    (title, parts.nth(1).unwrap_or_default())
}

/// «nombre:ruta», como guarda OBS para Windows una cámara → (nombre, ruta).
fn obs_device(saved: &str) -> (String, String) {
    let (name, path) = saved.split_once(':').unwrap_or((saved, ""));
    (obs_unquote(name), obs_unquote(path))
}

/// Dentro de cada parte de esas listas, OBS escribe «#3A» por «:» y «#22» por «#».
fn obs_unquote(part: &str) -> String {
    part.replace("#3A", ":").replace("#22", "#")
}

/// Entre `windows` (título y aplicación de cada una), la que capturaba OBS:
/// la de la aplicación `app` con ese título o, si no, otra de la misma. Sin
/// aplicación guardada, sólo vale el título.
fn best_window<'a>(windows: impl Iterator<Item = (&'a str, &'a str)>, title: &str, app: &str) -> Option<usize> {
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

/// La cámara de KebiLive que es la misma que una de OBS para Windows. Los dos
/// nombran al dispositivo con la misma ruta salvo por la categoría del final
/// (`#{…}\global`); las cámaras virtuales no tienen ruta y van por su nombre.
fn match_camera(cameras: &[(String, String)], name: &str, path: &str) -> Option<String> {
    let device = |path: &str| path.rsplit_once("#{").map_or(path, |(device, _)| device).to_ascii_lowercase();
    let wanted = device(path);
    cameras
        .iter()
        .find(|(id, _)| !wanted.is_empty() && device(id) == wanted)
        .or_else(|| cameras.iter().find(|(_, found)| !name.is_empty() && found == name))
        .map(|(id, _)| id.clone())
}

fn nearest_audio_bitrate(kbps: f64) -> u32 {
    *AUDIO_BITRATES.iter().min_by_key(|b| (**b as f64 - kbps).abs() as u64).unwrap_or(&160)
}

fn db_to_gain(db: f64) -> f32 {
    10f64.powf(db / 20.0) as f32
}

// ---------- Transformaciones ----------

/// Transformación de un elemento de escena de OBS.
#[derive(Clone, Debug, PartialEq)]
struct Item {
    pos: (f32, f32),
    scale: (f32, f32),
    rot: f32,
    align: u64,
    bounds_type: u64,
    bounds_align: u64,
    bounds: (f32, f32),
    crop: Crop,
}

impl Item {
    fn parse(v: &Value) -> Self {
        let crop = |k: &str| f32_of(&v[k]).unwrap_or(0.0).max(0.0);
        Self {
            pos: pair(&v["pos"]).unwrap_or((0.0, 0.0)),
            scale: pair(&v["scale"]).unwrap_or((1.0, 1.0)),
            rot: f32_of(&v["rot"]).unwrap_or(0.0),
            align: v["align"].as_u64().unwrap_or(ALIGN_LEFT | ALIGN_TOP),
            bounds_type: v["bounds_type"].as_u64().unwrap_or(0),
            bounds_align: v["bounds_align"].as_u64().unwrap_or(0),
            bounds: pair(&v["bounds"]).unwrap_or((0.0, 0.0)),
            crop: Crop { left: crop("crop_left"), top: crop("crop_top"), right: crop("crop_right"), bottom: crop("crop_bottom") },
        }
    }

    /// Desplazamiento desde la esquina superior izquierda de una caja `size`
    /// hasta su punto de alineación.
    fn anchor(align: u64, size: (f32, f32)) -> (f32, f32) {
        let x = if align & ALIGN_LEFT != 0 { 0.0 } else if align & ALIGN_RIGHT != 0 { size.0 } else { size.0 / 2.0 };
        let y = if align & ALIGN_TOP != 0 { 0.0 } else if align & ALIGN_BOTTOM != 0 { size.1 } else { size.1 / 2.0 };
        (x, y)
    }

    /// Rectángulo en lienzo de la parte visible (ya recortada) de una fuente de
    /// tamaño `native`, como lo dibuja OBS.
    fn rect(&self, native: (f32, f32)) -> Rect {
        let c = self.crop;
        let visible = ((native.0 - c.left - c.right).max(1.0), (native.1 - c.top - c.bottom).max(1.0));
        if self.bounds_type == 0 || self.bounds.0 <= 0.0 || self.bounds.1 <= 0.0 {
            let size = (visible.0 * self.scale.0.abs(), visible.1 * self.scale.1.abs());
            let (ax, ay) = Self::anchor(self.align, size);
            return (self.pos.0 - ax, self.pos.1 - ay, size.0, size.1);
        }
        let (bw, bh) = self.bounds;
        let (ax, ay) = Self::anchor(self.align, self.bounds);
        let (bx, by) = (self.pos.0 - ax, self.pos.1 - ay);
        let inner = (bw / visible.0).min(bh / visible.1);
        let content = match self.bounds_type {
            1 => (bw, bh),                                                     // estirar
            3 => {
                let outer = (bw / visible.0).max(bh / visible.1);
                (visible.0 * outer, visible.1 * outer)                         // cubrir
            }
            4 => (bw, visible.1 * bw / visible.0),                             // ajustar al ancho
            5 => (visible.0 * bh / visible.1, bh),                             // ajustar al alto
            6 if visible.0 <= bw && visible.1 <= bh => visible,                // sólo reducir
            _ => (visible.0 * inner, visible.1 * inner),                       // encajar
        };
        // KebiLive siempre centra el contenido en su caja: con «encajar» centrado
        // basta con la caja de OBS, que además no depende del tamaño original.
        if self.bounds_type == 2 && self.bounds_align == 0 {
            return (bx, by, bw, bh);
        }
        let (ox, oy) = Self::anchor(self.bounds_align, (bw - content.0, bh - content.1));
        (bx + ox, by + oy, content.0, content.1)
    }
}

// ---------- Importador ----------

enum Mapped {
    /// Fuente de vídeo: tipo, tamaño original en OBS y factor de su recorte
    /// para pasarlo a los píxeles que captura KebiLive.
    Visual { kind: SourceKind, native: Option<(f32, f32)>, crop_factor: (f32, f32), opacity: f32 },
    /// Cuenta atrás de cd.twitch-countdown.com; `page` es el tamaño de la página.
    Countdown { countdown: Countdown, page: (f32, f32) },
    Mic,
    SystemAudio,
    /// Audio de una aplicación: el nombre de su ejecutable, sin extensión.
    AppAudio(String),
    Unsupported(String),
}

struct Importer<'a> {
    machine: &'a dyn Machine,
    displays: Vec<ObsDisplay>,
    notes: Vec<String>,
    /// Lienzo de OBS (coordenadas de las escenas) y lienzo de salida.
    base: (f32, f32),
    canvas: (f32, f32),
}

impl Importer<'_> {
    fn note(&mut self, note: impl Into<String>) {
        let note = note.into();
        if !self.notes.contains(&note) {
            self.notes.push(note);
        }
    }

    fn video(&mut self, ini: &Ini, config: &mut Config) {
        let num = |k: &str| ini.num("Video", k).filter(|v| *v > 0.0);
        let base = (num("BaseCX").unwrap_or(1920.0), num("BaseCY").unwrap_or(1080.0));
        let output = (num("OutputCX").unwrap_or(base.0), num("OutputCY").unwrap_or(base.1));
        self.base = (base.0 as f32, base.1 as f32);
        config.video.width = output.0 as u32;
        config.video.height = output.1 as u32;
        self.canvas = (output.0 as f32, output.1 as f32);
        if base != output {
            self.note(format!(
                "OBS componía a {}×{} y reescalaba a {}×{}: KebiLive compone directamente a {}×{} (posiciones reescaladas)",
                base.0, base.1, output.0, output.1, output.0, output.1
            ));
        }
        let fps = match ini.num("Video", "FPSType").unwrap_or(0.0) as u32 {
            1 => num("FPSInt"),
            2 => num("FPSNum").zip(num("FPSDen")).map(|(n, d)| n / d),
            _ => ini.get("Video", "FPSCommon").and_then(|s| s.split_whitespace().next()?.parse().ok()),
        };
        if let Some(fps) = fps {
            config.video.fps = fps.round().max(1.0) as u32;
            if (fps - fps.round()).abs() > 0.001 {
                self.note(format!("{fps} fps redondeados a {} fps", config.video.fps));
            }
        }
    }

    fn output(&mut self, ini: &Ini, profile: &Path, config: &mut Config) {
        let out = &mut config.output;
        let advanced = ini.get("Output", "Mode") == Some("Advanced");
        let (encoder, bitrate, audio, dir, format);
        if advanced {
            let settings = read_json(&profile.join("streamEncoder.json"));
            encoder = ini.get("AdvOut", "Encoder").map(str::to_string);
            bitrate = settings["bitrate"].as_f64();
            let track = ini.num("AdvOut", "TrackIndex").unwrap_or(1.0) as u32;
            audio = ini.num("AdvOut", &format!("Track{track}Bitrate"));
            dir = ini.get("AdvOut", "RecFilePath").map(str::to_string);
            format = ini.get("AdvOut", "RecFormat2").or_else(|| ini.get("AdvOut", "RecFormat")).map(str::to_string);
            match settings["rate_control"].as_str() {
                Some("CBR") | None => out.rate_control = RateControl::Cbr,
                Some("ABR") | Some("VBR") => out.rate_control = RateControl::Abr,
                Some(other) => {
                    out.rate_control = RateControl::Cbr;
                    self.notes.push(format!("Control de tasa {other} no disponible: se usa CBR"));
                }
            }
            if let Some(k) = settings["keyint_sec"].as_f64().filter(|k| *k > 0.0) {
                out.keyframe_interval_sec = k as u32;
            }
            match settings["profile"].as_str() {
                Some("baseline") => out.profile = H264Profile::Baseline,
                Some("main") => out.profile = H264Profile::Main,
                Some("high") => out.profile = H264Profile::High,
                _ => {}
            }
        } else {
            encoder = ini.get("SimpleOutput", "StreamEncoder").map(str::to_string);
            bitrate = ini.num("SimpleOutput", "VBitrate");
            audio = ini.num("SimpleOutput", "ABitrate");
            dir = ini.get("SimpleOutput", "FilePath").map(str::to_string);
            format = ini.get("SimpleOutput", "RecFormat2").or_else(|| ini.get("SimpleOutput", "RecFormat")).map(str::to_string);
            // El modo sencillo de OBS emite siempre en CBR con keyframes cada 2 s.
            out.rate_control = RateControl::Cbr;
            out.keyframe_interval_sec = 2;
        }
        match encoder.as_deref().map(|e| (e, encoder_kind(e))) {
            Some((_, Some(kind))) => out.encoder = kind,
            Some((other, None)) => {
                let fallback = out.encoder;
                self.notes.push(format!("Codificador «{other}» no disponible: se usa {}", fallback.label()));
            }
            None => {}
        }
        if let Some(b) = bitrate.filter(|b| *b > 0.0) {
            out.video_bitrate_kbps = b as u32;
        }
        if let Some(a) = audio.filter(|a| *a > 0.0) {
            out.audio_bitrate_kbps = nearest_audio_bitrate(a);
        }
        if let Some(dir) = dir {
            out.record_dir = dir;
        }
        if let Some(format) = format
            && !matches!(format.as_str(), "mp4" | "hybrid_mp4" | "fragmented_mp4")
        {
            self.notes.push(format!("Grabación en «{format}» de OBS: KebiLive graba en MP4"));
        }
        if let Some(reconnect) = ini.flag("Output", "Reconnect") {
            out.auto_reconnect = reconnect;
        }
        if let Some(n) = ini.num("Output", "MaxRetries").filter(|n| *n > 0.0) {
            out.max_reconnect_attempts = n as u32;
        }
    }

    /// Destinos: el servicio principal y las salidas de Aitum Multistream.
    fn targets(&mut self, obs: &Path, profile: &Path, profile_name: &str) -> Vec<(Platform, String, String, String)> {
        let mut targets = Vec::new();
        let service = read_json(&profile.join("service.json"));
        let settings = &service["settings"];
        let key = settings["key"].as_str().unwrap_or("").trim().to_string();
        match service["type"].as_str() {
            Some(kind @ ("rtmp_common" | "rtmp_custom")) if !key.is_empty() => {
                let name = settings["service"].as_str().unwrap_or("");
                let server = settings["server"].as_str().unwrap_or("").trim();
                let platform = platform_for(if kind == "rtmp_common" { name } else { "" }, server);
                let server = if server.contains("://") { server } else { platform.default_server() };
                if server.is_empty() {
                    self.note(format!("Servicio principal «{name}»: no se conoce su servidor RTMP; no se importa"));
                } else {
                    if settings["use_auth"].as_bool() == Some(true) {
                        self.note("El servidor personalizado de OBS usa usuario y contraseña: KebiLive no los admite");
                    }
                    let label = if name.is_empty() { platform.label() } else { name };
                    targets.push((platform, label.to_string(), server.to_string(), key));
                }
            }
            Some("rtmp_common" | "rtmp_custom") => self.note("El servicio principal de OBS no tiene clave de emisión"),
            Some(other) => self.note(format!("El servicio principal de OBS ({other}) no es RTMP: no se importa")),
            None => {}
        }

        let aitum = read_json(&obs.join("plugin_config").join("aitum-multistream").join("config.json"));
        let profiles = aitum["profiles"].as_array().map(Vec::as_slice).unwrap_or_default();
        let matching = profiles.iter().find(|p| p["name"].as_str() == Some(profile_name));
        let chosen = matching.or_else(|| (profiles.len() == 1).then(|| &profiles[0]));
        for output in chosen.and_then(|p| p["outputs"].as_array()).into_iter().flatten() {
            let name = output["name"].as_str().unwrap_or("Aitum");
            let server = output["stream_server"].as_str().unwrap_or("").trim();
            let key = output["stream_key"].as_str().unwrap_or("").trim();
            if server.is_empty() || key.is_empty() {
                self.note(format!("Salida de Aitum «{name}» sin servidor o clave: no se importa"));
                continue;
            }
            targets.push((platform_for(name, server), name.to_string(), server.to_string(), key.to_string()));
        }

        // Emisiones del lienzo vertical: KebiLive tiene un único lienzo.
        let vertical = read_json(&obs.join("plugin_config").join("vertical-canvas").join("config.json"));
        let vertical_outputs = vertical["canvas"]
            .as_array()
            .into_iter()
            .flatten()
            .flat_map(|c| c["stream_outputs"].as_array().into_iter().flatten())
            .count();
        if vertical_outputs > 0 {
            self.note(format!("{vertical_outputs} emisión(es) del lienzo vertical no importadas (KebiLive tiene un solo lienzo)"));
        }
        targets
    }

    fn destinations(&mut self, targets: Vec<(Platform, String, String, String)>, config: &mut Config) {
        let mut filled = Vec::new();
        for (platform, name, server, key) in targets {
            let server = normalize_server(platform, &server);
            if config.destinations.iter().any(|d| d.server == server && d.key == key) {
                continue;
            }
            let free = config
                .destinations
                .iter()
                .position(|d| d.platform == platform && d.key.trim().is_empty() && !filled.contains(&d.id));
            let index = free.unwrap_or_else(|| {
                config.destinations.push(Destination::new(platform));
                config.destinations.len() - 1
            });
            let dest = &mut config.destinations[index];
            dest.server = server;
            dest.key = key;
            dest.enabled = true;
            if platform == Platform::Custom {
                dest.name = name;
            }
            filled.push(dest.id);
        }
    }

    fn opacity(&mut self, source: &Value) -> f32 {
        let name = source["name"].as_str().unwrap_or("");
        let mut opacity = 1.0;
        let mut unsupported = Vec::new();
        for filter in source["filters"].as_array().into_iter().flatten() {
            if filter["enabled"].as_bool() == Some(false) {
                continue;
            }
            match filter["id"].as_str().unwrap_or("") {
                "color_filter_v2" => opacity *= f32_of(&filter["settings"]["opacity"]).unwrap_or(1.0),
                "color_filter" => opacity *= f32_of(&filter["settings"]["opacity"]).unwrap_or(100.0) / 100.0,
                _ => unsupported.push(filter["name"].as_str().unwrap_or("?").to_string()),
            }
        }
        if !unsupported.is_empty() {
            self.note(format!("Filtros no soportados en «{name}»: {}", unsupported.join(", ")));
        }
        opacity.clamp(0.0, 1.0)
    }

    /// La pantalla que OBS guardó como `saved` (su UUID en macOS, la ruta de su
    /// monitor en Windows) o, si no está, la principal.
    fn display(&mut self, name: &str, saved: Option<&str>) -> Option<ObsDisplay> {
        let is_saved = |d: &&ObsDisplay| {
            saved.is_some_and(|s| d.uuid.eq_ignore_ascii_case(s) || (!d.monitor.is_empty() && d.monitor.eq_ignore_ascii_case(s)))
        };
        let found = self.displays.iter().find(is_saved).cloned();
        if found.is_none() {
            self.note(format!("«{name}»: la pantalla de OBS no está conectada; se usa la principal"));
        }
        found.or_else(|| self.displays.first().cloned())
    }

    /// Factor que pasa un recorte de OBS (en píxeles de la pantalla) a los de
    /// la imagen que captura KebiLive: la misma, porque la pantalla se captura
    /// a su resolución, como en OBS.
    fn display_crop_factor(&self, _pixels: (f32, f32)) -> (f32, f32) {
        (1.0, 1.0)
    }

    /// Captura de pantalla de `display`, con el tamaño que tenía en OBS.
    fn display_capture(&mut self, source: &Value, display: ObsDisplay, show_cursor: bool) -> Mapped {
        let pixels = (display.pixels.0 as f32, display.pixels.1 as f32);
        let crop_factor = self.display_crop_factor(pixels);
        let opacity = self.opacity(source);
        let uuid = (!display.uuid.is_empty()).then(|| display.uuid.clone());
        let kind = SourceKind::Display { display_id: display.id, show_cursor, uuid };
        Mapped::Visual { kind, native: Some(pixels), crop_factor, opacity }
    }

    /// Captura de ventana o de juego de OBS para Windows, que no guarda un id
    /// sino el título y el ejecutable: se busca la ventana abierta ahora.
    fn named_window(&mut self, source: &Value) -> Mapped {
        let name = source["name"].as_str().unwrap_or("");
        let s = &source["settings"];
        let game = source["id"] == "game_capture";
        // Versiones antiguas guardaban `capture_any_fullscreen` en vez del modo.
        let any_fullscreen = match s["capture_mode"].as_str() {
            Some(mode) => mode != "window",
            None => s["capture_any_fullscreen"].as_bool().unwrap_or(true),
        };
        if game && any_fullscreen {
            let hint = "captura de cualquier juego a pantalla completa: añade el juego como captura de ventana";
            return Mapped::Unsupported(format!("«{name}» ({hint})"));
        }
        let (saved_title, exe) = obs_window(s["window"].as_str().unwrap_or(""));
        // Con transparencia es casi siempre un avatar (VSeeFace, VTube Studio…):
        // una captura de ventana lo traería con fondo; Spout2 lo trae recortado.
        if game && s["allow_transparency"].as_bool() == Some(true) {
            let app = if exe.is_empty() { saved_title.as_str() } else { exe.as_str() };
            self.note(format!(
                "«{name}»: la captura de juego con transparencia de {app} pasa a ser una fuente Spout2; activa Spout2 en ese programa"
            ));
            let opacity = self.opacity(source);
            return Mapped::Visual { kind: SourceKind::Spout(Default::default()), native: None, crop_factor: (1.0, 1.0), opacity };
        }
        if game {
            self.note(format!("«{name}»: la captura de juego pasa a ser una captura de ventana"));
        }
        let (window_id, title, native) = match self.machine.window(&saved_title, &exe) {
            Some(window) => (window.id, window.title, Some((window.pixels.0 as f32, window.pixels.1 as f32))),
            None => {
                let app = if exe.is_empty() { saved_title.as_str() } else { exe.as_str() };
                self.note(format!("«{name}»: la ventana de {app} no está abierta ahora; vuelve a elegirla"));
                (0, saved_title, None)
            }
        };
        let opacity = self.opacity(source);
        // OBS guarda el cursor como `capture_cursor` en la de juego y `cursor` en la de ventana.
        let show_cursor = s[if game { "capture_cursor" } else { "cursor" }].as_bool().unwrap_or(true);
        Mapped::Visual { kind: SourceKind::Window { window_id, title, show_cursor, borderless: false }, native, crop_factor: (1.0, 1.0), opacity }
    }

    fn map(&mut self, source: &Value) -> Mapped {
        let name = source["name"].as_str().unwrap_or("");
        let id = source["id"].as_str().unwrap_or("");
        let s = &source["settings"];
        let unsupported = |what: &str| Mapped::Unsupported(format!("«{name}» ({what})"));
        let visual = |kind, native, crop_factor, opacity| Mapped::Visual { kind, native, crop_factor, opacity };
        match id {
            "coreaudio_input_capture" | "wasapi_input_capture" => Mapped::Mic,
            "coreaudio_output_capture" | "sck_audio_capture" | "wasapi_output_capture" => Mapped::SystemAudio,
            // OBS guarda la ventana elegida como «título:clase:ejecutable».
            "wasapi_process_output_capture" => match s["window"].as_str().and_then(obs_window_app) {
                Some(app) => Mapped::AppAudio(app),
                None => unsupported("audio de una aplicación sin elegir"),
            },
            // OBS para Windows: la pantalla va por la ruta de su monitor («DUMMY» si no se eligió).
            "monitor_capture" => {
                let saved = s["monitor_id"].as_str().filter(|id| *id != "DUMMY");
                let Some(display) = self.display(name, saved) else {
                    return unsupported("no hay pantallas");
                };
                self.display_capture(source, display, s["capture_cursor"].as_bool().unwrap_or(true))
            }
            "game_capture" => self.named_window(source),
            // Complemento Spout2 de OBS: el emisor por su nombre.
            "spout_capture" => {
                let sender = s["spoutsenders"].as_str().unwrap_or("").trim().to_string();
                let spout = crate::config::SpoutSource { sender, ..Default::default() };
                let opacity = self.opacity(source);
                visual(SourceKind::Spout(spout), None, (1.0, 1.0), opacity)
            }
            "window_capture" if s["window"].is_string() => self.named_window(source),
            "screen_capture" | "display_capture" | "window_capture" => {
                let show_cursor = s["show_cursor"].as_bool().unwrap_or(true);
                let kind = if id == "window_capture" { 1 } else if id == "display_capture" { 0 } else { s["type"].as_u64().unwrap_or(0) };
                match kind {
                    0 => {
                        let Some(display) = self.display(name, s["display_uuid"].as_str()) else {
                            return unsupported("no hay pantallas");
                        };
                        self.display_capture(source, display, show_cursor)
                    }
                    1 => {
                        let window_id = s["window"].as_u64().unwrap_or(0) as u32;
                        let title = s["window_name"].as_str().unwrap_or("").to_string();
                        self.note(format!("«{name}»: captura de ventana importada; vuelve a elegir la ventana (los ids cambian al reiniciar las apps)"));
                        let opacity = self.opacity(source);
                        visual(SourceKind::Window { window_id, title, show_cursor, borderless: false }, None, (1.0, 1.0), opacity)
                    }
                    _ => unsupported("captura de aplicación"),
                }
            }
            "macos-avcapture" | "macos-avcapture-fast" | "av_capture_input" | "av_capture_input_v2" => {
                let device_id = s["device"].as_str().unwrap_or("").to_string();
                if !device_id.is_empty() && !self.machine.cameras().contains(&device_id) {
                    let device = s["device_name"].as_str().unwrap_or(&device_id).to_string();
                    self.note(format!("«{name}»: la cámara {device} no está conectada ahora"));
                }
                let preset = s["preset"].as_str().and_then(parse_size).filter(|_| s["use_preset"].as_bool() != Some(false));
                let format = s["supported_format"]
                    .as_str()
                    .and_then(decode_base64)
                    .and_then(|bytes| parse_size(&String::from_utf8_lossy(&bytes)));
                let resolution = s["resolution"]
                    .as_str()
                    .and_then(|r| serde_json::from_str::<Value>(r).ok())
                    .and_then(|r| Some((f32_of(&r["width"])?, f32_of(&r["height"])?)));
                let native = preset.or(format).or(resolution).unwrap_or((1920.0, 1080.0));
                let opacity = self.opacity(source);
                visual(SourceKind::Camera { device_id }, Some(native), (1.0, 1.0), opacity)
            }
            // OBS para Windows (DirectShow).
            "dshow_input" => {
                let saved = s["video_device_id"].as_str().unwrap_or("");
                let (device, path) = obs_device(saved);
                let device_id = match_camera(&self.machine.camera_names(), &device, &path).unwrap_or_else(|| {
                    if !saved.is_empty() {
                        self.note(format!("«{name}»: la cámara {device} no está conectada ahora; vuelve a elegirla"));
                    }
                    // Sin cámara que le corresponda, se deja la ruta de OBS: no abre ninguna otra.
                    path
                });
                // Resolución «personalizada» (1) o la que prefiera el dispositivo.
                let custom = s["res_type"].as_u64() == Some(1);
                let native = s["resolution"].as_str().filter(|_| custom).and_then(parse_size).unwrap_or((1920.0, 1080.0));
                let opacity = self.opacity(source);
                visual(SourceKind::Camera { device_id }, Some(native), (1.0, 1.0), opacity)
            }
            "image_source" => {
                let path = s["file"].as_str().unwrap_or("").to_string();
                let native = self.machine.image_size(&path);
                if native.is_none() {
                    self.note(format!("«{name}»: no se puede leer la imagen {path}"));
                }
                let opacity = self.opacity(source);
                visual(SourceKind::Image { path }, native, (1.0, 1.0), opacity)
            }
            "color_source" | "color_source_v2" | "color_source_v3" => {
                let (rgb, alpha) = obs_color(&s["color"]).unwrap_or((0xFFFFFF, 1.0));
                let native = (f32_of(&s["width"]).unwrap_or(self.base.0), f32_of(&s["height"]).unwrap_or(self.base.1));
                let opacity = self.opacity(source) * alpha;
                visual(SourceKind::Color { rgb }, Some(native), (1.0, 1.0), opacity)
            }
            "text_ft2_source" | "text_ft2_source_v2" | "text_gdiplus" | "text_gdiplus_v2" | "text_gdiplus_v3" => {
                // El texto de Windows (GDI+) guarda lo mismo que el de FreeType con otras claves.
                let gdi = id.starts_with("text_gdiplus");
                let (from_file, file, color) = if gdi { ("read_from_file", "file", "color") } else { ("from_file", "text_file", "color1") };
                let text = if s[from_file].as_bool() == Some(true) {
                    s[file].as_str().and_then(|p| std::fs::read_to_string(p).ok()).unwrap_or_default()
                } else {
                    s["text"].as_str().unwrap_or("").to_string()
                };
                let default_size = if !gdi { 32.0 } else if id == "text_gdiplus" { 36.0 } else { 256.0 };
                let size = f32_of(&s["font"]["size"]).unwrap_or(default_size);
                let (rgb, _) = obs_color(&s[color]).unwrap_or((0xFFFFFF, 1.0));
                if let Some(face) = s["font"]["face"].as_str() {
                    self.note(format!("«{name}»: la tipografía {face} no se importa (se usa la del sistema)"));
                }
                let lines: Vec<&str> = text.lines().collect();
                let chars = lines.iter().map(|l| l.chars().count()).max().unwrap_or(1) as f32;
                let fitted = ((chars * size * 0.6).max(64.0), size * 1.3 * lines.len().max(1) as f32);
                // GDI+ puede dar al texto una caja de tamaño fijo, y lleva la opacidad en la propia fuente.
                let boxed = f32_of(&s["extents_cx"])
                    .zip(f32_of(&s["extents_cy"]))
                    .filter(|(w, h)| gdi && s["extents"].as_bool() == Some(true) && *w > 0.0 && *h > 0.0);
                let own_opacity = if gdi { f32_of(&s["opacity"]).unwrap_or(100.0) / 100.0 } else { 1.0 };
                let opacity = self.opacity(source) * own_opacity.clamp(0.0, 1.0);
                visual(SourceKind::Text { text, size, rgb }, Some(boxed.unwrap_or(fitted)), (1.0, 1.0), opacity)
            }
            "browser_source" => {
                let url = s["url"].as_str().unwrap_or("");
                let page = (f32_of(&s["width"]).unwrap_or(800.0), f32_of(&s["height"]).unwrap_or(600.0));
                match countdown_from_url(url) {
                    Some(countdown) => {
                        if s["restart_when_active"].as_bool() == Some(true) {
                            self.note(format!("«{name}»: la cuenta atrás se inicia a mano (en OBS se reiniciaba al mostrar la escena)"));
                        }
                        if let Some(font) = query_params(url).get("font").filter(|f| !f.is_empty()) {
                            self.note(format!("«{name}»: la tipografía {font} no está disponible; se usa {}", countdown.style.font.label().to_lowercase()));
                        }
                        Mapped::Countdown { countdown, page }
                    }
                    None => {
                        let local = s["is_local_file"].as_bool() == Some(true);
                        let url = if local { s["local_file"].as_str().unwrap_or("") } else { url };
                        if url.is_empty() {
                            return unsupported("navegador sin URL");
                        }
                        let fps = if s["fps_custom"].as_bool() == Some(true) { s["fps"].as_u64().unwrap_or(30) } else { 30 };
                        let browser = crate::config::BrowserSource {
                            url: url.to_string(),
                            width: page.0.round().clamp(16.0, 4096.0) as u32,
                            height: page.1.round().clamp(16.0, 4096.0) as u32,
                            fps: fps.clamp(1, 60) as u32,
                            css: s["css"].as_str().map(str::to_string).unwrap_or_else(|| crate::config::BROWSER_DEFAULT_CSS.into()),
                        };
                        self.note(format!("«{name}»: página web importada; su audio (alertas con sonido) no se captura"));
                        let opacity = self.opacity(source);
                        visual(SourceKind::Browser(browser), Some(page), (1.0, 1.0), opacity)
                    }
                }
            }
            "ffmpeg_source" => {
                let path = s["local_file"].as_str().unwrap_or("");
                let ext = Path::new(path).extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
                if s["is_local_file"].as_bool() == Some(false) || path.is_empty() {
                    let input = s["input"].as_str().unwrap_or("");
                    unsupported(&format!("multimedia remoto: {input}"))
                } else if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp" | "bmp" | "tif" | "tiff" | "heic") {
                    let native = self.machine.image_size(path);
                    let opacity = self.opacity(source);
                    visual(SourceKind::Image { path: path.to_string() }, native, (1.0, 1.0), opacity)
                } else {
                    let native = self.machine.video_size(path);
                    if native.is_none() {
                        self.note(format!("«{name}»: no se puede leer el vídeo {path}"));
                    }
                    let volume = f32_of(&source["volume"]).unwrap_or(1.0);
                    let muted = source["muted"].as_bool() == Some(true) || volume <= 0.0;
                    if !muted && (volume - 1.0).abs() > 0.01 {
                        self.note(format!("«{name}»: el volumen del vídeo ({:.0} %) no se importa", volume * 100.0));
                    }
                    let looping = s["looping"].as_bool().unwrap_or(false);
                    let opacity = self.opacity(source);
                    visual(SourceKind::Video { path: path.to_string(), looping, muted }, native, (1.0, 1.0), opacity)
                }
            }
            "vlc_source" => unsupported("lista de reproducción VLC"),
            "scene" => unsupported("escena anidada"),
            "group" => unsupported("grupo"),
            other => unsupported(other),
        }
    }

    /// Escenas del lienzo principal en el orden de OBS.
    fn scenes(&mut self, collection: &Value, config: &mut Config) {
        let sources = collection["sources"].as_array().map(Vec::as_slice).unwrap_or_default();
        let by_uuid: HashMap<&str, &Value> =
            sources.iter().filter_map(|s| Some((s["uuid"].as_str()?, s))).collect();
        let by_name: HashMap<&str, &Value> =
            sources.iter().filter_map(|s| Some((s["name"].as_str()?, s))).collect();
        let order: Vec<&str> = collection["scene_order"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| s["name"].as_str())
            .collect();
        let mut obs_scenes: Vec<&Value> = sources.iter().filter(|s| s["id"] == "scene").collect();
        obs_scenes.sort_by_key(|s| order.iter().position(|n| Some(*n) == s["name"].as_str()).unwrap_or(usize::MAX));

        let canvas_name = |uuid: &str| {
            collection["canvases"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|c| c["info"]["uuid"].as_str() == Some(uuid))
                .and_then(|c| c["info"]["name"].as_str())
                .unwrap_or("secundario")
                .to_string()
        };
        let active = collection["current_program_scene"].as_str().or(collection["current_scene"].as_str());
        let (sx, sy) = (self.canvas.0 / self.base.0.max(1.0), self.canvas.1 / self.base.1.max(1.0));

        let mut scenes = Vec::new();
        let mut active_id = None;
        let mut skipped: Vec<(String, Vec<String>)> = Vec::new();
        let mut unsupported: Vec<String> = Vec::new();
        let mut mic: Option<(&Value, usize)> = None;
        let mut system: Option<&Value> = None;
        let mut apps: Vec<(String, &Value)> = Vec::new();

        for obs_scene in obs_scenes {
            let scene_name = obs_scene["name"].as_str().unwrap_or("Escena");
            let canvas = obs_scene["canvas_uuid"].as_str().unwrap_or(MAIN_CANVAS);
            if canvas != MAIN_CANVAS {
                let canvas = canvas_name(canvas);
                match skipped.iter_mut().find(|(c, _)| *c == canvas) {
                    Some((_, names)) => names.push(scene_name.to_string()),
                    None => skipped.push((canvas, vec![scene_name.to_string()])),
                }
                continue;
            }
            let mut scene = Scene::new(scene_name);
            let mut has_mic = false;
            for item_value in obs_scene["settings"]["items"].as_array().into_iter().flatten() {
                let source = item_value["source_uuid"]
                    .as_str()
                    .and_then(|u| by_uuid.get(u))
                    .or_else(|| item_value["name"].as_str().and_then(|n| by_name.get(n)));
                let Some(&source) = source else { continue };
                let item = Item::parse(item_value);
                let name = source["name"].as_str().unwrap_or("Fuente").to_string();
                let (kind, rect, crop, opacity) = match self.map(source) {
                    Mapped::Mic => {
                        has_mic = true;
                        match mic {
                            None => mic = Some((source, 0)),
                            Some((m, _)) if m["uuid"] != source["uuid"] => {
                                self.note(format!("Hay varios micrófonos en OBS: sólo se importa «{}»", m["name"].as_str().unwrap_or("")));
                            }
                            _ => {}
                        }
                        continue;
                    }
                    Mapped::SystemAudio => {
                        system.get_or_insert(source);
                        continue;
                    }
                    Mapped::AppAudio(app) => {
                        if !apps.iter().any(|(known, _)| known.eq_ignore_ascii_case(&app)) {
                            apps.push((app, source));
                        }
                        continue;
                    }
                    Mapped::Unsupported(what) => {
                        if !unsupported.contains(&what) {
                            unsupported.push(what);
                        }
                        continue;
                    }
                    Mapped::Visual { kind, native, crop_factor, opacity } => {
                        let rect = match native {
                            Some(native) => item.rect(native),
                            None if item.bounds_type != 0 => item.rect(item.bounds),
                            None => item.rect(self.base),
                        };
                        let crop = Crop {
                            left: item.crop.left * crop_factor.0,
                            top: item.crop.top * crop_factor.1,
                            right: item.crop.right * crop_factor.0,
                            bottom: item.crop.bottom * crop_factor.1,
                        };
                        let crop = match native {
                            Some(n) if kind.supports_crop() => crop.clamped((n.0 * crop_factor.0, n.1 * crop_factor.1)),
                            _ if kind.supports_crop() => crop,
                            _ => Crop::default(),
                        };
                        (kind, rect, crop, opacity)
                    }
                    Mapped::Countdown { mut countdown, page } => {
                        let (x, y, w, h) = item.rect(page);
                        let visible = ((page.0 - item.crop.left - item.crop.right).max(1.0), (page.1 - item.crop.top - item.crop.bottom).max(1.0));
                        let scale = (w / visible.0, h / visible.1);
                        let center = (
                            x + (page.0 / 2.0 - item.crop.left) * scale.0,
                            y + (COUNTDOWN_PAGE_TEXT_CENTER_Y - item.crop.top) * scale.1,
                        );
                        countdown.style.size = (COUNTDOWN_PAGE_FONT * scale.1).round().max(8.0);
                        let size = self.machine.countdown_size(&countdown).unwrap_or_else(|| {
                            let chars = countdown.layout_texts().iter().map(|t| t.chars().count()).max().unwrap_or(8);
                            (chars as f32 * countdown.style.size * 0.62, countdown.style.size * 1.25)
                        });
                        let rect = (center.0 - size.0 / 2.0, center.1 - size.1 / 2.0, size.0, size.1);
                        (SourceKind::Countdown(countdown), rect, Crop::default(), 1.0)
                    }
                };
                if item.rot.abs() > 0.01 {
                    self.note(format!("«{name}»: la rotación ({}°) no se importa", item.rot));
                }
                if item.scale.0 < 0.0 || item.scale.1 < 0.0 {
                    self.note(format!("«{name}»: el volteo no se importa"));
                }
                if item.bounds_type == 1 || item.bounds_type == 3 {
                    self.note(format!("«{name}»: KebiLive encaja sin deformar ni recortar (en OBS se estiraba o cubría la caja)"));
                }
                let (x, y, w, h) = rect;
                let mut out = Source::new(name, kind, (self.canvas.0 as u32, self.canvas.1 as u32));
                out.set_rect(((x * sx).round(), (y * sy).round(), (w * sx).round().max(1.0), (h * sy).round().max(1.0)));
                out.crop = crop;
                out.opacity = opacity;
                out.visible = item_value["visible"].as_bool().unwrap_or(true);
                out.locked = item_value["locked"].as_bool().unwrap_or(false);
                scene.sources.push(out);
            }
            if has_mic {
                if let Some((_, count)) = mic.as_mut() {
                    *count += 1;
                }
            }
            if Some(scene_name) == active {
                active_id = Some(scene.id);
            }
            scenes.push(scene);
        }

        // Canales de audio globales (Ajustes → Audio de OBS).
        for key in ["AuxAudioDevice1", "AuxAudioDevice2", "AuxAudioDevice3", "AuxAudioDevice4"] {
            if collection[key].is_object() && mic.is_none() {
                mic = Some((&collection[key], scenes.len()));
            }
        }
        for key in ["DesktopAudioDevice1", "DesktopAudioDevice2"] {
            if collection[key].is_object() {
                system.get_or_insert(&collection[key]);
            }
        }

        if let Some((source, count)) = mic {
            self.mic(source, config);
            if count < scenes.len() {
                self.note(format!(
                    "El micrófono estaba en {count} de {} escenas de OBS; en KebiLive suena en todas",
                    scenes.len()
                ));
            }
        }
        if let Some(source) = system {
            let audio = &mut config.audio;
            audio.system_enabled = source["enabled"].as_bool().unwrap_or(true);
            audio.system_volume = f32_of(&source["volume"]).unwrap_or(1.0).clamp(0.0, 1.5);
            audio.system_muted = source["muted"].as_bool().unwrap_or(false);
        }
        for (app, source) in &apps {
            let id = config.audio.add_app(app);
            if let Some(channel) = config.audio.apps.iter_mut().find(|a| a.id == id) {
                channel.volume = f32_of(&source["volume"]).unwrap_or(1.0).clamp(0.0, 1.5);
                channel.muted = source["muted"].as_bool().unwrap_or(false);
            }
        }
        if !apps.is_empty() {
            let names: Vec<&str> = apps.iter().map(|(app, _)| app.as_str()).collect();
            self.note(if config.audio.system_enabled {
                format!(
                    "El audio de {} se importa como canal del mezclador; con el audio del sistema activo ya va incluido en él",
                    names.join(", ")
                )
            } else {
                format!("El audio de {} se importa como canal del mezclador (suena en todas las escenas)", names.join(", "))
            });
        }

        for what in unsupported {
            self.notes.push(format!("No se importa {what}"));
        }
        for (canvas, names) in skipped {
            self.notes.push(format!(
                "Lienzo «{canvas}» no importado (KebiLive tiene un único lienzo): {}",
                names.join(", ")
            ));
        }
        if !scenes.is_empty() {
            config.active_scene = active_id.unwrap_or(scenes[0].id);
            config.scenes = scenes;
        }
    }

    fn mic(&mut self, source: &Value, config: &mut Config) {
        let name = source["name"].as_str().unwrap_or("Micrófono");
        let device = source["settings"]["device_id"].as_str().filter(|d| !d.is_empty() && *d != "default");
        let mut volume = f32_of(&source["volume"]).unwrap_or(1.0);
        let mut unsupported = Vec::new();
        for filter in source["filters"].as_array().into_iter().flatten() {
            if filter["enabled"].as_bool() == Some(false) {
                continue;
            }
            match filter["id"].as_str() {
                Some("gain_filter") => volume *= db_to_gain(filter["settings"]["db"].as_f64().unwrap_or(0.0)),
                _ => unsupported.push(filter["name"].as_str().unwrap_or("?").to_string()),
            }
        }
        if !unsupported.is_empty() {
            self.note(format!("Filtros de audio no soportados en «{name}»: {}", unsupported.join(", ")));
        }
        if volume > 1.5 {
            self.note(format!("«{name}»: la ganancia de OBS supera el máximo de KebiLive (150 %)"));
        }
        if let Some(device) = device
            && !self.machine.microphones().iter().any(|m| m == device)
        {
            self.note(format!("«{name}»: el micrófono {device} no está conectado ahora"));
        }
        let audio = &mut config.audio;
        audio.mic_enabled = source["enabled"].as_bool().unwrap_or(true);
        audio.mic_device = device.map(str::to_string);
        audio.mic_volume = ((volume.clamp(0.0, 1.5)) * 100.0).round() / 100.0;
        audio.mic_muted = source["muted"].as_bool().unwrap_or(false);
    }
}

/// Cuenta atrás de cd.twitch-countdown.com (tamaño de letra de la página, sin escalar).
fn countdown_from_url(url: &str) -> Option<Countdown> {
    if !host_of(url).ends_with("twitch-countdown.com") {
        return None;
    }
    let params = query_params(url);
    let n = |k: &str| params.get(k).and_then(|v| v.trim().parse::<u64>().ok()).unwrap_or(0);
    let secs = n("hours")
        .saturating_mul(3600)
        .saturating_add(n("minutes").saturating_mul(60))
        .saturating_add(n("seconds"))
        .min(COUNTDOWN_MAX_SECS);
    if secs == 0 {
        return None;
    }
    let mut countdown = Countdown { duration_secs: secs, ..Countdown::default() };
    let style = &mut countdown.style;
    style.size = COUNTDOWN_PAGE_FONT;
    style.rgb = params.get("color").and_then(|c| hex_color(c)).unwrap_or(0xFFFFFF);
    // La página muestra siempre HH:MM:SS, sin fondo (OBS lo hace transparente).
    style.format = CountdownFormat::HoursMinutesSeconds;
    style.background = false;
    style.prefix = params.get("title").map(|t| t.trim().to_uppercase()).unwrap_or_default();
    let font = params.get("font").map(|f| f.to_ascii_lowercase()).unwrap_or_default();
    style.font = if font.contains("mono") || font.contains("code") || font.contains("courier") {
        CountdownFont::Mono
    } else if font.contains("serif") && !font.contains("sans") || font.contains("georgia") || font.contains("times") {
        CountdownFont::Serif
    } else if font.contains("rounded") || font.contains("nunito") || font.contains("quicksand") || font.contains("varela") {
        CountdownFont::Rounded
    } else {
        CountdownFont::System
    };
    // Tipografías de rótulo, gruesas aunque la página no pida negrita.
    let display = ["bebas", "anton", "oswald", "impact", "bangers", "black"];
    style.weight = if display.iter().any(|d| font.contains(d)) { CountdownWeight::Bold } else { CountdownWeight::Regular };
    Some(countdown)
}

/// Importa la configuración de OBS de `obs` sobre `base`. Las escenas se
/// sustituyen; los destinos se añaden a los existentes (rellenando los vacíos).
pub fn import(obs: &Path, base: &Config, machine: &dyn Machine) -> Result<Import> {
    let (profile, collection_path) = locate(obs)?;
    let ini = Ini::read(&profile.join("basic.ini"));
    let collection: Value = serde_json::from_slice(
        &std::fs::read(&collection_path).with_context(|| format!("No se pudo leer {}", collection_path.display()))?,
    )
    .with_context(|| format!("{} no es JSON válido", collection_path.display()))?;
    let profile_name = ini.get("General", "Name").map(str::to_string).unwrap_or_else(|| {
        profile.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
    });

    let mut config = base.clone();
    let mut importer =
        Importer { machine, displays: machine.displays(), notes: Vec::new(), base: (1920.0, 1080.0), canvas: (1920.0, 1080.0) };
    importer.video(&ini, &mut config);
    importer.output(&ini, &profile, &mut config);
    let targets = importer.targets(obs, &profile, &profile_name);
    importer.destinations(targets, &mut config);
    importer.scenes(&collection, &mut config);
    config.normalize();
    Ok(Import { config, profile, collection: collection_path, notes: importer.notes })
}

// ---------- Línea de órdenes ----------

/// `kebilive --import-obs [--obs-dir <carpeta>] [--dry-run]`
pub fn cli(args: &[String]) -> i32 {
    let value_of = |flag: &str| args.iter().position(|a| a == flag).and_then(|i| args.get(i + 1)).cloned();
    let dir = value_of("--obs-dir").map(PathBuf::from).unwrap_or_else(default_dir);
    let dry_run = args.iter().any(|a| a == "--dry-run");
    if !dry_run && !args.iter().any(|a| a == "--force") && app_running() {
        eprintln!(
            "KebiLive está abierto: ciérralo antes de importar (al salir guarda su configuración y \
             sobrescribiría la importada). Usa --force para importar igualmente."
        );
        return 1;
    }
    let path = Config::path();
    let base = if path.is_file() { Config::load() } else { Config::default() };
    let result = match import(&dir, &base, &System) {
        Ok(result) => result,
        Err(e) => {
            eprintln!("No se pudo importar desde OBS: {e:#}");
            return 1;
        }
    };
    print_report(&result);
    if dry_run {
        println!("\n(--dry-run: no se ha guardado nada)");
        return 0;
    }
    if path.is_file() {
        let backup = path.with_extension(format!("json.pre-obs-{}", crate::config::now_ms() / 1000));
        if let Err(e) = std::fs::copy(&path, &backup) {
            eprintln!("No se pudo hacer copia de {}: {e}", path.display());
            return 1;
        }
        println!("\nCopia de la configuración anterior: {}", backup.display());
    }
    match result.config.save() {
        Ok(()) => {
            println!("Guardado en {}", path.display());
            0
        }
        Err(e) => {
            eprintln!("No se pudo guardar {}: {e}", path.display());
            1
        }
    }
}

/// ¿Hay otra instancia de KebiLive (la app, no esta orden) en marcha?
fn app_running() -> bool {
    let own = std::process::id().to_string();
    // Una línea por proceso: "kebilive.exe","1234","Console",…
    std::process::Command::new("tasklist")
        .args(["/FI", "IMAGENAME eq kebilive.exe", "/FO", "CSV", "/NH"])
        .output()
        .map(|out| {
            String::from_utf8_lossy(&out.stdout).lines().any(|line| {
                let mut fields = line.split(',').map(|field| field.trim().trim_matches('"'));
                let (image, pid) = (fields.next().unwrap_or(""), fields.next().unwrap_or(""));
                image.eq_ignore_ascii_case("kebilive.exe") && pid != own && pid.parse::<u32>().is_ok()
            })
        })
        .unwrap_or(false)
}

fn print_report(result: &Import) {
    let c = &result.config;
    println!("Perfil:    {}", result.profile.display());
    println!("Escenas:   {}", result.collection.display());
    println!(
        "\nVídeo:     {}×{} a {} fps · {} · {} kbps {} · keyframe {} s · audio {} kbps",
        c.video.width,
        c.video.height,
        c.video.fps,
        c.output.encoder.label(),
        c.output.video_bitrate_kbps,
        c.output.rate_control.label(),
        c.output.keyframe_interval_sec,
        c.output.audio_bitrate_kbps
    );
    println!("Grabación: MP4 en {}", c.output.record_dir);
    let a = &c.audio;
    println!(
        "Micro:     {} · volumen {:.0} %{}",
        a.mic_device.as_deref().unwrap_or("predeterminado"),
        a.mic_volume * 100.0,
        if a.mic_muted { " · silenciado" } else { "" }
    );
    println!("Sistema:   {}", if a.system_enabled { format!("activo, {:.0} %", a.system_volume * 100.0) } else { "desactivado".into() });
    println!("\nDestinos:");
    for d in &c.destinations {
        let key = if d.key.is_empty() { "sin clave".to_string() } else { format!("clave de {} caracteres", d.key.chars().count()) };
        println!("  [{}] {:<20} {}  ({key})", if d.enabled { "x" } else { " " }, d.name, d.server);
    }
    println!("\nEscenas:");
    for scene in &c.scenes {
        let active = if scene.id == c.active_scene { " (activa)" } else { "" };
        println!("  {}{active}", scene.name);
        for s in scene.sources.iter().rev() {
            let crop = if s.crop.is_empty() {
                String::new()
            } else {
                format!(" recorte {}/{}/{}/{}", s.crop.left, s.crop.top, s.crop.right, s.crop.bottom)
            };
            println!(
                "    - {:<30} {:<12} {:>6} {:>6} {:>5}×{:<5}{}{}",
                s.name,
                s.kind.type_label(),
                s.x,
                s.y,
                s.w,
                s.h,
                crop,
                if s.visible { "" } else { " (oculta)" }
            );
        }
    }
    if !result.notes.is_empty() {
        println!("\nNo importado o aproximado:");
        for note in &result.notes {
            println!("  · {note}");
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::new_id;

    struct Fake;

    impl Machine for Fake {
        fn displays(&self) -> Vec<ObsDisplay> {
            vec![
                ObsDisplay { id: 1, uuid: "AAAA-MAIN".into(), monitor: String::new(), pixels: (3456, 2234) },
                ObsDisplay {
                    id: 7,
                    uuid: "00D24A4D-6E2A-4563-8F8E-C9F8EE692AA8".into(),
                    monitor: WINDOWS_MONITOR.into(),
                    pixels: (3840, 2160),
                },
            ]
        }
        fn microphones(&self) -> Vec<String> {
            vec!["mic-usb".into()]
        }
        fn cameras(&self) -> Vec<String> {
            vec!["0xcam".into()]
        }
        fn camera_names(&self) -> Vec<(String, String)> {
            vec![
                ("0xcam".into(), "FaceTime".into()),
                (r"\\?\usb#vid_046d&pid_082d&mi_00#7&38c4&0&0000#{e5323777-f976-4f5b-9b55-b94699c46e44}\global".into(), "C920".into()),
                (r"\\?\root#image#0000#{e5323777-f976-4f5b-9b55-b94699c46e44}\global".into(), "Iriun Webcam".into()),
            ]
        }
        fn window(&self, title: &str, app: &str) -> Option<ObsWindow> {
            let open = [("Partida guardada - Juego", "juego"), ("Documento: notas", "editor")];
            let found = open[best_window(open.iter().copied(), title, app)?];
            Some(ObsWindow { id: 4242, title: found.0.into(), pixels: (1600, 900) })
        }
        fn image_size(&self, _: &str) -> Option<(f32, f32)> {
            Some((400.0, 200.0))
        }
        fn video_size(&self, _: &str) -> Option<(f32, f32)> {
            Some((1920.0, 1080.0))
        }
        fn countdown_size(&self, c: &Countdown) -> Option<(f32, f32)> {
            Some((c.style.size * 4.0, c.style.size * 1.2))
        }
    }

    fn write(dir: &Path, rel: &str, text: &str) {
        let path = dir.join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }

    fn item(name: &str, uuid: &str, extra: Value) -> Value {
        let mut v = serde_json::json!({
            "name": name, "source_uuid": uuid, "visible": true, "locked": false, "rot": 0.0,
            "align": 5, "bounds_type": 0, "bounds_align": 0, "bounds": {"x": 0.0, "y": 0.0},
            "pos": {"x": 0.0, "y": 0.0}, "scale": {"x": 1.0, "y": 1.0},
            "crop_left": 0, "crop_top": 0, "crop_right": 0, "crop_bottom": 0
        });
        for (k, x) in extra.as_object().unwrap() {
            v[k] = x.clone();
        }
        v
    }

    /// Instalación de OBS de prueba parecida a una real (claves inventadas).
    fn fixture() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kebilive-obs-{}", new_id()));
        write(&dir, "user.ini", "[Basic]\nProfileDir=Stream Config\nSceneCollectionFile=Directo.json\n");
        write(
            &dir,
            "basic/profiles/Stream Config/basic.ini",
            "\u{feff}[General]\nName=Principal\n\n[Output]\nMode=Simple\nReconnect=true\nMaxRetries=100\n\n\
             [SimpleOutput]\nFilePath=/Users/test/Movies\nRecFormat2=fragmented_mov\nVBitrate=6000\nABitrate=160\n\
             StreamEncoder=apple_h264\n\n[Video]\nBaseCX=1920\nBaseCY=1080\nOutputCX=1920\nOutputCY=1080\nFPSType=0\nFPSCommon=29.97\n",
        );
        write(
            &dir,
            "basic/profiles/Stream Config/service.json",
            r#"{"type":"rtmp_common","settings":{"service":"Twitch","server":"auto","key":"live_twitch_key"}}"#,
        );
        write(
            &dir,
            "plugin_config/aitum-multistream/config.json",
            r#"{"profiles":[{"name":"Otro","outputs":[{"name":"No","stream_server":"rtmp://x","stream_key":"no"}]},
                {"name":"Principal","outputs":[
                 {"name":"Salida de YouTube","stream_server":"rtmps://a.rtmps.youtube.com:443/live2","stream_key":"yt-key"},
                 {"name":"Salida de Kick","stream_server":"rtmps://fa723fc1b171.global-contribute.live-video.net","stream_key":"sk_kick"},
                 {"name":"Salida de X (Twitter)","stream_server":"rtmp://fr.pscp.tv:80/x","stream_key":"xkey"},
                 {"name":"Mi servidor","stream_server":"rtmp://example.com/live","stream_key":"own"}]}]}"#,
        );
        let mic = serde_json::json!({
            "name": "Mic", "uuid": "u-mic", "id": "coreaudio_input_capture", "volume": 1.0, "muted": false,
            "settings": {"device_id": "mic-usb"},
            "filters": [
                {"name": "Ganancia", "id": "gain_filter", "enabled": true, "settings": {"db": -6.0}},
                {"name": "Limitador", "id": "limiter_filter", "enabled": true, "settings": {}}
            ]
        });
        let collection = serde_json::json!({
            "current_program_scene": "Pantalla",
            "scene_order": [{"name": "Countdown"}, {"name": "Pantalla"}],
            "canvases": [{"info": {"name": "Vertical", "uuid": "vvvv"}}],
            "sources": [
                mic,
                {"name": "Cam", "uuid": "u-cam", "id": "macos-avcapture", "settings": {
                    "device": "0xcam", "use_preset": true, "preset": "AVCaptureSessionPreset3840x2160"}},
                {"name": "Pantalla", "uuid": "u-screen", "id": "screen_capture",
                 "settings": {"display_uuid": "00D24A4D-6E2A-4563-8F8E-C9F8EE692AA8"}},
                {"name": "Countdown Timer", "uuid": "u-cd", "id": "browser_source", "settings": {
                    "url": "https://cd.twitch-countdown.com/countdown.html?title=&hours=0&minutes=6&seconds=0&color=fff&font=Bebas%20Neue",
                    "restart_when_active": true}},
                {"name": "Chat", "uuid": "u-chat", "id": "browser_source", "settings": {"url": "http://localhost:4321/chat"}},
                {"name": "fondo.mp4", "uuid": "u-bg", "id": "ffmpeg_source", "volume": 0.0,
                 "settings": {"local_file": "/x/fondo.mp4", "looping": true}},
                {"name": "Pantalla", "uuid": "s-pantalla", "id": "scene", "canvas_uuid": MAIN_CANVAS, "settings": {"items": [
                    item("Pantalla", "u-screen", serde_json::json!({"bounds_type": 2, "bounds": {"x": 1920.0, "y": 1080.0}})),
                    item("Mic", "u-mic", serde_json::json!({})),
                    item("Chat", "u-chat", serde_json::json!({"visible": false})),
                    item("Cam", "u-cam", serde_json::json!({
                        "pos": {"x": 1461.0, "y": 470.5}, "scale": {"x": 0.281879186630249, "y": 0.28208744525909424},
                        "crop_left": 740, "crop_right": 1472}))
                ]}},
                {"name": "Countdown", "uuid": "s-cd", "id": "scene", "settings": {"items": [
                    item("fondo.mp4", "u-bg", serde_json::json!({})),
                    item("Countdown Timer", "u-cd", serde_json::json!({
                        "pos": {"x": -661.0, "y": 413.0}, "scale": {"x": 2.75, "y": 2.75}, "crop_bottom": 512}))
                ]}},
                {"name": "Escena vertical", "uuid": "s-v", "id": "scene", "canvas_uuid": "vvvv", "settings": {"items": []}}
            ]
        });
        write(&dir, "basic/scenes/Directo.json", &collection.to_string());
        dir
    }

    #[test]
    fn imports_a_full_obs_setup() {
        let dir = fixture();
        let result = import(&dir, &Config::default(), &Fake).unwrap();
        let c = &result.config;

        assert_eq!((c.video.width, c.video.height, c.video.fps), (1920, 1080, 30));
        assert_eq!(c.output.encoder, EncoderKind::H264Hardware);
        assert_eq!((c.output.video_bitrate_kbps, c.output.audio_bitrate_kbps), (6000, 160));
        assert_eq!(c.output.record_dir, "/Users/test/Movies");
        assert_eq!(c.output.max_reconnect_attempts, 100);

        // Los destinos rellenan los huecos de cada plataforma; el resto se añaden.
        let dest = |p: Platform| c.destinations.iter().find(|d| d.platform == p && d.enabled).unwrap();
        assert_eq!(dest(Platform::Twitch).server, Platform::Twitch.default_server());
        assert_eq!(dest(Platform::Twitch).key, "live_twitch_key");
        assert_eq!(dest(Platform::YouTube).key, "yt-key");
        assert_eq!(dest(Platform::Kick).server, Platform::Kick.default_server(), "se completa la app RTMP");
        assert_eq!(dest(Platform::X).server, "rtmp://fr.pscp.tv:80/x");
        assert_eq!(dest(Platform::Custom).name, "Mi servidor");
        assert!(!c.destinations.iter().any(|d| d.key == "no"), "sólo el perfil activo de Aitum");
        assert_eq!(c.destinations.iter().filter(|d| d.platform == Platform::Twitch).count(), 1);

        // Audio: ganancia de -6 dB sobre volumen 1.
        assert_eq!(c.audio.mic_device.as_deref(), Some("mic-usb"));
        assert_eq!(c.audio.mic_volume, 0.5);

        // Escenas del lienzo principal en el orden de OBS; la activa, la de programa.
        let names: Vec<&str> = c.scenes.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Countdown", "Pantalla"]);
        assert_eq!(c.active_scene().name, "Pantalla");

        let pantalla = &c.scenes[1];
        let kinds: Vec<&str> = pantalla.sources.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(kinds, ["Pantalla", "Chat", "Cam"], "sin audio, en el mismo orden");
        let chat = &pantalla.sources[1];
        let SourceKind::Browser(page) = &chat.kind else { panic!("{:?}", chat.kind) };
        assert_eq!((page.url.as_str(), page.width, page.height), ("http://localhost:4321/chat", 800, 600));
        assert!(!chat.visible, "oculta como en OBS");
        let screen = &pantalla.sources[0];
        assert_eq!(
            screen.kind,
            SourceKind::Display {
                display_id: 7,
                show_cursor: true,
                uuid: Some("00D24A4D-6E2A-4563-8F8E-C9F8EE692AA8".into()),
            }
        );
        assert_eq!(screen.rect(), (0.0, 0.0, 1920.0, 1080.0));
        let cam = &pantalla.sources[2];
        assert_eq!(cam.kind, SourceKind::Camera { device_id: "0xcam".into() });
        assert_eq!(cam.crop, Crop { left: 740.0, top: 0.0, right: 1472.0, bottom: 0.0 });
        assert_eq!(cam.rect(), (1461.0, 471.0, 459.0, 609.0));

        // La cuenta atrás de navegador pasa a ser nativa, centrada donde estaba el texto.
        let fondo = &c.scenes[0].sources[0];
        assert_eq!(fondo.kind, SourceKind::Video { path: "/x/fondo.mp4".into(), looping: true, muted: true });
        assert_eq!(fondo.rect(), (0.0, 0.0, 1920.0, 1080.0));
        let countdown = &c.scenes[0].sources[1];
        let SourceKind::Countdown(cd) = &countdown.kind else { panic!("{:?}", countdown.kind) };
        assert_eq!(cd.duration_secs, 360);
        assert_eq!(cd.style.size, 179.0);
        assert_eq!(cd.style.format, CountdownFormat::HoursMinutesSeconds);
        assert!(!cd.style.background);
        let (cx, cy) = (countdown.x + countdown.w / 2.0, countdown.y + countdown.h / 2.0);
        assert!((cx - 439.0).abs() <= 1.0 && (cy - 538.0).abs() <= 1.0, "centro ({cx}, {cy})");

        let notes = result.notes.join("\n");
        for expected in ["Chat", "Limitador", "Escena vertical", "29.97", "fragmented_mov"] {
            assert!(notes.contains(expected), "falta «{expected}» en las notas:\n{notes}");
        }
        std::fs::remove_dir_all(dir).ok();
    }

    /// Como guarda OBS para Windows la segunda pantalla de `Fake`.
    const WINDOWS_MONITOR: &str = r"\\?\DISPLAY#GSM5B09#5&2c0ab0c5&0&UID4353#{e6f07b5f-ee97-4a90-b076-33f57bf4eaa7}";

    /// Instalación de OBS para Windows: otros tipos de fuente y rutas escapadas.
    fn windows_fixture() -> PathBuf {
        let dir = std::env::temp_dir().join(format!("kebilive-obs-{}", new_id()));
        write(&dir, "user.ini", "[Basic]\nProfileDir=Perfil\nSceneCollectionFile=Escenas.json\n");
        write(
            &dir,
            "basic/profiles/Perfil/basic.ini",
            "\u{feff}[General]\nName=Perfil\n\n[Output]\nMode=Simple\n\n[SimpleOutput]\nFilePath=C:\\\\Users\\\\test\\\\Videos\n\
             RecFormat2=hybrid_mp4\nVBitrate=10000\nABitrate=160\nStreamEncoder=nvenc\n\n\
             [Video]\nBaseCX=1920\nBaseCY=1080\nOutputCX=1920\nOutputCY=1080\nFPSType=0\nFPSCommon=60\n",
        );
        let boxed = serde_json::json!({"bounds_type": 2, "bounds": {"x": 1920.0, "y": 1080.0}});
        let collection = serde_json::json!({
            "current_scene": "Escena",
            "scene_order": [{"name": "Escena"}],
            "DesktopAudioDevice1": {"name": "Audio del escritorio", "id": "wasapi_output_capture", "volume": 1.0,
                                    "settings": {"device_id": "default"}},
            "AuxAudioDevice1": {"name": "Mic/Aux", "id": "wasapi_input_capture", "volume": 0.8, "settings": {"device_id": "mic-usb"}},
            "sources": [
                {"name": "Pantalla", "uuid": "u-screen", "id": "monitor_capture",
                 "settings": {"monitor_id": WINDOWS_MONITOR, "capture_cursor": false}},
                {"name": "Juego", "uuid": "u-game", "id": "game_capture",
                 "settings": {"capture_mode": "window", "window": "Partida guardada - Juego:UnityWndClass:Juego.exe"}},
                {"name": "Cualquiera", "uuid": "u-any", "id": "game_capture", "settings": {}},
                {"name": "Avatar", "uuid": "u-avatar", "id": "game_capture", "settings": {
                    "capture_mode": "window", "allow_transparency": true, "window": "VSeeFace:UnityWndClass:VSeeFace.exe"}},
                {"name": "VTS", "uuid": "u-vts", "id": "spout_capture", "settings": {"spoutsenders": "VTubeStudioSpout"}},
                {"name": "Notas", "uuid": "u-notes", "id": "window_capture", "settings": {"window": "Documento#3A notas:Notepad:editor.exe"}},
                {"name": "Cerrada", "uuid": "u-closed", "id": "window_capture", "settings": {"window": "Otra:Clase:cerrada.exe"}},
                {"name": "Webcam", "uuid": "u-cam", "id": "dshow_input", "settings": {
                    "video_device_id": "C920:\\\\?\\usb#22vid_046d&pid_082d&mi_00#227&38c4&0&0000#22{65e8773d-8f56-11d0-a3b9-00a0c9223196}\\global",
                    "res_type": 1, "resolution": "1280x720"}},
                {"name": "Móvil", "uuid": "u-phone", "id": "dshow_input", "settings": {"video_device_id": "Iriun Webcam:"}},
                {"name": "Rótulo", "uuid": "u-text", "id": "text_gdiplus_v3", "settings": {
                    "text": "Hola", "font": {"face": "Arial", "size": 64}, "color": 255, "opacity": 50,
                    "extents": true, "extents_cx": 400, "extents_cy": 100}},
                {"name": "Música", "uuid": "u-music", "id": "wasapi_process_output_capture", "volume": 0.5, "muted": true,
                    "settings": {"window": "Spotify Premium:Chrome_WidgetWin_1:Spotify.exe"}},
                {"name": "Sin elegir", "uuid": "u-noapp", "id": "wasapi_process_output_capture", "settings": {}},
                {"name": "Escena", "uuid": "s-1", "id": "scene", "settings": {"items": [
                    item("Música", "u-music", serde_json::json!({})),
                    item("Sin elegir", "u-noapp", serde_json::json!({})),
                    item("Pantalla", "u-screen", boxed),
                    item("Juego", "u-game", serde_json::json!({})),
                    item("Cualquiera", "u-any", serde_json::json!({})),
                    item("Avatar", "u-avatar", serde_json::json!({})),
                    item("VTS", "u-vts", serde_json::json!({})),
                    item("Notas", "u-notes", serde_json::json!({})),
                    item("Cerrada", "u-closed", serde_json::json!({})),
                    item("Webcam", "u-cam", serde_json::json!({})),
                    item("Móvil", "u-phone", serde_json::json!({})),
                    item("Rótulo", "u-text", serde_json::json!({}))
                ]}}
            ]
        });
        write(&dir, "basic/scenes/Escenas.json", &collection.to_string());
        dir
    }

    #[test]
    fn imports_an_obs_for_windows_setup() {
        let dir = windows_fixture();
        let result = import(&dir, &Config::default(), &Fake).unwrap();
        let c = &result.config;
        let notes = result.notes.join("\n");

        assert_eq!(c.output.encoder, EncoderKind::H264Hardware, "NVENC es H.264 por hardware");
        assert_eq!(c.output.record_dir, r"C:\Users\test\Videos", "sin las barras dobladas del .ini");
        assert_eq!(c.video.fps, 60);
        assert!(!notes.contains("hybrid_mp4") && !notes.contains("nvenc"), "{notes}");

        // Los canales de audio globales, con los dispositivos de WASAPI.
        assert_eq!((c.audio.mic_device.as_deref(), c.audio.mic_volume), (Some("mic-usb"), 0.8));
        assert!(c.audio.system_enabled);
        // El audio de una aplicación, como canal del mezclador con su volumen.
        let apps: Vec<_> = c.audio.apps.iter().map(|a| (a.app.as_str(), a.volume, a.muted)).collect();
        assert_eq!(apps, [("Spotify", 0.5, true)]);
        assert!(notes.contains("El audio de Spotify") && notes.contains("ya va incluido"), "{notes}");
        assert!(notes.contains("«Sin elegir» (audio de una aplicación sin elegir)"), "{notes}");
        assert_eq!(obs_window_app("Documento#3A notas:Notepad:editor.EXE").as_deref(), Some("editor"));
        assert_eq!(obs_window_app("Juego:Unity:juego").as_deref(), Some("juego"));
        assert_eq!(obs_window_app("Título:Clase:"), None);

        let sources = &c.scenes[0].sources;
        let names: Vec<&str> = sources.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["Pantalla", "Juego", "Avatar", "VTS", "Notas", "Cerrada", "Webcam", "Móvil", "Rótulo"]);

        // La pantalla, por la ruta de su monitor.
        let uuid = Some("00D24A4D-6E2A-4563-8F8E-C9F8EE692AA8".to_string());
        assert_eq!(sources[0].kind, SourceKind::Display { display_id: 7, show_cursor: false, uuid });
        assert_eq!(sources[0].rect(), (0.0, 0.0, 1920.0, 1080.0));

        // Las ventanas, por ejecutable y título: la que está abierta ahora, con su tamaño.
        assert_eq!(sources[1].kind, SourceKind::Window { window_id: 4242, title: "Partida guardada - Juego".into(), show_cursor: true, borderless: false });
        assert_eq!(sources[1].rect(), (0.0, 0.0, 1600.0, 900.0));
        assert_eq!(sources[4].kind, SourceKind::Window { window_id: 4242, title: "Documento: notas".into(), show_cursor: true, borderless: false });
        assert_eq!(sources[5].kind, SourceKind::Window { window_id: 0, title: "Otra".into(), show_cursor: true, borderless: false });

        // El avatar con transparencia y el complemento Spout2, como fuentes Spout2.
        assert_eq!(sources[2].kind, SourceKind::Spout(crate::config::SpoutSource::default()));
        let SourceKind::Spout(vts) = &sources[3].kind else { panic!("{:?}", sources[3].kind) };
        assert_eq!(vts.sender, "VTubeStudioSpout");

        // Las cámaras: la misma ruta con otra categoría, o el nombre si es virtual.
        let SourceKind::Camera { device_id } = &sources[6].kind else { panic!("{:?}", sources[6].kind) };
        assert!(device_id.starts_with(r"\\?\usb#vid_046d&pid_082d") && device_id.contains("e5323777"), "{device_id}");
        assert_eq!(sources[6].rect(), (0.0, 0.0, 1280.0, 720.0));
        let SourceKind::Camera { device_id } = &sources[7].kind else { panic!("{:?}", sources[7].kind) };
        assert!(device_id.starts_with(r"\\?\root#image"), "{device_id}");

        assert_eq!(sources[8].kind, SourceKind::Text { text: "Hola".into(), size: 64.0, rgb: 0xFF0000 });
        assert_eq!((sources[8].opacity, sources[8].rect()), (0.5, (0.0, 0.0, 400.0, 100.0)));

        for expected in ["Cualquiera", "cerrada.exe", "captura de juego pasa a ser", "Arial", "pasa a ser una fuente Spout2"] {
            assert!(notes.contains(expected), "falta «{expected}» en las notas:\n{notes}");
        }
        assert!(!notes.contains("Webcam") && !notes.contains("Móvil") && !notes.contains("«Pantalla»"), "{notes}");
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn keeps_existing_keys_and_adds_new_destinations() {
        let dir = fixture();
        let mut base = Config::default();
        let twitch = base.destinations.iter_mut().find(|d| d.platform == Platform::Twitch).unwrap();
        twitch.key = "otra".into();
        let result = import(&dir, &base, &Fake).unwrap();
        let keys: Vec<&str> = result
            .config
            .destinations
            .iter()
            .filter(|d| d.platform == Platform::Twitch)
            .map(|d| d.key.as_str())
            .collect();
        assert_eq!(keys, ["otra", "live_twitch_key"]);
        // Importar dos veces no duplica destinos.
        let again = import(&dir, &result.config, &Fake).unwrap();
        assert_eq!(again.config.destinations.len(), result.config.destinations.len());
        std::fs::remove_dir_all(dir).ok();
    }

    #[test]
    fn item_rect_follows_alignment_and_bounds() {
        let base = Item::parse(&serde_json::json!({}));
        let centered = Item { align: 0, pos: (960.0, 540.0), scale: (0.5, 0.5), ..base.clone() };
        assert_eq!(centered.rect((1920.0, 1080.0)), (480.0, 270.0, 960.0, 540.0));
        let bottom_right = Item { align: ALIGN_RIGHT | ALIGN_BOTTOM, pos: (1920.0, 1080.0), ..base.clone() };
        assert_eq!(bottom_right.rect((400.0, 200.0)), (1520.0, 880.0, 400.0, 200.0));
        // Encajar dentro de una caja alineada a la izquierda: el contenido pega al borde.
        let fit_left = Item { bounds_type: 2, bounds_align: ALIGN_LEFT, bounds: (1000.0, 1000.0), ..base.clone() };
        assert_eq!(fit_left.rect((2000.0, 1000.0)), (0.0, 250.0, 1000.0, 500.0));
        let to_width = Item { bounds_type: 4, bounds_align: ALIGN_TOP, bounds: (960.0, 960.0), ..base };
        assert_eq!(to_width.rect((1920.0, 1080.0)), (0.0, 0.0, 960.0, 540.0));
    }

    #[test]
    fn parses_helpers() {
        assert_eq!(obs_color(&serde_json::json!(4278190335u32)), Some((0xFF0000, 1.0)));
        assert_eq!(hex_color("fff"), Some(0xFFFFFF));
        assert_eq!(percent_decode("Bebas%20Neue+x"), "Bebas Neue x");
        assert_eq!(parse_size("AVCaptureSessionPreset1280x720"), Some((1280.0, 720.0)));
        let format = decode_base64("Mzg0MHgyMTYwIDI5Ljk3MC0yOS45NzAgMiA4NzU3MDQ0Mzg=").unwrap();
        assert_eq!(parse_size(&String::from_utf8(format).unwrap()), Some((3840.0, 2160.0)));
        assert_eq!(platform_for("Salida de X (Twitter)", "rtmp://fr.pscp.tv:80/x"), Platform::X);
        assert_eq!(platform_for("", "rtmp://lhr03.contribute.live-video.net/app"), Platform::Twitch);
        assert_eq!(platform_for("", "rtmps://fa723fc1b171.global-contribute.live-video.net"), Platform::Kick);
        assert_eq!(platform_for("Facebook Live", "rtmps://live-api-s.facebook.com:443/rtmp/"), Platform::Facebook);
        assert_eq!(platform_for("", "rtmps://live-api-s.facebook.com:443/rtmp/"), Platform::Facebook);
        let ini = Ini::parse("\u{feff}[A]\nk = v\n;c\n[B]\nn=2\nempty=\n");
        assert_eq!((ini.get("A", "k"), ini.num("B", "n"), ini.get("B", "empty")), (Some("v"), Some(2.0), None));
    }

    #[test]
    fn parses_what_obs_for_windows_saves() {
        assert_eq!(unescape(r"C:\\Users\\new\\x"), r"C:\Users\new\x");
        assert_eq!(unescape(r"a\nb\tc\"), "a\nb\\tc\\");
        assert_eq!(obs_window("Juego#3A nivel #221:Clase:juego.exe"), ("Juego: nivel #1".into(), "juego.exe".into()));
        assert_eq!(obs_window(""), (String::new(), String::new()));
        assert_eq!(obs_device(r"Cam#3A HD:\\?\usb#22vid#22{x}\global"), ("Cam: HD".into(), r"\\?\usb#vid#{x}\global".into()));

        for (id, kind) in [
            ("nvenc", Some(EncoderKind::H264Hardware)),
            ("obs_nvenc_hevc_tex", Some(EncoderKind::HevcHardware)),
            ("h264_texture_amf", Some(EncoderKind::H264Hardware)),
            ("obs_qsv11_v2", Some(EncoderKind::H264Hardware)),
            ("obs_x264", Some(EncoderKind::H264Software)),
            ("obs_nvenc_av1_tex", None),
        ] {
            assert_eq!(encoder_kind(id), kind, "{id}");
        }

        // La ventana: mismo ejecutable y título; si el título cambió, otra del mismo ejecutable.
        let open = [("Uno", "editor"), ("Dos", "Juego"), ("Tres", "juego")];
        let pick = |title, app| best_window(open.iter().copied(), title, app);
        assert_eq!(pick("Tres", "juego.exe"), Some(2));
        assert_eq!(pick("Ya no se llama así", "JUEGO.EXE"), Some(1));
        assert_eq!(pick("Uno", ""), Some(0));
        assert_eq!((pick("Uno", "otro.exe"), pick("Nada", "")), (None, None));

        let cameras = [(r"\\?\USB#VID_1#{aaa}\global".to_string(), "Cam".to_string()), ("virtual".into(), "OBS Virtual Camera".into())];
        assert_eq!(match_camera(&cameras, "Renombrada", r"\\?\usb#vid_1#{bbb}\global").as_deref(), Some(r"\\?\USB#VID_1#{aaa}\global"));
        assert_eq!(match_camera(&cameras, "OBS Virtual Camera", "").as_deref(), Some("virtual"));
        assert_eq!(match_camera(&cameras, "Otra", r"\\?\usb#vid_2#{bbb}\global"), None);
    }
}
