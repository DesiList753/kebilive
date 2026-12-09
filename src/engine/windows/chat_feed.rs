//! Fuente «Chat»: los últimos mensajes en columna; los nuevos entran por abajo.
//!
//! Como en macOS (`engine/compositor/chat_feed.rs`): cada mensaje se dibuja
//! una sola vez, fuera del hilo de composición, y los que caben se juntan en
//! una imagen. Quieta es una capa más; cuando llegan mensajes, la GPU sólo
//! desplaza esa imagen. Por muy rápido que vaya el chat, se prepara como mucho
//! una imagen por `STEP`: los que llegan mientras tanto entran juntos.

use super::cards::{LEAD, add_lines, chat_lines, contained, decode, font, rich_text};
use super::{Content, FULL_REGION, Layer};
use crate::config::{ChatBackground, ChatFeed, ChatHighlight, ChatMessage, Platform, Source};
use crate::i18n::{is_english, tr};
use image::RgbaImage;
use platform::d3d::{Device, Texture};
use platform::text::{self, Bitmap, Card, Fill};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, TryRecvError, sync_channel};
use std::time::{Duration, Instant};

/// Lo que tardan en entrar los mensajes nuevos.
const SLIDE: Duration = Duration::from_millis(250);

/// Lo mínimo entre una tanda de mensajes y la siguiente.
const STEP: Duration = Duration::from_millis(500);
/// Lo que se añade si la tanda cambió la columna entera (menos, en proporción):
/// con un chat muy rápido, da tiempo a leer y no se dibuja lo que nadie ve.
const READ: Duration = Duration::from_millis(1000);

/// Una fuente «Chat» en un lienzo.
pub struct Feed {
    style: ChatFeed,
    /// Tamaño de la columna de mensajes.
    size: (u32, u32),
    /// Los mensajes han cambiado desde la última columna pedida.
    stale: bool,
    /// Lo han hecho el estilo o el tamaño, o se ha borrado un mensaje a la vista: no espera.
    urgent: bool,
    job: Option<Receiver<Column>>,
    column: Option<Column>,
    image: Option<Arc<Texture>>,
    /// El panel de fondo ya dibujado, con lo que lo describe.
    panel: Option<((u32, u32, u32, u32), Arc<Texture>)>,
    since: Instant,
    /// Falta componer la columna ya quieta.
    moving: bool,
}

/// Mensajes preparados en segundo plano. De arriba abajo, la imagen lleva los que
/// se van, los que se quedan y los que entran.
struct Column {
    style: ChatFeed,
    size: (u32, u32),
    buffer: Option<Bitmap>,
    /// Alto de los que se van y de los que entran, con su separación.
    leaving: f32,
    entering: f32,
    /// Claves de los mensajes que quedan a la vista.
    keys: Vec<u64>,
    /// Son los mensajes de ejemplo.
    sample: bool,
    /// Se preparó con la interfaz en inglés (los de ejemplo van en su idioma).
    english: bool,
    /// Ya dibujados, para la siguiente columna.
    rows: Vec<Row>,
}

impl Column {
    /// ¿Se ha borrado alguno de los mensajes que enseña? Los que sólo han quedado
    /// atrás (más antiguos que los de su plataforma) no cuentan.
    fn lost(&self, messages: &[ChatMessage]) -> bool {
        !self.sample
            && self.rows.iter().map(|row| &row.message).filter(|shown| self.keys.contains(&shown.content.key)).any(|shown| {
                let mut keys = messages.iter().filter(|m| m.platform == shown.platform).map(|m| m.content.key);
                keys.next().is_none_or(|oldest| oldest < shown.content.key && keys.all(|key| key != shown.content.key))
            })
    }
}

struct Row {
    message: ChatMessage,
    image: Option<Arc<Bitmap>>,
}

impl Feed {
    pub fn new(style: &ChatFeed) -> Self {
        Self {
            style: style.clone(),
            size: (0, 0),
            stale: false,
            urgent: false,
            job: None,
            column: None,
            image: None,
            panel: None,
            since: Instant::now(),
            moving: false,
        }
    }

    /// Recoge la columna que se estuviera preparando y pide otra si hace falta.
    /// Devuelve si hay que volver a componer.
    pub fn update(&mut self, device: &Arc<Device>, messages: &Arc<Vec<ChatMessage>>, live: bool, changed: bool) -> bool {
        self.stale |= changed;
        let mut arrived = false;
        match self.job.as_ref().map(Receiver::try_recv) {
            Some(Ok(mut column)) => {
                self.image = column
                    .buffer
                    .take()
                    .and_then(|b| Texture::from_bgra(device, b.width, b.height, &b.bgra, b.width as usize * 4))
                    .map(Arc::new);
                self.column = Some(column);
                self.job = None;
                self.since = Instant::now();
                self.moving = true;
                arrived = true;
            }
            Some(Err(TryRecvError::Disconnected)) => self.job = None,
            Some(Err(TryRecvError::Empty)) | None => {}
        }
        let column = self.column.as_ref();
        self.urgent |= self.stale && (changed || arrived) && column.is_some_and(|c| c.lost(messages));
        // Al cambiar el idioma, los de ejemplo se rehacen aunque no llegue nada.
        self.urgent |= self.job.is_none() && column.is_some_and(|c| c.sample && c.english != is_english());
        let pause = column.map_or(Duration::ZERO, |c| STEP + READ.mul_f32((c.entering / c.size.1.max(1) as f32).min(1.0)));
        let due = self.urgent || (self.stale && self.since.elapsed() >= pause);
        if due && self.job.is_none() && !self.moving && self.size.0 > 0 && self.size.1 > 0 {
            (self.stale, self.urgent) = (false, false);
            self.prepare(messages.clone(), live);
        }
        self.moving
    }

    fn prepare(&mut self, messages: Arc<Vec<ChatMessage>>, live: bool) {
        let (style, size) = (self.style.clone(), self.size);
        let (mut shown, mut rows) = (None, Vec::new());
        if let Some(column) = &mut self.column
            && column.style == style
            && column.size.0 == size.0
        {
            shown = Some((column.keys.clone(), column.sample));
            rows = std::mem::take(&mut column.rows);
        }
        let (tx, rx) = sync_channel(1);
        self.job = Some(rx);
        platform::process::spawn_detached("midulive-chat-feed", move || {
            let _ = tx.send(build(style, size, &messages, live, shown, rows));
        });
    }

    /// Cuánto han entrado los mensajes nuevos: de 0 a 1, frenando al final.
    fn entrance(&self) -> f32 {
        if self.column.as_ref().is_none_or(|c| c.entering <= 0.0) {
            return 1.0;
        }
        let t = (self.since.elapsed().as_secs_f32() / SLIDE.as_secs_f32()).min(1.0);
        1.0 - (1.0 - t).powi(3)
    }

    /// El panel de fondo (redondeado) como textura; se dibuja al cambiar.
    fn panel(&mut self, device: &Arc<Device>, w: f32, h: f32, style: &ChatFeed) -> Option<Arc<Texture>> {
        let key = (w as u32, h as u32, style.bg_rgb, style.bg_radius.to_bits());
        if let Some((known, texture)) = &self.panel
            && *known == key
        {
            return Some(texture.clone());
        }
        let fill = Fill { rect: [0.0, 0.0, w, h], rgb: style.bg_rgb, alpha: 1.0, radius: style.bg_radius };
        let bitmap = text::draw_card(&Card { size: (w, h), fills: vec![fill], ..Card::default() })?;
        let texture = Arc::new(Texture::from_bgra(device, bitmap.width, bitmap.height, &bitmap.bgra, bitmap.width as usize * 4)?);
        self.panel = Some((key, texture.clone()));
        Some(texture)
    }

    /// Añade sus capas. En directo (`live`) nunca pinta los mensajes de ejemplo.
    pub fn draw(&mut self, device: &Arc<Device>, source: &Source, style: &ChatFeed, live: bool, layers: &mut Vec<Layer>) {
        // En píxeles enteros: el texto se ve tan nítido como se dibujó.
        let (mut x, mut y) = (source.x.round(), source.y.round());
        let (mut w, mut h) = (source.w.round(), source.h.round());
        if style.background == ChatBackground::Panel {
            let content = self.panel(device, w, h, style).map_or(Content::Color(style.bg_rgb), Content::Texture);
            layers.push(Layer { content, x, y, w, h, opacity: source.opacity * style.bg_opacity, region: FULL_REGION });
            let pad = (style.size * 0.6).round();
            (x, y, w, h) = (x + pad, y + pad, w - pad * 2.0, h - pad * 2.0);
        }
        let size = (w.clamp(0.0, 8000.0) as u32, h.clamp(0.0, 8000.0) as u32);
        if self.size != size || self.style != *style {
            self.size = size;
            self.style = style.clone();
            self.urgent = true;
        }
        let entered = self.entrance();
        self.moving &= entered < 1.0;
        let (Some(column), Some(image)) = (&self.column, &self.image) else { return };
        if live && column.sample {
            return;
        }
        let (iw, ih) = (image.width() as f32, image.height() as f32);
        let bottom = y + h;
        let top = bottom - ih + column.entering * (1.0 - entered);
        let stay = ih - column.entering;
        // Cada tramo de la imagen con su opacidad.
        let parts = if entered < 1.0 {
            [(0.0, column.leaving, 1.0 - entered), (column.leaving, stay, 1.0), (stay, ih, entered)]
        } else {
            [(column.leaving, ih, 1.0), (0.0, 0.0, 0.0), (0.0, 0.0, 0.0)]
        };
        for (from, to, opacity) in parts {
            // Nada sale de su caja.
            let (from, to) = (from.max(y - top), to.min(bottom - top));
            if to <= from {
                continue;
            }
            layers.push(Layer {
                content: Content::Texture(image.clone()),
                x,
                y: top + from,
                w: iw,
                h: to - from,
                opacity: source.opacity * opacity,
                region: [0.0, from / ih, 1.0, to / ih],
            });
        }
    }
}

/// Junta los últimos mensajes que caben en `size`. `shown` son las claves de la
/// columna anterior (y si eran de ejemplo); sin ella, aparecen sin animación.
fn build(
    style: ChatFeed,
    size: (u32, u32),
    messages: &[ChatMessage],
    live: bool,
    shown: Option<(Vec<u64>, bool)>,
    mut cache: Vec<Row>,
) -> Column {
    let wanted = |message: &&ChatMessage| style.platforms.includes(message.platform);
    let sample = !live && !messages.iter().any(|m| wanted(&m));
    let english = is_english();
    let samples;
    let messages = if sample {
        samples = sample_messages();
        samples.as_slice()
    } else {
        messages
    };
    let shown = shown.filter(|(_, was_sample)| *was_sample == sample).map(|(keys, _)| keys);
    let newest = shown.as_ref().map(|keys| keys.iter().copied().max().unwrap_or(0));
    let (width, limit, gap) = (size.0 as usize, size.1 as usize, style.gap.round() as usize);

    // Del más nuevo al más antiguo: los que caben y, si entra alguno, los que se van.
    let (mut column, mut rows, mut keys) = (Vec::new(), Vec::new(), Vec::new());
    let (mut height, mut entering, mut leaving) = (0, 0, 0);
    let mut full = false;
    let mut logos = Logos::default();
    for message in messages.iter().rev().filter(wanted) {
        let key = message.content.key;
        let was_shown = shown.as_ref().is_some_and(|keys| keys.contains(&key));
        if full && !was_shown {
            continue;
        }
        let row = match cache.iter().position(|row| row.message == *message) {
            Some(i) => cache.swap_remove(i),
            None => {
                let logo = if style.logos { logos.get(message.platform) } else { None };
                let image = message_card(message, &style, width as f32, logo).and_then(|card| text::draw_card(&card));
                Row { message: message.clone(), image: image.map(Arc::new) }
            }
        };
        if let Some(image) = row.image.clone() {
            let h = (image.height as usize).min(limit);
            full |= !keys.is_empty() && height + h > limit;
            if !full {
                height += h + gap;
                entering += if newest.is_some_and(|newest| key > newest) { h + gap } else { 0 };
                keys.push(key);
                column.push((image, h));
            } else if was_shown && entering > 0 {
                leaving += h + gap;
                column.push((image, h));
            }
        }
        rows.push(row);
        if full && entering == 0 {
            break;
        }
    }
    let buffer = stack(&column, width, height + leaving, gap);
    Column { style, size, buffer, leaving: leaving as f32, entering: entering as f32, keys, sample, english, rows }
}

/// Una imagen con las de `rows`, la primera abajo del todo.
fn stack(rows: &[(Arc<Bitmap>, usize)], width: usize, height: usize, gap: usize) -> Option<Bitmap> {
    if width == 0 || height == 0 || width > 16384 || height > 16384 {
        return None;
    }
    let stride = width * 4;
    let mut bgra = vec![0u8; stride * height];
    let mut bottom = height;
    for (image, h) in rows {
        let top = bottom.checked_sub(*h)?;
        let source = image.width as usize * 4;
        let len = source.min(stride);
        for y in 0..*h {
            let row = image.bgra.get(y * source..y * source + len)?;
            let start = (top + y) * stride;
            bgra.get_mut(start..start + len)?.copy_from_slice(row);
        }
        bottom = top.saturating_sub(gap);
    }
    Some(Bitmap { width: width as u32, height: height as u32, bgra })
}

/// Un mensaje: el logo de su plataforma, el nombre y el texto seguido, en líneas
/// de como mucho `width` píxeles.
fn message_card(message: &ChatMessage, style: &ChatFeed, width: f32, logo: Option<Arc<RgbaImage>>) -> Option<Card> {
    let chat = &message.content;
    let size = style.size;
    // Un Super Chat lleva siempre su color.
    let fill = match (chat.background, style.background) {
        (Some(rgb), _) => Some((rgb, 1.0)),
        (None, ChatBackground::Bubbles) => Some((style.bg_rgb, style.bg_opacity)),
        (None, _) => None,
    };
    let (text_rgb, name_rgb) = match chat.background {
        Some(_) => (chat.color, chat.color),
        None => (style.rgb, style.name_rgb.unwrap_or(chat.color)),
    };
    let shadow = if style.shadow && chat.background.is_none() { size * 0.2 } else { 0.0 };
    // Sin fondo, sólo el hueco para que la sombra no se corte.
    let (pad_x, pad_y) = match fill {
        Some(_) => ((size * 0.5).round(), (size * 0.32).round()),
        None => (shadow.ceil(), (shadow * 0.75).ceil()),
    };
    let (regular, bold) = (font(style.font, size, 400, text_rgb), font(style.font, size, 700, name_rgb));
    let name = text::line(chat.name.trim(), &bold);
    let logo_size = (size * 0.9).round();
    let name_x = if logo.is_some() { logo_size + (size * 0.3).round() } else { 0.0 };
    let (name_w, name_h) = name.as_ref().map_or((0.0, 0.0), |name| (name.width.ceil(), name.height.ceil()));
    let lead = name_x + name_w + (size * 0.12).round();

    let (text, emotes) = rich_text(&chat.text, &chat.emotes);
    let inner = (width - pad_x * 2.0).max(size);
    let mut lines = chat_lines(&format!("{LEAD} {text}"), size, inner, lead, |text| text::line(text, &regular));
    let first = lines.first_mut()?;
    first.height = first.height.max(name_h).max(if logo.is_some() { logo_size } else { 0.0 });
    let first = first.height;
    let w = (lines.iter().map(|line| line.width).fold(0.0, f32::max) + pad_x * 2.0).min(width).ceil();
    let h = (lines.iter().map(|line| line.height).sum::<f32>() + pad_y * 2.0).ceil();

    let fills = fill.map(|(rgb, alpha)| Fill { rect: [0.0, 0.0, w, h], rgb, alpha, radius: style.bg_radius });
    let mut card = Card { size: (w, h), fills: fills.into_iter().collect(), shadow, ..Card::default() };
    // Centrados en la primera línea.
    let at = |x: f32, height: f32| (pad_x + x, pad_y + ((first - height) / 2.0).round());
    if let Some(logo) = logo {
        card.images.extend(contained(&logo, at(0.0, logo_size), logo_size));
    }
    card.texts.extend(name.map(|name| (name, at(name_x, name_h))));
    add_lines(&mut card, lines, emotes, pad_x, pad_y);
    Some(card)
}

/// Los logos ya descodificados.
#[derive(Default)]
struct Logos(Vec<(Platform, Option<Arc<RgbaImage>>)>);

impl Logos {
    fn get(&mut self, platform: Platform) -> Option<Arc<RgbaImage>> {
        if let Some((_, logo)) = self.0.iter().find(|(p, _)| *p == platform) {
            return logo.clone();
        }
        let file: &[u8] = match platform {
            Platform::Twitch => include_bytes!("../../../resources/platforms/twitch.png"),
            Platform::YouTube => include_bytes!("../../../resources/platforms/youtube.png"),
            _ => return None,
        };
        let logo = decode(file).map(Arc::new);
        self.0.push((platform, logo.clone()));
        logo
    }
}

/// Lo que se ve al colocar la fuente y elegir su estilo si el chat está vacío,
/// en el idioma de la interfaz. Nunca sale en el directo ni en la grabación.
fn sample_messages() -> Vec<ChatMessage> {
    [
        (Platform::Twitch, "ana_dev", 0xFF8FB1, tr("¡Hola a todos! 👋", "Hi everyone! 👋")),
        (Platform::YouTube, "@carlos", 0x7FB2FF, tr("¿Qué toca hoy?", "What's on today?")),
        (Platform::Twitch, "lucia", 0x6FE3C1, tr("Qué ganas de empezar 🔥", "Can't wait to get started 🔥")),
        (
            Platform::YouTube,
            "@pablo",
            0xFFC46B,
            tr("Se ve y se oye perfecto, gracias por el directo", "Looks and sounds perfect, thanks for the stream"),
        ),
        (Platform::Twitch, "marta", 0xC4A1FF, tr("Saludos desde Barcelona", "Greetings from Barcelona")),
        (
            Platform::YouTube,
            tr("@ejemplo", "@example"),
            0xFF9D7A,
            tr(
                "Así se verá tu chat. Estos mensajes no salen en el directo.",
                "This is how your chat will look. These messages never go out on stream.",
            ),
        ),
    ]
    .into_iter()
    .zip(1..)
    .map(|((platform, name, color, text), key)| ChatMessage {
        platform,
        content: ChatHighlight { key, name: name.into(), color, text: text.into(), ..Default::default() },
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn message(key: u64, platform: Platform, text: &str) -> ChatMessage {
        ChatMessage { platform, content: ChatHighlight { key, name: format!("user{key}"), color: 0x7FB2FF, text: text.into(), ..Default::default() } }
    }

    fn twitch(keys: std::ops::Range<u64>) -> Vec<ChatMessage> {
        keys.map(|key| message(key, Platform::Twitch, "Hola, ¿qué tal?")).collect()
    }

    fn next(previous: Option<Column>, style: &ChatFeed, messages: &[ChatMessage], live: bool) -> Column {
        let (shown, rows) = previous.map_or((None, Vec::new()), |c| (Some((c.keys, c.sample)), c.rows));
        build(style.clone(), (400, 300), messages, live, shown, rows)
    }

    #[test]
    fn new_messages_enter_and_old_ones_leave() {
        let style = ChatFeed::default();
        let first = next(None, &style, &twitch(1..4), true);
        assert_eq!(first.keys, [3, 2, 1]);
        assert_eq!((first.entering, first.leaving), (0.0, 0.0), "la primera columna aparece sin animación");
        let buffer = first.buffer.as_ref().expect("imagen");
        assert_eq!(buffer.width, 400);
        assert!(buffer.bgra.chunks_exact(4).any(|p| p[3] == 255), "hay texto dibujado");

        // Llegan tantos que los de antes ya no caben: entran unos y se van otros.
        let second = next(Some(first), &style, &twitch(1..12), true);
        assert!(second.entering > 0.0 && second.leaving > 0.0, "{} {}", second.entering, second.leaving);
        assert_eq!(second.keys.first(), Some(&11));
        assert!(!second.keys.contains(&1));
    }

    #[test]
    fn samples_never_go_live() {
        let style = ChatFeed::default();
        let editing = next(None, &style, &[], false);
        assert!(editing.sample && editing.buffer.is_some(), "sin mensajes, los de ejemplo");
        let live = next(None, &style, &[], true);
        assert!(!live.sample && live.buffer.is_none(), "en directo, nada");
    }

    #[test]
    fn deleted_messages_count_as_lost() {
        let style = ChatFeed::default();
        let column = next(None, &style, &twitch(1..4), true);
        assert!(!column.lost(&twitch(1..6)), "llegar más no es perder");
        let mut deleted = twitch(1..4);
        deleted.remove(1);
        assert!(column.lost(&deleted));
    }
}
