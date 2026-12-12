// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Desi. Based on Midulive by midudev.
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! KebiLive: alternativa nativa a OBS para Windows. Todo el código `unsafe` (FFI
//! con las APIs del sistema) vive en `crates/platform-windows`, tras APIs seguras.
#![forbid(unsafe_code)]
// Sin ventana de consola al abrirla (ver `attach_parent_console`).
#![windows_subsystem = "windows"]

#[cfg(not(windows))]
compile_error!("KebiLive sólo funciona en Windows.");

#[macro_use]
mod i18n;
mod config;
mod engine;
mod kick;
mod logging;
mod obs_import;
mod report;
mod selftest;
mod twitch;
mod update;
mod youtube;
mod ui;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--import-obs" || a == "--selftest") {
        platform::process::attach_parent_console();
    } else if std::env::var_os("KEBILIVE_CONFIG_DIR").is_none() && platform::tray::show_running() {
        // Ya estaba abierta (quizá oculta junto al reloj, en directo): se enseña
        // su ventana en vez de abrir otra copia con la misma configuración.
        return;
    }
    logging::init();
    log::info!(
        "KebiLive {} · Windows {} · {}",
        env!("CARGO_PKG_VERSION"),
        platform::process::os_version().unwrap_or_default(),
        platform::process::cpu_brand().unwrap_or_default(),
    );
    if args.iter().any(|a| a == "--import-obs") {
        let code = obs_import::cli(&args);
        logging::flush();
        std::process::exit(code);
    }
    if args.iter().any(|a| a == "--selftest") {
        // Nada depende del bucle de mensajes del hilo principal.
        let code = selftest::run(&args);
        logging::flush();
        std::process::exit(code);
    }
    ui::run();
}
