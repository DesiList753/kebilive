//! Reportes y vigilancia de la memoria.
//!
//! «Enviar reporte» (Ajustes → General) manda al servidor de Kebi lo que cuenta
//! la persona y, si lo deja, el final del registro de la app, sin el nombre de
//! usuario de Windows. Las claves nunca llegan al registro.
//!
//! `MemoryWatch` mira cada minuto cuánta memoria usa la app. Lo anota en el
//! registro y, si crece sin control, avisa (con un botón para enviar el reporte)
//! y vuelve a abrir las capturas para soltar lo que hayan acumulado.

use crate::i18n::tr;
use crate::twitch::http::{self, Body};
use anyhow::{Result, bail};
use serde_json::json;
use std::path::Path;

/// Lo que se manda del registro: su final, donde está lo que acaba de pasar.
const LOG_TAIL: usize = 384 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Lo pide la persona.
    Report,
    /// Tras el aviso de memoria.
    #[cfg_attr(test, allow(dead_code))]
    Memory,
}

#[derive(Clone, Debug)]
pub struct Report {
    pub kind: Kind,
    pub install: String,
    pub message: String,
    pub contact: String,
    /// Datos del equipo y del registro (ya sin datos personales); `None` si no se adjunta.
    pub log: Option<String>,
}

/// Envía el reporte; devuelve su número.
pub fn send(report: &Report) -> Result<u64> {
    let body = json!({
        "install": report.install,
        "version": env!("CARGO_PKG_VERSION"),
        "os": os(),
        "kind": match report.kind { Kind::Report => "report", Kind::Memory => "memory" },
        "message": report.message.trim().chars().take(4000).collect::<String>(),
        "contact": Some(report.contact.trim()).filter(|c| !c.is_empty()).map(|c| c.chars().take(200).collect::<String>()),
        "log": report.log,
    });
    let resp = http::request("POST", &format!("{}/kebilive/report", crate::kick::server()), &[], Body::Json(&body))?;
    if resp.status == 429 {
        bail!("{}", tr("Ya enviaste varios reportes seguidos; prueba en un rato.", "You've sent several reports in a row; try again in a while."));
    }
    if !resp.ok() {
        bail!("{}", trf!("El servidor no aceptó el reporte ({})", "The server didn't accept the report ({})", resp.status));
    }
    #[derive(serde::Deserialize)]
    struct Sent {
        id: u64,
    }
    Ok(resp.json::<Sent>()?.id)
}

fn os() -> String {
    format!("Windows {}", ::platform::process::os_version().unwrap_or_default())
}

/// Lo que se adjunta: los datos del equipo y el final del registro, sin el
/// nombre de usuario de Windows (va en las rutas).
pub fn attachment(machine: &str) -> String {
    let log = crate::logging::path().and_then(|path| tail(path, LOG_TAIL)).unwrap_or_default();
    let mut out = format!("== Equipo ==\n{machine}\n\n== Registro (final) ==\n{log}");
    if let Some(home) = dirs::home_dir() {
        out = anonymize(&out, &home.to_string_lossy());
    }
    out
}

/// Las rutas de la carpeta del usuario pasan a `%USERPROFILE%`, y su nombre, a `<usuario>`.
fn anonymize(text: &str, home: &str) -> String {
    let mut out = text.to_string();
    for variant in [home.to_string(), home.replace('\\', "/")] {
        if variant.len() > 3 {
            out = replace_ignore_case(&out, &variant, "%USERPROFILE%");
        }
    }
    let user = home.rsplit(['\\', '/']).next().unwrap_or_default();
    if user.chars().count() >= 3 {
        out = replace_ignore_case(&out, user, "<usuario>");
    }
    out
}

fn replace_ignore_case(text: &str, needle: &str, with: &str) -> String {
    let (lower, needle_lower) = (text.to_lowercase(), needle.to_lowercase());
    // Si pasar a minúsculas cambia longitudes (raro), sin distinguir no se puede: tal cual.
    if lower.len() != text.len() || needle_lower.len() != needle.len() {
        return text.replace(needle, with);
    }
    let mut out = String::with_capacity(text.len());
    let mut last = 0;
    for (at, _) in lower.match_indices(&needle_lower) {
        if at < last || !text.is_char_boundary(at) || !text.is_char_boundary(at + needle.len()) {
            continue;
        }
        out.push_str(&text[last..at]);
        out.push_str(with);
        last = at + needle.len();
    }
    out.push_str(&text[last..]);
    out
}

/// Los últimos `max` bytes de un archivo, empezando en una línea entera.
fn tail(path: &Path, max: usize) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let start = bytes.len().saturating_sub(max);
    let mut text = String::from_utf8_lossy(&bytes[start..]).into_owned();
    if start > 0
        && let Some(newline) = text.find('\n')
    {
        text.drain(..=newline);
    }
    Some(text)
}

// ----- Vigilancia de la memoria -----

/// Lo que hay que hacer tras mirar la memoria.
#[derive(Debug, Default, PartialEq)]
pub struct Check {
    /// Línea para el registro (aviso si `warn`).
    pub log: Option<String>,
    pub warn: bool,
    /// Reabrir las capturas y avisar a la persona.
    pub alarm: bool,
}

/// Cada cuánto se anota la memoria aunque no cambie (en muestras de un minuto).
const LOG_EVERY: u32 = 10;
/// Crecer esto desde la última anotación se anota enseguida.
const JUMP: u64 = 512 << 20;
/// Por debajo de esto nunca hay alarma.
const ALARM_MIN: u64 = 3 << 30;
/// Entre dos alarmas tiene que crecer al menos esto más.
const ALARM_STEP: u64 = 1 << 30;

#[derive(Debug, Default)]
pub struct MemoryWatch {
    samples: u32,
    logged: u64,
    alarmed: u64,
}

impl MemoryWatch {
    /// `private`: memoria del proceso; `gpu`: (propia, compartida) en la GPU;
    /// `ram`: la del equipo; `captures`: qué capturas hay abiertas.
    pub fn check(&mut self, private: u64, gpu: Option<(u64, u64)>, ram: Option<u64>, captures: &str) -> Check {
        self.samples += 1;
        let mb = |b: u64| b >> 20;
        let line = || {
            let gpu = gpu.map_or_else(String::new, |(local, shared)| format!(" · GPU {} MB propia, {} MB compartida", mb(local), mb(shared)));
            format!("Memoria: {} MB{gpu} · capturas: {captures}", mb(private))
        };
        // Lo que se considera demasiado: 3 GB o el 40 % de la RAM, lo que sea más.
        let limit = ALARM_MIN.max(ram.unwrap_or(0) / 10 * 4);
        if private >= limit && private >= self.alarmed + ALARM_STEP {
            self.alarmed = private;
            self.logged = private;
            return Check { log: Some(format!("{} — demasiada; se reabren las capturas", line())), warn: true, alarm: true };
        }
        let jumped = private >= self.logged + JUMP;
        if self.samples == 1 || self.samples % LOG_EVERY == 0 || jumped {
            self.logged = private;
            return Check { log: Some(line()), warn: jumped && self.samples > 1, alarm: false };
        }
        Check::default()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MB: u64 = 1 << 20;
    const GB: u64 = 1 << 30;

    #[test]
    fn healthy_memory_only_logs_now_and_then() {
        let mut watch = MemoryWatch::default();
        let first = watch.check(200 * MB, Some((100 * MB, 80 * MB)), Some(16 * GB), "navegador×1");
        assert_eq!(first.log.as_deref(), Some("Memoria: 200 MB · GPU 100 MB propia, 80 MB compartida · capturas: navegador×1"));
        assert!(!first.warn && !first.alarm);
        for minute in 2..LOG_EVERY {
            assert_eq!(watch.check(210 * MB, None, Some(16 * GB), "x"), Check::default(), "minuto {minute}");
        }
        assert!(watch.check(210 * MB, None, Some(16 * GB), "x").log.is_some());
    }

    #[test]
    fn growth_is_logged_and_then_alarms_once_per_gigabyte() {
        let mut watch = MemoryWatch::default();
        watch.check(200 * MB, None, Some(8 * GB), "x");
        let jump = watch.check(800 * MB, None, Some(8 * GB), "x");
        assert!(jump.warn && !jump.alarm && jump.log.is_some());
        let alarm = watch.check(3 * GB + 300 * MB, None, Some(8 * GB), "navegador×1");
        assert!(alarm.alarm && alarm.warn);
        assert!(alarm.log.unwrap().contains("se reabren las capturas"));
        // Sigue alta pero no ha crecido otro GB: no se repite la alarma.
        assert!(!watch.check(3 * GB + 900 * MB, None, Some(8 * GB), "x").alarm);
        assert!(watch.check(4 * GB + 400 * MB, None, Some(8 * GB), "x").alarm);
    }

    #[test]
    fn big_machines_have_a_higher_limit() {
        let mut watch = MemoryWatch::default();
        watch.check(200 * MB, None, Some(64 * GB), "x");
        assert!(!watch.check(4 * GB, None, Some(64 * GB), "x").alarm);
        assert!(watch.check(26 * GB, None, Some(64 * GB), "x").alarm);
    }

    #[test]
    fn reports_leave_out_the_windows_user() {
        let text = "Imagen: C:\\Users\\JuanP\\Pictures\\fondo.png\nWebView2 en c:/users/juanp/AppData\nHola juanp";
        let clean = anonymize(text, "C:\\Users\\juanp");
        assert_eq!(clean, "Imagen: %USERPROFILE%\\Pictures\\fondo.png\nWebView2 en %USERPROFILE%/AppData\nHola <usuario>");
    }

    #[test]
    fn the_log_tail_starts_at_a_whole_line() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("kebilive.log");
        std::fs::write(&path, "primera línea larga\nsegunda\ntercera\n").unwrap();
        assert_eq!(tail(&path, 16).as_deref(), Some("tercera\n"));
        assert_eq!(tail(&path, 1000).as_deref(), Some("primera línea larga\nsegunda\ntercera\n"));
    }
}

/// Contra el servidor de verdad: `cargo test live_report -- --ignored`. Deja un
/// reporte de prueba (y su aviso en el canal del equipo).
#[cfg(test)]
#[test]
#[ignore = "usa la red y deja un reporte"]
fn live_report() {
    let report = Report {
        kind: Kind::Report,
        install: "0123456789abcdef0123456789abcdef".into(),
        message: "Prueba del envío de reportes desde las pruebas de KebiLive (ignorar).".into(),
        contact: String::new(),
        log: Some(attachment("equipo de prueba")),
    };
    let id = send(&report).expect("el servidor aceptó el reporte");
    println!("reporte #{id}");
}
