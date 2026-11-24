; Agent Relay's additions to Tauri's NSIS installer (docs/design/windows.md).
;
; The relay command ships as bin\relay.exe, a folder of its own, so the PATH entry that
; "Install the relay command" adds names no other program of the app. The app adds the
; folder to the user's PATH (HKCU\Environment); uninstalling takes it off again.

!macro NSIS_HOOK_PREINSTALL
  ; A relay.exe still running (relay serve, relay claude) cannot be overwritten, but it can be
  ; renamed: move it aside so the new one goes in, and remove the old file once it is free.
  Delete "$INSTDIR\bin\relay.exe.old"
  IfFileExists "$INSTDIR\bin\relay.exe" 0 +2
    Rename "$INSTDIR\bin\relay.exe" "$INSTDIR\bin\relay.exe.old"
!macroend

!macro NSIS_HOOK_POSTINSTALL
  Delete "$INSTDIR\bin\relay.exe.old"
!macroend

!macro NSIS_HOOK_PREUNINSTALL
  ${If} $UpdateMode <> 1
    ; Off the user's PATH, by the command itself (it edits only its own entry).
    IfFileExists "$INSTDIR\bin\relay.exe" 0 +2
      nsExec::Exec '"$INSTDIR\bin\relay.exe" windows-path remove'
  ${EndIf}
  ; Free relay.exe for removal if it still runs.
  Delete "$INSTDIR\bin\relay.exe.old"
  IfFileExists "$INSTDIR\bin\relay.exe" 0 +2
    Rename "$INSTDIR\bin\relay.exe" "$INSTDIR\bin\relay.exe.old"
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  Delete /REBOOTOK "$INSTDIR\bin\relay.exe.old"
  RMDir "$INSTDIR\bin"
  RMDir "$INSTDIR"
  ; "Delete the application data": the app's own folder too (its key, settings and logs).
  ${If} $DeleteAppDataCheckboxState = 1
  ${AndIf} $UpdateMode <> 1
    SetShellVarContext current
    RMDir /r "$APPDATA\Agent Relay"
  ${EndIf}
!macroend
