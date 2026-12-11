//! Integración con Kick: inicio de sesión (OAuth 2.1 con PKCE), la clave de
//! emisión y la información del directo (título, categoría y etiquetas).
//!
//! Kick no tiene chat por la API pública sin un servidor que reciba sus
//! webhooks, así que aquí no hay chat.

pub mod api;

use crate::config::KickClient;

/// Client ID y secreto de una app de Kick (kick.com → Ajustes → Desarrollador).
/// Kick pide el secreto también con PKCE. Lo normal es pegarlos en Ajustes →
/// Emisión; también se pueden fijar al compilar (en el entorno o en
/// `.env.local`, ver `build.rs`) o al ejecutar con `MIDULIVE_KICK_CLIENT_ID` y
/// `MIDULIVE_KICK_CLIENT_SECRET`.
#[derive(Clone, Debug, PartialEq)]
pub struct Credentials {
    pub id: String,
    pub secret: String,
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

/// La app fijada al compilar o por entorno, si la hay.
pub fn built_in() -> Option<Credentials> {
    Some(Credentials {
        id: setting("MIDULIVE_KICK_CLIENT_ID", option_env!("MIDULIVE_KICK_CLIENT_ID"))?,
        secret: setting("MIDULIVE_KICK_CLIENT_SECRET", option_env!("MIDULIVE_KICK_CLIENT_SECRET"))?,
    })
}

/// La app integrada o, si no hay, la pegada en Ajustes (con sus dos valores).
pub fn credentials(saved: &KickClient) -> Option<Credentials> {
    built_in().or_else(|| {
        let value = |v: &str| Some(v.trim().to_string()).filter(|v| !v.is_empty());
        Some(Credentials { id: value(&saved.id)?, secret: value(&saved.secret)? })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn la_app_pegada_necesita_id_y_secreto() {
        let client = |id: &str, secret: &str| KickClient { id: id.into(), secret: secret.into() };
        assert_eq!(credentials(&client("id", "")), None);
        assert_eq!(credentials(&client("", "s")), None);
        assert_eq!(credentials(&client(" id ", " s ")), Some(Credentials { id: "id".into(), secret: "s".into() }));
    }
}
