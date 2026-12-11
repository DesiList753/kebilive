; Instalador de KebiLive para Windows (Inno Setup 6). Lo compila
; scripts/package-windows.sh, que pasa la versión y la carpeta con KebiLive.exe y
; las licencias:
;
;   ISCC /DAppVersion=X.Y.Z /DAppFiles=<carpeta> /O<salida> installer.iss
;
; Se instala para el usuario (en %LOCALAPPDATA%\Programs\KebiLive), sin pedir
; permisos de administrador; una versión nueva se instala encima de la anterior.
; Los ajustes y los registros no se tocan al desinstalar.

#ifndef AppVersion
  #error Falta /DAppVersion
#endif
#ifndef AppFiles
  #error Falta /DAppFiles (la carpeta con KebiLive.exe)
#endif
; «1.2.3-beta.1» → 1.2.3: los datos de versión del .exe sólo admiten números.
#define FileVersion Copy(AppVersion, 1, Pos("-", AppVersion + "-") - 1)

[Setup]
; Identifica la instalación entre versiones: no se cambia nunca.
AppId={{C9B4408E-A3C3-4D21-AE04-1F457E64FB2D}
AppName=KebiLive
AppVersion={#AppVersion}
AppVerName=KebiLive {#AppVersion}
AppPublisher=Desi
AppPublisherURL=https://github.com/DesiList753/kebilive
AppSupportURL=https://github.com/DesiList753/kebilive/issues
AppUpdatesURL=https://github.com/DesiList753/kebilive/releases
AppCopyright=© 2026 Desi. Based on Midulive by midudev
VersionInfoVersion={#FileVersion}
PrivilegesRequired=lowest
DefaultDirName={autopf}\KebiLive
DisableProgramGroupPage=yes
; Windows 10 2004 o posterior, de 64 bits.
MinVersion=10.0.19041
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
; Si KebiLive está abierta, el instalador pide cerrarla antes de copiar nada.
CloseApplications=yes
RestartApplications=no
SetupIconFile=AppIcon.ico
UninstallDisplayIcon={app}\KebiLive.exe
UninstallDisplayName=KebiLive
WizardStyle=modern
ShowLanguageDialog=auto
Compression=lzma2/max
SolidCompression=yes
OutputBaseFilename=KebiLive-{#AppVersion}-windows-x64-setup

[Languages]
Name: "es"; MessagesFile: "compiler:Languages\Spanish.isl"
Name: "en"; MessagesFile: "compiler:Default.isl"

[Tasks]
Name: "desktopicon"; Description: "{cm:CreateDesktopIcon}"; GroupDescription: "{cm:AdditionalIcons}"; Flags: unchecked

[Files]
Source: "{#AppFiles}\*"; DestDir: "{app}"; Flags: ignoreversion recursesubdirs createallsubdirs

[Icons]
Name: "{autoprograms}\KebiLive"; Filename: "{app}\KebiLive.exe"
Name: "{autodesktop}\KebiLive"; Filename: "{app}\KebiLive.exe"; Tasks: desktopicon

[Run]
Filename: "{app}\KebiLive.exe"; Description: "{cm:LaunchProgram,KebiLive}"; Flags: nowait postinstall skipifsilent
