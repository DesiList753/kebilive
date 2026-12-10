//! Información y ajustes del proceso: CPU, memoria, prioridad de hilos,
//! datos del sistema y bloqueo de la suspensión.

use windows::Win32::Foundation::FILETIME;
use windows::Win32::Globalization::GetUserDefaultLocaleName;
use windows::Win32::System::Power::{
    ES_CONTINUOUS, ES_DISPLAY_REQUIRED, ES_SYSTEM_REQUIRED, EXECUTION_STATE, GetSystemPowerStatus, SYSTEM_POWER_STATUS,
    SetThreadExecutionState,
};
use windows::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows::Win32::System::Registry::{HKEY_LOCAL_MACHINE, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::SystemInformation::{
    GetLogicalProcessorInformationEx, GlobalMemoryStatusEx, MEMORYSTATUSEX, RelationProcessorCore,
};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, GetProcessTimes, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
    THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_HIGHEST,
};
use windows::core::PCWSTR;

/// Ejecuta `work` en un hilo propio llamado `name`. Un pánico queda en ese
/// hilo (el hook ya lo ha registrado en disco). Si el sistema no puede crear
/// más hilos, se ejecuta en el que llama para no perder el cierre de sesiones.
pub fn spawn_detached(name: &str, work: impl FnOnce() + Send + 'static) {
    use std::sync::{Arc, Mutex};
    let clean: String = name.chars().filter(|&c| c != '\0').collect();
    let slot = Arc::new(Mutex::new(Some(work)));
    let inner = slot.clone();
    let run = move |slot: Arc<Mutex<Option<_>>>| {
        let work: Option<_> = slot.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(work) = work {
            let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
        }
    };
    if let Err(e) = std::thread::Builder::new().name(clean).spawn(move || run(inner)) {
        log::error!("No se pudo crear el hilo {name}: {e}; se ejecuta en el actual");
        run(slot);
    }
}

fn filetime_secs(time: FILETIME) -> f64 {
    // Intervalos de 100 ns.
    ((u64::from(time.dwHighDateTime) << 32) | u64::from(time.dwLowDateTime)) as f64 / 1e7
}

/// Segundos de CPU (usuario + núcleo) que lleva consumidos el proceso.
pub fn cpu_time_secs() -> f64 {
    let (mut created, mut exited, mut kernel, mut user) = Default::default();
    // SAFETY: el pseudo-handle del proceso actual siempre es válido y los
    // cuatro punteros apuntan a FILETIME locales.
    let ok = unsafe { GetProcessTimes(GetCurrentProcess(), &mut created, &mut exited, &mut kernel, &mut user) };
    if ok.is_err() {
        return 0.0;
    }
    filetime_secs(kernel) + filetime_secs(user)
}

/// Clase de prioridad de un hilo (los mismos niveles que la QoS de macOS).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ThreadQos {
    /// Plazos de cada frame o bloque de audio.
    UserInteractive,
    /// Trabajo que alguien espera (decodificar vídeo, enviar a la red).
    UserInitiated,
    /// Trabajo de fondo sin plazo estricto.
    Utility,
}

/// Fija la prioridad del hilo actual. Devuelve `false` si el sistema la rechaza.
pub fn set_thread_qos(qos: ThreadQos) -> bool {
    let priority = match qos {
        ThreadQos::UserInteractive => THREAD_PRIORITY_HIGHEST,
        ThreadQos::UserInitiated => THREAD_PRIORITY_ABOVE_NORMAL,
        ThreadQos::Utility => THREAD_PRIORITY_BELOW_NORMAL,
    };
    // SAFETY: sólo cambia la prioridad del hilo que llama (pseudo-handle válido).
    unsafe { SetThreadPriority(GetCurrentThread(), priority) }.is_ok()
}

/// Memoria privada del proceso («Memoria» del Administrador de tareas), en bytes.
pub fn phys_footprint() -> Option<u64> {
    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: `counters` tiene `size` bytes; la versión EX empieza con los
    // campos de PROCESS_MEMORY_COUNTERS y el sistema distingue ambas por `size`.
    unsafe {
        GetProcessMemoryInfo(GetCurrentProcess(), (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(), size).ok()?;
    }
    Some(counters.PrivateUsage as u64)
}

/// Memoria física del equipo: (total, disponible), en bytes.
pub fn system_memory() -> Option<(u64, u64)> {
    let mut status = MEMORYSTATUSEX { dwLength: size_of::<MEMORYSTATUSEX>() as u32, ..Default::default() };
    // SAFETY: la estructura lleva su tamaño, como exige la función.
    unsafe { GlobalMemoryStatusEx(&mut status).ok()? };
    Some((status.ullTotalPhys, status.ullAvailPhys))
}

/// Si está activado el ahorro de energía (el «ahorro de batería» de Windows 10):
/// como el modo de bajo consumo de macOS, frena la CPU, la GPU y lo que corre en
/// segundo plano. En Windows 11 puede estar activado también con el cargador.
pub fn energy_saver_on() -> bool {
    let mut status = SYSTEM_POWER_STATUS::default();
    // SAFETY: puntero a una estructura local que la llamada rellena.
    unsafe { GetSystemPowerStatus(&mut status) }.is_ok() && status.SystemStatusFlag == 1
}

/// Versión de Windows («10.0.26100»). Se lee del registro: `GetVersionEx`
/// responde 6.2 a los ejecutables sin manifiesto de compatibilidad.
pub fn os_version() -> Option<String> {
    let build = registry_string(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion", "CurrentBuildNumber")?;
    Some(format!("10.0.{build}"))
}

/// Nombre comercial del procesador.
pub fn cpu_brand() -> Option<String> {
    registry_string(r"HARDWARE\DESCRIPTION\System\CentralProcessor\0", "ProcessorNameString")
}

/// Núcleos físicos del procesador (sin contar los hilos de cada uno).
pub fn physical_cores() -> Option<u64> {
    let mut bytes = 0u32;
    // SAFETY: la primera llamada sólo pregunta el tamaño; la segunda escribe
    // como mucho los `bytes` bytes que tiene `records`.
    let records = unsafe {
        let _ = GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut bytes);
        let mut records = vec![0u8; bytes as usize];
        GetLogicalProcessorInformationEx(RelationProcessorCore, Some(records.as_mut_ptr().cast()), &mut bytes).ok()?;
        records.truncate(bytes as usize);
        records
    };
    // Un registro por núcleo; cada uno lleva su tamaño en su segundo campo.
    let (mut cores, mut at) = (0u64, 0usize);
    while let Some(size) = records.get(at + 4..at + 8) {
        let size = u32::from_ne_bytes(size.try_into().ok()?) as usize;
        if size == 0 {
            break;
        }
        cores += 1;
        at += size;
    }
    (cores > 0).then_some(cores)
}

/// Valor de texto de una clave de `HKEY_LOCAL_MACHINE`.
fn registry_string(key: &str, value: &str) -> Option<String> {
    let wide = |text: &str| text.encode_utf16().chain([0]).collect::<Vec<u16>>();
    let (key, value) = (wide(key), wide(value));
    let mut buf = [0u16; 256];
    let mut bytes = size_of_val(&buf) as u32;
    // SAFETY: `key` y `value` terminan en nulo y viven durante la llamada;
    // `buf` tiene `bytes` bytes y RRF_RT_REG_SZ garantiza un texto terminado en nulo.
    let status = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            PCWSTR(key.as_ptr()),
            PCWSTR(value.as_ptr()),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    status.ok().ok()?;
    Some(utf16_until_nul(&buf).trim().to_string()).filter(|text| !text.is_empty())
}

/// Idioma preferido del usuario («es-CL»).
pub fn user_locale() -> Option<String> {
    let mut buf = [0u16; 85]; // LOCALE_NAME_MAX_LENGTH
    // SAFETY: la función escribe como mucho `buf.len()` unidades, con el nulo.
    let len = unsafe { GetUserDefaultLocaleName(&mut buf) };
    (len > 1).then(|| utf16_until_nul(&buf))
}

fn utf16_until_nul(buf: &[u16]) -> String {
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    String::from_utf16_lossy(&buf[..len])
}

/// Mientras exista alguno, el equipo no se suspende; con `keep_display`, la
/// pantalla tampoco se apaga.
///
/// `SetThreadExecutionState` es un estado por hilo, así que un hilo propio lo
/// mantiene hasta que se suelta el valor.
pub struct KeepAwake {
    stop: Option<std::sync::mpsc::Sender<()>>,
}

impl KeepAwake {
    pub fn begin(keep_display: bool) -> Self {
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let spawned = std::thread::Builder::new().name("midulive-keep-awake".into()).spawn(move || {
            let mut state = ES_CONTINUOUS | ES_SYSTEM_REQUIRED;
            if keep_display {
                state |= ES_DISPLAY_REQUIRED;
            }
            set_execution_state(state);
            // Termina cuando se suelta el emisor.
            let _ = stopped.recv();
            set_execution_state(ES_CONTINUOUS);
        });
        if let Err(e) = spawned {
            log::warn!("No se pudo impedir la suspensión del equipo: {e}");
        }
        Self { stop: Some(stop) }
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.stop.take();
    }
}

fn set_execution_state(state: EXECUTION_STATE) {
    // SAFETY: sólo cambia el estado de energía que pide el hilo que llama.
    unsafe { SetThreadExecutionState(state) };
}

/// Abre una dirección (`https:`, `ms-settings:`…) con la aplicación asociada.
pub fn open_url(url: &str) -> bool {
    std::process::Command::new("explorer.exe").arg(url).spawn().is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reports_process_and_system_info() {
        assert!(cpu_time_secs() >= 0.0);
        assert!(phys_footprint().is_some_and(|bytes| bytes > 0));
        assert!(system_memory().is_some_and(|(total, free)| total > free && free > 0));
        assert!(os_version().is_some_and(|v| v.starts_with("10.")));
        assert!(cpu_brand().is_some());
        let logical = std::thread::available_parallelism().map_or(1, |n| n.get() as u64);
        assert!(physical_cores().is_some_and(|cores| (1..=logical).contains(&cores)));
        eprintln!("ahorro de energía: {}", energy_saver_on());
        assert!(user_locale().is_some());
    }

    #[test]
    fn spawn_detached_runs_and_contains_panics() {
        let (tx, rx) = std::sync::mpsc::channel();
        spawn_detached("panics", || panic!("se queda en su hilo"));
        spawn_detached("works", move || tx.send(7).unwrap());
        assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(5)), Ok(7));
    }
}

/// La app no abre consola propia (subsistema «windows»): las órdenes de línea
/// (`--import-obs`, `--selftest`) escriben en la de quien las lanzó. Si la
/// salida ya va a un archivo o una tubería, se deja como está.
pub fn attach_parent_console() {
    use windows::Win32::System::Console::{ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_OUTPUT_HANDLE};
    // SAFETY: consultas sin punteros; si no hay consola de la que colgarse, falla sin más.
    unsafe {
        let redirected = GetStdHandle(STD_OUTPUT_HANDLE).is_ok_and(|handle| !handle.is_invalid() && !handle.0.is_null());
        if !redirected {
            let _ = AttachConsole(ATTACH_PARENT_PROCESS);
        }
    }
}
