//! Ventana «Enviar reporte»: lo que pasó, un contacto opcional y, si se deja,
//! el registro de la app. Lo recibe el servidor de Kebi (ver `crate::report`).

use super::main_view::MainView;
use crate::i18n::tr;
use crate::report::{self, Kind, Report};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::input::{Input, InputState, Textarea, TextareaState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{ActiveTheme as _, Disableable as _, Sizable as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::*;
use gpui_kit::*;

pub struct ReportForm {
    main: Entity<MainView>,
    kind: Kind,
    message: Entity<TextareaState>,
    contact: Entity<InputState>,
    attach_log: bool,
    sending: bool,
    error: Option<String>,
}

/// Abre la ventana (también encima de Ajustes).
pub fn open(main: Entity<MainView>, kind: Kind, window: &mut Window, cx: &mut App) {
    let form = cx.new(|cx| ReportForm::new(main, kind, window, cx));
    window.open_dialog(cx, move |dialog, _, _| dialog.w(px(520.)).title(tr("Enviar reporte", "Send a report")).child(form.clone()));
}

impl ReportForm {
    fn new(main: Entity<MainView>, kind: Kind, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let prefill = match kind {
            Kind::Memory => tr(
                "KebiLive empezó a usar demasiada memoria. Lo que estaba haciendo:",
                "KebiLive started using too much memory. What I was doing:",
            ),
            Kind::Report => "",
        };
        let message = cx.new(|cx| {
            TextareaState::new(window, cx)
                .rows(6)
                .default_value(prefill)
                .placeholder(tr("Qué pasó y qué estabas haciendo", "What happened and what you were doing"))
        });
        let contact = cx.new(|cx| {
            InputState::new(window, cx).placeholder(tr(
                "Opcional: tu Discord o correo, por si hay que preguntarte algo",
                "Optional: your Discord or email, in case we need to ask you something",
            ))
        });
        Self { main, kind, message, contact, attach_log: true, sending: false, error: None }
    }

    fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let message = self.message.read(cx).value().to_string();
        if message.trim().is_empty() && !self.attach_log {
            self.error = Some(tr("Cuenta qué pasó o adjunta el registro.", "Describe what happened or attach the log.").into());
            cx.notify();
            return;
        }
        let m = self.main.read(cx);
        let install = m.config.kick_client.install.clone();
        let machine = self.attach_log.then(|| machine_summary(m));
        let report = Report { kind: self.kind, install, message, contact: self.contact.read(cx).value().to_string(), log: None };
        self.sending = true;
        self.error = None;
        cx.notify();
        let handle = window.window_handle();
        cx.spawn(async move |this, cx| {
            let sent = super::twitch::blocking(move || {
                let report = Report { log: machine.as_deref().map(report::attachment), ..report };
                report::send(&report)
            })
            .await;
            this.update(cx, |this, cx| {
                this.sending = false;
                match sent {
                    Ok(id) => {
                        log::info!("Reporte #{id} enviado");
                        let _ = handle.update(cx, |_, window, cx| {
                            window.close_dialog(cx);
                            window.push_notification(
                                Notification::success(trf!(
                                    "Reporte #{id} enviado. ¡Gracias!",
                                    "Report #{id} sent. Thank you!"
                                ))
                                .title("KebiLive"),
                                cx,
                            );
                        });
                    }
                    Err(e) => {
                        log::warn!("No se pudo enviar el reporte: {e:#}");
                        this.error = Some(format!("{e:#}"));
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

/// El tipo de la fuente y, en las que más memoria pueden ocupar, su tamaño
/// («Imagen 7680×4320», «Navegador 1920×1080 a 30 fps»). Nunca la ruta ni la URL.
fn source_detail(source: &crate::config::Source) -> String {
    use crate::config::SourceKind;
    let label = source.kind.type_label();
    match &source.kind {
        SourceKind::Image { path } => match crate::engine::compositor::image_size(path) {
            Some((w, h)) => format!("{label} {w}×{h}"),
            None => format!("{label} (no se pudo leer)"),
        },
        SourceKind::Browser(page) => format!("{label} {}×{} a {} fps", page.width, page.height, page.fps),
        _ => label.to_string(),
    }
}

/// Datos del equipo para el reporte (sin rutas ni claves).
fn machine_summary(m: &MainView) -> String {
    use ::platform::process;
    let gpu = ::platform::d3d::Device::shared().map_or_else(
        || "sin Direct3D 11".to_string(),
        |device| {
            let a = device.adapter();
            let usage = device
                .video_memory_usage()
                .map_or_else(String::new, |(local, shared)| format!(" · en uso {} MB propia, {} MB compartida", local >> 20, shared >> 20));
            format!(
                "{} (controlador {}) · {} MB propia{usage}",
                a.name,
                a.driver_version.as_deref().unwrap_or("?"),
                a.dedicated_video_memory >> 20
            )
        },
    );
    let ram = process::system_memory().map_or_else(|| "?".into(), |(total, free)| format!("{} MB, libres {} MB", total >> 20, free >> 20));
    let video = &m.config.video;
    let sources: Vec<String> = m.config.active_scene().sources.iter().filter(|s| s.visible).map(source_detail).collect();
    format!(
        "KebiLive {} · Windows {}\nCPU: {}\nGPU: {gpu}\nRAM: {ram}\nMemoria de KebiLive: {} MB\nLienzo: {}×{} a {} fps\nFuentes visibles: {}\nCapturas abiertas: {}",
        env!("CARGO_PKG_VERSION"),
        process::os_version().unwrap_or_default(),
        process::cpu_brand().unwrap_or_default(),
        process::phys_footprint().unwrap_or(0) >> 20,
        video.width,
        video.height,
        video.fps,
        if sources.is_empty() { "ninguna".into() } else { sources.join(", ") },
        m.engine.capture_summary(),
    )
}

impl Render for ReportForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = cx.theme().clone();
        let sending = self.sending;
        let log_dir = crate::logging::path().and_then(|p| p.parent()).map(|p| p.to_path_buf());
        v_flex()
            .gap_3()
            .child(div().text_sm().text_color(theme.muted_foreground).child(tr(
                "Llega directo a quien hace KebiLive. Si algo falló, cuenta qué estabas haciendo.",
                "It goes straight to KebiLive's developer. If something broke, describe what you were doing.",
            )))
            .child(Textarea::new(&self.message).small())
            .child(Input::new(&self.contact).small())
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Switch::new("report-log")
                            .small()
                            .label(tr("Adjuntar el registro de la app", "Attach the app's log"))
                            .checked(self.attach_log)
                            .on_change(cx.listener(|this, on: &bool, _, cx| {
                                this.attach_log = *on;
                                cx.notify();
                            })),
                    )
                    .child(div().flex_1())
                    .when_some(log_dir, |el, dir| {
                        el.child(
                            Button::new("report-open-log")
                                .xsmall()
                                .ghost()
                                .label(tr("Ver el registro", "Open the log"))
                                .on_click(move |_, _, cx| cx.open_url(&format!("file:///{}", dir.display()))),
                        )
                    }),
            )
            .child(div().text_xs().text_color(theme.muted_foreground).child(tr(
                "El registro dice qué hizo la app (fuentes, GPU, errores). No lleva claves ni contraseñas, y tu usuario de Windows se quita antes de enviarlo.",
                "The log says what the app did (sources, GPU, errors). It has no keys or passwords, and your Windows user name is removed before sending.",
            )))
            .when_some(self.error.clone(), |el, error| el.child(div().text_sm().text_color(super::palette::warn()).child(error)))
            .child(
                h_flex().justify_end().gap_2().child(
                    Button::new("report-send")
                        .primary()
                        .small()
                        .loading(sending)
                        .disabled(sending)
                        .label(if sending { tr("Enviando…", "Sending…") } else { tr("Enviar", "Send") })
                        .on_click(cx.listener(|this, _, window, cx| this.send(window, cx))),
                ),
            )
    }
}
