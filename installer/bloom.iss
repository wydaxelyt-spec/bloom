; Built by CI:  ISCC.exe installer\bloom.iss   (expects the files in dist\)
#define AppName "Bloom"
#define AppVersion "0.1.0"

[Setup]
AppId={{6F1C2B7E-3D4A-4E59-9C1B-8A2F5D0E7B31}
AppName={#AppName}
AppVersion={#AppVersion}
AppPublisher=Bloom
DefaultDirName={autopf}\Bloom
DefaultGroupName=Bloom
DisableProgramGroupPage=yes
; Installs for the current user by default, no administrator prompt.
PrivilegesRequired=lowest
PrivilegesRequiredOverridesAllowed=dialog
ArchitecturesAllowed=x64compatible
ArchitecturesInstallIn64BitMode=x64compatible
MinVersion=10.0
OutputDir=..\output
OutputBaseFilename=BloomSetup
SetupIconFile=..\app\assets\bloom.ico
UninstallDisplayIcon={app}\bloom.exe
LicenseFile=..\LICENSE
Compression=lzma2/max
SolidCompression=yes
WizardStyle=modern
ChangesAssociations=yes
CloseApplications=yes

[Tasks]
Name: "desktopicon"; Description: "Create a desktop shortcut"; Flags: unchecked
Name: "contextmenu"; Description: "Add Bloom to the right-click menu"
Name: "associate"; Description: "Offer Bloom in ""Open with"" for archive files"

[Files]
Source: "..\dist\bloom.exe"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\dist\7z.dll"; DestDir: "{app}"; Flags: ignoreversion
Source: "..\dist\licenses\*"; DestDir: "{app}\licenses"; Flags: ignoreversion

[Icons]
Name: "{autoprograms}\Bloom"; Filename: "{app}\bloom.exe"
Name: "{autodesktop}\Bloom"; Filename: "{app}\bloom.exe"; Tasks: desktopicon

[Registry]
; File type shared by every extension below.
Root: HKA; Subkey: "Software\Classes\Bloom.Archive"; ValueType: string; ValueData: "Archive"; Flags: uninsdeletekey; Tasks: associate
Root: HKA; Subkey: "Software\Classes\Bloom.Archive\DefaultIcon"; ValueType: string; ValueData: "{app}\bloom.exe,0"; Tasks: associate
Root: HKA; Subkey: "Software\Classes\Bloom.Archive\shell\open\command"; ValueType: string; ValueData: """{app}\bloom.exe"" ""%1"""; Tasks: associate
#define Ext(str e) \
  'Root: HKA; Subkey: "Software\Classes\.' + e + '\OpenWithProgids"; ValueType: string; ValueName: "Bloom.Archive"; ValueData: ""; Flags: uninsdeletevalue; Tasks: associate' + NewLine + \
  'Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.' + e + '\shell\BloomExtract"; ValueType: string; ValueData: "Extract with Bloom..."; Flags: uninsdeletekey; Tasks: contextmenu' + NewLine + \
  'Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.' + e + '\shell\BloomExtract"; ValueType: string; ValueName: "Icon"; ValueData: "{app}\bloom.exe"; Tasks: contextmenu' + NewLine + \
  'Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.' + e + '\shell\BloomExtract\command"; ValueType: string; ValueData: """{app}\bloom.exe"" --extract ""%1"""; Tasks: contextmenu' + NewLine + \
  'Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.' + e + '\shell\BloomExtractHere"; ValueType: string; ValueData: "Extract here with Bloom"; Flags: uninsdeletekey; Tasks: contextmenu' + NewLine + \
  'Root: HKA; Subkey: "Software\Classes\SystemFileAssociations\.' + e + '\shell\BloomExtractHere\command"; ValueType: string; ValueData: """{app}\bloom.exe"" --extract-here ""%1"""; Tasks: contextmenu'
#emit Ext("7z")
#emit Ext("zip")
#emit Ext("rar")
#emit Ext("iso")
#emit Ext("tar")
#emit Ext("gz")
#emit Ext("tgz")
#emit Ext("bz2")
#emit Ext("xz")
#emit Ext("zst")
#emit Ext("lz4")
#emit Ext("br")
#emit Ext("cab")
#emit Ext("wim")
#emit Ext("001")

Root: HKA; Subkey: "Software\Classes\*\shell\BloomCompress"; ValueType: string; ValueData: "Compress with Bloom"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\*\shell\BloomCompress\command"; ValueType: string; ValueData: """{app}\bloom.exe"" --compress ""%1"""; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\BloomCompress"; ValueType: string; ValueData: "Compress with Bloom"; Flags: uninsdeletekey; Tasks: contextmenu
Root: HKA; Subkey: "Software\Classes\Directory\shell\BloomCompress\command"; ValueType: string; ValueData: """{app}\bloom.exe"" --compress ""%1"""; Tasks: contextmenu

[Run]
Filename: "{app}\bloom.exe"; Description: "Open Bloom"; Flags: nowait postinstall skipifsilent
