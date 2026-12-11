//! Integración con Kick: inicio de sesión (OAuth 2.1 con PKCE), la clave de
//! emisión y la información del directo (título, categoría y etiquetas).
//!
//! El chat se lee por el WebSocket (Pusher) de la web de Kick: la API pública
//! sólo lo da por webhooks, que necesitan un servidor.

pub mod api;
pub mod chat;

use crate::config::KickClient;
use api::Exchange;

/// Servidor de Kebi que canjea las sesiones de la app de Kick de KebiLive.
const SERVER: &str = "https://api.bitdock.dev";

/// App de Kick con la que se inicia sesión y quién canjea sus códigos.
#[derive(Clone, Debug, PartialEq)]
pub struct Credentials {
    pub id: String,
    pub exchange: Exchange,
}

fn setting(var: &str, built: Option<&str>) -> Option<String> {
    if cfg!(test) {
        return None;
    }
    std::env::var(var)
        .ok()
        .or_else(|| built.map(str::to_string))
        .map(|v| v.trim().to_string())
        .filter(|v| !v.is_empty())
}

/// El servidor de Kebi (`KEBILIVE_KICK_SERVER` lo cambia, para probar).
pub fn server() -> String {
    setting("KEBILIVE_KICK_SERVER", None).unwrap_or_else(|| SERVER.to_string())
}

/// Si la compilación trae la app de Kick de KebiLive.
pub fn has_built_in() -> bool {
    setting("KEBILIVE_KICK_CLIENT_ID", option_env!("KEBILIVE_KICK_CLIENT_ID")).is_some()
}

/// La app de Kick de KebiLive, si la compilación trae su Client ID (que no es
/// secreto). Su secreto no viaja en la app: los códigos y las renovaciones los
/// canjea el servidor de Kebi (`KEBILIVE_KICK_SERVER` lo cambia, para probar).
pub fn built_in(saved: &KickClient) -> Option<Credentials> {
    let id = setting("KEBILIVE_KICK_CLIENT_ID", option_env!("KEBILIVE_KICK_CLIENT_ID"))?;
    let base = server();
    Some(Credentials { id, exchange: Exchange::Server { base, install: saved.install.clone() } })
}

/// La app de KebiLive o, si la compilación no la trae, la pegada en Ajustes
/// (con sus dos valores; esa canjea directamente con Kick).
pub fn credentials(saved: &KickClient) -> Option<Credentials> {
    built_in(saved).or_else(|| {
        let value = |v: &str| Some(v.trim().to_string()).filter(|v| !v.is_empty());
        Some(Credentials { id: value(&saved.id)?, exchange: Exchange::Own { secret: value(&saved.secret)? } })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_app_pegada_necesita_id_y_secreto() {
        let client = |id: &str, secret: &str| KickClient { id: id.into(), secret: secret.into(), install: String::new() };
        assert_eq!(credentials(&client("id", "")), None);
        assert_eq!(credentials(&client("", "s")), None);
        assert_eq!(
            credentials(&client(" id ", " s ")),
            Some(Credentials { id: "id".into(), exchange: Exchange::Own { secret: "s".into() } })
        );
    }
}
