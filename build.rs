/// Ajustes que se incrustan al compilar (los leen `option_env!`). No van en el
/// código: cada build usa los suyos, del entorno o de `.env.local` (ignorado por git).
const BUILD_SETTINGS: [&str; 3] =
    ["MIDULIVE_TWITCH_CLIENT_ID", "MIDULIVE_YOUTUBE_CLIENT_ID", "MIDULIVE_YOUTUBE_CLIENT_SECRET"];

fn main() {
    let root = std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").unwrap());

    // Incrusta Info.plist en el binario para que macOS muestre los diálogos de
    // permisos (cámara, micrófono) también al ejecutar con `cargo run`, sin bundle.
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        let plist = root.join("resources/Info.plist");
        println!("cargo:rerun-if-changed={}", plist.display());
        println!("cargo:rustc-link-arg-bins=-Wl,-sectcreate,__TEXT,__info_plist,{}", plist.display());
    }
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        windows_resources(&root);
    }

    // Lo que ya viene en el entorno manda sobre `.env.local`. Si el archivo no
    // existe no se vigila (Cargo recompilaría siempre): tras crearlo, `touch build.rs`.
    for key in BUILD_SETTINGS {
        println!("cargo:rerun-if-env-changed={key}");
    }
    let env_file = root.join(".env.local");
    let Ok(text) = std::fs::read_to_string(&env_file) else { return };
    println!("cargo:rerun-if-changed={}", env_file.display());
    for line in text.lines().map(str::trim).filter(|l| !l.starts_with('#')) {
        let Some((key, value)) = line.split_once('=') else { continue };
        let (key, value) = (key.trim(), value.trim().trim_matches('"'));
        if BUILD_SETTINGS.contains(&key) && !value.is_empty() && std::env::var_os(key).is_none() {
            println!("cargo:rustc-env={key}={value}");
        }
    }
}

/// Incrusta en el .exe de Windows su icono y sus datos de versión (los que
/// enseña el Explorador). El icono con id 1 es además el que GPUI pone en la
/// ventana y en la barra de tareas; el manifiesto lo incrusta GPUI.
fn windows_resources(root: &std::path::Path) {
    let icon = root.join("resources/windows/AppIcon.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    // «1.2.3-beta.1» → 1,2,3,0
    let mut numbers: Vec<u16> = version.split(['.', '-', '+']).take(3).map(|n| n.parse().unwrap_or(0)).collect();
    numbers.resize(4, 0);
    let numbers = numbers.iter().map(u16::to_string).collect::<Vec<_>>().join(",");
    let icon = icon.display().to_string().replace('\\', "\\\\");
    let script = format!(
        r#"#pragma code_page(65001)
1 ICON "{icon}"
1 VERSIONINFO
FILEVERSION {numbers}
PRODUCTVERSION {numbers}
FILEOS 0x40004
FILETYPE 0x1
BEGIN
    BLOCK "StringFileInfo"
    BEGIN
        BLOCK "040904b0"
        BEGIN
            VALUE "CompanyName", "midudev"
            VALUE "FileDescription", "Midulive"
            VALUE "FileVersion", "{version}"
            VALUE "InternalName", "midulive"
            VALUE "LegalCopyright", "© 2026 Miguel Ángel Durán (midudev)"
            VALUE "OriginalFilename", "midulive.exe"
            VALUE "ProductName", "Midulive"
            VALUE "ProductVersion", "{version}"
        END
    END
    BLOCK "VarFileInfo"
    BEGIN
        VALUE "Translation", 0x409, 1200
    END
END
"#
    );
    let path = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap()).join("midulive.rc");
    std::fs::write(&path, script).expect("no se pudo escribir midulive.rc");
    embed_resource::compile(&path, embed_resource::NONE).manifest_optional().expect("no se pudieron compilar los recursos de Windows");
}
