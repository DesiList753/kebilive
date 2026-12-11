//! Tarjetas del chat y de las alertas, con el texto de DirectWrite y el origen
//! arriba a la izquierda.

use crate::config::{ChatHighlight, ChatOverlayStyle, CountdownFont, TwitchAlert, TwitchAlertEvent, TwitchAlertStyle};
use image::RgbaImage;
use platform::text::{self, Card, Fill, Line, Picture, Style};
use std::time::Duration;

/// Lo que tarda en entrar el mensaje del chat.
pub(super) const CHAT_ENTRANCE: Duration = Duration::from_millis(700);
/// Lo que tarda en irse.
pub(super) const CHAT_EXIT: Duration = Duration::from_millis(300);

/// Dónde está el mensaje del chat mientras entra o sale.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct ChatPose {
    /// Cuánto le falta por subir: de 1 (abajo del todo) a 0 (en su sitio).
    pub drop: f32,
    pub opacity: f32,
}

fn ease(t: f32) -> f32 {
    let t = t.clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

impl ChatPose {
    pub const RESTED: Self = Self { drop: 0.0, opacity: 1.0 };

    /// Sube como un muelle sin rebote (arranca y frena poco a poco) y aparece del
    /// todo en el primer tercio, para que se vea subir.
    pub fn entering(elapsed: Duration) -> Self {
        const STIFFNESS: f32 = 8.0;
        let t = elapsed.as_secs_f32() / CHAT_ENTRANCE.as_secs_f32();
        if t >= 1.0 {
            return Self::RESTED;
        }
        let spring = |t: f32| (1.0 + STIFFNESS * t) * (-STIFFNESS * t).exp();
        Self { drop: (spring(t) - spring(1.0)) / (1.0 - spring(1.0)), opacity: ease(t * 3.0) }
    }

    /// Baja y se desvanece desde donde estuviera; `None` cuando ya se ha ido.
    pub fn leaving(self, elapsed: Duration) -> Option<Self> {
        let t = elapsed.as_secs_f32() / CHAT_EXIT.as_secs_f32();
        (t < 1.0).then(|| Self { drop: self.drop + (1.0 - self.drop) * t * t, opacity: self.opacity * (1.0 - ease(t)) })
    }
}

/// Fondo de la tarjeta del chat (y color de la inicial del autor).
const CHAT_BACKGROUND: u32 = 0x101116;
/// Radio de la tarjeta del chat, en proporción al tamaño de letra.
pub(super) const CHAT_RADIUS: f32 = 0.55;

/// Ocupa en el texto el sitio de un emoji con imagen.
const EMOTE: char = '\u{FFFC}';
/// Al principio del texto, deja un hueco para lo que vaya delante.
pub(super) const LEAD: char = '\u{FFFB}';

/// Letra del sistema con el aspecto elegido.
pub(super) fn font(family: CountdownFont, size: f32, weight: u16, rgb: u32) -> Style {
    let family = match family {
        CountdownFont::System => text::Family::System,
        CountdownFont::Rounded => text::Family::Rounded,
        CountdownFont::Serif => text::Family::Serif,
        CountdownFont::Mono => text::Family::Mono,
    };
    Style { size, rgb, family, weight, tabular: false }
}

pub(super) fn decode(bytes: &[u8]) -> Option<RgbaImage> {
    if bytes.is_empty() {
        return None;
    }
    image::load_from_memory(bytes).ok().map(|image| image.to_rgba8())
}

/// `image` a `w`×`h` píxeles, lista para una tarjeta (BGRA premultiplicado).
fn scaled(image: &RgbaImage, w: u32, h: u32) -> Option<text::Image> {
    let (w, h) = (w.max(1), h.max(1));
    let resized;
    let image = if image.dimensions() == (w, h) {
        image
    } else {
        resized = image::imageops::resize(image, w, h, image::imageops::FilterType::CatmullRom);
        &resized
    };
    let mut bgra = Vec::with_capacity(image.as_raw().len());
    for pixel in image.pixels() {
        let [r, g, b, a] = pixel.0;
        let premultiply = |c: u8| ((u16::from(c) * u16::from(a) + 127) / 255) as u8;
        bgra.extend_from_slice(&[premultiply(b), premultiply(g), premultiply(r), a]);
    }
    text::Image::from_bgra(w, h, bgra)
}

/// `image` entera y centrada en el cuadrado de lado `side` con esquina en `at`.
pub(super) fn contained(image: &RgbaImage, at: (f32, f32), side: f32) -> Option<Picture> {
    let (iw, ih) = (image.width().max(1) as f32, image.height().max(1) as f32);
    let scale = (side / iw).min(side / ih);
    let (w, h) = ((iw * scale).round().max(1.0), (ih * scale).round().max(1.0));
    let at = (at.0 + ((side - w) / 2.0).round(), at.1 + ((side - h) / 2.0).round());
    Some(Picture { image: scaled(image, w as u32, h as u32)?, at, radius: 0.0 })
}

/// Reparte `text` en líneas que no superan `max` según `measure`. Las palabras
/// más largas que una línea se parten por caracteres. Busca cada corte por
/// bisección: medir texto es lo que más cuesta.
pub(super) fn wrap_lines(text: &str, max: f32, mut measure: impl FnMut(&str) -> f32) -> Vec<String> {
    // El mayor `n` de `1..=len` con el que cabe `text(n)`; 0 si no cabe ninguno.
    let mut longest = |len: usize, text: &dyn Fn(usize) -> String| {
        let (mut lo, mut hi, mut mid) = (0, len, len);
        while lo < hi {
            if measure(&text(mid)) <= max { lo = mid } else { hi = mid - 1 }
            mid = (lo + hi).div_ceil(2);
        }
        lo
    };
    let mut lines = Vec::new();
    for paragraph in text.lines() {
        let mut words: std::collections::VecDeque<String> = paragraph.split_whitespace().map(String::from).collect();
        while !words.is_empty() {
            let line = |n: usize| words.range(..n).map(String::as_str).collect::<Vec<_>>().join(" ");
            let fit = longest(words.len(), &line);
            if fit > 0 {
                lines.push(line(fit));
                words.drain(..fit);
                continue;
            }
            // No cabe ni una palabra: lo que quepa de ella, y el resto sigue en la siguiente línea.
            let chars: Vec<char> = words.pop_front().unwrap_or_default().chars().collect();
            let fit = longest(chars.len(), &|n| chars[..n].iter().collect()).max(1);
            lines.push(chars.iter().take(fit).collect());
            if fit < chars.len() {
                words.push_front(chars[fit..].iter().collect());
            }
        }
    }
    lines
}

/// Inicial del autor para su círculo: la primera letra o cifra del nombre (sin
/// la @ de YouTube), en mayúscula.
fn chat_initial(name: &str) -> Option<String> {
    let name = name.trim();
    let first = name.chars().find(|c| c.is_alphanumeric()).or_else(|| name.chars().next())?;
    Some(first.to_uppercase().collect())
}

/// El texto del mensaje con `EMOTE` en lugar de cada emoji con imagen, y esas
/// imágenes en orden. Las que no se pueden leer se quedan como texto; las que aún
/// no han llegado (sin bytes), como un hueco.
pub(super) fn rich_text(
    message: &str,
    emotes: &[(std::ops::Range<usize>, std::sync::Arc<[u8]>)],
) -> (String, Vec<Option<RgbaImage>>) {
    let (mut text, mut images, mut at) = (String::new(), Vec::new(), 0);
    let plain = |part: &str| part.replace([EMOTE, LEAD], "");
    for (range, bytes) in emotes {
        let (Some(before), true) = (message.get(at..range.start), message.is_char_boundary(range.end)) else { continue };
        let image = decode(bytes);
        if image.is_none() && !bytes.is_empty() {
            continue;
        }
        text.push_str(&plain(before));
        text.push(EMOTE);
        images.push(image);
        at = range.end;
    }
    text.push_str(&plain(message.get(at..).unwrap_or_default()));
    (text, images)
}

fn emote_size(size: f32) -> f32 {
    (size * 1.35).round()
}

/// Línea del mensaje: textos y emojis (`None`), cada uno con su x.
pub(super) struct ChatCardLine {
    parts: Vec<(f32, Option<Line>)>,
    pub width: f32,
    pub height: f32,
    /// Lado de sus emojis.
    emote: f32,
}

/// Reparte el texto de un mensaje (ver `rich_text`) en líneas de como mucho
/// `max` píxeles, con sus textos (los crea `block`, a tamaño `size`) y emojis
/// colocados. Si empieza por `LEAD`, deja ahí un hueco de ancho `lead`.
pub(super) fn chat_lines(text: &str, size: f32, max: f32, lead: f32, block: impl Fn(&str) -> Option<Line>) -> Vec<ChatCardLine> {
    let (emote, space) = (emote_size(size), (size * 0.28).round());
    // Reparte una línea en textos y emojis (`None`), cada uno con su x; y su ancho.
    let place = |line: &str| {
        let (line, mut x) = line.strip_prefix(LEAD).map_or((line, 0.0), |rest| (rest, lead));
        let mut parts = Vec::new();
        for (i, part) in line.split(EMOTE).enumerate() {
            if i > 0 {
                parts.push((x, None));
                x += emote;
            }
            let word = part.trim();
            if part.starts_with(' ') {
                x += space;
            }
            if let Some(block) = block(word) {
                let width = block.width;
                parts.push((x, Some(block)));
                x += width;
                if part.ends_with(' ') {
                    x += space;
                }
            }
        }
        (parts, x)
    };
    wrap_lines(text, max, |line| place(line).1)
        .iter()
        .map(|line| {
            let (parts, width) = place(line);
            let height = parts.iter().map(|(_, part): &(f32, Option<Line>)| part.as_ref().map_or(emote, |b| b.height.ceil()));
            ChatCardLine { width: width.ceil(), height: height.fold(0.0, f32::max), parts, emote }
        })
        .filter(|line| line.width > 0.0)
        .collect()
}

/// Pone en `card` las líneas de un mensaje, con sus emojis en orden, desde `top` hacia abajo.
pub(super) fn add_lines(card: &mut Card, lines: Vec<ChatCardLine>, emotes: Vec<Option<RgbaImage>>, left: f32, mut top: f32) {
    let mut emotes = emotes.into_iter();
    for line in lines {
        for (x, part) in line.parts {
            let height = part.as_ref().map_or(line.emote, |block| block.height.ceil());
            let at = (left + x, top + ((line.height - height) / 2.0).round());
            match part {
                Some(block) => card.texts.push((block, at)),
                None => card.images.extend(emotes.next().flatten().and_then(|image| contained(&image, at, line.emote))),
            }
        }
        top += line.height;
    }
}

fn whole(size: (f32, f32), rgb: u32, alpha: f32, radius: f32) -> Fill {
    Fill { rect: [0.0, 0.0, size.0, size.1], rgb, alpha, radius }
}

fn dims(line: &Line) -> (f32, f32) {
    (line.width.ceil(), line.height.ceil())
}

/// El círculo del autor en (`x`, `top`): su foto o, sin ella, su inicial sobre su color.
fn add_author(card: &mut Card, name: &str, avatar: Option<&[u8]>, color: u32, at: (f32, f32), side: f32, initial: &Style) {
    card.fills.push(Fill { rect: [at.0, at.1, side, side], rgb: color, alpha: 1.0, radius: side / 2.0 });
    let photo = avatar.and_then(decode).and_then(|image| scaled(&image, side as u32, side as u32));
    if let Some(image) = photo {
        card.images.push(Picture { image, at, radius: side / 2.0 });
    } else if let Some(letter) = chat_initial(name).and_then(|c| text::line(&c, initial)) {
        let (lw, lh) = dims(&letter);
        card.texts.push((letter, (at.0 + ((side - lw) / 2.0).round(), at.1 + ((side - lh) / 2.0).round())));
    }
}

/// Tarjeta del mensaje destacado: cabecera con la foto del autor (o un círculo
/// de su color con su inicial) y su nombre, y debajo el texto partido en líneas
/// de como mucho `max_width` píxeles, todo sobre una caja redondeada oscura.
pub(super) fn chat_card(chat: &ChatHighlight, style: &ChatOverlayStyle, max_width: f32) -> Option<Card> {
    let size = style.size.clamp(8.0, 400.0);
    let (pad_x, pad_y) = ((size * 0.7).round(), (size * 0.6).round());
    let avatar = (size * 1.2).round();
    // Entre el círculo y el nombre, y entre la cabecera y el mensaje.
    let (beside, below) = ((size * 0.35).round(), (size * 0.35).round());
    let inner = (max_width - pad_x * 2.0).max(size * 4.0);
    let (background, text_color) = chat.background.map_or((CHAT_BACKGROUND, 0xFFFFFF), |rgb| (rgb, chat.color));
    let name = text::line(chat.name.trim(), &font(CountdownFont::System, size * 0.8, 700, chat.color));
    let text_font = font(CountdownFont::System, size, 500, text_color);
    let (text, emotes) = rich_text(&chat.text, &chat.emotes);
    let lines = chat_lines(&text, size, inner, 0.0, |text| text::line(text, &text_font));
    if name.is_none() && lines.is_empty() {
        return None;
    }
    let (header_w, header_h) = name.as_ref().map_or((0.0, 0.0), |name| {
        let (w, h) = dims(name);
        (avatar + beside + w, avatar.max(h))
    });
    let lines_w = lines.iter().map(|line| line.width).fold(0.0, f32::max);
    let lines_h: f32 = lines.iter().map(|line| line.height).sum();
    let spacing = if name.is_some() && !lines.is_empty() { below } else { 0.0 };
    let size_px = ((header_w.max(lines_w) + pad_x * 2.0).ceil(), (header_h + spacing + lines_h + pad_y * 2.0).ceil());
    // El color de un Super Chat, sin transparencia para que sea el suyo.
    let alpha = if chat.background.is_some() { 1.0 } else { 0.92 };
    let mut card = Card { size: size_px, fills: vec![whole(size_px, background, alpha, size * CHAT_RADIUS)], ..Card::default() };
    if let Some(name) = name {
        let circle = (pad_x, pad_y + ((header_h - avatar) / 2.0).round());
        let initial = font(CountdownFont::System, size * 0.62, 700, background);
        add_author(&mut card, &chat.name, chat.avatar.as_deref(), chat.color, circle, avatar, &initial);
        let nh = dims(&name).1;
        card.texts.push((name, (pad_x + avatar + beside, pad_y + ((header_h - nh) / 2.0).round())));
    }
    add_lines(&mut card, lines, emotes, pad_x, pad_y + header_h + spacing);
    Some(card)
}

/// Verde de Kick.
const KICK_GREEN: u32 = 0x53FC18;

/// Tarjeta de la alerta: la foto del autor (o un círculo de su color con su
/// inicial), su nombre y qué ha hecho, y debajo su mensaje partido en líneas de
/// como mucho `max_width` píxeles.
pub(super) fn alert_card(alert: &TwitchAlert, style: &TwitchAlertStyle, max_width: f32) -> Option<Card> {
    // Las de Kick, con los colores de Kick mientras no se hayan cambiado los de la fuente.
    let kick_look;
    let style = if alert.kick && style.bg_rgb == TwitchAlertStyle::default().bg_rgb {
        kick_look = TwitchAlertStyle { bg_rgb: KICK_GREEN, rgb: 0x0B0E0F, ..style.clone() };
        &kick_look
    } else {
        style
    };
    let size = style.size.clamp(8.0, 400.0);
    let (pad_x, pad_y) = ((size * 0.7).round(), (size * 0.6).round());
    let avatar = (size * 1.9).round();
    let (beside, below) = ((size * 0.45).round(), (size * 0.4).round());
    let text_size = size * 0.72;
    let text_font = font(style.font, text_size, 500, style.rgb);
    let name = text::line(alert.name.trim(), &font(style.font, size, 700, style.rgb))?;
    let icon = match alert.event {
        TwitchAlertEvent::Subscription | TwitchAlertEvent::Resubscription => "⭐",
        TwitchAlertEvent::Gift => "🎁",
        TwitchAlertEvent::Host => "📣",
    };
    let title = text::line(&format!("{icon} {}", alert.title.trim()), &font(style.font, size * 0.62, 600, style.rgb));
    let (name_w, name_h) = dims(&name);
    let (title_w, title_h) = title.as_ref().map_or((0.0, 0.0), dims);
    let header_h = avatar.max(name_h + title_h);
    let header_w = avatar + beside + name_w.max(title_w);
    let (text, emotes) = if style.message { rich_text(&alert.text, &alert.emotes) } else { Default::default() };
    let inner = (max_width - pad_x * 2.0).max(size * 4.0);
    let lines = chat_lines(&text, text_size, inner, 0.0, |text| text::line(text, &text_font));
    let lines_w = lines.iter().map(|line| line.width).fold(0.0, f32::max);
    let lines_h: f32 = lines.iter().map(|line| line.height).sum();
    let spacing = if lines.is_empty() { 0.0 } else { below };
    let size_px = ((header_w.max(lines_w) + pad_x * 2.0).ceil(), (header_h + spacing + lines_h + pad_y * 2.0).ceil());
    let alpha = style.bg_opacity.clamp(0.0, 1.0);
    let mut card = Card { size: size_px, fills: vec![whole(size_px, style.bg_rgb, alpha, size * CHAT_RADIUS)], ..Card::default() };
    let circle = (pad_x, pad_y + ((header_h - avatar) / 2.0).round());
    let initial = font(CountdownFont::System, size * 0.95, 700, CHAT_BACKGROUND);
    add_author(&mut card, &alert.name, alert.avatar.as_deref(), alert.color, circle, avatar, &initial);
    // Nombre y título, juntos y centrados junto al círculo.
    let left = pad_x + avatar + beside;
    let top = pad_y + ((header_h - name_h - title_h) / 2.0).round();
    card.texts.push((name, (left, top)));
    if let Some(title) = title {
        card.texts.push((title, (left, top + name_h)));
    }
    add_lines(&mut card, lines, emotes, pad_x, pad_y + header_h + spacing);
    Some(card)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chat(text: &str) -> ChatHighlight {
        ChatHighlight { key: 1, name: "midudev".into(), color: 0xFF8FB1, text: text.into(), ..Default::default() }
    }

    #[test]
    fn wraps_words_and_long_words() {
        let measure = |line: &str| line.chars().count() as f32;
        assert_eq!(wrap_lines("uno dos tres", 7.0, measure), ["uno dos", "tres"]);
        assert_eq!(wrap_lines("abcdefghij kl", 4.0, measure), ["abcd", "efgh", "ij", "kl"]);
        assert_eq!(wrap_lines("a\nb", 10.0, measure), ["a", "b"]);
    }

    #[test]
    fn chat_card_wraps_to_width() {
        let style = ChatOverlayStyle::default();
        let short = chat_card(&chat("Hola"), &style, 640.0).unwrap();
        let long = chat_card(&chat(&"Un mensaje bastante largo que no cabe en una línea. ".repeat(3)), &style, 640.0).unwrap();
        assert!(long.size.0 <= 640.0 && long.size.1 > short.size.1, "{:?} vs {:?}", long.size, short.size);
        assert!(text::draw_card(&long).is_some());
        assert!(chat_card(&ChatHighlight::default(), &style, 640.0).is_none(), "sin nombre ni texto no hay tarjeta");
    }

    #[test]
    fn emotes_take_their_place_in_the_text() {
        let mut png = Vec::new();
        let dot = RgbaImage::from_pixel(8, 4, image::Rgba([255, 0, 0, 255]));
        dot.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let message = ChatHighlight { emotes: vec![(5..10, png.into())], ..chat("Hola Kappa amigos") };
        let (text, images) = rich_text(&message.text, &message.emotes);
        assert_eq!(text, format!("Hola {EMOTE} amigos"));
        assert_eq!(images.len(), 1);
        let card = chat_card(&message, &ChatOverlayStyle::default(), 800.0).unwrap();
        assert_eq!(card.images.len(), 1, "el emoji va como imagen");
        assert_eq!(card.texts.len(), 4, "inicial, nombre y los dos trozos de texto");
    }

    /// Guarda las tarjetas en `KEBILIVE_CHAT_PNG` (y la alerta junto a ella) para verlas.
    #[test]
    #[ignore]
    fn chat_card_png() {
        let path = std::env::var("KEBILIVE_CHAT_PNG").expect("KEBILIVE_CHAT_PNG");
        // Con `KEBILIVE_CHAT_IMAGE=/ruta.png`, esa imagen hace de avatar y de emoji.
        let image: Option<std::sync::Arc<[u8]>> =
            std::env::var("KEBILIVE_CHAT_IMAGE").ok().map(|path| std::fs::read(path).unwrap().into());
        let text = "¿Alguien ha probado :a: ya el nuevo modo de KebiLive para enseñar mensajes del chat en el directo? 🚀 :a::a:";
        let emotes: Vec<_> = image.iter().flat_map(|i| text.match_indices(":a:").map(|(at, _)| (at..at + 3, i.clone()))).collect();
        let save = |card: Card, path: &str| {
            let mut bitmap = text::draw_card(&card).unwrap();
            // De BGRA premultiplicado a RGBA recto.
            for p in bitmap.bgra.chunks_exact_mut(4) {
                let a = u32::from(p[3]).max(1);
                let straight = |c: u8| (u32::from(c) * 255 / a).min(255) as u8;
                (p[0], p[1], p[2]) = (straight(p[2]), straight(p[1]), straight(p[0]));
            }
            RgbaImage::from_raw(bitmap.width, bitmap.height, bitmap.bgra).unwrap().save(path).unwrap();
        };
        let chat = ChatHighlight {
            name: "midudev".into(),
            color: 0x9146FF,
            text: text.into(),
            avatar: image.clone(),
            emotes: emotes.clone(),
            ..Default::default()
        };
        save(chat_card(&chat, &ChatOverlayStyle::default(), 640.0).unwrap(), &path);
        let alert = TwitchAlert {
            name: "midudev".into(),
            color: 0xFF4500,
            title: "Suscripción de nivel 1 · 5 meses".into(),
            text: text.into(),
            emotes,
            ..Default::default()
        };
        save(alert_card(&alert, &TwitchAlertStyle::default(), 640.0).unwrap(), &path.replace(".png", "-alert.png"));
    }

    #[test]
    fn alert_card_grows_with_the_message() {
        let alert = TwitchAlert {
            key: 1,
            name: "midudev".into(),
            color: 0xFF4500,
            title: "Suscripción de nivel 1 · 5 meses".into(),
            text: "¡Gracias por los directos!".into(),
            ..Default::default()
        };
        let style = TwitchAlertStyle::default();
        let (w, h) = alert_card(&alert, &style, 800.0).unwrap().size;
        assert!(w > 200.0 && w <= 800.0, "{w}");
        let quiet = TwitchAlertStyle { message: false, ..style.clone() };
        assert!(alert_card(&alert, &quiet, 800.0).unwrap().size.1 < h, "sin mensaje es más baja");
        let long = TwitchAlert { text: "Un mensaje muy largo que no cabe en una sola línea de la tarjeta".repeat(2), ..alert.clone() };
        let (lw, lh) = alert_card(&long, &style, 800.0).unwrap().size;
        assert!(lw <= 800.0 && lh > h, "se parte en líneas: {lw}×{lh}");
    }
}
