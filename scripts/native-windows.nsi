Unicode true
ManifestDPIAware true
RequestExecutionLevel user
SetCompressor /SOLID lzma
AllowSkipFiles off

!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "nsDialogs.nsh"
!include "x64.nsh"
!include "Win\COM.nsh"
!include "Win\RestartManager.nsh"

; Keep the previous per-user install identity so an upgrade replaces the old host.
!define PRODUCT "AI Quota"
!define APP "ai-quota-gpui.exe"
!define LEGACY "ai-quota-desktop.exe"
!define CLI "ai-quota-cli.exe"
!define DESKTOP_LINK "$DESKTOP\${PRODUCT}.lnk"
!define START_LINK "$SMPROGRAMS\${PRODUCT}.lnk"
!define APP_ICON "ai-quota-${ICON_ID}.ico"
!define APPKEY "Software\aiquota\${PRODUCT}"
!define UNINSTALLKEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${PRODUCT}"
!define RUNKEY "Software\Microsoft\Windows\CurrentVersion\Run"

Name "${PRODUCT}"
OutFile "${INSTALLER}"
InstallDir "$LOCALAPPDATA\${PRODUCT}"
InstallDirRegKey HKCU "${APPKEY}" ""
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${PRODUCT}"
VIAddVersionKey "FileDescription" "${PRODUCT} Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "AI Quota contributors"

!define MUI_ICON "..\crates\quota-desktop\icons\icon.ico"
!define MUI_UNICON "${MUI_ICON}"
!define MUI_ABORTWARNING
Page custom ChooseEdition SaveEdition
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\${APP}"
; MUI's second finish-page checkbox runs a custom action instead of opening a file.
!define MUI_FINISHPAGE_SHOWREADME
!define MUI_FINISHPAGE_SHOWREADME_TEXT "$(CreateDesktop)"
!define MUI_FINISHPAGE_SHOWREADME_NOTCHECKED
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION CreateDesktopShortcut
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "SimpChinese"
!insertmacro MUI_LANGUAGE "English"

Var BusyFile
Var AppProcess
Var LinkTarget
Var MigrateLegacy
Var Edition
Var CombinedSize
Var FullRadio
Var LiteRadio

LangString ChooseEditionTitle ${LANG_SIMPCHINESE} "选择安装版本"
LangString ChooseEditionTitle ${LANG_ENGLISH} "Choose your edition"
LangString ChooseEditionHint ${LANG_SIMPCHINESE} "以后可重新运行安装程序切换版本，保留配置和历史用量。"
LangString ChooseEditionHint ${LANG_ENGLISH} "Run setup again to switch editions and keep your settings and history."
LangString FullTitle ${LANG_SIMPCHINESE} "完整版"
LangString FullTitle ${LANG_ENGLISH} "Full"
LangString FullInfo ${LANG_SIMPCHINESE} "胶囊、快查、原生主面板和高级设置。可按需启用浏览器 WebUI。"
LangString FullInfo ${LANG_ENGLISH} "Floating pill, quick view, native dashboard and settings. Includes an optional local WebUI."
LangString LiteTitle ${LANG_SIMPCHINESE} "轻量版"
LangString LiteTitle ${LANG_ENGLISH} "Light"
LangString LiteInfo ${LANG_SIMPCHINESE} "仅使用胶囊、快查和托盘菜单。不安装主面板或 WebUI。"
LangString LiteInfo ${LANG_ENGLISH} "Floating pill, quick view and tray menu only. No dashboard or WebUI."
LangString SharedInfo ${LANG_SIMPCHINESE} "两个版本都包含命令行工具，支持 Antigravity 额度采集。"
LangString SharedInfo ${LANG_ENGLISH} "Both editions include the CLI for Antigravity quota collection."

LangString CreateDesktop ${LANG_SIMPCHINESE} "创建桌面快捷方式"
LangString CreateDesktop ${LANG_ENGLISH} "Create a desktop shortcut"
LangString Need64Bit ${LANG_SIMPCHINESE} "AI Quota 需要 64 位 Windows。"
LangString Need64Bit ${LANG_ENGLISH} "AI Quota requires 64-bit Windows."
LangString ConfirmClose ${LANG_SIMPCHINESE} "AI Quota 正在运行（$BusyFile）。$\r$\n$\r$\n单击“确定”结束该进程并继续。未保存的更改可能会丢失。"
LangString ConfirmClose ${LANG_ENGLISH} "AI Quota is running ($BusyFile).$\r$\n$\r$\nClick OK to end this process and continue. Unsaved changes may be lost."
LangString CloseApp ${LANG_SIMPCHINESE} "无法更新 $BusyFile。请关闭占用该文件的程序，检查写入权限，然后重试。"
LangString CloseApp ${LANG_ENGLISH} "Cannot update $BusyFile. Close the application using it, check write permissions and retry."
LangString SameDir ${LANG_SIMPCHINESE} "请使用原安装目录 $0 升级，或先卸载旧版。"
LangString SameDir ${LANG_ENGLISH} "Upgrade in the existing folder $0 or uninstall the previous version first."

Function .onInit
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP|MB_OK "$(Need64Bit)" /SD IDOK
    Abort
  ${EndIf}
  SetRegView 64
  ; NSIS counts both embedded hosts. Cache the original total for Back/Next.
  SectionGetSize 0 $CombinedSize
  ; Existing installs without an edition are full. Silent upgrades keep the choice.
  ReadRegStr $Edition HKCU "${APPKEY}" "Edition"
  ${If} $Edition != "lite"
    StrCpy $Edition "full"
  ${EndIf}
  ${GetParameters} $0
  ClearErrors
  ${GetOptions} $0 "/LITE" $1
  ${IfNot} ${Errors}
    StrCpy $Edition "lite"
  ${EndIf}
  ClearErrors
  ${GetOptions} $0 "/FULL" $1
  ${IfNot} ${Errors}
    StrCpy $Edition "full"
  ${EndIf}
  ClearErrors
FunctionEnd

Function ChooseEdition
  !insertmacro MUI_HEADER_TEXT "$(ChooseEditionTitle)" "$(ChooseEditionHint)"
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    Abort
  ${EndIf}

  ${NSD_CreateFirstRadioButton} 0 5u 100% 14u "$(FullTitle)"
  Pop $FullRadio
  ${NSD_CreateLabel} 12u 21u -12u 26u "$(FullInfo)"
  Pop $0
  ${NSD_CreateAdditionalRadioButton} 0 52u 100% 14u "$(LiteTitle)"
  Pop $LiteRadio
  ${NSD_CreateLabel} 12u 68u -12u 26u "$(LiteInfo)"
  Pop $0
  ${NSD_CreateLabel} 0 112u 100% 23u "$(SharedInfo)"
  Pop $0
  ${If} $Edition == "lite"
    ${NSD_Check} $LiteRadio
  ${Else}
    ${NSD_Check} $FullRadio
  ${EndIf}
  nsDialogs::Show
FunctionEnd

Function SaveEdition
  ${NSD_GetState} $LiteRadio $0
  ${If} $0 == ${BST_CHECKED}
    StrCpy $Edition "lite"
    IntOp $0 $CombinedSize - ${FULL_APP_KB}
  ${Else}
    StrCpy $Edition "full"
    IntOp $0 $CombinedSize - ${LITE_APP_KB}
  ${EndIf}
  SectionSetSize 0 $0
FunctionEnd

; Restart Manager can also report unrelated programs holding a file open.
; Keep only a handle whose executable path matches the file being replaced.
; RM_PROCESS_INFO starts with the PID. The two fixed UTF-16 strings follow
; RM_UNIQUE_PROCESS, then four DWORDs (RestartManager.h).
!define RM_INFO_SIZE 668 ; 12 + (256 + 64) * 2 + 16

!macro DefineFileChecks prefix
Function ${prefix}FindAppProcess
  System::Store S
  StrCpy $AppProcess 0
  !insertmacro RestartManager_StartSession $3
  ${If} $3 == ""
    Goto done
  ${EndIf}
  !insertmacro RestartManager_RegisterFile $3 "$INSTDIR\$BusyFile"
  ${If} $0 <> 0
    Goto end_session
  ${EndIf}
  System::Call 'rstrtmgr::RmGetList(i r3, *i .r4, *i 0, p 0, *i .r5) i.r0'
  ${If} $0 <> 234 ; ERROR_MORE_DATA
    Goto end_session
  ${EndIf}
  IntOp $5 $4 * ${RM_INFO_SIZE}
  System::Alloc $5
  Pop $5
  ${If} $5 P= 0
    Goto end_session
  ${EndIf}

  System::Call 'rstrtmgr::RmGetList(i r3, *i .r1, *i r4 .r4, p r5, *i .r2) i.r0'
  ${If} $0 = 0
    StrCpy $6 $5
    ${DoWhile} $4 > 0
      System::Call '*$6(i .r7)'
      ; SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE
      System::Call 'kernel32::OpenProcess(i 0x101001, i 0, i r7) p.r8'
      ${If} $8 P<> 0
        System::Call 'kernel32::QueryFullProcessImageNameW(p r8, i 0, w .r9, *i ${NSIS_MAX_STRLEN}) i.r0'
        ${If} $0 <> 0
        ${AndIf} $9 == "$INSTDIR\$BusyFile"
          StrCpy $AppProcess $8
          ${ExitDo}
        ${EndIf}
        System::Call 'kernel32::CloseHandle(p r8)'
      ${EndIf}
      IntOp $6 $6 + ${RM_INFO_SIZE}
      IntOp $4 $4 - 1
    ${Loop}
  ${EndIf}
  System::Free $5
end_session:
  !insertmacro RestartManager_EndSession $3
done:
  System::Store L
FunctionEnd

; Preflight all files before modifying the installation. Never kill in silent mode.
Function ${prefix}CheckWritable
  StrCpy $R0 0
  ${DoWhile} ${FileExists} "$INSTDIR\$BusyFile"
    ClearErrors
    FileOpen $1 "$INSTDIR\$BusyFile" a
    ${IfNot} ${Errors}
      FileClose $1
      ${ExitDo}
    ${EndIf}
    ; Short-lived CLI invocations and exiting processes can release the file on their own.
    ${If} $R0 < 4
      IntOp $R0 $R0 + 1
      Sleep 125
      ${Continue}
    ${EndIf}
    StrCpy $R0 0
    ${If} ${Silent}
      Abort
    ${EndIf}
    Call ${prefix}FindAppProcess
    ${If} $AppProcess P<> 0
      MessageBox MB_OKCANCEL|MB_ICONEXCLAMATION|MB_DEFBUTTON2 "$(ConfirmClose)" /SD IDCANCEL IDOK confirmed
      System::Call 'kernel32::CloseHandle(p $AppProcess)'
      SetErrorLevel 1
      Quit
    confirmed:
      ; Retain the verified handle across the prompt so PID reuse cannot target another process.
      System::Call 'kernel32::TerminateProcess(p $AppProcess, i 0)'
      System::Call 'kernel32::WaitForSingleObject(p $AppProcess, i 3000) i.r1'
      System::Call 'kernel32::CloseHandle(p $AppProcess)'
      ${If} $1 = 0
        ${Continue}
      ${EndIf}
    ${EndIf}
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$(CloseApp)" /SD IDCANCEL IDRETRY retry
    SetErrorLevel 1
    Quit
  retry:
  ${Loop}
FunctionEnd
!macroend

!insertmacro DefineFileChecks ""
!insertmacro DefineFileChecks "un."

!macro CheckWritable file
  StrCpy $BusyFile "${file}"
  !ifdef __UNINSTALL__
    Call un.CheckWritable
  !else
    Call CheckWritable
  !endif
!macroend

!macro NotifyShortcut link
  ; SHCNE_UPDATEITEM and SHCNF_PATHW. Only invalidate the affected link.
  System::Call 'shell32::SHChangeNotify(i 0x2000, i 0x0005, w "${link}", p 0)'
!macroend

!macro CreateAppShortcut link
  CreateShortCut "${link}" "$INSTDIR\${APP}" "" "$INSTDIR\${APP_ICON}" 0
  !insertmacro NotifyShortcut "${link}"
!macroend

Function CreateDesktopShortcut
  ${IfNot} ${FileExists} "${DESKTOP_LINK}"
    !insertmacro CreateAppShortcut "${DESKTOP_LINK}"
  ${EndIf}
FunctionEnd

; Refresh only links owned by this install. Saving the loaded link preserves
; its arguments, working directory, hotkey and other user settings.
!macro SyncExistingShortcut link
  StrCpy $LinkTarget ""
  ${If} ${FileExists} "${link}"
    !insertmacro ComHlpr_CreateInProcInstance ${CLSID_ShellLink} ${IID_IShellLink} r4 ""
    ${If} $4 P<> 0
      ${IUnknown::QueryInterface} $4 '("${IID_IPersistFile}", .r5)'
      ${If} $5 P<> 0
        ${IPersistFile::Load} $5 '("${link}", ${STGM_READ}).r6'
        ${If} $6 = 0
          ${IShellLink::GetPath} $4 '(.r7, ${NSIS_MAX_STRLEN}, 0, 4).r6' ; SLGP_RAWPATH
          ${If} $6 = 0
            StrCpy $LinkTarget $7
            !ifndef __UNINSTALL__
              ${If} $MigrateLegacy == 1
              ${AndIf} $LinkTarget == "$INSTDIR\${LEGACY}"
                ${IShellLink::SetPath} $4 '("$INSTDIR\${APP}").r6'
                ${If} $6 = 0
                  StrCpy $LinkTarget "$INSTDIR\${APP}"
                ${EndIf}
              ${EndIf}
              ${If} $LinkTarget == "$INSTDIR\${APP}"
                ${IShellLink::SetIconLocation} $4 '("$INSTDIR\${APP_ICON}", 0).r6'
                ${If} $6 = 0
                  ${IPersistFile::Save} $5 '("${link}", 1).r6'
                ${EndIf}
              ${EndIf}
            !endif
          ${EndIf}
        ${EndIf}
        ${IUnknown::Release} $5 ""
      ${EndIf}
      ${IUnknown::Release} $4 ""
    ${EndIf}
    ${If} $LinkTarget == "$INSTDIR\${APP}"
      !ifdef __UNINSTALL__
        Delete "${link}"
      !else
        !insertmacro NotifyShortcut "${link}"
      !endif
    ${EndIf}
  ${EndIf}
!macroend

Section "AI Quota"
  ReadRegStr $0 HKCU "${APPKEY}" ""
  ${If} $0 != ""
  ${AndIf} $0 != $INSTDIR
  ${AndIf} ${FileExists} "$0\uninstall.exe"
    MessageBox MB_ICONSTOP|MB_OK "$(SameDir)" /SD IDOK
    Abort
  ${EndIf}
  ReadRegStr $2 HKCU "${UNINSTALLKEY}" "MainBinaryName"
  !insertmacro CheckWritable "${APP}"
  !insertmacro CheckWritable "${CLI}"
  ${If} $0 == $INSTDIR
  ${AndIf} $2 == "${LEGACY}"
    !insertmacro CheckWritable "${LEGACY}"
  ${EndIf}

  SetOutPath "$INSTDIR"
  ; Both branches intentionally use the same installed filename. Keep the
  ; order in sync with package-windows.ps1's solid archive verification.
  ${If} $Edition == "lite"
    File "${RELEASE_DIR}\lite\${APP}"
  ${Else}
    File "${RELEASE_DIR}\${APP}"
  ${EndIf}
  File "${RELEASE_DIR}\${CLI}"
  File /oname=${APP_ICON} "${MUI_ICON}"
  WriteUninstaller "$INSTDIR\uninstall.exe"

  ${If} $0 == $INSTDIR
  ${AndIf} $2 == "${LEGACY}"
    StrCpy $MigrateLegacy 1
    ClearErrors
    Delete "$INSTDIR\${LEGACY}"
    ${If} ${Errors}
      MessageBox MB_ICONSTOP|MB_OK "$(CloseApp)" /SD IDOK
      Abort
    ${EndIf}
    ; Old autostart entries may be quoted or have a trailing space.
    ReadRegStr $3 HKCU "${RUNKEY}" "${PRODUCT}"
    ${If} $3 == "$INSTDIR\${LEGACY}"
    ${OrIf} $3 == "$INSTDIR\${LEGACY} "
    ${OrIf} $3 == '"$INSTDIR\${LEGACY}"'
    ${OrIf} $3 == '"$INSTDIR\${LEGACY}" '
      WriteRegStr HKCU "${RUNKEY}" "${PRODUCT}" '"$INSTDIR\${APP}"'
    ${EndIf}
  ${EndIf}

  !insertmacro SyncExistingShortcut "${DESKTOP_LINK}"
  ${If} ${FileExists} "${START_LINK}"
    !insertmacro SyncExistingShortcut "${START_LINK}"
  ${Else}
    !insertmacro CreateAppShortcut "${START_LINK}"
  ${EndIf}

  ; The ICO name changes only when the artwork changes, avoiding stale shell
  ; cache entries. Never interpret registry contents as an arbitrary path.
  ClearErrors
  ReadRegDWORD $R0 HKCU "${APPKEY}" "IconId"
  ${IfNot} ${Errors}
    IntFmt $R0 "%08x" $R0
    ${If} $R0 != "${ICON_ID}"
      Delete "$INSTDIR\ai-quota-$R0.ico"
    ${EndIf}
  ${EndIf}
  WriteRegDWORD HKCU "${APPKEY}" "IconId" 0x${ICON_ID}
  WriteRegStr HKCU "${APPKEY}" "" "$INSTDIR"
  WriteRegStr HKCU "${APPKEY}" "Edition" "$Edition"
  WriteRegStr HKCU "${UNINSTALLKEY}" "MainBinaryName" "${APP}"
  WriteRegStr HKCU "${UNINSTALLKEY}" "DisplayName" "${PRODUCT}"
  WriteRegStr HKCU "${UNINSTALLKEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINSTALLKEY}" "DisplayIcon" '"$INSTDIR\${APP_ICON}"'
  WriteRegStr HKCU "${UNINSTALLKEY}" "Publisher" "aiquota"
  WriteRegStr HKCU "${UNINSTALLKEY}" "InstallLocation" '"$INSTDIR"'
  WriteRegStr HKCU "${UNINSTALLKEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegDWORD HKCU "${UNINSTALLKEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINSTALLKEY}" "NoRepair" 1
SectionEnd

Section "Uninstall"
  SetRegView 64
  !insertmacro CheckWritable "${APP}"
  !insertmacro CheckWritable "${CLI}"
  ReadRegStr $0 HKCU "${RUNKEY}" "${PRODUCT}"
  ${If} $0 == '"$INSTDIR\${APP}"'
    DeleteRegValue HKCU "${RUNKEY}" "${PRODUCT}"
  ${EndIf}
  ReadRegStr $0 HKCU "${APPKEY}" ""
  ${If} $0 == $INSTDIR
    !insertmacro SyncExistingShortcut "${START_LINK}"
    !insertmacro SyncExistingShortcut "${DESKTOP_LINK}"
    DeleteRegKey HKCU "${UNINSTALLKEY}"
    DeleteRegKey HKCU "${APPKEY}"
  ${EndIf}
  Delete "$INSTDIR\${APP}"
  Delete "$INSTDIR\${CLI}"
  Delete "$INSTDIR\${APP_ICON}"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
SectionEnd
