Unicode True
RequestExecutionLevel user

!include "MUI2.nsh"
!include "LogicLib.nsh"

!ifndef VERSION
  !define VERSION "0.4.0"
!endif
!ifndef DIST_DIR
  !define DIST_DIR "."
!endif
!ifndef OUT_FILE
  !define OUT_FILE "purrdl-v${VERSION}-x86_64-pc-windows-msvc-setup.exe"
!endif

!define UNINSTALL_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\PurrDL"

Name "PurrDL"
OutFile "${OUT_FILE}"
InstallDir "$LOCALAPPDATA\Programs\PurrDL"
InstallDirRegKey HKCU "Software\PurrDL" "InstallDir"
SetCompressor /SOLID lzma

!define MUI_ABORTWARNING
!define MUI_COMPONENTSPAGE_NODESC
!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_COMPONENTS
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\purrdl.exe"
!define MUI_FINISHPAGE_RUN_TEXT "立即启动 PurrDL"
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_UNPAGE_FINISH
!insertmacro MUI_LANGUAGE "SimpChinese"

!macro StopPurrDL
  nsExec::ExecToLog '"$SYSDIR\taskkill.exe" /F /IM purrdl.exe'
  Pop $0 ; Nonzero is expected when the daemon is not running.
  Sleep 300
!macroend

!macro UpdateUserPath action
  ; Pass the directory as data, not PowerShell code. Never put PATH in an NSIS string.
  System::Call 'kernel32::SetEnvironmentVariableW(w "PURRDL_INSTALL_DIR", w "$INSTDIR")'
  nsExec::ExecToLog `"$SYSDIR\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -NonInteractive -ExecutionPolicy Bypass -Command "\
    $$ErrorActionPreference = 'Stop'; \
    $$dir = $$env:PURRDL_INSTALL_DIR; \
    if (!$$dir -or $$dir.Contains(';')) { throw 'Invalid PATH entry' }; \
    $$old = [string][Environment]::GetEnvironmentVariable('Path', 'User'); \
    $$new = ($$old -split ';' | Where-Object { $$_.Trim().Trim([char]34).TrimEnd('\') -ine $$dir.TrimEnd('\') }) -join ';'; \
    if ('${action}' -eq 'add') { \
      if ($$new -cne $$old) { exit 0 }; \
      if ($$old -and !$$old.EndsWith(';')) { $$new += ';' }; \
      $$new += $$dir \
    }; \
    if ($$new -cne $$old) { [Environment]::SetEnvironmentVariable('Path', $$new, 'User') }"`
  Pop $0
  System::Call 'kernel32::SetEnvironmentVariableW(w "PURRDL_INSTALL_DIR", p 0)'
  ${If} $0 != 0
    MessageBox MB_ICONEXCLAMATION|MB_OK "无法更新用户 PATH 环境变量，请手动检查 $INSTDIR。" /SD IDOK
  ${EndIf}
!macroend

Section "PurrDL 核心程序 (purrdl.exe + pdl.exe)" SecCore
  SectionIn RO
  !insertmacro StopPurrDL
  SetOutPath "$INSTDIR"
  File "${DIST_DIR}\purrdl.exe"
  File "${DIST_DIR}\pdl.exe"
  File "${DIST_DIR}\README.md"
  File "${DIST_DIR}\README.en.md"
  File "${DIST_DIR}\LICENSE"

  WriteUninstaller "$INSTDIR\Uninstall.exe"
  WriteRegStr HKCU "Software\PurrDL" "InstallDir" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayName" "PurrDL"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "Publisher" "Mythos-404"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "DisplayIcon" "$INSTDIR\purrdl.exe,0"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINSTALL_KEY}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
  WriteRegStr HKCU "${UNINSTALL_KEY}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALL_KEY}" "NoRepair" 1
SectionEnd

Section "开始菜单快捷方式" SecStartMenu
  CreateDirectory "$SMPROGRAMS\PurrDL"
  CreateShortcut "$SMPROGRAMS\PurrDL\PurrDL.lnk" "$INSTDIR\purrdl.exe"
  CreateShortcut "$SMPROGRAMS\PurrDL\Uninstall PurrDL.lnk" "$INSTDIR\Uninstall.exe"
SectionEnd

Section "将 pdl 与 purrdl 加入用户 PATH 环境变量" SecPath
  !insertmacro UpdateUserPath add
SectionEnd

Section /o "关联 .torrent 种子文件" SecTorrent
  WriteRegStr HKCU "Software\Classes\.torrent" "" "PurrDL.Torrent"
  WriteRegStr HKCU "Software\Classes\PurrDL.Torrent" "" "BitTorrent 种子文件"
  WriteRegStr HKCU "Software\Classes\PurrDL.Torrent\DefaultIcon" "" "$INSTDIR\purrdl.exe,0"
  WriteRegStr HKCU "Software\Classes\PurrDL.Torrent\shell\open\command" "" '"$INSTDIR\purrdl.exe" "%1"'
SectionEnd

Section /o "关联 magnet: 磁力链接协议" SecMagnet
  WriteRegStr HKCU "Software\Classes\magnet" "" "URL:Magnet Protocol"
  WriteRegStr HKCU "Software\Classes\magnet" "URL Protocol" ""
  WriteRegStr HKCU "Software\Classes\magnet\DefaultIcon" "" "$INSTDIR\purrdl.exe,0"
  WriteRegStr HKCU "Software\Classes\magnet\shell\open\command" "" '"$INSTDIR\purrdl.exe" "%1"'
SectionEnd

Section -RefreshAssociations
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
SectionEnd

Section "Uninstall"
  !insertmacro StopPurrDL
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "PurrDL"

  ReadRegStr $0 HKCU "Software\Classes\.torrent" ""
  ${If} $0 == "PurrDL.Torrent"
    DeleteRegValue HKCU "Software\Classes\.torrent" ""
    DeleteRegKey /ifempty HKCU "Software\Classes\.torrent"
  ${EndIf}
  DeleteRegKey HKCU "Software\Classes\PurrDL.Torrent"
  ReadRegStr $0 HKCU "Software\Classes\magnet\shell\open\command" ""
  ${If} $0 == '"$INSTDIR\purrdl.exe" "%1"'
    DeleteRegKey HKCU "Software\Classes\magnet"
  ${EndIf}
  System::Call 'shell32::SHChangeNotify(i 0x08000000, i 0, p 0, p 0)'
  !insertmacro UpdateUserPath remove

  Delete "$SMPROGRAMS\PurrDL\PurrDL.lnk"
  Delete "$SMPROGRAMS\PurrDL\Uninstall PurrDL.lnk"
  RMDir "$SMPROGRAMS\PurrDL"
  Delete "$INSTDIR\purrdl.exe"
  Delete "$INSTDIR\pdl.exe"
  Delete "$INSTDIR\README.md"
  Delete "$INSTDIR\README.en.md"
  Delete "$INSTDIR\LICENSE"
  Delete "$INSTDIR\Uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${UNINSTALL_KEY}"
  DeleteRegKey HKCU "Software\PurrDL"
SectionEnd
