; 屏风安装包（系统设计「工程结构、依赖、构建发布 · 安装包」）。
; 用 scripts\package.ps1 生成，不要直接改版本号：它会传 VERSION、EXE、OUTFILE 进来。
; 装到当前用户目录，不要管理员权限；不签名。

Unicode true
ManifestDPIAware true
SetCompressor /SOLID lzma

!include "MUI2.nsh"
!include "FileFunc.nsh"
!include "LogicLib.nsh"

!ifndef VERSION
  !define VERSION "0.0.0"
!endif
!ifndef EXE
  !define EXE "..\target\release\pingfeng.exe"
!endif
!ifndef OUTFILE
  !define OUTFILE "..\target\dist\pingfeng-setup-${VERSION}.exe"
!endif

!define APPNAME "屏风"
!define UNINST_KEY "Software\Microsoft\Windows\CurrentVersion\Uninstall\Pingfeng"
!define RUN_KEY "Software\Microsoft\Windows\CurrentVersion\Run"

Name "${APPNAME}"
OutFile "${OUTFILE}"
InstallDir "$LOCALAPPDATA\Programs\Pingfeng"
InstallDirRegKey HKCU "${UNINST_KEY}" "InstallLocation"
RequestExecutionLevel user
BrandingText "${APPNAME} ${VERSION}"

VIProductVersion "${VERSION}.0"
VIAddVersionKey /LANG=2052 "ProductName" "${APPNAME}"
VIAddVersionKey /LANG=2052 "FileDescription" "${APPNAME} 安装程序"
VIAddVersionKey /LANG=2052 "FileVersion" "${VERSION}"
VIAddVersionKey /LANG=2052 "ProductVersion" "${VERSION}"
VIAddVersionKey /LANG=2052 "LegalCopyright" ""

!define MUI_ABORTWARNING
; 安装包和卸载程序也用屏风的图标（assets\pingfeng.ico，由 examples\make_icon.rs 生成）
!define MUI_ICON "..\assets\pingfeng.ico"
!define MUI_UNICON "..\assets\pingfeng.ico"
!define MUI_FINISHPAGE_RUN "$INSTDIR\pingfeng.exe"
!define MUI_FINISHPAGE_RUN_TEXT "运行屏风"

!insertmacro MUI_PAGE_WELCOME
!insertmacro MUI_PAGE_DIRECTORY
!insertmacro MUI_PAGE_INSTFILES
!insertmacro MUI_PAGE_FINISH

!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES

!insertmacro MUI_LANGUAGE "SimpChinese"

; 让正在运行的屏风退出：它会先把藏着的窗口和声音还回去。用安装包自带的这份 exe 发请求，
; 不管正在运行的屏风装在哪里都能让它退出。
Function QuitRunning
  InitPluginsDir
  File "/oname=$PLUGINSDIR\pingfeng.exe" "${EXE}"
  retry:
  ExecWait '"$PLUGINSDIR\pingfeng.exe" --quit' $0
  ${If} $0 == 2
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "屏风正以管理员身份运行，安装程序没法让它退出。请在任务栏右下角右键屏风图标，选「退出」，然后点「重试」。" IDRETRY retry
    Abort
  ${ElseIf} $0 != 0
    MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "屏风没能退出。请在任务栏右下角右键屏风图标，选「退出」，然后点「重试」。" IDRETRY retry
    Abort
  ${EndIf}
  Delete "$PLUGINSDIR\pingfeng.exe"
FunctionEnd

Section "屏风" SecMain
  SectionIn RO
  Call QuitRunning
  SetOutPath "$INSTDIR"
  File "/oname=pingfeng.exe" "${EXE}"
  WriteUninstaller "$INSTDIR\uninstall.exe"
  CreateShortCut "$SMPROGRAMS\${APPNAME}.lnk" "$INSTDIR\pingfeng.exe"

  WriteRegStr HKCU "${UNINST_KEY}" "DisplayName" "${APPNAME}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayVersion" "${VERSION}"
  WriteRegStr HKCU "${UNINST_KEY}" "DisplayIcon" "$INSTDIR\pingfeng.exe"
  WriteRegStr HKCU "${UNINST_KEY}" "InstallLocation" "$INSTDIR"
  WriteRegStr HKCU "${UNINST_KEY}" "UninstallString" '"$INSTDIR\uninstall.exe"'
  WriteRegStr HKCU "${UNINST_KEY}" "QuietUninstallString" '"$INSTDIR\uninstall.exe" /S'
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoModify" 1
  WriteRegDWORD HKCU "${UNINST_KEY}" "NoRepair" 1
  ${GetSize} "$INSTDIR" "/S=0K" $0 $1 $2
  IntFmt $0 "0x%08X" $0
  WriteRegDWORD HKCU "${UNINST_KEY}" "EstimatedSize" "$0"
SectionEnd

Section "Uninstall"
  ; 先退出（恢复全部），再按恢复日志把万一还藏着的窗口还回去
  ${If} ${FileExists} "$INSTDIR\pingfeng.exe"
    ExecWait '"$INSTDIR\pingfeng.exe" --quit'
    ExecWait '"$INSTDIR\pingfeng.exe" --recover'
  ${EndIf}
  DeleteRegValue HKCU "${RUN_KEY}" "Pingfeng"

  Delete "$SMPROGRAMS\${APPNAME}.lnk"
  Delete "$INSTDIR\pingfeng.exe"
  Delete "$INSTDIR\uninstall.exe"
  RMDir "$INSTDIR"
  DeleteRegKey HKCU "${UNINST_KEY}"

  ; 设置和日志默认保留；静默卸载不删
  IfSilent done
  MessageBox MB_YESNO|MB_ICONQUESTION|MB_DEFBUTTON2 "要不要把屏风的设置和日志也一起删掉？$\r$\n（$LOCALAPPDATA\Pingfeng）" IDNO done
  RMDir /r "$LOCALAPPDATA\Pingfeng"
  done:
SectionEnd
