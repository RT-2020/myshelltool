Unicode true
Name "myshelltool Native Preview"
OutFile "${SETUP_OUTPUT}"
Icon "${APP_ICON}"
UninstallIcon "${APP_ICON}"
InstallDir "$LOCALAPPDATA\Programs\myshelltool-native-managed"
RequestExecutionLevel user
SetCompressor /SOLID lzma
SetOverwrite off
CRCCheck on

!define APP_REG_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\myshelltool-native-install-v1"
!define APP_MENU "$SMPROGRAMS\myshelltool Native Preview Managed"
!define APP_ROOT "$LOCALAPPDATA\Programs\myshelltool-native-managed"
!define APP_DATA "$APPDATA\com.redtei.myshelltool"
!define LEGACY_NATIVE_DATA "$LOCALAPPDATA\myshelltool-native"
!define TAURI_REG_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\myshelltool"
!define TAURI_ROOT "$LOCALAPPDATA\myshelltool"
!define VERSION_DIRECTORY "v${NATIVE_VERSION}"
!define APPLICATION "myshelltool-desktop.exe"

VIProductVersion "${NATIVE_VERSION}.0"
VIAddVersionKey /LANG=2052 "ProductName" "myshelltool Native Preview"
VIAddVersionKey /LANG=2052 "InternalName" "myshelltool-native-windows-x86_64-setup"
VIAddVersionKey /LANG=2052 "OriginalFilename" "myshelltool-native-setup.exe"
VIAddVersionKey /LANG=2052 "FileDescription" "myshelltool independent native installer"
VIAddVersionKey /LANG=2052 "FileVersion" "${NATIVE_VERSION}.0"
VIAddVersionKey /LANG=2052 "ProductVersion" "${NATIVE_VERSION}"
VIAddVersionKey /LANG=2052 "LegalCopyright" "myshelltool contributors"

Var LifecycleHandle
Var LegacyLifecycleHandle
Var LegacyTauriDir
Var LegacyTauriUninstall
Var LegacyTauriResult
Var LegacyTauriGone
Var LegacyTauriErr
Var DesktopShortcutOwned
Var RootMenuShortcutOwned
Var PreviousVersion
Var PreviousDirectory
Var PreviousMajor
Var PreviousMinor
Var PreviousPatch
Var StageOwned

LoadLanguageFile "${NSISDIR}\Contrib\Language files\SimpChinese.nlf"
LicenseText "只为当前用户安装原生客户端，直接复用原数据目录（%APPDATA%\com.redtei.myshelltool）。安装完成后会尝试卸载已关闭的旧版 Tauri 程序并保留全部数据。"
LicenseData "${NATIVE_PAYLOAD}\LICENSE"
Page license
Page instfiles
UninstPage uninstConfirm
UninstPage instfiles

; The app holds this same file open with share mode zero from startup until exit.
; Versioned payloads are staged only after this lease is held.
!macro AcquireLease PREFIX
Function ${PREFIX}AcquireLease
    System::Call 'kernel32::GetFileAttributesW(w "${APP_DATA}") i.r0'
    StrCmp $0 "-1" create_directory
    IntOp $1 $0 & 0x410
    IntCmp $1 16 directory_ok denied denied
  create_directory:
    CreateDirectory "${APP_DATA}"
    System::Call 'kernel32::GetFileAttributesW(w "${APP_DATA}") i.r0'
    IntOp $1 $0 & 0x410
    IntCmp $1 16 directory_ok denied denied
  directory_ok:
    StrCpy $2 0
  try_lease:
    System::Call 'kernel32::GetFileAttributesW(w "${APP_DATA}\workbench-lifecycle.lock") i.r0'
    StrCmp $0 "-1" open_lease
    IntOp $1 $0 & 0x410
    IntCmp $1 0 open_lease denied denied
  open_lease:
    ; OPEN_ALWAYS, FILE_FLAG_OPEN_REPARSE_POINT, no sharing. Handle lives until process exit.
    System::Call 'kernel32::CreateFileW(w "${APP_DATA}\workbench-lifecycle.lock", i 0xC0000000, i 0, p 0, i 4, i 0x00200000, p 0) p.r0'
    StrCmp $0 "-1" retry
    StrCpy $LifecycleHandle $0
!if "${PREFIX}" == ""
    ; Pre-1.0.2 native builds locked LEGACY_NATIVE_DATA instead of APP_DATA.
    ; Reset retry budget so the legacy lock check gets its own full wait window.
    StrCpy $2 0
    System::Call 'kernel32::GetFileAttributesW(w "${LEGACY_NATIVE_DATA}\workbench-lifecycle.lock") i.r0'
    StrCmp $0 "-1" lease_ready
    IntOp $1 $0 & 0x410
    IntCmp $1 0 open_legacy_lease denied denied
  open_legacy_lease:
    System::Call 'kernel32::CreateFileW(w "${LEGACY_NATIVE_DATA}\workbench-lifecycle.lock", i 0xC0000000, i 0, p 0, i 3, i 0x00200000, p 0) p.r0'
    StrCmp $0 "-1" retry_legacy
    StrCpy $LegacyLifecycleHandle $0
    Goto lease_ready
  retry_legacy:
    IntOp $2 $2 + 1
    IntCmp $2 48 denied 0 denied
    Sleep 250
    Goto open_legacy_lease
  lease_ready:
!endif
    Return
  retry:
    IntOp $2 $2 + 1
    IntCmp $2 48 denied 0 denied
    Sleep 250
    Goto try_lease
  denied:
    MessageBox MB_OK|MB_ICONSTOP "无法取得原生工作台锁。请关闭其他原生客户端或安装程序后重试。" /SD IDOK
    SetErrorLevel 3
    Quit
FunctionEnd
!macroend

!insertmacro AcquireLease ""
!insertmacro AcquireLease "un."

!macro ConfirmRegistrationAbsent ELSE_LABEL
    ; Use the same HKCU view as the NSIS registry instructions. Only ERROR_FILE_NOT_FOUND is absence.
    System::Call 'advapi32::RegOpenKeyExW(p 0x80000001, w "${APP_REG_KEY}", i 0, i 0x20019, *p .r1) i.r0'
    StrCmp $0 "0" 0 +2
    System::Call 'advapi32::RegCloseKey(p r1)'
    StrCmp $0 "2" 0 ${ELSE_LABEL}
!macroend

Function .onInit
    SetShellVarContext current
    StrCmp "$INSTDIR" "${APP_ROOT}" 0 unexpected
    Call AcquireLease
    System::Call 'kernel32::GetFileAttributesW(w "$LOCALAPPDATA\Programs") i.r0'
    StrCmp $0 "-1" root_check
    IntOp $1 $0 & 0x410
    IntCmp $1 16 root_check unexpected unexpected
  root_check:
    ClearErrors
    ReadRegStr $0 HKCU "${APP_REG_KEY}" "NativeInstallProtocol"
    IfErrors fresh
    StrCmp $0 "1" managed
  fresh:
    !insertmacro ConfirmRegistrationAbsent unexpected
    IfFileExists "$INSTDIR" unexpected
    IfFileExists "$INSTDIR\*.*" unexpected
    IfFileExists "${APP_MENU}" unexpected
    IfFileExists "${APP_MENU}\*.*" unexpected
    Goto new_target
  managed:
    System::Call 'kernel32::GetFileAttributesW(w "${APP_MENU}") i.r0'
    StrCmp $0 "-1" root_owned
    IntOp $1 $0 & 0x410
    IntCmp $1 16 root_owned unexpected unexpected
  root_owned:
    ReadRegStr $0 HKCU "${APP_REG_KEY}" "InstallLocation"
    StrCmp $0 "$INSTDIR" 0 unexpected
    System::Call 'kernel32::GetFileAttributesW(w "$INSTDIR") i.r0'
    IntOp $1 $0 & 0x410
    IntCmp $1 16 read_version unexpected unexpected
  read_version:
    ClearErrors
    ReadRegDWORD $PreviousMajor HKCU "${APP_REG_KEY}" "NativeVersionMajor"
    IfErrors unexpected
    ReadRegDWORD $PreviousMinor HKCU "${APP_REG_KEY}" "NativeVersionMinor"
    IfErrors unexpected
    ReadRegDWORD $PreviousPatch HKCU "${APP_REG_KEY}" "NativeVersionPatch"
    IfErrors unexpected
    IntCmpU $PreviousMajor 65535 0 0 unexpected
    IntCmpU $PreviousMinor 65535 0 0 unexpected
    IntCmpU $PreviousPatch 65535 0 0 unexpected
    ReadRegStr $PreviousVersion HKCU "${APP_REG_KEY}" "DisplayVersion"
    StrCmp $PreviousVersion "$PreviousMajor.$PreviousMinor.$PreviousPatch" 0 unexpected
    StrCpy $PreviousDirectory "$INSTDIR\v$PreviousVersion"
    ReadRegStr $0 HKCU "${APP_REG_KEY}" "NativeExecutable"
    StrCmp $0 "$PreviousDirectory\${APPLICATION}" 0 unexpected
    System::Call 'kernel32::GetFileAttributesW(w "$PreviousDirectory") i.r0'
    IntOp $1 $0 & 0x410
    IntCmp $1 16 online_version unexpected unexpected
  online_version:
    IfFileExists "$PreviousDirectory\${APPLICATION}" 0 unexpected
    System::Call 'kernel32::GetFileAttributesW(w "$PreviousDirectory\${APPLICATION}") i.r0'
    IntOp $1 $0 & 0x410
    IntCmp $1 0 compare_major unexpected unexpected
  compare_major:
    IntCmpU $PreviousMajor ${NATIVE_MAJOR} compare_minor new_target downgrade
  compare_minor:
    IntCmpU $PreviousMinor ${NATIVE_MINOR} compare_patch new_target downgrade
  compare_patch:
    IntCmpU $PreviousPatch ${NATIVE_PATCH} downgrade new_target downgrade
  new_target:
    IfFileExists "$INSTDIR\${VERSION_DIRECTORY}" unexpected
    IfFileExists "$INSTDIR\${VERSION_DIRECTORY}\*.*" unexpected
    Return
  downgrade:
    MessageBox MB_OK|MB_ICONSTOP "安装程序版本不高于已安装版本，未更改现有安装。" /SD IDOK
    SetErrorLevel 4
    Quit
  unexpected:
    MessageBox MB_OK|MB_ICONSTOP "无法确认现有原生安装或目标目录的安全状态，原文件已保留。" /SD IDOK
    SetErrorLevel 2
    Quit
FunctionEnd

!macro DeleteKnownPayload ROOT
    Delete "${ROOT}\${APPLICATION}"
    Delete "${ROOT}\LICENSE"
    Delete "${ROOT}\使用说明.md"
    Delete "${ROOT}\迁移进度.md"
    Delete "${ROOT}\原生更新渠道验证.md"
    Delete "${ROOT}\Windows-DLL-Imports.txt"
    Delete "${ROOT}\SHA256SUMS.txt"
    Delete "${ROOT}\uninstall-native-preview.exe"
    RMDir "${ROOT}"
!macroend

!macro WriteManagedRegistration VERSION DIRECTORY MAJOR MINOR PATCH
    WriteRegStr HKCU "${APP_REG_KEY}" "DisplayName" "myshelltool Native Preview"
    WriteRegStr HKCU "${APP_REG_KEY}" "Publisher" "myshelltool"
    WriteRegStr HKCU "${APP_REG_KEY}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "${APP_REG_KEY}" "NativeExecutable" "${DIRECTORY}\${APPLICATION}"
    WriteRegStr HKCU "${APP_REG_KEY}" "DisplayIcon" "${DIRECTORY}\${APPLICATION}"
    WriteRegStr HKCU "${APP_REG_KEY}" "UninstallString" '$\"${DIRECTORY}\uninstall-native-preview.exe$\"'
    WriteRegDWORD HKCU "${APP_REG_KEY}" "NativeVersionMajor" ${MAJOR}
    WriteRegDWORD HKCU "${APP_REG_KEY}" "NativeVersionMinor" ${MINOR}
    WriteRegDWORD HKCU "${APP_REG_KEY}" "NativeVersionPatch" ${PATCH}
    WriteRegDWORD HKCU "${APP_REG_KEY}" "NoModify" 1
    WriteRegDWORD HKCU "${APP_REG_KEY}" "NoRepair" 1
    WriteRegStr HKCU "${APP_REG_KEY}" "DisplayVersion" "${VERSION}"
    WriteRegStr HKCU "${APP_REG_KEY}" "NativeInstallProtocol" "1"
!macroend

!macro WriteManagedShortcut DIRECTORY
    CreateDirectory "${APP_MENU}"
    CreateShortCut "${APP_MENU}\myshelltool Native Preview.lnk" "${DIRECTORY}\${APPLICATION}" "" "${DIRECTORY}\${APPLICATION}" 0
!macroend

!macro ConfirmShortcutAbsent SHORTCUT
    ; GetFileAttributesW must report file or parent not found. Access denied is inconclusive.
    System::Call 'kernel32::GetFileAttributesW(w "${APP_MENU}\${SHORTCUT}") i.r0 ?e'
    Pop $1
    StrCmp $0 "-1" 0 rollback_incomplete
    StrCmp $1 "2" +2
    StrCmp $1 "3" 0 rollback_incomplete
!macroend

Section "myshelltool Native Preview"
    ClearErrors
    CreateDirectory "$INSTDIR"
    IfErrors stage_failed
    System::Call 'kernel32::GetFileAttributesW(w "$INSTDIR") i.r0'
    IntOp $1 $0 & 0x410
    IntCmp $1 16 create_revision stage_failed stage_failed
  create_revision:
    System::Call 'kernel32::CreateDirectoryW(w "$INSTDIR\${VERSION_DIRECTORY}", p 0) i.r0'
    StrCmp $0 "0" stage_failed
    StrCpy $StageOwned "1"
    ClearErrors
    SetOutPath "$INSTDIR\${VERSION_DIRECTORY}"
    IfErrors stage_failed
    File "${NATIVE_PAYLOAD}\${APPLICATION}"
    File "${NATIVE_PAYLOAD}\LICENSE"
    File "${NATIVE_PAYLOAD}\使用说明.md"
    File "${NATIVE_PAYLOAD}\迁移进度.md"
    File "${NATIVE_PAYLOAD}\原生更新渠道验证.md"
    File "${NATIVE_PAYLOAD}\Windows-DLL-Imports.txt"
    File "${NATIVE_PAYLOAD}\SHA256SUMS.txt"
    WriteUninstaller "$INSTDIR\${VERSION_DIRECTORY}\uninstall-native-preview.exe"
    IfErrors stage_failed

    !insertmacro WriteManagedRegistration "${NATIVE_VERSION}" "$INSTDIR\${VERSION_DIRECTORY}" ${NATIVE_MAJOR} ${NATIVE_MINOR} ${NATIVE_PATCH}
    IfErrors rollback
    !insertmacro WriteManagedShortcut "$INSTDIR\${VERSION_DIRECTORY}"
    IfErrors rollback
    StrCmp $PreviousDirectory "" run_legacy_tauri_cleanup
    ; Remove the legacy shortcut only after switching registration and the main shortcut.
    Delete "${APP_MENU}\Loopback Demo.lnk"
    IfErrors rollback
    SetOutPath "$INSTDIR"
    Delete "$PreviousDirectory\体验回环.cmd"
    !insertmacro DeleteKnownPayload "$PreviousDirectory"
  run_legacy_tauri_cleanup:
    Call UninstallLegacyTauri
    Call WriteUserEntryShortcuts
    Goto finished

  rollback:
    StrCmp $PreviousDirectory "" rollback_first rollback_existing
  rollback_first:
    DeleteRegKey HKCU "${APP_REG_KEY}"
    Delete "${APP_MENU}\myshelltool Native Preview.lnk"
    RMDir "${APP_MENU}"
    ; The key can already be absent if initial registration failed before it was created.
    !insertmacro ConfirmRegistrationAbsent rollback_incomplete
    !insertmacro ConfirmShortcutAbsent "myshelltool Native Preview.lnk"
    Goto stage_failed
  rollback_existing:
    ClearErrors
    !insertmacro WriteManagedRegistration "$PreviousVersion" "$PreviousDirectory" $PreviousMajor $PreviousMinor $PreviousPatch
    IfErrors rollback_incomplete
    !insertmacro WriteManagedShortcut "$PreviousDirectory"
    IfErrors rollback_incomplete
  stage_failed:
    StrCmp $StageOwned "1" 0 failure_message
    SetOutPath "$TEMP"
    !insertmacro DeleteKnownPayload "$INSTDIR\${VERSION_DIRECTORY}"
    StrCmp $PreviousDirectory "" 0 +2
    RMDir "$INSTDIR"
  failure_message:
    MessageBox MB_OK|MB_ICONSTOP "无法完成安装。已尝试保留现有原生程序和数据。" /SD IDOK
    SetErrorLevel 5
    Quit
  rollback_incomplete:
    MessageBox MB_OK|MB_ICONSTOP "无法恢复原生安装记录或快捷方式。安装文件和数据已保留。请联系维护者核对安装状态。" /SD IDOK
    SetErrorLevel 6
    Quit
  finished:
SectionEnd

; Strip one pair of surrounding ASCII quotes from a registry path string.
Function StripOuterQuotes
    Pop $R0
    StrLen $R2 $R0
    IntCmp $R2 2 0 strip_done
    StrCpy $R1 $R0 1 0
    StrCmp $R1 '"' 0 strip_done
    StrCpy $R1 $R0 1 -1
    StrCmp $R1 '"' 0 strip_done
    IntOp $R2 $R2 - 2
    StrCpy $R0 $R0 $R2 1
  strip_done:
    Push $R0
FunctionEnd

; Strip trailing ASCII backslashes from a registry directory path.
Function StripTrailingBackslash
    Pop $R0
  trim_loop:
    StrLen $R2 $R0
    IntCmp $R2 0 trim_done trim_done
    StrCpy $R1 $R0 1 -1
    StrCmp $R1 '\' 0 trim_done
    IntOp $R2 $R2 - 1
    StrCpy $R0 $R0 $R2 0
    Goto trim_loop
  trim_done:
    Push $R0
FunctionEnd

; Input on stack: file path. Output in $LegacyTauriErr: "ok", "running", "badtype", or Win32 error code.
Function CheckTauriFileUnlocked
    Pop $R0
    System::Call 'kernel32::GetFileAttributesW(w "$R0") i.r0'
    StrCmp $0 "-1" unlocked_ok
    IntOp $1 $0 & 0x410
    IntCmp $1 0 open_probe bad_type bad_type
  open_probe:
    System::Call 'kernel32::CreateFileW(w "$R0", i 0x40000000, i 0, p 0, i 3, i 0x00200000, p 0) p.r0 ?e'
    Pop $R1
    StrCmp $0 "-1" probe_failed
    System::Call 'kernel32::CloseHandle(p r0)'
    Goto unlocked_ok
  probe_failed:
    StrCmp $R1 "32" probe_running
    StrCmp $R1 "33" probe_running
    StrCpy $LegacyTauriErr $R1
    Return
  probe_running:
    StrCpy $LegacyTauriErr "running"
    Return
  bad_type:
    StrCpy $LegacyTauriErr "badtype"
    Return
  unlocked_ok:
    StrCpy $LegacyTauriErr "ok"
FunctionEnd

; Run only after the new native build, registration, and managed shortcut have succeeded.
; Sets $LegacyTauriGone to "1" only when absence of the legacy Tauri registration is confirmed.
Function UninstallLegacyTauri
    StrCpy $LegacyTauriGone "0"
    System::Call 'advapi32::RegOpenKeyExW(p 0x80000001, w "${TAURI_REG_KEY}", i 0, i 0x20019, *p .r1) i.r0'
    StrCmp $0 "0" tauri_reg_open
    StrCmp $0 "2" tauri_absent
    Return
  tauri_reg_open:
    System::Call 'advapi32::RegCloseKey(p r1)'
    ClearErrors
    ReadRegStr $0 HKCU "${TAURI_REG_KEY}" "DisplayName"
    IfErrors tauri_done
    StrCmp $0 "myshelltool" 0 tauri_done
    ReadRegStr $0 HKCU "${TAURI_REG_KEY}" "InstallLocation"
    IfErrors tauri_done
    Push $0
    Call StripOuterQuotes
    Call StripTrailingBackslash
    Pop $LegacyTauriDir
    StrCmp $LegacyTauriDir "${TAURI_ROOT}" 0 tauri_non_default
    ReadRegStr $0 HKCU "${TAURI_REG_KEY}" "UninstallString"
    IfErrors tauri_done
    Push $0
    Call StripOuterQuotes
    Pop $LegacyTauriUninstall
    StrCmp $LegacyTauriUninstall "${TAURI_ROOT}\uninstall.exe" 0 tauri_non_default

    System::Call 'kernel32::GetFileAttributesW(w "${TAURI_ROOT}") i.r0'
    StrCmp $0 "-1" tauri_done
    IntOp $1 $0 & 0x410
    IntCmp $1 16 0 tauri_done tauri_done
    System::Call 'kernel32::GetFileAttributesW(w "${TAURI_ROOT}\uninstall.exe") i.r0'
    StrCmp $0 "-1" tauri_done
    IntOp $1 $0 & 0x410
    IntCmp $1 0 0 tauri_done tauri_done

    ; Do not kill a running legacy SSH session; check the executable and bundled runtime DLLs.
    Push "${TAURI_ROOT}\myshelltool.exe"
    Call CheckTauriFileUnlocked
    StrCmp $LegacyTauriErr "ok" 0 tauri_probe_blocked
    Push "${TAURI_ROOT}\WebView2Loader.dll"
    Call CheckTauriFileUnlocked
    StrCmp $LegacyTauriErr "ok" 0 tauri_probe_blocked
    Push "${TAURI_ROOT}\libgcc_s_seh-1.dll"
    Call CheckTauriFileUnlocked
    StrCmp $LegacyTauriErr "ok" 0 tauri_probe_blocked
    Push "${TAURI_ROOT}\libstdc++-6.dll"
    Call CheckTauriFileUnlocked
    StrCmp $LegacyTauriErr "ok" 0 tauri_probe_blocked
    Push "${TAURI_ROOT}\libwinpthread-1.dll"
    Call CheckTauriFileUnlocked
    StrCmp $LegacyTauriErr "ok" 0 tauri_probe_blocked

    SetOutPath "$TEMP"
    ClearErrors
    StrCpy $LegacyTauriResult ""
    ExecWait '"${TAURI_ROOT}\uninstall.exe" /S _?=${TAURI_ROOT}' $LegacyTauriResult
    IfErrors tauri_exec_failed
    StrCmp $LegacyTauriResult "0" 0 tauri_uninstall_failed
    Delete "${TAURI_ROOT}\uninstall.exe"
    RMDir "${TAURI_ROOT}"

    System::Call 'advapi32::RegOpenKeyExW(p 0x80000001, w "${TAURI_REG_KEY}", i 0, i 0x20019, *p .r1) i.r0'
    StrCmp $0 "0" tauri_still_registered
    StrCmp $0 "2" tauri_absent
    Goto tauri_uninstall_incomplete
  tauri_still_registered:
    System::Call 'advapi32::RegCloseKey(p r1)'
  tauri_uninstall_incomplete:
    MessageBox MB_OK|MB_ICONEXCLAMATION "新版已安装完成，但旧版 myshelltool 的卸载记录仍存在或无法确认已清除（状态码 $0）。请在「已安装的应用」中核对旧版状态，连接数据会保留。" /SD IDOK
    Return
  tauri_absent:
    StrCpy $LegacyTauriGone "1"
    Return
  tauri_non_default:
    MessageBox MB_OK|MB_ICONINFORMATION "新版已安装完成。检测到旧版 myshelltool 位于非默认位置，未自动卸载。请在「已安装的应用」中手动卸载旧版，连接数据会保留。" /SD IDOK
    Return
  tauri_probe_blocked:
    StrCmp $LegacyTauriErr "running" tauri_running
    StrCmp $LegacyTauriErr "badtype" tauri_done
    MessageBox MB_OK|MB_ICONEXCLAMATION "新版已安装完成，但无法确认旧版 myshelltool 文件状态（错误码 $LegacyTauriErr），未自动卸载。请在「已安装的应用」中手动卸载旧版，连接数据会保留。" /SD IDOK
    Return
  tauri_running:
    MessageBox MB_OK|MB_ICONINFORMATION "新版已安装完成。检测到旧版 myshelltool 或其依赖文件正在使用中，请在保存并关闭旧版后从「已安装的应用」卸载旧版。全部连接数据目录已共用，不会被删除。" /SD IDOK
    Return
  tauri_exec_failed:
    MessageBox MB_OK|MB_ICONEXCLAMATION "新版已安装完成，但无法启动旧版 myshelltool 卸载程序。请在「已安装的应用」中手动卸载旧版，连接数据会保留。" /SD IDOK
    Return
  tauri_uninstall_failed:
    MessageBox MB_OK|MB_ICONEXCLAMATION "新版已安装完成，但旧版 myshelltool 未能自动卸载（退出码 $LegacyTauriResult）。请在「已安装的应用」中手动卸载旧版，连接数据会保留。" /SD IDOK
  tauri_done:
FunctionEnd

; Create/update user-facing Desktop and Start Menu root shortcuts only when no foreign Tauri entry owns them.
; Runs after UninstallLegacyTauri so legacy uninstallation cannot delete the newly written shortcuts.
Function WriteUserEntryShortcuts
    ClearErrors
    ReadRegStr $DesktopShortcutOwned HKCU "${APP_REG_KEY}" "DesktopShortcutOwned"
    IfErrors 0 +2
    StrCpy $DesktopShortcutOwned "0"
    ClearErrors
    ReadRegStr $RootMenuShortcutOwned HKCU "${APP_REG_KEY}" "RootMenuShortcutOwned"
    IfErrors 0 +2
    StrCpy $RootMenuShortcutOwned "0"

    System::Call 'kernel32::GetFileAttributesW(w "$DESKTOP") i.r0'
    StrCmp $0 "-1" root_menu_shortcut
    IntOp $1 $0 & 0x410
    IntCmp $1 16 desktop_check root_menu_shortcut root_menu_shortcut
  desktop_check:
    StrCmp $DesktopShortcutOwned "1" write_desktop
    StrCmp $LegacyTauriGone "1" 0 root_menu_shortcut
    System::Call 'kernel32::GetFileAttributesW(w "$DESKTOP\myshelltool.lnk") i.r0 ?e'
    Pop $1
    StrCmp $0 "-1" 0 root_menu_shortcut
    StrCmp $1 "2" write_desktop root_menu_shortcut
  write_desktop:
    ClearErrors
    SetOutPath "$INSTDIR\${VERSION_DIRECTORY}"
    CreateShortCut "$DESKTOP\myshelltool.lnk" "$INSTDIR\${VERSION_DIRECTORY}\${APPLICATION}" "" "$INSTDIR\${VERSION_DIRECTORY}\${APPLICATION}" 0
    IfErrors root_menu_shortcut
    WriteRegStr HKCU "${APP_REG_KEY}" "DesktopShortcutOwned" "1"

  root_menu_shortcut:
    System::Call 'kernel32::GetFileAttributesW(w "$SMPROGRAMS") i.r0'
    StrCmp $0 "-1" shortcuts_done
    IntOp $1 $0 & 0x410
    IntCmp $1 16 menu_check shortcuts_done shortcuts_done
  menu_check:
    StrCmp $RootMenuShortcutOwned "1" write_menu
    StrCmp $LegacyTauriGone "1" 0 shortcuts_done
    System::Call 'kernel32::GetFileAttributesW(w "$SMPROGRAMS\myshelltool.lnk") i.r0 ?e'
    Pop $1
    StrCmp $0 "-1" 0 shortcuts_done
    StrCmp $1 "2" write_menu shortcuts_done
  write_menu:
    ClearErrors
    SetOutPath "$INSTDIR\${VERSION_DIRECTORY}"
    CreateShortCut "$SMPROGRAMS\myshelltool.lnk" "$INSTDIR\${VERSION_DIRECTORY}\${APPLICATION}" "" "$INSTDIR\${VERSION_DIRECTORY}\${APPLICATION}" 0
    IfErrors shortcuts_done
    WriteRegStr HKCU "${APP_REG_KEY}" "RootMenuShortcutOwned" "1"
  shortcuts_done:
    SetOutPath "$TEMP"
FunctionEnd

Function un.onInit
    SetShellVarContext current
    StrCmp "$INSTDIR" "${APP_ROOT}\${VERSION_DIRECTORY}" 0 unexpected
    ReadRegStr $0 HKCU "${APP_REG_KEY}" "NativeInstallProtocol"
    StrCmp $0 "1" 0 unexpected
    ReadRegStr $0 HKCU "${APP_REG_KEY}" "NativeExecutable"
    StrCmp $0 "$INSTDIR\${APPLICATION}" 0 unexpected
    Call un.AcquireLease
    ReadRegStr $0 HKCU "${APP_REG_KEY}" "NativeExecutable"
    StrCmp $0 "$INSTDIR\${APPLICATION}" 0 unexpected
    System::Call 'kernel32::GetFileAttributesW(w "$INSTDIR") i.r0'
    IntOp $1 $0 & 0x410
    IntCmp $1 16 check_root unexpected unexpected
  check_root:
    System::Call 'kernel32::GetFileAttributesW(w "${APP_ROOT}") i.r0'
    IntOp $1 $0 & 0x410
    IntCmp $1 16 check_menu unexpected unexpected
  check_menu:
    System::Call 'kernel32::GetFileAttributesW(w "${APP_MENU}") i.r0'
    StrCmp $0 "-1" allowed
    IntOp $1 $0 & 0x410
    IntCmp $1 16 allowed unexpected unexpected
  unexpected:
    SetErrorLevel 2
    Quit
  allowed:
FunctionEnd

Section "Uninstall"
    SetOutPath "$TEMP"
    ClearErrors
    ReadRegStr $0 HKCU "${APP_REG_KEY}" "DesktopShortcutOwned"
    StrCmp $0 "1" 0 skip_desktop_shortcut
    System::Call 'kernel32::GetFileAttributesW(w "$DESKTOP") i.r0'
    StrCmp $0 "-1" skip_desktop_shortcut
    IntOp $1 $0 & 0x410
    IntCmp $1 16 0 skip_desktop_shortcut skip_desktop_shortcut
    Delete "$DESKTOP\myshelltool.lnk"
  skip_desktop_shortcut:
    ClearErrors
    ReadRegStr $0 HKCU "${APP_REG_KEY}" "RootMenuShortcutOwned"
    StrCmp $0 "1" 0 skip_root_menu_shortcut
    System::Call 'kernel32::GetFileAttributesW(w "$SMPROGRAMS") i.r0'
    StrCmp $0 "-1" skip_root_menu_shortcut
    IntOp $1 $0 & 0x410
    IntCmp $1 16 0 skip_root_menu_shortcut skip_root_menu_shortcut
    Delete "$SMPROGRAMS\myshelltool.lnk"
  skip_root_menu_shortcut:
    !insertmacro DeleteKnownPayload "$INSTDIR"
    RMDir "${APP_ROOT}"
    Delete "${APP_MENU}\myshelltool Native Preview.lnk"
    RMDir "${APP_MENU}"
    DeleteRegKey HKCU "${APP_REG_KEY}"
SectionEnd
