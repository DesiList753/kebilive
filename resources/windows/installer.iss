; Instalador de Midulive para Windows (Inno Setup 6). Lo compila
; scripts/package-windows.sh, que pasa la versión y la carpeta con Midulive.exe y
; las licencias:
;
;   ISCC /DAppVersion=X.Y.Z /DAppFiles=<carpeta> /O<salida> installer.iss
;
; Se instala para el usuario (en %LOCALAPPDATA%\Programs\Midulive), sin pedir
; permisos de administrador; una versión nueva se instala encima de la anterior.
; Los ajustes y los registros no se tocan al desinstalar.

#ifndef AppVersion
  #error Falta /DAppVersion
#endif
#ifndef AppFiles
  #error Falta /DAppFiles (la carpeta con Midulive.exe)
#endif
; «1.2.3-beta.1» → 1.2.3: los datos de versión del .exe sólo admiten números.
#define FileVersion Copy(AppVersion, 1, Pos("-", AppVersion + "-") - 1)

[Setup]
; Identifica la instalación entre versiones: no se cambia nunca.
AppId={{F44DF5D7-EC34-4F4A-A9F5-F21E95EF2CD2}
AppName=Midulive
AppVersion={#AppVersion}
AppVerName=Midulive {#AppVersion}
AppPublisher=midudev
AppPublisherURL=https://midu.live
AppSupportURL=https://github.com/DesiList753/midulive/issues
AppUpdatesURL=https://github.com/DesiList753/midulive/releases
AppCopyright=© 2026 Miguel Ángel Durán (midudev)
VersionInfoVersion={#FileVersion}
PrivilegesRequired=lowest
DefaultDirName={autopf}\Midulive
DisableProgramGroupPage=yes
; Windows 10 2004 o posterior, de 64 bits.
MinVersion=10.0.19041
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Si Midulive está abierta, el instalador pide cerrarla antes de copiar nada.
CloseApplications=yes
RestartApplications=no
SetupIconFile=AppIcon.ico
UninstallDisplayIcon={app}\Midulive.exe
UninstallDisplayName=Midulive
WizardStyle=modern
ShowLanguageDialog=auto
Compression=lzma2/max
SolidCompression=yes
OutputBaseFilename=Midulive-{#AppVersion}-windows-x64-setup

[Languages]
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#AppFiles}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\Midulive"; Filename: "{app}\Midulive.exe"
Name: "{autodesktop}\Midulive"; Filename: "{app}\Midulive.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\Midulive.exe"; Description: "{cm:LaunchProgram,Midulive}"; Flags: nowait postinstall skipifsilent
