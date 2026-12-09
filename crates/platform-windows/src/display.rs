//! Pantallas conectadas.

use crate::capture::{monitors, utf16_until_nul};
use windows::Win32::Graphics::Gdi::{DISPLAY_DEVICEW, EnumDisplayDevicesW};
use windows::Win32::UI::WindowsAndMessaging::EDD_GET_DEVICE_INTERFACE_NAME;
use windows::core::HSTRING;

/// Ids de las pantallas activas (ver `capture::Monitor::id`), la principal primero.
pub fn active_displays() -> Vec<u32> {
    monitors().into_iter().map(|m| m.id).collect()
}

/// Identificador estable de una pantalla (su nombre de dispositivo): sobrevive
/// a apagarla y encenderla. Vacío si no está conectada.
pub fn display_uuid(id: u32) -> String {
    monitors().into_iter().find(|m| m.id == id).map(|m| m.device).unwrap_or_default()
}

/// Ruta de interfaz del monitor enchufado a una pantalla
/// (`\\?\DISPLAY#GSM5B09#…#{e6f07b5f-…}`): nombra al monitor en sí y no a la
/// salida de la tarjeta, y es como lo guarda OBS. Vacía si no se conoce.
pub fn display_interface(id: u32) -> String {
    let device = display_uuid(id);
    if device.is_empty() {
        return String::new();
    }
    let mut found = DISPLAY_DEVICEW { cb: size_of::<DISPLAY_DEVICEW>() as u32, ..Default::default() };
    // SAFETY: la cadena vive durante la llamada y `found` lleva su tamaño.
    let known = unsafe { EnumDisplayDevicesW(&HSTRING::from(device), 0, &mut found, EDD_GET_DEVICE_INTERFACE_NAME) };
    if known.as_bool() { utf16_until_nul(&found.DeviceID) } else { String::new() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_the_monitor_behind_each_display() {
        for id in active_displays() {
            let (device, interface) = (display_uuid(id), display_interface(id));
            println!("{device} → {interface}");
            assert!(device.starts_with(r"\\.\DISPLAY"), "{device}");
            // Una pantalla sin monitor (sesión remota) no tiene ruta.
            assert!(interface.is_empty() || interface.starts_with(r"\\?\DISPLAY#"), "{interface}");
        }
        assert_eq!(display_interface(0), "");
    }
}
