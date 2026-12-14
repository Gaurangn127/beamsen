Unicode true
RequestExecutionLevel user
ManifestDPIAware true
SetCompressor /SOLID lzma
!include "MUI2.nsh"
!include "x64.nsh"
!include "FileFunc.nsh"
!include "nsDialogs.nsh"

BrandingText "Beamsen"
Var WantCLI
Var WantDesktop
Var DirField
Var DesktopCheck
Var CLICheck
Var ExistingDir

!define ROOT "..\.."
!define ARP "Software\Microsoft\Windows\CurrentVersion\Uninstall\Beamsen"
Name "Beamsen"
OutFile "${ROOT}\target\dist\Beamsen-${VERSION}-windows-x64-setup.exe"
InstallDir "$LOCALAPPDATA\Programs\Beamsen"
VIProductVersion "${VERSION}.0"
VIAddVersionKey "ProductName" "Beamsen"
VIAddVersionKey "FileDescription" "Beamsen Setup"
VIAddVersionKey "FileVersion" "${VERSION}"
VIAddVersionKey "LegalCopyright" "Beamsen contributors"

!define MUI_BGCOLOR "F4F2EC"
!define MUI_TEXTCOLOR "1C1D20"
!define MUI_HEADERIMAGE
!define MUI_HEADERIMAGE_RIGHT
!define MUI_HEADERIMAGE_BITMAP "${ROOT}\target\header.bmp"
!define MUI_HEADERIMAGE_UNBITMAP "${ROOT}\target\header.bmp"
!define MUI_ICON "${ROOT}\assets\beamsen.ico"
!define MUI_UNICON "${ROOT}\assets\beamsen.ico"
!define MUI_WELCOMEFINISHPAGE_BITMAP "${ROOT}\target\welcome.bmp"
!define MUI_WELCOMEPAGE_TITLE "Install Beamsen ${VERSION}"
!define MUI_WELCOMEPAGE_TEXT "Stream windows and displays to your phone over your local network.$\r$\n$\r$\nSetup installs Beamsen for your account and adds it to Start.$\r$\n$\r$\nIf you are updating, close Beamsen first. Your presets and certificates will be kept."
!insertmacro MUI_PAGE_WELCOME
Page custom OptionsPage OptionsLeave
!insertmacro MUI_PAGE_INSTFILES
!define MUI_FINISHPAGE_RUN "$INSTDIR\beamsen.exe"
!define MUI_FINISHPAGE_RUN_PARAMETERS "gui"
!define MUI_FINISHPAGE_TITLE "Beamsen is ready"
!define MUI_FINISHPAGE_TEXT "Open Beamsen from Start. Choose a window or display, then scan the stream QR code on your phone."
!insertmacro MUI_PAGE_FINISH
!insertmacro MUI_UNPAGE_CONFIRM
!insertmacro MUI_UNPAGE_INSTFILES
!insertmacro MUI_LANGUAGE "English"

!include "path.nsh"

Function .onInit
    ${IfNot} ${RunningX64}
        MessageBox MB_ICONSTOP "Beamsen requires 64-bit Windows." /SD IDOK
        Abort
    ${EndIf}
    SetRegView 64
    ReadRegStr $ExistingDir HKCU "${ARP}" "InstallLocation"
    ${If} $ExistingDir != ""
        StrCpy $INSTDIR $ExistingDir
    ${EndIf}
    ReadRegDWORD $WantDesktop HKCU "${ARP}" "DesktopShortcut"
    ReadRegDWORD $WantCLI HKCU "${ARP}" "AddedToPath"
    ${GetParameters} $0
    ClearErrors
    ${GetOptions} $0 "/CLI" $1
    IfErrors +2
        StrCpy $WantCLI 1
    ClearErrors
    ${GetOptions} $0 "/DESKTOP" $1
    IfErrors +2
        StrCpy $WantDesktop 1
FunctionEnd

Function OptionsPage
    !insertmacro MUI_HEADER_TEXT "Installation options" "Choose where to install Beamsen and how to launch it."
    nsDialogs::Create 1018
    Pop $0
    ${If} $0 == error
        Abort
    ${EndIf}
    ${NSD_CreateLabel} 0 4u 100% 12u "Installation folder"
    Pop $0
    ${NSD_CreateText} 0 19u 76% 14u "$INSTDIR"
    Pop $DirField
    SendMessage $DirField ${EM_SETREADONLY} 1 0
    ${NSD_CreateBrowseButton} 78% 18u 22% 16u "Browse..."
    Pop $0
    ${NSD_OnClick} $0 BrowseFolder
    ${If} $ExistingDir != ""
        EnableWindow $0 0
        ${NSD_CreateLabel} 0 38u 100% 14u "Setup will update your existing installation."
        Pop $0
    ${EndIf}
    ${NSD_CreateCheckBox} 0 59u 100% 14u "Create a desktop shortcut"
    Pop $DesktopCheck
    ${NSD_SetState} $DesktopCheck $WantDesktop
    ${NSD_CreateCheckBox} 0 82u 100% 14u "Add Beamsen to my PATH"
    Pop $CLICheck
    ${NSD_SetState} $CLICheck $WantCLI
    ${NSD_CreateLabel} 11u 98u 94% 24u "Run beamsen from a new PowerShell or Command Prompt window."
    Pop $0
    nsDialogs::Show
FunctionEnd

Function BrowseFolder
    Pop $0
    nsDialogs::SelectFolderDialog "Choose a folder for Beamsen" "$INSTDIR"
    Pop $0
    StrCmp $0 error done
    ${GetFileName} "$0" $1
    ${If} $1 != "Beamsen"
        StrCpy $0 "$0\Beamsen"
    ${EndIf}
    ${NSD_SetText} $DirField "$0"
    done:
FunctionEnd

Function OptionsLeave
    ${NSD_GetText} $DirField $INSTDIR
    ${NSD_GetState} $DesktopCheck $WantDesktop
    ${NSD_GetState} $CLICheck $WantCLI
    ${StrLoc} $0 "$INSTDIR" ";" ">"
    ${If} $WantCLI = 1
    ${AndIf} $0 != ""
        MessageBox MB_ICONEXCLAMATION "Choose a folder without a semicolon to add Beamsen to PATH."
        Abort
    ${EndIf}
FunctionEnd

Section "Beamsen"
    SetOutPath "$INSTDIR"
    ; Replace in one same-volume operation, including older PowerShell installs.
    File /oname=beamsen.new "${ROOT}\target\release\beamsen.exe"
    retry:
        System::Call 'kernel32::MoveFileExW(w "$INSTDIR\beamsen.new", w "$INSTDIR\beamsen.exe", i 1) i.r0'
        StrCmp $0 0 0 installed
        MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Close Beamsen and click Retry to update it." /SD IDCANCEL IDRETRY retry
        Delete "$INSTDIR\beamsen.new"
        Abort
    installed:
    File /oname=LICENSE.txt "${ROOT}\LICENSE"
    ReadRegDWORD $0 HKCU "${ARP}" "DesktopShortcut"
    ClearErrors
    WriteUninstaller "$INSTDIR\Uninstall.exe"
    CreateShortcut "$SMPROGRAMS\Beamsen.lnk" "$INSTDIR\beamsen.exe" "gui"
    ${If} $WantDesktop = 1
        CreateShortcut "$DESKTOP\Beamsen.lnk" "$INSTDIR\beamsen.exe" "gui"
        WriteRegDWORD HKCU "${ARP}" "DesktopShortcut" 1
    ${ElseIf} $0 = 1
        Delete "$DESKTOP\Beamsen.lnk"
        DeleteRegValue HKCU "${ARP}" "DesktopShortcut"
    ${EndIf}
    WriteRegStr HKCU "${ARP}" "DisplayName" "Beamsen"
    WriteRegStr HKCU "${ARP}" "DisplayVersion" "${VERSION}"
    WriteRegStr HKCU "${ARP}" "Publisher" "Beamsen contributors"
    WriteRegStr HKCU "${ARP}" "DisplayIcon" "$INSTDIR\beamsen.exe,0"
    WriteRegStr HKCU "${ARP}" "InstallLocation" "$INSTDIR"
    WriteRegStr HKCU "${ARP}" "UninstallString" '"$INSTDIR\Uninstall.exe"'
    WriteRegStr HKCU "${ARP}" "QuietUninstallString" '"$INSTDIR\Uninstall.exe" /S'
    WriteRegDWORD HKCU "${ARP}" "NoModify" 1
    WriteRegDWORD HKCU "${ARP}" "NoRepair" 1
    ${If} ${Errors}
        Abort "Could not complete the shortcuts or uninstall registration. Run Setup again to repair Beamsen."
    ${EndIf}
    Call UpdatePath
SectionEnd

Section "Uninstall"
    SetRegView 64
    retry:
        ClearErrors
        Delete "$INSTDIR\beamsen.exe"
        IfErrors 0 removed
        MessageBox MB_RETRYCANCEL|MB_ICONEXCLAMATION "Close Beamsen and click Retry to uninstall it." /SD IDCANCEL IDRETRY retry
        Abort
    removed:
    StrCpy $WantCLI 0
    Call un.UpdatePath
    ReadRegDWORD $0 HKCU "${ARP}" "DesktopShortcut"
    ${If} $0 = 1
        Delete "$DESKTOP\Beamsen.lnk"
    ${EndIf}
    Delete "$SMPROGRAMS\Beamsen.lnk"
    DeleteRegKey HKCU "${ARP}"
    Delete "$INSTDIR\LICENSE.txt"
    Delete "$INSTDIR\Uninstall.exe"
    RMDir "$INSTDIR"
SectionEnd
