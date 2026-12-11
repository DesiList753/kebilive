//! Plantillas de escena: «Empezamos pronto», «Pantalla y cámara», «Charla»,
//! «Vuelvo enseguida» y «Despedida». Cada una crea una escena nueva con sus
//! fuentes ya colocadas, usando la pantalla principal y la primera cámara.

use super::main_view::MainView;
use crate::config::{
    Canvas, ChatFeed, ChatOverlayStyle, Config, Countdown, CountdownStyle, Mask, Scene, Source, SourceKind,
};
use crate::engine::devices::{self, DeviceInfo, DisplayInfo};
use crate::i18n::tr;
use gpui_kit::*;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Template {
    StartingSoon,
    ScreenAndCamera,
    JustChatting,
    BeRightBack,
    Ending,
}

impl Template {
    pub const ALL: [Template; 5] =
        [Template::StartingSoon, Template::ScreenAndCamera, Template::JustChatting, Template::BeRightBack, Template::Ending];

    pub fn label(self) -> &'static str {
        match self {
            Template::StartingSoon => tr("Empezamos pronto", "Starting soon"),
            Template::ScreenAndCamera => tr("Pantalla y cámara", "Screen and camera"),
            Template::JustChatting => tr("Charla (cámara y chat)", "Just chatting (camera and chat)"),
            Template::BeRightBack => tr("Vuelvo enseguida", "Be right back"),
            Template::Ending => tr("Despedida", "Ending"),
        }
    }

    /// Usa la pantalla o la cámara: hay que buscarlas antes (tarda un poco).
    fn needs_devices(self) -> bool {
        matches!(self, Template::ScreenAndCamera | Template::JustChatting)
    }
}

/// Fondo oscuro de las escenas de espera.
const BACKGROUND: u32 = 0x14161C;

/// La escena de la plantilla. Sin pantalla o sin cámara, se queda sin esa fuente.
pub fn scene(template: Template, config: &Config, display: Option<&DisplayInfo>, camera: Option<&DeviceInfo>) -> Scene {
    let (cw, ch) = config.canvas_size(Canvas::Main);
    let (cw, ch) = (cw as f32, ch as f32);
    let mut scene = Scene::new(template.label());
    let mut add = |source: Source| scene.sources.push(source);
    let color = || config.new_source(tr("Fondo", "Background"), SourceKind::Color { rgb: BACKGROUND });
    // Texto grande centrado (algo por encima del centro si `raise`).
    let title = |text: &str, size: f32, raise: f32| {
        let mut source = config.new_source(text, SourceKind::Text { text: text.into(), size, rgb: 0xFFFFFF });
        source.x = ((cw - source.w) / 2.0).max(0.0).round();
        source.y = ((ch - source.h) / 2.0 - raise).round();
        source
    };
    let alerts = || config.new_source(tr("Alertas", "Alerts"), SourceKind::TwitchAlerts(Default::default()));
    let chat_feed = || config.new_source(tr("Chat", "Chat"), SourceKind::ChatFeed(ChatFeed::default()));
    let screen = display.map(|d| {
        let kind = SourceKind::Display { display_id: d.id, show_cursor: true, uuid: (!d.uuid.is_empty()).then(|| d.uuid.clone()) };
        config.new_source(tr("Pantalla", "Screen"), kind)
    });
    let cam = camera.map(|c| config.new_source(c.name.clone(), SourceKind::Camera { device_id: c.id.clone() }));
    match template {
        Template::StartingSoon => {
            add(color());
            add(title(tr("El directo empieza en un momento", "The stream starts in a moment"), 64.0, ch * 0.18));
            let style = CountdownStyle {
                prefix: tr("Empezamos en ", "Starting in ").into(),
                end_text: tr("¡Ya empezamos!", "Here we go!").into(),
                ..CountdownStyle::default()
            };
            let mut countdown = config.new_source(tr("Cuenta atrás", "Countdown"), SourceKind::Countdown(Countdown { style, ..Countdown::default() }));
            countdown.y = (countdown.y + ch * 0.06).round();
            add(countdown);
            add(chat_feed());
            add(alerts());
        }
        Template::ScreenAndCamera => {
            add(color());
            add_all(&mut add, screen);
            if let Some(mut cam) = cam {
                cam.effects.mask = Mask::Rounded;
                cam.effects.shadow = true;
                add(cam);
            }
            add(config.new_source(tr("Chat individual", "Single chat"), SourceKind::Chat(ChatOverlayStyle::default())));
            add(alerts());
        }
        Template::JustChatting => {
            add(color());
            if let Some(mut cam) = cam {
                (cam.x, cam.y, cam.w, cam.h) = (0.0, 0.0, cw, ch);
                add(cam);
            }
            add(chat_feed());
            add(alerts());
        }
        Template::BeRightBack => {
            add(color());
            add(title(tr("Vuelvo enseguida", "Be right back"), 96.0, 0.0));
            add(chat_feed());
            add(alerts());
        }
        Template::Ending => {
            add(color());
            add(title(tr("¡Gracias por ver el directo!", "Thanks for watching!"), 96.0, ch * 0.05));
            add(title(tr("Nos vemos en el próximo", "See you next time"), 48.0, -ch * 0.08));
            add(alerts());
        }
    }
    scene
}

fn add_all(add: &mut impl FnMut(Source), source: Option<Source>) {
    if let Some(source) = source {
        add(source);
    }
}

/// Crea la escena de la plantilla y la activa. Busca antes la pantalla
/// principal y la primera cámara, si la plantilla las usa.
pub fn add(main: &Entity<MainView>, template: Template, cx: &mut App) {
    if !template.needs_devices() {
        main.update(cx, |m, cx| m.add_template_scene(scene(template, &m.config, None, None), cx));
        return;
    }
    let found = cx.background_spawn(async {
        let displays = devices::list_shareable().displays;
        let main_id = devices::main_display_id();
        let display = displays.iter().find(|d| d.id == main_id).or(displays.first()).cloned();
        (display, devices::list_cameras().into_iter().next())
    });
    let main = main.downgrade();
    cx.spawn(async move |cx| {
        let (display, camera) = found.await;
        main.update(cx, |m, cx| {
            let scene = scene(template, &m.config, display.as_ref(), camera.as_ref());
            m.add_template_scene(scene, cx);
        })
        .ok();
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::{DeviceInfo, DisplayInfo, Template, scene};
    use crate::config::{Config, Scene, SourceKind};

    fn kinds(scene: &Scene) -> Vec<&'static str> {
        scene
            .sources
            .iter()
            .map(|s| match s.kind {
                SourceKind::Color { .. } => "color",
                SourceKind::Text { .. } => "texto",
                SourceKind::Countdown(_) => "cuenta",
                SourceKind::Display { .. } => "pantalla",
                SourceKind::Camera { .. } => "cámara",
                SourceKind::Chat(_) => "chat individual",
                SourceKind::ChatFeed(_) => "chat",
                SourceKind::TwitchAlerts(_) => "alertas",
                _ => "otra",
            })
            .collect()
    }

    #[test]
    fn templates_place_their_sources_inside_the_canvas() {
        let config = Config::default();
        let display = DisplayInfo { id: 7, uuid: "u".into(), width: 1920, height: 1080 };
        let camera = DeviceInfo { id: "cam".into(), name: "Webcam".into() };
        for template in Template::ALL {
            let scene = scene(template, &config, Some(&display), Some(&camera));
            assert_eq!(scene.name, template.label());
            assert!(matches!(scene.sources[0].kind, SourceKind::Color { .. }), "{template:?}: fondo al fondo");
            for s in &scene.sources {
                assert!(s.x >= 0.0 && s.y >= 0.0 && s.x + s.w <= 1920.5 && s.y + s.h <= 1080.5, "{template:?}: {} fuera", s.name);
            }
        }
        let screen = scene(Template::ScreenAndCamera, &config, Some(&display), Some(&camera));
        assert_eq!(kinds(&screen), ["color", "pantalla", "cámara", "chat individual", "alertas"]);
        let SourceKind::Display { display_id, .. } = screen.sources[1].kind else { unreachable!() };
        assert_eq!(display_id, 7);
        assert_eq!(kinds(&scene(Template::StartingSoon, &config, None, None)), ["color", "texto", "cuenta", "chat", "alertas"]);
        // Sin cámara ni pantalla, la escena se crea igual, sin ellas.
        assert_eq!(kinds(&scene(Template::JustChatting, &config, None, None)), ["color", "chat", "alertas"]);
    }

    #[test]
    fn vertical_canvas_gets_its_own_layout() {
        let mut config = Config::default();
        config.vertical.enabled = true;
        let scene = scene(Template::BeRightBack, &config, None, None);
        assert!(scene.sources.iter().all(|s| s.vertical.is_some()));
    }
}
