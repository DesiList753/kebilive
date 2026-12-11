//! Información de un directo de YouTube que se edita desde la app: título,
//! descripción, categoría, etiquetas y privacidad.
//!
//! El directo es un vídeo: el texto se cambia con `videos.update` (50 unidades
//! de cuota) y la privacidad con `liveBroadcasts.update`. Al actualizar, YouTube
//! borra lo que no se le manda, así que se reenvía lo leído que la app no toca.

use super::api::Client;
use crate::i18n::tr;
use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};

/// Límites de YouTube.
pub const TITLE_MAX: usize = 100;
pub const DESCRIPTION_MAX: usize = 5000;
/// Las etiquetas suman como máximo 500 caracteres (las que llevan espacios
/// cuentan también las comillas que les pone YouTube).
pub const TAGS_MAX: usize = 500;

/// En qué momento está el directo.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BroadcastState {
    Live,
    Upcoming,
    /// El de «Emitir ahora»: recibe la clave predeterminada y sirve para todos los directos.
    Persistent,
}

impl BroadcastState {
    pub fn label(self) -> &'static str {
        match self {
            BroadcastState::Live => tr("En directo", "Live"),
            BroadcastState::Upcoming => tr("Programado", "Scheduled"),
            BroadcastState::Persistent => tr("Emitir ahora", "Stream now"),
        }
    }
}

/// Un directo que se puede editar.
#[derive(Clone, Debug, PartialEq)]
pub struct BroadcastSummary {
    pub id: String,
    pub title: String,
    pub state: BroadcastState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Privacy {
    Public,
    Unlisted,
    Private,
}

impl Privacy {
    pub const ALL: [Privacy; 3] = [Privacy::Public, Privacy::Unlisted, Privacy::Private];

    pub fn api(self) -> &'static str {
        match self {
            Privacy::Public => "public",
            Privacy::Unlisted => "unlisted",
            Privacy::Private => "private",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Privacy::Public => tr("Público", "Public"),
            Privacy::Unlisted => tr("Oculto", "Unlisted"),
            Privacy::Private => tr("Privado", "Private"),
        }
    }

    fn parse(text: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|p| p.api() == text)
    }
}

/// Lo que se edita de un directo.
#[derive(Clone, Debug, PartialEq)]
pub struct BroadcastInfo {
    pub id: String,
    pub title: String,
    pub description: String,
    pub category_id: String,
    pub tags: Vec<String>,
    pub privacy: Privacy,
    /// Idiomas del vídeo y la declaración de «contenido para niños»: no se
    /// editan, pero se reenvían para que YouTube no los borre.
    default_language: Option<String>,
    default_audio_language: Option<String>,
    made_for_kids: Option<bool>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Category {
    pub id: String,
    pub title: String,
}

/// Directos que se pueden editar: los activos, los programados y el de
/// «Emitir ahora», en ese orden y sin repetir.
pub fn broadcasts(client: &Client) -> Result<Vec<BroadcastSummary>> {
    let mut out = Vec::new();
    let queries = [
        ("broadcastStatus=active&broadcastType=all", Some(BroadcastState::Live)),
        ("broadcastStatus=upcoming&broadcastType=all", Some(BroadcastState::Upcoming)),
        ("mine=true&broadcastType=persistent", None),
    ];
    for (filter, state) in queries {
        let data = client.call("GET", &format!("/liveBroadcasts?part=snippet,status&maxResults=10&{filter}"), None)?;
        for item in parse_summaries(&data, state) {
            if !out.iter().any(|b: &BroadcastSummary| b.id == item.id) {
                out.push(item);
            }
        }
    }
    Ok(out)
}

fn parse_summaries(data: &Value, state: Option<BroadcastState>) -> Vec<BroadcastSummary> {
    data["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|item| {
            let id = item["id"].as_str().filter(|id| !id.is_empty())?.to_string();
            let title = item["snippet"]["title"].as_str().unwrap_or_default().to_string();
            // El persistente puede estar en directo: manda su estado real.
            let live = matches!(item["status"]["lifeCycleStatus"].as_str(), Some("live" | "liveStarting"));
            let state = if live { BroadcastState::Live } else { state.unwrap_or(BroadcastState::Persistent) };
            // Los terminados no se editan desde aquí.
            (item["status"]["lifeCycleStatus"].as_str() != Some("complete")).then_some(BroadcastSummary { id, title, state })
        })
        .collect()
}

/// Lee la información editable del directo `id` (1 unidad).
pub fn broadcast_info(client: &Client, id: &str) -> Result<BroadcastInfo> {
    let data = client.call("GET", &format!("/videos?part=snippet,status&id={}", crate::twitch::http::encode(id)), None)?;
    parse_info(&data).ok_or_else(|| anyhow!(tr("YouTube no encuentra ese directo", "YouTube can't find that live stream")))
}

fn parse_info(data: &Value) -> Option<BroadcastInfo> {
    let item = data["items"].get(0)?;
    let snippet = &item["snippet"];
    let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
    let optional = |v: &Value| v.as_str().filter(|s| !s.is_empty()).map(str::to_string);
    Some(BroadcastInfo {
        id: item["id"].as_str()?.to_string(),
        title: text(&snippet["title"]),
        description: text(&snippet["description"]),
        category_id: text(&snippet["categoryId"]),
        tags: snippet["tags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|t| t.as_str().map(str::to_string))
            .collect(),
        privacy: Privacy::parse(item["status"]["privacyStatus"].as_str().unwrap_or_default()).unwrap_or(Privacy::Public),
        default_language: optional(&snippet["defaultLanguage"]),
        default_audio_language: optional(&snippet["defaultAudioLanguage"]),
        made_for_kids: item["status"]["selfDeclaredMadeForKids"].as_bool().or(item["status"]["madeForKids"].as_bool()),
    })
}

/// Comprueba lo que YouTube rechazaría, con un mensaje que se entienda.
pub fn validate(info: &BroadcastInfo) -> Result<(), String> {
    let title = info.title.trim();
    if title.is_empty() {
        return Err(tr("El título no puede estar vacío", "The title can't be empty").into());
    }
    if title.chars().count() > TITLE_MAX {
        return Err(trf!("El título admite como máximo {TITLE_MAX} caracteres", "The title can be at most {TITLE_MAX} characters"));
    }
    if info.description.chars().count() > DESCRIPTION_MAX {
        return Err(trf!(
            "La descripción admite como máximo {DESCRIPTION_MAX} caracteres",
            "The description can be at most {DESCRIPTION_MAX} characters"
        ));
    }
    if [title, info.description.as_str()].iter().any(|t| t.contains(['<', '>'])) {
        return Err(tr("YouTube no admite los signos < ni > en el título ni en la descripción", "YouTube doesn't allow < or > in the title or description").into());
    }
    if tags_length(&info.tags) > TAGS_MAX {
        return Err(trf!("Las etiquetas suman más de {TAGS_MAX} caracteres", "The tags add up to more than {TAGS_MAX} characters"));
    }
    Ok(())
}

/// Lo que cuentan las etiquetas para el límite de YouTube: cada una, más la
/// coma que las separa y las comillas de las que tienen espacios.
pub fn tags_length(tags: &[String]) -> usize {
    let each: usize = tags.iter().map(|t| t.chars().count() + if t.contains(' ') { 2 } else { 0 }).sum();
    each + tags.len().saturating_sub(1)
}

/// Etiquetas escritas separadas por comas, sin vacías ni repetidas.
pub fn parse_tags(text: &str) -> Vec<String> {
    let mut tags: Vec<String> = Vec::new();
    for tag in text.split(',').map(|t| t.trim().trim_start_matches('#').trim()) {
        if !tag.is_empty() && !tags.iter().any(|t| t.eq_ignore_ascii_case(tag)) {
            tags.push(tag.to_string());
        }
    }
    tags
}

/// Guarda `info` en YouTube. `before` es lo leído: la privacidad sólo se envía si cambió.
pub fn update(client: &Client, before: &BroadcastInfo, info: &BroadcastInfo) -> Result<()> {
    if let Err(e) = validate(info) {
        bail!("{e}");
    }
    let text_changed = (&before.title, &before.description, &before.category_id, &before.tags)
        != (&info.title, &info.description, &info.category_id, &info.tags);
    if text_changed {
        client.call("PUT", "/videos?part=snippet", Some(&snippet_body(info)))?;
    }
    if before.privacy != info.privacy {
        client.call("PUT", "/liveBroadcasts?part=status", Some(&status_body(info)))?;
    }
    Ok(())
}

fn snippet_body(info: &BroadcastInfo) -> Value {
    let mut snippet = json!({
        "title": info.title.trim(),
        "description": info.description,
        "categoryId": info.category_id,
        "tags": info.tags,
    });
    if let Some(lang) = &info.default_language {
        snippet["defaultLanguage"] = json!(lang);
    }
    if let Some(lang) = &info.default_audio_language {
        snippet["defaultAudioLanguage"] = json!(lang);
    }
    json!({ "id": info.id, "snippet": snippet })
}

fn status_body(info: &BroadcastInfo) -> Value {
    let mut status = json!({ "privacyStatus": info.privacy.api() });
    if let Some(kids) = info.made_for_kids {
        status["selfDeclaredMadeForKids"] = json!(kids);
    }
    json!({ "id": info.id, "status": status })
}

/// Categorías que se pueden asignar a un vídeo, en el idioma de la interfaz (1 unidad).
pub fn categories(client: &Client) -> Result<Vec<Category>> {
    let hl = if crate::i18n::is_english() { "en" } else { "es" };
    let data = client.call("GET", &format!("/videoCategories?part=snippet&regionCode=US&hl={hl}"), None)?;
    Ok(parse_categories(&data))
}

fn parse_categories(data: &Value) -> Vec<Category> {
    let mut list: Vec<Category> = data["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| item["snippet"]["assignable"].as_bool() == Some(true))
        .filter_map(|item| {
            Some(Category {
                id: item["id"].as_str()?.to_string(),
                title: item["snippet"]["title"].as_str()?.to_string(),
            })
        })
        .collect();
    list.sort_by_key(|c| c.title.to_lowercase());
    list
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Value {
        json!({"items": [{
            "id": "vid1",
            "snippet": {
                "title": "Directo de prueba", "description": "Hola", "categoryId": "20",
                "tags": ["rust", "programación"], "defaultLanguage": "es", "channelTitle": "midu",
                "liveBroadcastContent": "upcoming"
            },
            "status": {"privacyStatus": "unlisted", "selfDeclaredMadeForKids": false, "embeddable": true}
        }]})
    }

    #[test]
    fn lee_la_informacion_del_video() {
        let info = parse_info(&sample()).unwrap();
        assert_eq!(info.id, "vid1");
        assert_eq!(info.title, "Directo de prueba");
        assert_eq!(info.category_id, "20");
        assert_eq!(info.tags, ["rust", "programación"]);
        assert_eq!(info.privacy, Privacy::Unlisted);
        assert_eq!(info.made_for_kids, Some(false));
        assert!(parse_info(&json!({"items": []})).is_none());
    }

    #[test]
    fn reenvia_lo_que_no_se_edita() {
        let mut info = parse_info(&sample()).unwrap();
        info.title = "  Nuevo título ".into();
        let body = snippet_body(&info);
        assert_eq!(body["id"], "vid1");
        assert_eq!(body["snippet"]["title"], "Nuevo título");
        assert_eq!(body["snippet"]["defaultLanguage"], "es");
        assert_eq!(body["snippet"]["categoryId"], "20");
        // Los campos de sólo lectura no se mandan.
        assert!(body["snippet"].get("channelTitle").is_none());
        assert!(body["snippet"].get("defaultAudioLanguage").is_none());
        let status = status_body(&info);
        assert_eq!(status["status"], json!({"privacyStatus": "unlisted", "selfDeclaredMadeForKids": false}));
    }

    #[test]
    fn valida_como_youtube() {
        let ok = parse_info(&sample()).unwrap();
        assert!(validate(&ok).is_ok());
        let with = |f: fn(&mut BroadcastInfo)| {
            let mut info = ok.clone();
            f(&mut info);
            validate(&info)
        };
        assert!(with(|i| i.title = "   ".into()).is_err());
        assert!(with(|i| i.title = "x".repeat(101)).is_err());
        assert!(with(|i| i.title = "x".repeat(100)).is_ok());
        assert!(with(|i| i.description = "a <b> c".into()).is_err());
        assert!(with(|i| i.tags = vec!["x".repeat(250), "y".repeat(250)]).is_err());
    }

    #[test]
    fn cuenta_las_etiquetas_como_youtube() {
        assert_eq!(tags_length(&[]), 0);
        assert_eq!(tags_length(&["rust".into()]), 4);
        // «"en vivo"» lleva comillas y la coma separa.
        assert_eq!(tags_length(&["rust".into(), "en vivo".into()]), 4 + 1 + 9);
        assert_eq!(parse_tags(" #rust, Rust ,, en vivo "), ["rust", "en vivo"]);
    }

    #[test]
    fn lista_los_directos_sin_los_terminados() {
        let data = json!({"items": [
            {"id": "a", "snippet": {"title": "Ahora"}, "status": {"lifeCycleStatus": "live"}},
            {"id": "b", "snippet": {"title": "Luego"}, "status": {"lifeCycleStatus": "ready"}},
            {"id": "c", "snippet": {"title": "Fin"}, "status": {"lifeCycleStatus": "complete"}}
        ]});
        let list = parse_summaries(&data, Some(BroadcastState::Upcoming));
        assert_eq!(list.iter().map(|b| (b.id.as_str(), b.state)).collect::<Vec<_>>(), [
            ("a", BroadcastState::Live),
            ("b", BroadcastState::Upcoming)
        ]);
        let persistent = parse_summaries(&json!({"items": [{"id": "p", "snippet": {}, "status": {"lifeCycleStatus": "ready"}}]}), None);
        assert_eq!(persistent[0].state, BroadcastState::Persistent);
    }

    #[test]
    fn categorias_asignables_ordenadas() {
        let data = json!({"items": [
            {"id": "28", "snippet": {"title": "Ciencia y tecnología", "assignable": true}},
            {"id": "18", "snippet": {"title": "Cortos", "assignable": false}},
            {"id": "20", "snippet": {"title": "Videojuegos", "assignable": true}},
            {"id": "1", "snippet": {"title": "Cine y animación", "assignable": true}}
        ]});
        let titles: Vec<_> = parse_categories(&data).into_iter().map(|c| c.title).collect();
        assert_eq!(titles, ["Ciencia y tecnología", "Cine y animación", "Videojuegos"]);
    }
}
