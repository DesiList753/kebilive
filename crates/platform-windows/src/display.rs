//! Pantallas conectadas.

use crate::capture::monitors;

/// Ids de las pantallas activas (ver `capture::Monitor::id`), la principal primero.
pub fn active_displays() -> Vec<u32> {
    monitors().into_iter().map(|m| m.id).collect()
}

/// Identificador estable de una pantalla (su nombre de dispositivo): sobrevive
/// a apagarla y encenderla. Vacío si no está conectada.
pub fn display_uuid(id: u32) -> String {
    monitors().into_iter().find(|m| m.id == id).map(|m| m.device).unwrap_or_default()
}
