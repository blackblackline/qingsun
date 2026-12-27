Unicode true
RequestExecutionLevel user
ManifestDPIAware true
SetCompressor /SOLID lzma
SetCompressorDictSize 32
CRCCheck force
!ifdef SIGN_UNINSTALLER
  ; Sign the generated binary before WriteUninstaller embeds it.
  !uninstfinalize '"${POWERSHELL_EXE}" -NoLogo -NoProfile -NonInteractive -File "${SIGN_UNINSTALLER}" -Uninstaller "%1"' = 0
!endif
!include "MUI2.nsh"
!include "LogicLib.nsh"
!include "FileFunc.nsh"
!include "nsDialogs.nsh"
!include "x64.nsh"

!ifndef APP_EXE
  !error "Pass /DAPP_EXE=<absolute path to the release build>"
!endif
!ifndef SETUP_FILE
  !error "Pass /DSETUP_FILE=<absolute output path>"
!endif
!ifndef VERSION
  !define VERSION "0.1.0"
!endif

; The test build has separate registration and shortcuts. Its switches
; are compiled out entirely in packages delivered to users.
!ifdef TEST_BUILD
  !define PRODUCT "青隼安装验收-${TEST_BUILD}"
  !define APP_ID "Qingsun.Test.${TEST_BUILD}"
!else
  !define PRODUCT "青隼"
  !define APP_ID "Qingsun"
!endif
!define REG_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\${APP_ID}"
!define OWNER_FILE "workspace\.qingsun-workspace"
!define EXE "apiclient.exe"
!define UNINST "卸载青隼.exe"
!define ICON "..\..\crates\apiclient-ui\assets\qingsun.ico"

Name "${PRODUCT}"
OutFile "${SETUP_FILE}"
; A trailing slash tells the native Browse dialog to use the exact folder
; selected, without adding the last component of the suggested path.
!ifdef TEST_BUILD
  InstallDir "$EXEDIR\QA ${TEST_BUILD}\自定义目录 青隼\"
!else
  InstallDir "$LOCALAPPDATA\Programs\Qingsun\"
!endif
; NSIS honours an explicit /D= over this value. Do not redirect an explicit
; destination to the old install in .onInit, especially during a silent run.
InstallDirRegKey HKCU "${REG_KEY}" "InstallLocation"
BrandingText "青隼   /   API 工作台      ${VERSION}"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "${PRODUCT}"
VIAddVersionKey "ProductVersion" "${VERSION}"
VIAddVersionKey "FileVersion" "${VERSION}.0"
VIAddVersionKey "FileDescription" "${PRODUCT}安装程序"
VIAddVersionKey "LegalCopyright" "青隼"
ShowInstDetails nevershow
ShowUninstDetails nevershow

Var Existing
Var InstallationId
Var Accepted
Var Verified
Var Confirmed
Var Reason
Var Keep
Var KeepBox
Var Desc
Var HasLink
Var StartLink
Var DesktopLink
Var UninstallLink
Var RegStatus
Var RegDisposition
Var WorkspaceGuard
Var AppGuard
Var PreviousGuard
Var UpgradeBusy
Var AppRollback
Var UninstallRollback

!define MUI_ICON "${ICON}"
!define MUI_UNICON "${ICON}"
!define MUI_ABORTWARNING
!define MUI_DIRECTORYPAGE_TEXT_TOP "首次安装请选择当前账户可写的本地空文件夹，也可输入新路径。程序安装在所选目录，接口、脚本、参数和加密密钥保存在其中的 workspace 文件夹。升级请选择原目录。"
!define MUI_DIRECTORYPAGE_TEXT_DESTINATION "安装目录（直接输入路径或点击「浏览」）"
!define MUI_PAGE_HEADER_TEXT "选择青隼的安装位置"
!define MUI_PAGE_HEADER_SUBTEXT "仅为当前 Windows 账户安装"
!define MUI_PAGE_CUSTOMFUNCTION_LEAVE ValidateDirectory
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_TITLE "青隼已安装"
!define MUI_FINISHPAGE_TEXT "工作区位置$\r$\n$INSTDIR\workspace$\r$\n$\r$\n$Desc"
!define MUI_FINISHPAGE_RUN "$INSTDIR\${EXE}"
!define MUI_FINISHPAGE_RUN_TEXT "启动青隼"
!define MUI_FINISHPAGE_SHOWREADME
!define MUI_FINISHPAGE_SHOWREADME_TEXT "创建桌面快捷方式"
!define MUI_FINISHPAGE_SHOWREADME_FUNCTION DesktopShortcut
!define MUI_FINISHPAGE_SHOWREADME_NOTCHECKED
!insertmacro MUI_PAGE_FINISH

UninstPage custom un.DataPage un.ConfirmData
!insertmacro MUI_UNPAGE_INSTFILES
!define MUI_FINISHPAGE_TITLE "青隼已卸载"
!define MUI_FINISHPAGE_TEXT "$Desc"
!insertmacro MUI_UNPAGE_FINISH
!insertmacro MUI_LANGUAGE "SimpChinese"

; Application registration can be disabled by local Windows policies.
; Validate the per-install marker even when no registry key is available.
!macro ReadInstallation
  ReadRegStr $Existing HKCU "${REG_KEY}" "InstallLocation"
  ReadRegStr $InstallationId HKCU "${REG_KEY}" "InstallationId"
  ReadINIStr $3 "$INSTDIR\.qingsun-install" "install" "directory"
  ReadINIStr $4 "$INSTDIR\.qingsun-install" "install" "profile"
  ${If} $Existing == ""
  ${AndIf} $3 == $INSTDIR
  ${AndIf} $4 == $LOCALAPPDATA
    StrCpy $Existing $3
    ReadINIStr $InstallationId "$INSTDIR\.qingsun-install" "install" "id"
  ${EndIf}
!macroend

!macro InitPaths
  SetShellVarContext current
  SetRegView 64
  ReadRegStr $Existing HKCU "${REG_KEY}" "InstallLocation"
  ReadRegStr $InstallationId HKCU "${REG_KEY}" "InstallationId"
  StrCpy $StartLink "$SMPROGRAMS\${PRODUCT}.lnk"
  StrCpy $DesktopLink "$DESKTOP\${PRODUCT}.lnk"
  StrCpy $UninstallLink "$SMPROGRAMS\卸载${PRODUCT}.lnk"
  !ifdef TEST_BUILD
    StrCpy $StartLink "$INSTDIR\menu-test.lnk"
    StrCpy $DesktopLink "$INSTDIR\desktop-test.lnk"
    StrCpy $UninstallLink "$INSTDIR\uninstall-test.lnk"
  !endif
!macroend

; Only test binaries can redirect their own HKCU calls to a disposable
; file. Abort before any registration code if the private hive cannot open.
!ifdef TEST_HIVE
  !ifndef TEST_BUILD
    !error "Private hives are only available in isolated tests"
  !endif
  !macro TestHive ROOT
    System::Call 'advapi32::RegLoadAppKeyW(w "${ROOT}\registration.hiv", *p .r1, i 0xF003F, i 1, i 0) i.r0'
    ${If} $0 == 0
      System::Call 'advapi32::RegOverridePredefKey(p 0x80000001, p r1) i.r0'
    ${EndIf}
    ${If} $0 != 0
      SetErrorLevel 10
      Abort
    ${EndIf}
  !macroend
!endif

Function .onInit
  !ifdef TEST_HIVE
    !insertmacro TestHive "$EXEDIR\QA ${TEST_BUILD}"
  !endif
  ${IfNot} ${RunningX64}
    MessageBox MB_ICONSTOP "青隼需要 64 位 Windows。" /SD IDOK
    Abort
  ${EndIf}
  !insertmacro InitPaths
FunctionEnd

; A path can be redirected by any ancestor, not only its final component.
; Missing folders are acceptable on first install; access errors are not.
!macro DefinePlainPath PREFIX
Function ${PREFIX}CheckPlainPath
  StrCpy $HasLink 1
  loop:
    StrLen $1 $0
    IntCmp $1 3 valid valid +1
    System::Call 'kernel32::GetFileAttributesW(w r0) i.r1 ?e'
    Pop $2
    ${If} $1 == -1
      StrCmp $2 2 next
      StrCmp $2 3 next
      Return
    ${EndIf}
    IntOp $1 $1 & 0x410
    StrCmp $1 16 next
    Return
  next:
    ${GetParent} "$0" $1
    StrCmp $1 $0 0 +2
    Return
    StrCpy $0 $1
    Goto loop
  valid:
    StrCpy $HasLink 0
FunctionEnd
!macroend
!insertmacro DefinePlainPath ""
!insertmacro DefinePlainPath "un."

; $0 = failed path, $3 = Win32 status, $Reason = operation. Only inspect
; the current process token on access denied. Never change permissions.
Function DirectoryError
  StrCpy $Reason "$Reason（Windows 错误 $3）$\r$\n$0"
  StrCmp $3 5 0 choose
  System::Call 'kernel32::GetCurrentProcess() p.r0'
  System::Call 'advapi32::OpenProcessToken(p r0, i 8, *p .r1) i.r2'
  StrCmp $2 0 choose
  ; TokenIntegrityLevel returns a mandatory label SID with one RID.
  StrCpy $6 8192
  System::Alloc 256
  Pop $2
  StrCmp $2 0 close
  System::Call 'advapi32::GetTokenInformation(p r1, i 25, p r2, i 256, *i .r3) i.r4'
  StrCmp $4 0 release
  System::Call '*$2(p .r4)'
  System::Call 'advapi32::GetSidSubAuthority(p r4, i 0) p.r5'
  StrCmp $5 0 release
  System::Call '*$5(i .r6)'
  release:
    System::Free $2
  close:
    System::Call 'kernel32::CloseHandle(p r1)'
    ${If} $6 < 8192
      StrCpy $Reason "$Reason$\r$\n$\r$\n安装程序处于 Windows 低完整性环境，写入受限。请从青隼官方发布页重新下载到系统的「下载」文件夹，再运行安装程序。"
      Return
    ${EndIf}
  choose:
    StrCpy $Reason "$Reason$\r$\n$\r$\n请检查路径和权限，或选择当前账户可写的其他文件夹。"
FunctionEnd

; Probe the selected directory and, on upgrades, the existing workspace.
; GetTempFileNameW creates a unique file in $0. Delete only that file.
Function CheckWritableFolder
  System::Call 'kernel32::GetTempFileNameW(w r0, w "qsu", i 0, w .r1) i.r2 ?e'
  Pop $3
  ${If} $2 == 0
    StrCpy $Reason "无法在此目录写入文件"
    Call DirectoryError
    Return
  ${EndIf}
  System::Call 'kernel32::DeleteFileW(w r1) i.r2 ?e'
  Pop $3
  ${If} $2 == 0
    StrCpy $0 $1
    StrCpy $Reason "无法删除写入测试文件"
    Call DirectoryError
    Return
  ${EndIf}
  StrCpy $Reason ""
FunctionEnd

; $0 = verified installation's lock or program path. Return an open handle
; in $1, or "" if absent. Never create, truncate or follow a reparse point.
; WorkspaceLock opens apiclient.lock for read/write with FILE_SHARE_READ.
; Write access also detects mapped images that Windows can rename.
Function GuardUpgradeFile
  StrCpy $Reason ""
  StrCpy $1 ""
  System::Call 'kernel32::GetFileAttributesW(w r0) i.r2 ?e'
  Pop $3
  ${If} $2 == -1
    StrCmp $3 2 absent
    StrCmp $3 3 absent
    Goto denied
  ${EndIf}
  IntOp $2 $2 & 0x410
  ${If} $2 != 0
    StrCpy $Reason "安装文件或工作区锁不是普通文件，未执行覆盖。$\r$\n$0"
    Return
  ${EndIf}
  ; GENERIC_WRITE, FILE_SHARE_READ, OPEN_EXISTING, FILE_FLAG_OPEN_REPARSE_POINT.
  System::Call 'kernel32::CreateFileW(w r0, i 0x40000000, i 1, p 0, i 3, i 0x200000, p 0) p.r1 ?e'
  Pop $3
  IntCmp $1 -1 denied
  absent:
    Return
  denied:
    ${If} $3 == 32
    ${OrIf} $3 == 33
    ${OrIf} $3 == 1224
      StrCpy $UpgradeBusy 1
      StrCpy $Reason "此目录中的青隼仍在运行或程序文件正被占用。$\r$\n$INSTDIR$\r$\n$\r$\n请先保存工作并退出青隼。"
    ${Else}
      StrCpy $Reason "无法检查安装文件是否可以替换"
      Call DirectoryError
    ${EndIf}
FunctionEnd

Function ReleaseAppGuard
  ${If} $AppGuard != ""
    System::Call 'kernel32::CloseHandle(p $AppGuard)'
    StrCpy $AppGuard ""
  ${EndIf}
FunctionEnd

Function ReleaseUpgradeGuards
  Call ReleaseAppGuard
  ${If} $PreviousGuard != ""
    System::Call 'kernel32::CloseHandle(p $PreviousGuard)'
    StrCpy $PreviousGuard ""
  ${EndIf}
  ${If} $WorkspaceGuard != ""
    System::Call 'kernel32::CloseHandle(p $WorkspaceGuard)'
    StrCpy $WorkspaceGuard ""
  ${EndIf}
FunctionEnd

; The legacy .previous exception requires an intact installation, including
; both ownership markers. Reject empty, missing, linked or inaccessible files.
!macro RequireUpgradeFile RELATIVE
  System::Call 'kernel32::GetFileAttributesW(w "$INSTDIR\${RELATIVE}") i.r2'
  IntOp $2 $2 & 0x410
  StrCmp $2 0 +2
  Return
  ; FILE_READ_ATTRIBUTES with full sharing is compatible with our app guard.
  System::Call 'kernel32::CreateFileW(w "$INSTDIR\${RELATIVE}", i 0x80, i 7, p 0, i 3, i 0x200000, p 0) p.r1'
  IntCmp $1 -1 done
  System::Call 'kernel32::GetFileSizeEx(p r1, *l .r2) i.r3'
  System::Call 'kernel32::CloseHandle(p r1)'
  StrCmp $3 0 done
  StrCmp $2 0 done
!macroend

; A fresh install accepts an empty directory. An upgrade may replace only
; this user's registered binaries. A retained workspace requires opt-in.
Function CheckDirectory
  StrCpy $UpgradeBusy 0
  StrCpy $Reason "请选择专用的本地文件夹，不能直接安装到磁盘根目录。"
  StrCmp $INSTDIR "" done
  System::Call 'kernel32::GetFullPathNameW(w "$INSTDIR", i ${NSIS_MAX_STRLEN}, w .r1, p 0) i.r0'
  IntCmp $0 0 done done +1
  IntCmp $0 ${NSIS_MAX_STRLEN} done +1 done
  StrCpy $INSTDIR $1
  ${GetRoot} "$INSTDIR" $0
  StrCmp $0 "" done
  StrCmp $0 $INSTDIR done
  StrCmp "$0\" $INSTDIR done
  StrCpy $1 $INSTDIR 2
  StrCmp $1 "\\" done
  ; Use one canonical spelling in the marker, registry and uninstaller.
  StrCpy $1 $INSTDIR 1 -1
  StrCmp $1 "\" 0 +2
  StrCpy $INSTDIR $INSTDIR -1
  StrLen $1 $INSTDIR
  ${If} $1 > 175
    StrCpy $Reason "目录太长，请选择层级更少的文件夹，为接口和场景文件留出路径空间。"
    Return
  ${EndIf}
  !ifdef TEST_BUILD
    ; Even a manually launched test package can only touch a direct child
    ; of its dedicated QA tree, never a regular user's installation.
    ${GetParent} "$INSTDIR" $1
    StrCpy $Reason "验收包只允许安装在本次验收的临时目录中。"
    StrCmp $1 "$EXEDIR\QA ${TEST_BUILD}" +2
    Return
    StrCpy $StartLink "$INSTDIR\menu-test.lnk"
    StrCpy $DesktopLink "$INSTDIR\desktop-test.lnk"
    StrCpy $UninstallLink "$INSTDIR\uninstall-test.lnk"
  !endif
  StrCpy $Reason "安装路径含有链接、非文件夹项或无法访问的目录，请使用普通文件夹。"
  StrCpy $0 "$INSTDIR\workspace"
  Call CheckPlainPath
  ${If} $HasLink != 0
    ${If} $1 == -1
      StrCpy $Reason "无法检查此目录"
      StrCpy $3 $2
      Call DirectoryError
    ${EndIf}
    Return
  ${EndIf}
  !insertmacro ReadInstallation
  ${If} $Existing != ""
  ${AndIf} $Existing != $INSTDIR
    StrCpy $Reason "已安装在 $Existing。更换安装位置前，请先卸载原程序并保留工作区。"
    Return
  ${EndIf}
  ${If} $Existing != ""
    StrCpy $Reason "安装记录与目录不一致。未覆盖任何程序，请检查原安装位置。"
    StrCmp $3 $INSTDIR +2
    Return
    StrCmp $4 $LOCALAPPDATA +2
    Return
    StrCmp $InstallationId "" done
    ReadINIStr $1 "$INSTDIR\.qingsun-install" "install" "id"
    StrCmp $1 $InstallationId +2
    Return
    ReadINIStr $1 "$INSTDIR\.qingsun-install" "install" "owner"
    StrCmp $1 "${APP_ID}" +2
    Return
  ${EndIf}
  StrCpy $Reason "安装目录或工作区是链接，请使用普通文件夹。"
  System::Call 'kernel32::GetFileAttributesW(w "$INSTDIR\workspace") i.r0'
  ${If} $0 != -1
    IntOp $0 $0 & 0x400
    StrCmp $0 0 +2
    Return
    StrCpy $Reason "这里已有其他工作区。请选择新的空文件夹，不要直接安装到预览版目录。"
    ReadINIStr $1 "$INSTDIR\${OWNER_FILE}" "workspace" "owner"
    StrCmp $1 "${APP_ID}" +2
    Return
  ${EndIf}
  ; Guard this directory only, before any write probes. A running old
  ; image can already be named apiclient.previous.
  ${If} ${FileExists} "$INSTDIR\${OWNER_FILE}"
    StrCpy $0 "$INSTDIR\workspace\apiclient.lock"
    Call GuardUpgradeFile
    StrCmp $Reason "" +2
    Return
    StrCpy $WorkspaceGuard $1
  ${EndIf}
  ${If} $Existing != ""
    StrCpy $0 "$INSTDIR\${EXE}"
    Call GuardUpgradeFile
    StrCmp $Reason "" +2
    Return
    StrCpy $AppGuard $1
    ; Older installers could rename a running image. Leave that file
    ; untouched and prevent it from being launched during the upgrade.
    StrCpy $0 "$INSTDIR\apiclient.previous"
    Call GuardUpgradeFile
    StrCmp $Reason "" +2
    Return
    StrCpy $PreviousGuard $1
    ${If} $PreviousGuard != ""
      StrCpy $Reason "发现旧版 apiclient.previous，但原安装文件或归属记录不完整。未覆盖任何文件。"
      StrCmp $AppGuard "" done
      !insertmacro RequireUpgradeFile ".qingsun-install"
      !insertmacro RequireUpgradeFile "${OWNER_FILE}"
      !insertmacro RequireUpgradeFile "${EXE}"
      !insertmacro RequireUpgradeFile "${UNINST}"
    ${EndIf}
  ${EndIf}
  StrCpy $Reason "发现未处理的安装文件。请检查文件夹中的 .new、.rollback 或 .previous 文件。"
  IfFileExists "$INSTDIR\*.new" done
  IfFileExists "$INSTDIR\*.rollback" done
  IfFileExists "$INSTDIR\uninstall.previous" done
  ${If} $PreviousGuard == ""
    IfFileExists "$INSTDIR\apiclient.previous" done
  ${EndIf}
  ${If} $Existing == ""
    FindFirst $0 $1 "$INSTDIR\*"
    loop:
      StrCmp $1 "" endloop
      StrCmp $1 "." next
      StrCmp $1 ".." next
      StrCmp $1 "workspace" next
      StrCpy $Reason "此文件夹不为空。请新建专用的空文件夹，以免覆盖已有文件。"
      FindClose $0
      Return
    next:
      FindNext $0 $1
      Goto loop
    endloop:
    FindClose $0
  ${EndIf}
  ; Create missing parents and keep the actual error instead of a generic
  ; NSIS error flag. ERROR_ALREADY_EXISTS is normal for a selected folder.
  System::Call 'shell32::SHCreateDirectoryExW(p 0, w "$INSTDIR", p 0) i.r3'
  ${If} $3 != 0
  ${AndIf} $3 != 183
    StrCpy $Reason "无法创建安装目录"
    StrCpy $0 $INSTDIR
    Call DirectoryError
    Return
  ${EndIf}
  StrCpy $0 $INSTDIR
  Call CheckWritableFolder
  StrCmp $Reason "" +2
  Return
  ${If} ${FileExists} "$INSTDIR\${OWNER_FILE}"
    StrCpy $0 "$INSTDIR\workspace"
    Call CheckWritableFolder
  ${EndIf}
  done:
FunctionEnd

Function ValidateDirectory
  StrCpy $Accepted ""
  Call CheckDirectory
  Call ReleaseUpgradeGuards
  ${If} $Reason != ""
    ${If} $UpgradeBusy == 1
      StrCpy $Reason "$Reason 再点击「安装」重试。"
    ${EndIf}
    MessageBox MB_ICONEXCLAMATION "$Reason"
    Abort
  ${EndIf}
  ${If} $Existing == ""
  ${AndIf} ${FileExists} "$INSTDIR\${OWNER_FILE}"
    MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "这里保留着上次卸载的工作区。是否继续使用？$\r$\n$\r$\n$INSTDIR\workspace$\r$\n$\r$\n如需从空白开始，请选“否”并换到空文件夹。" IDYES +2
    Abort
    StrCpy $Accepted $INSTDIR
  ${EndIf}
FunctionEnd

; A replaced .lnk belongs to the user. Only remove a link whose timestamp
; still matches what this installation created. Pre-existing links and
; installations without a recorded timestamp are deliberately left alone.
!macro CreateOwnedLink LINK KEY TARGET
  ${IfNot} ${FileExists} "${LINK}"
    ClearErrors
    CreateShortcut "${LINK}" "$INSTDIR\${TARGET}"
    ${IfNot} ${Errors}
      GetFileTime "${LINK}" $0 $1
      ${IfNot} ${Errors}
        WriteINIStr "$INSTDIR\.qingsun-install" "install" "${KEY}" "$0-$1"
      ${EndIf}
    ${EndIf}
  ${EndIf}
!macroend

!macro RemoveOwnedLink LINK KEY
  ClearErrors
  ReadINIStr $2 "$INSTDIR\.qingsun-install" "install" "${KEY}"
  GetFileTime "${LINK}" $0 $1
  ${IfNot} ${Errors}
  ${AndIf} $2 == "$0-$1"
    Delete "${LINK}"
  ${EndIf}
!macroend

Function DesktopShortcut
  SetOutPath "$INSTDIR"
  !insertmacro CreateOwnedLink "$DesktopLink" "desktop" "${EXE}"
FunctionEnd

; RegCreateKeyEx returns an LSTATUS directly. Never infer access denial
; from a missing key, and never roll back a pre-existing registration.
Function RegisterInstallation
  !ifdef TEST_BUILD
    IfFileExists "$EXEDIR\QA ${TEST_BUILD}\deny-registration" 0 +3
      StrCpy $RegStatus 5
      Return
  !endif
  ; HKCU, KEY_QUERY_VALUE | KEY_SET_VALUE | KEY_WOW64_64KEY.
  System::Call 'advapi32::RegCreateKeyExW(p 0x80000001, w "${REG_KEY}", i 0, p 0, i 0, i 0x103, p 0, *p .r1, *i .r2) i.r0'
  StrCpy $RegStatus $0
  StrCmp $RegStatus 0 +2
  Return
  StrCpy $RegDisposition $2
  System::Call 'advapi32::RegCloseKey(p r1)'
  ${If} $RegDisposition != 1
    ReadRegStr $0 HKCU "${REG_KEY}" "InstallationId"
    ReadRegStr $1 HKCU "${REG_KEY}" "InstallLocation"
    ${If} $0 != $InstallationId
    ${OrIf} $1 != $INSTDIR
      StrCpy $RegStatus "conflict"
      Return
    ${EndIf}
  ${EndIf}
  ClearErrors
  StrCpy $RegStatus "write"
  WriteRegStr HKCU "${REG_KEY}" "InstallationId" "$InstallationId"
  WriteRegStr HKCU "${REG_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${REG_KEY}" "UninstallString" '$\"$INSTDIR\${UNINST}$\"'
  WriteRegStr HKCU "${REG_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${REG_KEY}" "Publisher" "青隼"
  WriteRegStr HKCU "${REG_KEY}" "DisplayIcon" "$INSTDIR\${EXE}"
  WriteRegDWORD HKCU "${REG_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${REG_KEY}" "NoRepair" 1
  IfErrors rollback
  WriteRegStr HKCU "${REG_KEY}" "DisplayName" "${PRODUCT}"
  IfErrors rollback
  StrCpy $RegStatus "verify"
  ReadRegStr $0 HKCU "${REG_KEY}" "InstallationId"
  ReadRegStr $1 HKCU "${REG_KEY}" "InstallLocation"
  ReadRegStr $2 HKCU "${REG_KEY}" "UninstallString"
  ReadRegStr $3 HKCU "${REG_KEY}" "DisplayName"
  IfErrors rollback
  StrCmp $0 $InstallationId 0 rollback
  StrCmp $1 $INSTDIR 0 rollback
  StrCmp $2 '$\"$INSTDIR\${UNINST}$\"' 0 rollback
  StrCmp $3 "${PRODUCT}" 0 rollback
  StrCpy $RegStatus 0
  Return
  rollback:
    ${If} $RegDisposition == 1
      ReadRegStr $0 HKCU "${REG_KEY}" "InstallationId"
      ${If} $0 == $InstallationId
        ; Remove a leaf key with values, but never recurse into subkeys.
        System::Call 'advapi32::RegDeleteKeyExW(p 0x80000001, w "${REG_KEY}", i 0x100, i 0) i.r0'
      ${EndIf}
    ${EndIf}
FunctionEnd

Section "青隼"
  check_directory:
  Call CheckDirectory
  ${If} $Reason != ""
    Call ReleaseUpgradeGuards
    !ifdef TEST_BUILD
      FileOpen $0 "$EXEDIR\diag-${TEST_BUILD}.log" w
      FileWriteUTF16LE /BOM $0 "$INSTDIR | $Reason"
      FileClose $0
    !endif
    ${If} $UpgradeBusy == 1
      MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "$Reason 然后点击「重试」。" /SD IDCANCEL IDRETRY check_directory
      SetErrorLevel 5
      Abort
    ${EndIf}
    MessageBox MB_ICONSTOP "$Reason" /SD IDOK
    SetErrorLevel 2
    Abort
  ${EndIf}
  ${If} $Existing == ""
  ${AndIf} ${FileExists} "$INSTDIR\${OWNER_FILE}"
  ${AndIf} $Accepted != $INSTDIR
    !ifdef TEST_BUILD
      IfFileExists "$INSTDIR\workspace\qa-reuse-${TEST_BUILD}" accepted
    !endif
    Call ReleaseUpgradeGuards
    SetErrorLevel 8
    Abort
    !ifdef TEST_BUILD
      accepted:
    !endif
  ${EndIf}
  ; Hold both guards while staging. Keep the workspace guard across
  ; the final rename and rollback, closing it before the finish page.
  ClearErrors
  StrCpy $Reason "切换到安装目录"
  SetOutPath "$INSTDIR"
  IfErrors failed
  SetOverwrite on
  StrCpy $Reason "写入程序文件"
  File "/oname=$INSTDIR\apiclient.new" "${APP_EXE}"
  IfErrors failed
  WriteUninstaller "$INSTDIR\uninstall.new"
  IfErrors failed
  CreateDirectory "$INSTDIR\workspace"
  IfErrors failed
  ${IfNot} ${FileExists} "$INSTDIR\${OWNER_FILE}"
    WriteINIStr "$INSTDIR\${OWNER_FILE}" "workspace" "owner" "${APP_ID}"
    IfErrors failed
    SetFileAttributes "$INSTDIR\${OWNER_FILE}" HIDDEN
  ${EndIf}
  ${If} $Existing == ""
    ClearErrors
    System::Call 'ole32::CoCreateGuid(g .r1) i.r0'
    StrCpy $InstallationId $1
    StrCpy $Reason "生成安装标识 $0"
    StrCmp $InstallationId "" failed
    StrCmp $0 0 +2
    Goto failed
    StrCpy $Reason "安装标识文件"
    FileOpen $0 "$INSTDIR\.qingsun-install" w
    IfErrors failed
    FileWriteUTF16LE /BOM $0 "[install]$\r$\n"
    FileClose $0
    WriteINIStr "$INSTDIR\.qingsun-install" "install" "directory" "$INSTDIR"
    WriteINIStr "$INSTDIR\.qingsun-install" "install" "profile" "$LOCALAPPDATA"
    WriteINIStr "$INSTDIR\.qingsun-install" "install" "id" "$InstallationId"
    IfErrors failed
    WriteINIStr "$INSTDIR\.qingsun-install" "install" "owner" "${APP_ID}"
    IfErrors failed
    SetFileAttributes "$INSTDIR\.qingsun-install" HIDDEN
  ${EndIf}
  StrCpy $Reason "替换程序"
  StrCpy $AppRollback ""
  StrCpy $UninstallRollback ""
  Call ReleaseAppGuard
  ClearErrors
  ${If} ${FileExists} "$INSTDIR\${EXE}"
    Rename "$INSTDIR\${EXE}" "$INSTDIR\apiclient.rollback"
    IfErrors failed
    StrCpy $AppRollback "$INSTDIR\apiclient.rollback"
  ${EndIf}
  Rename "$INSTDIR\apiclient.new" "$INSTDIR\${EXE}"
  IfErrors restore
  ${If} ${FileExists} "$INSTDIR\${UNINST}"
    Rename "$INSTDIR\${UNINST}" "$INSTDIR\uninstall.previous"
    IfErrors undo
    StrCpy $UninstallRollback "$INSTDIR\uninstall.previous"
  ${EndIf}
  Rename "$INSTDIR\uninstall.new" "$INSTDIR\${UNINST}"
  IfErrors undo
  Call RegisterInstallation
  WriteINIStr "$INSTDIR\.qingsun-install" "install" "registration" "$RegStatus"
  ${If} $RegStatus == 0
    !insertmacro RemoveOwnedLink "$UninstallLink" "uninstallShortcut"
    StrCpy $Desc "可在 Windows「已安装的应用」中卸载青隼。卸载时默认保留工作区。"
  ${Else}
    !insertmacro CreateOwnedLink "$UninstallLink" "uninstallShortcut" "${UNINST}"
    StrCpy $Desc "Windows 卸载项登记未完成（$RegStatus）。请打开安装目录中的「${UNINST}」。"
    ClearErrors
    ReadINIStr $2 "$INSTDIR\.qingsun-install" "install" "uninstallShortcut"
    GetFileTime "$UninstallLink" $0 $1
    ${IfNot} ${Errors}
    ${AndIf} $2 == "$0-$1"
      StrCpy $Desc "Windows 卸载项登记未完成（$RegStatus）。请从开始菜单选择「卸载${PRODUCT}」，或运行安装目录中的「${UNINST}」。"
    ${EndIf}
  ${EndIf}
  ; Only touch backup paths after this transaction successfully moved them.
  ${If} $AppRollback != ""
    Delete "$AppRollback"
  ${EndIf}
  ${If} $UninstallRollback != ""
    Delete "$UninstallRollback"
  ${EndIf}
  !insertmacro CreateOwnedLink "$StartLink" "shortcut" "${EXE}"
  Goto done
  undo:
    ${If} $UninstallRollback != ""
      Rename "$UninstallRollback" "$INSTDIR\${UNINST}"
    ${EndIf}
    Delete "$INSTDIR\${EXE}"
  restore:
    ${If} $AppRollback != ""
      Rename "$AppRollback" "$INSTDIR\${EXE}"
    ${EndIf}
  failed:
    Call ReleaseUpgradeGuards
    !ifdef TEST_BUILD
      FileOpen $0 "$EXEDIR\diag-${TEST_BUILD}.log" w
      FileWriteUTF16LE /BOM $0 "$INSTDIR | failed: $Reason | $InstallationId"
      FileClose $0
    !endif
    ${If} $Existing == ""
      Delete "$INSTDIR\.qingsun-install"
    ${EndIf}
    Delete "$INSTDIR\apiclient.new"
    Delete "$INSTDIR\uninstall.new"
    MessageBox MB_ICONSTOP "安装未完成。请关闭正在运行的青隼，并检查目录权限和可用空间。$\r$\n$INSTDIR$\r$\n$Reason" /SD IDOK
    SetErrorLevel 3
    Abort
  done:
    Call ReleaseUpgradeGuards
SectionEnd

Function un.VerifyInstallation
  StrCpy $0 "$INSTDIR"
  Call un.CheckPlainPath
  !insertmacro ReadInstallation
  ReadINIStr $0 "$INSTDIR\.qingsun-install" "install" "id"
  ReadINIStr $1 "$INSTDIR\.qingsun-install" "install" "owner"
  System::Call 'kernel32::GetFileAttributesW(w "$INSTDIR") i.r2'
  IntOp $2 $2 & 0x400
  ${If} $Existing == ""
  ${OrIf} $HasLink != 0
  ${OrIf} $3 != $INSTDIR
  ${OrIf} $4 != $LOCALAPPDATA
  ${OrIf} $InstallationId == ""
  ${OrIf} $InstallationId != $0
  ${OrIf} $1 != "${APP_ID}"
  ${OrIf} $2 != 0
  ${OrIf} $Existing != $INSTDIR
    MessageBox MB_ICONSTOP "安装位置与当前账户的安装记录不一致。未删除任何文件。" /SD IDOK
    SetErrorLevel 4
    Abort
  ${EndIf}
FunctionEnd

Function un.onInit
  !ifdef TEST_HIVE
    ; test.ps1 executes a private copy beside registration.hiv.
    !insertmacro TestHive "$EXEDIR"
  !endif
  !insertmacro InitPaths
  StrCpy $Keep 1
  StrCpy $Confirmed ""
  Call un.VerifyInstallation
  !ifdef TEST_BUILD
    ; Only the non-distributable test variant exercises the second branch silently.
    IfSilent 0 done
    ${GetParent} "$INSTDIR" $1
    StrCmp $1 "$EXEDIR" 0 done
    ${GetFileName} "$1" $2
    StrCmp $2 "QA ${TEST_BUILD}" 0 done
    IfFileExists "$INSTDIR\qa-confirm-${TEST_BUILD}" 0 done
      StrCpy $Keep 0
      StrCpy $Confirmed "$INSTDIR\workspace"
    done:
  !endif
FunctionEnd

Function un.DataPage
  !insertmacro MUI_HEADER_TEXT "卸载青隼" "请选择是否保留工作区数据"
  nsDialogs::Create 1018
  Pop $0
  ${If} $0 == error
    Abort
  ${EndIf}
  ${NSD_CreateLabel} 0 4u 100% 16u "卸载将移除程序和快捷方式。"
  Pop $0
  ${NSD_CreateCheckbox} 0 26u 100% 15u "保留工作区数据（推荐）"
  Pop $KeepBox
  ${NSD_Check} $KeepBox
  ${NSD_CreateLabel} 11u 48u 95% 26u "勾选后可在原目录重装并继续使用。取消勾选将永久删除接口、脚本、参数、场景、密钥、历史和导出文件。"
  Pop $0
  ${NSD_CreateLabel} 0 86u 100% 12u "工作区位置"
  Pop $0
  ${NSD_CreateLabel} 0 102u 100% 36u "$INSTDIR\workspace"
  Pop $0
  nsDialogs::Show
FunctionEnd

Function un.ConfirmData
  StrCpy $Confirmed ""
  ${NSD_GetState} $KeepBox $Keep
  ${If} $Keep == 0
    MessageBox MB_ICONEXCLAMATION|MB_YESNO|MB_DEFBUTTON2 "确定永久删除以下文件夹及全部内容吗？$\r$\n$\r$\n$INSTDIR\workspace$\r$\n$\r$\n包括你放入其中的其他文件。删除后无法撤销。" IDYES confirmed
    StrCpy $Keep 1
    Abort
    confirmed:
    StrCpy $Confirmed "$INSTDIR\workspace"
  ${EndIf}
FunctionEnd

; Scan without following junctions, mount points or symbolic links.
; Even when deletion was requested, keep the tree if it contains one.
Function un.Scan
  Exch $0
  Push $1
  Push $2
  Push $3
  System::Call 'kernel32::GetFileAttributesW(w r0) i.r3'
  IntOp $3 $3 & 0x400
  StrCmp $3 0 +2
  Goto invalid
  StrLen $3 $0
  IntCmp $3 245 invalid +1 invalid
  ClearErrors
  FindFirst $1 $2 "$0\*"
  IfErrors invalid
  loop:
    StrCmp $2 "" end
    StrCmp $2 "." next
    StrCmp $2 ".." next
    System::Call 'kernel32::GetFileAttributesW(w "$0\$2") i.r3'
    IntOp $3 $3 & 0x410
    StrCmp $3 0 next
    StrCmp $3 16 +2
    Goto invalidClose
    Push "$0\$2"
    Call un.Scan
    StrCmp $HasLink 1 end
  next:
    FindNext $1 $2
    Goto loop
  invalidClose:
    StrCpy $HasLink 1
  end:
    FindClose $1
    Goto done
  invalid:
    StrCpy $HasLink 1
  done:
  Pop $3
  Pop $2
  Pop $1
  Pop $0
FunctionEnd

Section "Uninstall"
  ; The wizard may have stayed open while another process replaced a folder.
  Call un.VerifyInstallation
  StrCpy $Verified 0
  StrCpy $Desc "工作区已保留。$\r$\n$INSTDIR\workspace$\r$\n$\r$\n下次安装到原目录可继续使用。"
  System::Call 'kernel32::GetFileAttributesW(w "$INSTDIR\workspace") i.r0'
  ${If} $0 == -1
    StrCpy $Keep 1
    StrCpy $Desc "已卸载程序。安装目录中未找到可访问的工作区。"
  ${ElseIf} $Keep == 0
    StrCmp $Confirmed "$INSTDIR\workspace" 0 unsafe
    ReadINIStr $0 "$INSTDIR\${OWNER_FILE}" "workspace" "owner"
    StrCmp $0 "${APP_ID}" 0 unsafe
    System::Call 'kernel32::GetFileAttributesW(w "$INSTDIR") i.r0'
    IntOp $0 $0 & 0x400
    StrCmp $0 0 +2
    Goto unsafe
    StrCpy $HasLink 0
    Push "$INSTDIR\workspace"
    Call un.Scan
    StrCmp $HasLink 0 +2
    Goto unsafe
    StrCpy $Verified 1
  ${EndIf}
  ${If} ${FileExists} "$INSTDIR\${EXE}"
    ClearErrors
    Delete "$INSTDIR\${EXE}"
    IfErrors busy
  ${EndIf}
  ; Keep the uninstall command, identity and data usable for retry if the
  ; key cannot be removed. RegDeleteKeyEx refuses unrelated child keys.
  ReadRegStr $0 HKCU "${REG_KEY}" "InstallationId"
  ReadRegStr $1 HKCU "${REG_KEY}" "InstallLocation"
  ${If} $0 == $InstallationId
  ${AndIf} $1 == $INSTDIR
    System::Call 'advapi32::RegDeleteKeyExW(p 0x80000001, w "${REG_KEY}", i 0x100, i 0) i.r0'
    ${If} $0 != 0
    ${AndIf} $0 != 2
      MessageBox MB_ICONEXCLAMATION "程序已移除，Windows 卸载项清理失败（$0）。工作区已保留。请检查登记权限或其他子项后重新运行「${UNINST}」。" /SD IDOK
      SetErrorLevel 9
      Abort
    ${EndIf}
  ${EndIf}
  ${If} $Verified == 1
    ClearErrors
    RMDir /r "$INSTDIR\workspace"
    StrCpy $Desc "程序和工作区数据已删除。"
    IfErrors 0 cleaned
    StrCpy $Desc "程序已卸载。部分工作区文件被占用或无法删除，请检查以下目录。$\r$\n$\r$\n$INSTDIR\workspace"
    MessageBox MB_ICONEXCLAMATION "$Desc" /SD IDOK
    SetErrorLevel 6
  ${EndIf}
  cleaned:
  !insertmacro RemoveOwnedLink "$StartLink" "shortcut"
  !insertmacro RemoveOwnedLink "$DesktopLink" "desktop"
  !insertmacro RemoveOwnedLink "$UninstallLink" "uninstallShortcut"
  Delete "$INSTDIR\${UNINST}"
  Delete "$INSTDIR\.qingsun-install"
  SetOutPath "$TEMP"
  RMDir "$INSTDIR"
  Goto done
  busy:
    MessageBox MB_ICONEXCLAMATION "无法移除程序。请退出青隼，再重新卸载。工作区已保留。" /SD IDOK
    SetErrorLevel 5
    Abort
  unsafe:
    MessageBox MB_ICONEXCLAMATION "无法确认工作区归属，或其中包含链接或过长路径。已停止卸载。请选择保留数据后重试。" /SD IDOK
    SetErrorLevel 7
    Abort
  done:
SectionEnd
