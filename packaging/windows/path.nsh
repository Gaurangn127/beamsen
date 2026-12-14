; Edit the per-user PATH only when requested. Track ownership so uninstall
; leaves a matching entry that predates Beamsen alone.
!include "StrFunc.nsh"
${StrLoc}
${UnStrLoc}

!macro PathFunction prefix find
Function ${prefix}UpdatePath
    ReadRegDWORD $5 HKCU "${ARP}" "AddedToPath"
    ${If} $WantCLI != 1
    ${AndIf} $5 != 1
        Return
    ${EndIf}

    ; Read unexpanded variables, preserving the value type. RegGetValueW
    ; reports an oversized value instead of silently truncating a long PATH.
    IntOp $0 ${NSIS_MAX_STRLEN} * 2
    System::Call 'advapi32::RegGetValueW(p 0x80000001, w "Environment", w "Path", i 0x10000006, *i .r4, w .r1, *i r0) i.r0'
    ${If} $0 = 2
        StrCpy $1 ""
        StrCpy $4 2
    ${ElseIf} $0 != 0
        Goto pathError
    ${EndIf}
    StrLen $2 $1
    IntOp $2 $2 + 2
    IntCmp $2 ${NSIS_MAX_STRLEN} pathError 0 pathError
    ${${find}} $3 ";$1;" ";$INSTDIR;" ">"
    ${If} $WantCLI = 1
        StrCmp $3 "" 0 done
        StrLen $0 $INSTDIR
        IntOp $2 $2 + $0
        IntCmp $2 ${NSIS_MAX_STRLEN} pathError 0 pathError
        ${If} $1 == ""
            StrCpy $1 "$INSTDIR"
        ${Else}
            StrCpy $1 "$1;$INSTDIR"
        ${EndIf}
    ${Else}
        StrCmp $3 "" done
        StrLen $2 $INSTDIR
        IntOp $2 $2 + $3
        StrCpy $0 $1 "" $2
        ${If} $3 = 0
            StrCpy $1 $0 "" 1
        ${Else}
            IntOp $3 $3 - 1
            StrCpy $1 $1 $3
            StrCpy $1 "$1$0"
        ${EndIf}
    ${EndIf}

    ClearErrors
    ${If} $4 = 1
        WriteRegStr HKCU "Environment" "Path" "$1"
    ${Else}
        WriteRegExpandStr HKCU "Environment" "Path" "$1"
    ${EndIf}
    IfErrors pathError
    WriteRegDWORD HKCU "${ARP}" "AddedToPath" $WantCLI
    SendMessage ${HWND_BROADCAST} ${WM_SETTINGCHANGE} 0 "STR:Environment" /TIMEOUT=3000
    Return
    pathError:
        MessageBox MB_ICONEXCLAMATION "Windows could not update your user PATH. You can edit it in Environment Variables." /SD IDOK
    done:
FunctionEnd
!macroend

!insertmacro PathFunction "" "StrLoc"
!insertmacro PathFunction "un." "UnStrLoc"
