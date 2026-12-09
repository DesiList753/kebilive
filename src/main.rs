// SPDX-License-Identifier: GPL-3.0-only
// Copyright © 2026 Miguel Ángel Durán (midudev). Additional terms under
// section 7 of the license (attribution, trademarks): see NOTICE.md.
//! Midulive: alternativa nativa a OBS para macOS. Todo el código `unsafe` (FFI con
//! los frameworks del sistema) vive en `crates/platform`, tras APIs seguras.
#![forbid(unsafe_code)]
// En Windows, sin ventana de consola al abrirla (ver `attach_parent_console`).
#![cfg_attr(windows, windows_subsystem = "windows")]

// Mientras el motor de Windows esté a medias, parte del código común no tiene quien lo use allí.
#![cfg_attr(windows, allow(dead_code))]

// La capa de sistema se llama `platform` en los dos sistemas.
#[cfg(windows)]
extern crate platform_windows as platform;

#[macro_use]
mod i18n;
mod config;
mod engine;
mod logging;
mod obs_import;
mod selftest;
mod twitch;
mod update;
mod youtube;
mod ui;

fn main() {
    // WebKit (fuentes de navegador) usa en este proceso su propio asignador, cuyo
    // hilo de limpieza suspende periódicamente todos los hilos (también los de
    // audio y composición) y gasta ~1,5 puntos de CPU con una página abierta. Con
    // el `malloc` del sistema (`Malloc=1`) no existe ese hilo. Sólo afecta a este
    // proceso (la página se ejecuta en el suyo).
    //
    // La variable tiene que estar en el entorno desde el principio: al abrir la
    // app la pone LaunchServices (`LSEnvironment` del Info.plist). Lanzada de otro
    // modo (`cargo run`, terminal), el proceso se reemplaza a sí mismo con ella
    // (`exec`, mismo PID): cambiar el entorno en marcha no es seguro, porque los
    // frameworks del sistema ya han creado hilos que podrían leerlo a la vez.
    #[cfg(target_os = "macos")]
    if std::env::var_os("Malloc").is_none() {
        relaunch_with_env("Malloc", "1");
    }
    let args: Vec<String> = std::env::args().collect();
    #[cfg(windows)]
    if args.iter().any(|a| a == "--import-obs" || a == "--selftest") {
        platform::process::attach_parent_console();
    }
    logging::init();
    #[cfg(target_os = "macos")]
    log::info!(
        "Midulive {} · macOS {} · {}",
        env!("CARGO_PKG_VERSION"),
        platform::process::sysctl_string("kern.osproductversion").unwrap_or_default(),
        platform::process::sysctl_string("machdep.cpu.brand_string").unwrap_or_default(),
    );
    #[cfg(windows)]
    log::info!(
        "Midulive {} · Windows {} · {}",
        env!("CARGO_PKG_VERSION"),
        platform::process::os_version().unwrap_or_default(),
        platform::process::cpu_brand().unwrap_or_default(),
    );
    if args.iter().any(|a| a == update::FINISH_FLAG) {
        let code = update::finish(&args);
        logging::flush();
        std::process::exit(code);
    }
    if args.iter().any(|a| a == "--import-obs") {
        std::process::exit(obs_import::cli(&args));
    }
    if args.iter().any(|a| a == "--selftest") {
        // La prueba corre en un hilo; el principal atiende el run loop como en la app real
        // (AVFoundation lo necesita para entregar muestras).
        #[cfg(target_os = "macos")]
        {
            std::thread::spawn(move || std::process::exit(selftest::run(&args)));
            // Las fuentes de navegador necesitan NSApplication (sin icono en el Dock).
            if let Some(mtm) = objc2::MainThreadMarker::new() {
                let app = objc2_app_kit::NSApplication::sharedApplication(mtm);
                app.setActivationPolicy(objc2_app_kit::NSApplicationActivationPolicy::Accessory);
            }
            objc2_core_foundation::CFRunLoop::run();
            return;
        }
        // En Windows nada depende del bucle de mensajes del hilo principal.
        #[cfg(windows)]
        std::process::exit(selftest::run(&args));
    }
    ui::run();
}

#[cfg(target_os = "macos")]
/// Reemplaza el proceso por el mismo ejecutable, con los mismos argumentos y
/// `key=value` en el entorno. Sólo vuelve si no se pudo (y se sigue sin ella).
fn relaunch_with_env(key: &str, value: &str) {
    use std::os::unix::process::CommandExt;
    let Ok(exe) = std::env::current_exe() else { return };
    let mut args = std::env::args_os();
    let arg0 = args.next().unwrap_or_else(|| exe.clone().into_os_string());
    let error = std::process::Command::new(&exe).arg0(arg0).args(args).env(key, value).exec();
    eprintln!("[WARN] No se pudo relanzar con {key}={value}: {error}");
}
