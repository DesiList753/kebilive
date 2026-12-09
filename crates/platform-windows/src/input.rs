//! Botones extra del ratón como atajos globales. Pendiente: no se capturan.

/// Avisa de las pulsaciones de los botones elegidos mientras existe.
pub struct MouseButtonHook;

impl MouseButtonHook {
    pub fn start(_on_press: impl Fn(i64) + Send + 'static) -> Self {
        log::warn!("Atajos con botones del ratón sin implementar en Windows");
        Self
    }

    pub fn set_buttons(&self, _buttons: impl IntoIterator<Item = i64>) {}

    pub fn set_learning(&self, _on: bool) {}
}

/// Windows no pide permiso para observar el ratón.
pub fn has_permission() -> bool {
    true
}
