; During /P /UPDATE the stock Tauri CheckIfAppIsRunning can force-close
; every process using the app executable, including independent CLI helpers.
; A first install or a regular manual reinstall uses the normal wizard.
!macro NSIS_HOOK_PREINSTALL
  Var /GLOBAL ForegroundLock
  Var /GLOBAL SavedPassiveMode
  ${If} $UpdateMode = 1
    ; The app exits just after ShellExecuteW. Take over its exclusive lock
    ; (OPEN_EXISTING, no sharing, FILE_FLAG_OPEN_REPARSE_POINT). Never
    ; create a fallback directory or proceed on failure.
    StrCpy $4 50
    wait_for_exit:
      System::Call 'kernel32::CreateFileW(w "$LOCALAPPDATA\${BUNDLEID}\local-v1\terminal-update.lock", i 0xC0000000, i 0, p 0, i 3, i 0x00200000, p 0) p .r0'
      ${If} $0 = -1
      ${OrIf} $0 = 0
        IntOp $4 $4 - 1
        ${If} $4 = 0
          Goto stop_update
        ${EndIf}
        Sleep 100
        Goto wait_for_exit
      ${EndIf}
    StrCpy $ForegroundLock $0

    ; Also catch a legacy process that does not participate in the lock.
    !insertmacro RestartManager_StartSession $RestartManagerSession
    ${If} $RestartManagerSession == ""
      Goto stop_update
    ${EndIf}
    !insertmacro RestartManager_RegisterFile $RestartManagerSession "$INSTDIR\${MAINBINARYNAME}.exe"
    ${If} $0 = 0
      System::Call 'RSTRTMGR::RmGetList(i $RestartManagerSession, *i .r1, *i 0 .r2, p 0, *i .r3) i .r0'
    ${EndIf}
    !insertmacro RestartManager_EndSession $RestartManagerSession
    ${If} $0 != 0
      stop_update:
      nsis_tauri_utils::StrReplace "$(appRunning)" "{{product_name}}" "${PRODUCTNAME}"
      Pop $AppRunningMessage
      Abort $AppRunningMessage
    ${EndIf}

    ; Any process starting between the checks must still get the stock
    ; interactive close prompt. Never give passive consent to termination.
    StrCpy $SavedPassiveMode $PassiveMode
    StrCpy $PassiveMode 0
  ${EndIf}
!macroend

!macro NSIS_HOOK_POSTINSTALL
  ${If} $UpdateMode = 1
    StrCpy $PassiveMode $SavedPassiveMode
    ; Tauri skipped the passive shortcut step while the prompt was enabled.
    ${If} $PassiveMode = 1
    ${AndIfNot} ${Silent}
      Call CreateOrUpdateDesktopShortcut
    ${EndIf}
    System::Call 'kernel32::CloseHandle(p $ForegroundLock)'
  ${EndIf}
!macroend
