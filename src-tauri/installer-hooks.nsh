!macro NSIS_HOOK_PREINSTALL
  IfFileExists "$INSTDIR\mcbrowser-proxy.exe" 0 mcbrowser_proxy_preinstall_done

  DetailPrint "Stopping McBrowser proxy workers before replacing application files"
  nsExec::ExecToStack '"$SYSDIR\taskkill.exe" /F /T /IM "mcbrowser-proxy.exe"'
  Pop $0
  Pop $1
  Sleep 1000

  ; Removing the old sidecar first prevents NSIS from retaining a same-version
  ; or previously locked executable while updating the main application.
  Delete "$INSTDIR\mcbrowser-proxy.exe"

  mcbrowser_proxy_preinstall_done:
!macroend
