; The Windows installer, which scripts/package.sh builds with makensis from
; the folder of the Windows zip. Defines: VERSION (x.y.z), SCHEME (of
; invite links), STAGE (the folder that holds Howl.exe and LICENSE), OUT
; (the installer), and PLAIN to store everything uncompressed, for the scan
; of paths.
;
; It installs for the current user, with no administrator prompt. The
; uninstaller keeps the user's data (%APPDATA%\Howl, %LOCALAPPDATA%\Howl).
; An update from inside Howl runs it silent, over the copy that runs: the
; one installed, or a portable one (/D=, setup_args in
; crates/howl-ui/src/update.rs).
; Over the Howl before this one (howl.exe beside howl_app.dll, under the
; same Uninstall key) it runs that one's uninstaller first.
Unicode true
ManifestDPIAware true
RequestExecutionLevel user
!ifdef PLAIN
    SetCompress off
!else
    SetCompressor /SOLID lzma
!endif

!include MUI2.nsh
!include FileFunc.nsh
!include LogicLib.nsh
!include Win\COM.nsh
!include Win\Propkey.nsh

!define UNINSTALL "Software\Microsoft\Windows\CurrentVersion\Uninstall\Howl"
!define CLASS "Software\Classes\${SCHEME}"
; The app's AppUserModelID (apps/desktop/src/win.rs). On the shortcut, it
; lets the taskbar group a pinned Howl with its windows. It also names the
; login item's value.
!define AUMID "Howl.Desktop"
!define RUN "Software\Microsoft\Windows\CurrentVersion\Run"
!define STARTUP_APPROVED "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run"

Name "Howl"
OutFile "${OUT}"
InstallDir "$LOCALAPPDATA\Programs\Howl"
InstallDirRegKey HKCU "${UNINSTALL}" InstallLocation
BrandingText "Howl ${VERSION}"

!define MUI_ICON "../apps/desktop/windows/Howl.ico"
!define MUI_UNICON "../apps/desktop/windows/Howl.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\Howl.exe"
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"

; Removes the Howl before this one where its Uninstall key puts it: its
; uninstaller ends it, deletes its files and its shortcuts, and keeps the
; user's data. Run in place (_?=), it waits, and leaves itself behind.
Function RemoveOld
    ReadRegStr $0 HKCU "${UNINSTALL}" InstallLocation
    ${If} $0 == ""
    ${OrIfNot} ${FileExists} "$0\howl_app.dll"
        Return
    ${EndIf}
    ${If} ${FileExists} "$0\uninstall.exe"
        ExecWait '"$0\uninstall.exe" /S _?=$0'
    ${EndIf}
    Delete "$0\howl.exe"
    Delete "$0\howl_app.dll"
    Delete "$0\uninstall.exe"
    RMDir "$0"
FunctionEnd

; Gives the shortcut $0 the app's AppUserModelID. A failure leaves the
; shortcut as it was.
Function SetAumid
    !insertmacro ComHlpr_CreateInProcInstance ${CLSID_ShellLink} ${IID_IShellLink} r1 ""
    ${If} $1 P= 0
        Return
    ${EndIf}
    ${IUnknown::QueryInterface} $1 '("${IID_IPersistFile}",.r2)'
    ${If} $2 P<> 0
        ${IPersistFile::Load} $2 '("$0",${STGM_READWRITE}).r5'
        ${IUnknown::QueryInterface} $1 '("${IID_IPropertyStore}",.r3)'
        ${If} $5 = 0
        ${AndIf} $3 P<> 0
            System::Call '*${SYSSTRUCT_PROPERTYKEY}(${PKEY_AppUserModel_ID})p.r4'
            System::Call '*(&w${NSIS_MAX_STRLEN} "${AUMID}")p.r6'
            ; VT_LPWSTR, then the pointer where a PROPVARIANT holds it.
            System::Call '*(&i2 ${VT_LPWSTR},&i6 0,p r6,p 0)p.r7'
            ${IPropertyStore::SetValue} $3 '($4,$7).r5'
            ${If} $5 = 0
                ${IPropertyStore::Commit} $3 ".r5"
            ${EndIf}
            ${If} $5 = 0
                ${IPersistFile::Save} $2 '("$0",1)'
            ${EndIf}
            System::Free $4
            System::Free $6
            System::Free $7
        ${EndIf}
        !insertmacro ComHlpr_SafeRelease $3
        ${IUnknown::Release} $2 ""
    ${EndIf}
    ${IUnknown::Release} $1 ""
FunctionEnd

; An update from inside Howl passes /RELAUNCH, so Howl opens again.
Function Relaunch
    ${If} ${Silent}
        ${GetParameters} $0
        ${GetOptions} $0 "/RELAUNCH" $1
        ${IfNot} ${Errors}
            Exec '"$INSTDIR\Howl.exe"'
        ${EndIf}
    ${EndIf}
FunctionEnd

Section
    Call RemoveOld
    SetOutPath "$INSTDIR"
    ; Under a silent auto-update (/S), the running Howl that launched this
    ; installer may still be exiting when we reach here: wait up to 10 s for
    ; its executable lock to clear before extracting the new Howl.exe.
    ${If} ${Silent}
        StrCpy $0 0
        ${DoWhile} $0 < 50
            ${IfNot} ${FileExists} "$INSTDIR\Howl.exe"
                ${ExitDo}
            ${EndIf}
            ClearErrors
            Delete "$INSTDIR\Howl.exe"
            ${IfNot} ${Errors}
                ${ExitDo}
            ${EndIf}
            Sleep 200
            IntOp $0 $0 + 1
        ${Loop}
    ${EndIf}
    ; A folder that takes no file, or a Howl that still runs: the old one
    ; stays, so nothing may say that this version is installed.
    ClearErrors
    File "${STAGE}/Howl.exe"
    ${If} ${Errors}
        Call Relaunch
        Abort
    ${EndIf}
    File "${STAGE}/LICENSE"
    ; A portable copy updates itself beside an installed one: the shortcut
    ; and the Uninstall key stay the installed one's, or nothing would name
    ; it any more.
    ReadRegStr $0 HKCU "${UNINSTALL}" InstallLocation
    ${If} ${Silent}
    ${AndIf} $0 != ""
    ${AndIf} $0 != "$INSTDIR"
    ${AndIf} ${FileExists} "$0\uninstall.exe"
        Return
    ${EndIf}
    WriteUninstaller "$INSTDIR\uninstall.exe"
    CreateShortcut "$SMPROGRAMS\Howl.lnk" "$INSTDIR\Howl.exe"
    StrCpy $0 "$SMPROGRAMS\Howl.lnk"
    Call SetAumid
    ; The values the app writes at start, so it finds them in place.
    WriteRegStr HKCU "${CLASS}" "" "URL:Howl"
    WriteRegStr HKCU "${CLASS}" "URL Protocol" ""
    WriteRegStr HKCU "${CLASS}\DefaultIcon" "" "$INSTDIR\Howl.exe,0"
    WriteRegStr HKCU "${CLASS}\shell\open\command" "" '"$INSTDIR\Howl.exe" "%1"'
    WriteRegStr HKCU "${UNINSTALL}" DisplayName "Howl"
    WriteRegStr HKCU "${UNINSTALL}" DisplayVersion "${VERSION}"
    WriteRegStr HKCU "${UNINSTALL}" DisplayIcon "$INSTDIR\Howl.exe"
    WriteRegStr HKCU "${UNINSTALL}" InstallLocation "$INSTDIR"
    WriteRegStr HKCU "${UNINSTALL}" UninstallString '"$INSTDIR\uninstall.exe"'
    WriteRegStr HKCU "${UNINSTALL}" QuietUninstallString '"$INSTDIR\uninstall.exe" /S'
    WriteRegDWORD HKCU "${UNINSTALL}" NoModify 1
    WriteRegDWORD HKCU "${UNINSTALL}" NoRepair 1
    ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
    WriteRegDWORD HKCU "${UNINSTALL}" EstimatedSize $0
SectionEnd

Function .onInstSuccess
    Call Relaunch
FunctionEnd

Section Uninstall
    ; nsh's runner takes this argument to remove the app's registration
    ; for notifications, and exits.
    ExecWait '"$INSTDIR\Howl.exe" --nsh-unregister'
    ; A running Howl holds its file.
retry:
    ClearErrors
    Delete "$INSTDIR\Howl.exe"
    IfErrors 0 deleted
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "请先退出 Howl，再重试。" /SD IDCANCEL IDRETRY retry
    Abort
deleted:
    Delete "$INSTDIR\LICENSE"
    Delete "$INSTDIR\uninstall.exe"
    ; Only when empty: the user may have installed into a folder of theirs.
    RMDir "$INSTDIR"
    Delete "$SMPROGRAMS\Howl.lnk"
    DeleteRegKey HKCU "${CLASS}"
    DeleteRegKey HKCU "${UNINSTALL}"
    ; 开机时启动: nsh's login item is the Run value named by the app's id,
    ; and Windows keeps whether the user allows it under StartupApproved.
    DeleteRegValue HKCU "${RUN}" "${AUMID}"
    DeleteRegValue HKCU "${STARTUP_APPROVED}" "${AUMID}"
SectionEnd
