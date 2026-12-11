//! Actualizaciones de la app: busca la última versión publicada en GitHub y
//! avisa si hay una más nueva, con sus novedades.
//!
//! La copia instalada se actualiza sola: baja el instalador de la release por
//! HTTPS, comprueba que coincide con el SHA-256 publicado junto a él y que
//! viene firmado con la clave de KebiLive (Ed25519, `resources/update.pub`) y, al
//! cerrar la app, lo ejecuta en silencio y vuelve a abrir KebiLive. Es lo mismo
//! que bajarlo a mano de la página de la release. Una copia sin instalar (el
//! zip) no se toca: su botón abre esa página.

use crate::i18n::tr;
use crate::twitch::http;
use anyhow::{Context, Result, anyhow, bail, ensure};
use std::path::{Path, PathBuf};

/// Repositorio de GitHub del que salen las versiones.
pub const REPO: &str = "DesiList753/kebilive";

/// Clave pública con la que se firman los instaladores (`scripts/sign-update.mjs`).
const UPDATE_KEY: &str = include_str!("../resources/update.pub");

/// Tope de la descarga del instalador.
const MAX_DOWNLOAD: usize = 256 * 1024 * 1024;

/// Versión `X.Y.Z`, con un sufijo opcional (`-beta.1`) que va antes de la final.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Version {
    numbers: [u64; 3],
    pre: Option<String>,
}

impl Version {
    pub fn parse(text: &str) -> Option<Self> {
        let text = text.trim().trim_start_matches('v');
        let (core, pre) = match text.split_once('-') {
            Some((core, pre)) => (core, Some(pre.to_string())),
            None => (text, None),
        };
        let mut parts = core.split('.').map(|n| n.parse::<u64>().ok());
        let numbers = [parts.next()??, parts.next()??, parts.next()??];
        parts.next().is_none().then_some(Self { numbers, pre })
    }

    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("versión de Cargo.toml")
    }
}

impl Ord for Version {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        // Con los mismos números, la versión final va después de sus betas.
        self.numbers.cmp(&other.numbers).then_with(|| match (&self.pre, &other.pre) {
            (None, None) => std::cmp::Ordering::Equal,
            (None, Some(_)) => std::cmp::Ordering::Greater,
            (Some(_), None) => std::cmp::Ordering::Less,
            (Some(a), Some(b)) => a.cmp(b),
        })
    }
}

impl PartialOrd for Version {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [major, minor, patch] = self.numbers;
        write!(f, "{major}.{minor}.{patch}")?;
        if let Some(pre) = &self.pre {
            write!(f, "-{pre}")?;
        }
        Ok(())
    }
}

/// Una versión publicada.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// Notas de la release, en Markdown.
    pub notes: String,
    /// Página de la release en GitHub.
    pub page: String,
    setup_url: String,
    sha256_url: String,
    signature_url: String,
}

impl Release {
    /// Una versión de ejemplo para las pruebas de la interfaz.
    #[cfg(test)]
    pub fn sample(version: &str, notes: &str) -> Self {
        Self {
            version: Version::parse(version).expect("versión"),
            notes: notes.into(),
            page: format!("https://github.com/{REPO}/releases/tag/v{version}"),
            setup_url: String::new(),
            sha256_url: String::new(),
            signature_url: String::new(),
        }
    }
}

#[derive(serde::Deserialize)]
struct GitHubRelease {
    tag_name: String,
    html_url: String,
    #[serde(default)]
    body: Option<String>,
    #[serde(default)]
    draft: bool,
    #[serde(default)]
    prerelease: bool,
    #[serde(default)]
    published_at: Option<String>,
    #[serde(default)]
    assets: Vec<GitHubAsset>,
}

#[derive(serde::Deserialize)]
struct GitHubAsset {
    name: String,
    browser_download_url: String,
}

/// La última versión publicada, si es más nueva que `current`.
///
/// La API de GitHub sólo deja 60 consultas por hora a cada dirección IP sin
/// cuenta, y hay conexiones que comparten IP entre mucha gente: a esas les
/// responde 403 casi siempre. Si la API falla, se lee lo mismo de
/// `latest.json`, un archivo de la propia release que no pasa por ese límite.
pub fn check(current: &Version) -> Result<Option<Release>> {
    let release = latest_from_api().or_else(|api_error| {
        latest_from_manifest().map_err(|manifest_error| {
            log::info!("Tampoco se pudo leer latest.json: {manifest_error:#}");
            api_error
        })
    })?;
    newer_release(release, current)
}

fn latest_from_api() -> Result<GitHubRelease> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let resp = http::request("GET", &url, &[("X-GitHub-Api-Version", "2022-11-28")], http::Body::None)
        .context(tr("No se pudo consultar la última versión", "Could not look up the latest version"))?;
    if !resp.ok() {
        bail!("{}", trf!("GitHub respondió {}: {}", "GitHub answered {}: {}", resp.status, resp.error_message()));
    }
    resp.json()
}

/// La descripción de la última release que el flujo de publicación sube junto
/// al instalador, con el mismo formato que da la API.
fn latest_from_manifest() -> Result<GitHubRelease> {
    let url = format!("https://github.com/{REPO}/releases/latest/download/latest.json");
    let resp = http::request("GET", &url, &[], http::Body::None)?;
    ensure!(resp.ok(), "latest.json: {}", resp.status);
    resp.json()
}

fn newer_release(release: GitHubRelease, current: &Version) -> Result<Option<Release>> {
    let version = Version::parse(&release.tag_name)
        .ok_or_else(|| anyhow!(trf!("Versión no válida: {}", "Invalid version: {}", release.tag_name)))?;
    if release.draft || release.prerelease || version <= *current {
        return Ok(None);
    }
    let setup_name = setup_file(&version);
    let asset = |name: &str| release.assets.iter().find(|a| a.name == name).map(|a| a.browser_download_url.clone());
    // Una versión puede salir sin compilación para Windows: ahí no hay a qué actualizar.
    if asset(&setup_name).is_none() {
        return Ok(None);
    }
    let missing = || anyhow!(trf!("La versión {version} no trae {setup_name}", "Version {version} has no {setup_name}"));
    Ok(Some(Release {
        setup_url: asset(&setup_name).ok_or_else(missing)?,
        sha256_url: asset(&format!("{setup_name}.sha256")).ok_or_else(missing)?,
        // Sin firma no se instala: podría no venir de KebiLive.
        signature_url: asset(&format!("{setup_name}.sig")).ok_or_else(missing)?,
        notes: release.body.unwrap_or_default().trim().to_string(),
        page: release.html_url,
        version,
    }))
}

/// Lo que trae una versión, según las notas de su release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Changes {
    pub version: Version,
    /// Página de la release en GitHub.
    pub page: String,
    /// Día de publicación (`AAAA-MM-DD`).
    pub date: Option<String>,
    /// Apartados de las notas (`New`, `Fixes`…) con sus puntos.
    pub sections: Vec<(String, Vec<String>)>,
}

/// Las versiones publicadas después de `from` y hasta `to` (incluida), de la
/// más nueva a la más antigua.
pub fn changes_between(from: &Version, to: &Version) -> Result<Vec<Changes>> {
    let url = format!("https://api.github.com/repos/{REPO}/releases?per_page=100");
    let resp = http::request("GET", &url, &[("X-GitHub-Api-Version", "2022-11-28")], http::Body::None)
        .context(tr("No se pudieron leer las novedades", "Could not read what's new"))?;
    if !resp.ok() {
        bail!("{}", trf!("GitHub respondió {}: {}", "GitHub answered {}: {}", resp.status, resp.error_message()));
    }
    Ok(select_changes(resp.json()?, from, to))
}

fn select_changes(releases: Vec<GitHubRelease>, from: &Version, to: &Version) -> Vec<Changes> {
    let mut changes: Vec<Changes> = releases
        .into_iter()
        .filter(|release| !release.draft && !release.prerelease)
        .filter_map(|release| {
            let version = Version::parse(&release.tag_name)?;
            (version > *from && version <= *to).then(|| Changes {
                sections: note_sections(release.body.as_deref().unwrap_or_default()),
                date: release.published_at.and_then(|date| date.get(..10).map(str::to_string)),
                page: release.html_url,
                version,
            })
        })
        .collect();
    changes.sort_by(|a, b| b.version.cmp(&a.version));
    changes
}

/// Los puntos de las notas de una release, por apartado (`## New`, `## Fixes`…).
/// El de instalación no cuenta: no es una novedad.
pub fn note_sections(notes: &str) -> Vec<(String, Vec<String>)> {
    let mut sections: Vec<(String, Vec<String>)> = Vec::new();
    let mut title = String::new();
    for line in notes.lines().map(str::trim) {
        if let Some(heading) = line.strip_prefix("## ") {
            title = heading.trim().to_string();
            continue;
        }
        let Some(item) = line.strip_prefix("- ").or_else(|| line.strip_prefix("* ")) else { continue };
        if title.eq_ignore_ascii_case("install") || item.trim().is_empty() {
            continue;
        }
        match sections.last_mut() {
            Some((last, items)) if *last == title => items.push(item.trim().to_string()),
            _ => sections.push((title.clone(), vec![item.trim().to_string()])),
        }
    }
    sections
}

/// El instalador de `version`, como se sube a la release.
fn setup_file(version: &Version) -> String {
    format!("KebiLive-{version}-windows-x64-setup.exe")
}

/// La carpeta de `kebilive.exe`, o `None` si es una compilación de desarrollo:
/// lanzada por Cargo (`cargo run`, las pruebas) o dentro de su carpeta `target`.
pub fn running_app() -> Option<PathBuf> {
    if std::env::var_os("CARGO_MANIFEST_DIR").is_some() {
        return None;
    }
    let exe = std::env::current_exe().ok()?;
    let dir = exe.parent()?;
    let built_here = dir.ancestors().any(|d| d.file_name().is_some_and(|name| name == "target"));
    (!built_here).then(|| dir.to_path_buf())
}

/// Por qué no se puede instalar la versión nueva desde la app; `None` si se
/// puede. Sólo la copia que puso el instalador (la que tiene su desinstalador
/// al lado) se actualiza sola: la del zip se baja a mano.
pub fn install_blocker(app: Option<&Path>) -> Option<&'static str> {
    match app {
        Some(app) if app.join("unins000.exe").is_file() => None,
        Some(_) => Some(tr(
            "Esta copia no está instalada (es la del zip): la versión nueva se baja a mano.",
            "This copy isn't installed (it's the zip one): the new version is downloaded by hand.",
        )),
        None => Some(tr("Las compilaciones de desarrollo no se actualizan solas.", "Development builds don't update themselves.")),
    }
}

/// Carpeta donde espera el instalador descargado.
fn staging_dir() -> Result<PathBuf> {
    Ok(dirs::data_local_dir().context("sin %LOCALAPPDATA%")?.join("KebiLive").join("Update"))
}

/// Baja el instalador de `release` y comprueba su SHA-256. Devuelve su ruta.
pub fn prepare(release: &Release, _app: &Path, progress: &mut dyn FnMut(usize, Option<usize>)) -> Result<PathBuf> {
    let setup = http::download_with_progress(&release.setup_url, MAX_DOWNLOAD, progress)?;
    let expected = http::download(&release.sha256_url)?;
    let expected = String::from_utf8_lossy(&expected);
    let expected = expected.split_whitespace().next().unwrap_or_default();
    ensure!(
        expected.len() == 64 && expected.eq_ignore_ascii_case(&sha256_hex(&setup)),
        "{}",
        tr("La descarga no coincide con su SHA-256", "The download doesn't match its SHA-256")
    );
    let signature = http::download(&release.signature_url)?;
    ensure!(
        verify(UPDATE_KEY, &release.version, &sha256_hex(&setup), &String::from_utf8_lossy(&signature)),
        "{}",
        tr(
            "La versión nueva no está firmada por KebiLive: no se instala",
            "The new version isn't signed by KebiLive: it won't be installed"
        )
    );
    let stage = staging_dir()?;
    let _ = std::fs::remove_dir_all(&stage);
    std::fs::create_dir_all(&stage)?;
    let path = stage.join(setup_file(&release.version));
    std::fs::write(&path, &setup).context(tr("No se pudo guardar la versión nueva", "Could not save the new version"))?;
    Ok(path)
}

/// Deja preparado un proceso que, cuando esta app se cierre, ejecuta el
/// instalador en silencio y abre otra vez KebiLive (la versión nueva).
pub fn install_when_closed(setup: &Path, _app: &Path) -> Result<()> {
    use std::os::windows::process::CommandExt as _;
    // Sin consola y en su propio grupo: sigue vivo al cerrarse la app.
    const CREATE_NO_WINDOW: u32 = 0x0800_0000;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let exe = std::env::current_exe()?;
    let script = install_script(std::process::id(), setup, &exe);
    std::process::Command::new("powershell.exe")
        .args(["-NoProfile", "-NonInteractive", "-ExecutionPolicy", "Bypass", "-WindowStyle", "Hidden", "-Command", &script])
        .creation_flags(CREATE_NO_WINDOW | CREATE_NEW_PROCESS_GROUP)
        .spawn()
        .context(tr("No se pudo preparar la instalación", "Could not prepare the installation"))?;
    Ok(())
}

/// La orden de PowerShell que espera a que se cierre la app (`pid`), instala y
/// la vuelve a abrir. Si la app tarda, el instalador la cierra él mismo.
fn install_script(pid: u32, setup: &Path, exe: &Path) -> String {
    let quote = |path: &Path| format!("'{}'", path.display().to_string().replace('\'', "''"));
    format!(
        "Wait-Process -Id {pid} -Timeout 60 -ErrorAction SilentlyContinue; \
         Start-Process -FilePath {setup} -ArgumentList '/VERYSILENT','/SUPPRESSMSGBOXES','/NORESTART','/NOCANCEL' -Wait; \
         Remove-Item -LiteralPath {setup} -Force -ErrorAction SilentlyContinue; \
         Start-Process -FilePath {exe}",
        setup = quote(setup),
        exe = quote(exe),
    )
}

/// Borra lo que quedara de una actualización a medias.
pub fn clean_leftovers(_: &Path) {
    if let Ok(stage) = staging_dir() {
        let _ = std::fs::remove_dir_all(stage);
    }
}

/// Lo que se firma de cada instalador (igual que en `scripts/sign-update.mjs`).
fn signed_message(version: &Version, sha256: &str) -> String {
    format!("kebilive-update\n{version}\n{}", sha256.to_ascii_lowercase())
}

/// La firma (hex) es de `public_key` (hex) sobre esta versión y este SHA-256.
fn verify(public_key: &str, version: &Version, sha256: &str, signature: &str) -> bool {
    use ed25519_dalek::{Signature, VerifyingKey};
    let bytes = |hex: &str| -> Option<Vec<u8>> {
        let hex = hex.trim();
        (hex.len() % 2 == 0)
            .then(|| (0..hex.len()).step_by(2).map(|i| u8::from_str_radix(hex.get(i..i + 2)?, 16).ok()).collect())
            .flatten()
    };
    let (Some(key), Some(signature)) = (bytes(public_key), bytes(signature)) else { return false };
    let (Ok(key), Ok(signature)) = (<[u8; 32]>::try_from(key), <[u8; 64]>::try_from(signature)) else { return false };
    let Ok(key) = VerifyingKey::from_bytes(&key) else { return false };
    key.verify_strict(signed_message(version, sha256).as_bytes(), &Signature::from_bytes(&signature)).is_ok()
}

fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes).iter().map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    #[test]
    fn compares_versions() {
        assert!(v("0.3.0") > v("0.2.9"));
        assert!(v("v0.10.0") > v("0.9.1"));
        assert!(v("1.0.0") > v("1.0.0-beta.2"));
        assert!(v("1.0.0-beta.2") > v("1.0.0-beta.1"));
        assert_eq!(v("v1.2.3"), v("1.2.3"));
        assert_eq!(v("1.2.3-rc.1").to_string(), "1.2.3-rc.1");
        for bad in ["", "1.2", "1.2.3.4", "a.b.c", "first-live-stream"] {
            assert!(Version::parse(bad).is_none(), "{bad}");
        }
        assert_eq!(Version::current().to_string(), env!("CARGO_PKG_VERSION"));
    }

    fn github(tag: &str, assets: &[&str]) -> GitHubRelease {
        GitHubRelease {
            tag_name: tag.into(),
            html_url: format!("https://github.com/{REPO}/releases/tag/{tag}"),
            body: Some("## New\n\n- something\n".into()),
            draft: false,
            prerelease: false,
            published_at: Some(format!("2026-12-1{}T20:00:00Z", tag.len() % 10)),
            assets: assets
                .iter()
                .map(|name| GitHubAsset { name: name.to_string(), browser_download_url: format!("https://example.com/{name}") })
                .collect(),
        }
    }

    #[test]
    fn picks_newer_releases_with_their_installer() {
        let name = setup_file(&v("0.4.0"));
        assert_eq!(name, "KebiLive-0.4.0-windows-x64-setup.exe");
        let files = [name.clone(), format!("{name}.sha256"), format!("{name}.sig")];
        let zip: Vec<&str> = files.iter().map(String::as_str).collect();
        let release = newer_release(github("v0.4.0", &zip), &v("0.3.0")).unwrap().unwrap();
        assert_eq!(release.version, v("0.4.0"));
        assert_eq!(release.setup_url, format!("https://example.com/{name}"));
        assert_eq!(release.sha256_url, format!("https://example.com/{name}.sha256"));
        assert_eq!(release.notes, "## New\n\n- something");
        let zip_only = ["KebiLive-0.4.0-windows-x64.zip", "KebiLive-0.4.0-windows-x64.zip.sha256"];
        assert!(newer_release(github("v0.4.0", &zip_only), &v("0.3.0")).unwrap().is_none(), "sin instalador");
        assert!(newer_release(github("v0.4.0", &zip), &v("0.4.0")).unwrap().is_none(), "la misma");
        assert!(newer_release(github("v0.4.0", &zip), &v("0.5.0")).unwrap().is_none(), "una anterior");
        assert!(newer_release(github("v0.4.0", &zip[..1]), &v("0.3.0")).is_err(), "sin su SHA-256");
        assert!(newer_release(github("v0.4.0", &zip[..2]), &v("0.3.0")).is_err(), "sin su firma");
        let mut pre = github("v0.4.0", &zip);
        pre.prerelease = true;
        assert!(newer_release(pre, &v("0.3.0")).unwrap().is_none(), "las betas no se ofrecen");
    }

    #[test]
    fn only_signed_installers_pass() {
        use ed25519_dalek::{Signer, SigningKey};
        let key = SigningKey::from_bytes(&[7; 32]);
        let public: String = key.verifying_key().as_bytes().iter().map(|b| format!("{b:02x}")).collect();
        let sha = sha256_hex(b"instalador");
        let sign = |version: &str, sha: &str| -> String {
            key.sign(signed_message(&v(version), sha).as_bytes()).to_bytes().iter().map(|b| format!("{b:02x}")).collect()
        };
        let good = sign("0.6.0", &sha);
        assert!(verify(&public, &v("0.6.0"), &sha, &format!("{good}\n")));
        assert!(verify(&public, &v("0.6.0"), &sha.to_uppercase(), &good), "el hex en mayúsculas vale");
        assert!(!verify(&public, &v("0.6.1"), &sha, &good), "firma de otra versión");
        assert!(!verify(&public, &v("0.6.0"), &sha256_hex(b"otro"), &good), "otro instalador");
        let other: String = SigningKey::from_bytes(&[8; 32]).verifying_key().as_bytes().iter().map(|b| format!("{b:02x}")).collect();
        assert!(!verify(&other, &v("0.6.0"), &sha, &good), "otra clave");
        assert!(!verify(&public, &v("0.6.0"), &sha, "zz"), "basura");
        // Hecha con scripts/sign-update.mjs y la misma clave de prueba ([7; 32]).
        let from_script = "3324765e8c39af54f678e5585a603cbba54b0e2443a8b8863b2b20144871a335\
                           c320c4b1145d2beb8f323b64601e73f6280f0068f88cd18131f3b9000c20d701";
        assert!(verify(&public, &v("0.6.0"), &sha, from_script), "el script y la app firman lo mismo");
        // La clave compilada es una clave Ed25519 válida.
        assert!(bytes_ok(UPDATE_KEY));
    }

    fn bytes_ok(hex: &str) -> bool {
        let hex = hex.trim();
        hex.len() == 64 && hex.chars().all(|c| c.is_ascii_hexdigit())
    }

    #[test]
    fn parses_the_github_answer() {
        let zip = setup_file(&v("0.3.0"));
        let json = format!(
            r#"{{"tag_name":"v0.3.0","html_url":"https://github.com/midudev/midulive/releases/tag/v0.3.0",
            "draft":false,"prerelease":false,"body":null,"assets":[
            {{"name":"{zip}","browser_download_url":"https://x/z"}},
            {{"name":"{zip}.sha256","browser_download_url":"https://x/s"}},
            {{"name":"{zip}.sig","browser_download_url":"https://x/g"}}]}}"#
        );
        let release: GitHubRelease = serde_json::from_str(&json).unwrap();
        assert_eq!(newer_release(release, &v("0.2.0")).unwrap().unwrap().notes, "");
    }

    #[test]
    fn reads_release_notes_by_section() {
        let notes = "## New\n\n- stream to Facebook\n- redesign Settings\n\n## Fixes\n\n* fix the chat\n\n\
                     ## Install\n\n- not a change\n```sh\nbrew install\n```";
        assert_eq!(
            note_sections(notes),
            [
                ("New".to_string(), vec!["stream to Facebook".to_string(), "redesign Settings".to_string()]),
                ("Fixes".to_string(), vec!["fix the chat".to_string()]),
            ]
        );
        assert!(note_sections("Sin lista").is_empty());
    }

    #[test]
    fn collects_the_versions_in_between() {
        let releases = ["v0.1.0", "v0.4.0", "v0.2.0", "v0.3.0", "v0.5.0", "first-live-stream"].map(|tag| github(tag, &[]));
        let versions = |from: &str, to: &str| {
            select_changes(releases.iter().map(|r| github(&r.tag_name, &[])).collect(), &v(from), &v(to))
                .into_iter()
                .map(|c| c.version.to_string())
                .collect::<Vec<_>>()
        };
        assert_eq!(versions("0.1.0", "0.4.0"), ["0.4.0", "0.3.0", "0.2.0"], "de la más nueva a la más antigua");
        assert_eq!(versions("0.3.0", "0.4.0"), ["0.4.0"]);
        assert!(versions("0.4.0", "0.4.0").is_empty());
        let changes = select_changes(vec![github("v0.4.0", &[])], &v("0.3.0"), &v("0.4.0"));
        assert_eq!(changes[0].date.as_deref(), Some("2026-12-16"));
        assert_eq!(changes[0].sections, [("New".to_string(), vec!["something".to_string()])]);
    }

    #[test]
    fn only_the_installed_copy_updates_itself() {
        assert!(install_blocker(None).is_some());
        let dir = std::env::temp_dir().join(format!("kebilive-update-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        assert!(install_blocker(Some(&dir)).is_some(), "la del zip");
        std::fs::write(dir.join("unins000.exe"), b"").unwrap();
        assert!(install_blocker(Some(&dir)).is_none(), "la instalada");
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(running_app(), None, "las pruebas las lanza Cargo");
    }

    #[test]
    fn the_install_script_quotes_its_paths() {
        let script = install_script(42, Path::new(r"C:\Users\O'Brien\setup.exe"), Path::new(r"C:\Apps\KebiLive.exe"));
        assert!(script.starts_with("Wait-Process -Id 42 "));
        assert!(script.contains(r"-FilePath 'C:\Users\O''Brien\setup.exe' -ArgumentList '/VERYSILENT'"));
        assert!(script.ends_with(r"Start-Process -FilePath 'C:\Apps\KebiLive.exe'"));
    }
}
