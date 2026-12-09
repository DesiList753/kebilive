//! Pantallas conectadas. Pendiente: de momento no se enumera ninguna.

/// Ids de las pantallas activas.
pub fn active_displays() -> Vec<u32> {
    Vec::new()
}

/// Identificador estable de una pantalla (sobrevive a apagarla y encenderla).
/// Vacío si no se conoce.
pub fn display_uuid(_id: u32) -> String {
    String::new()
}
