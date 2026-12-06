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

!macro NSIS_HOOK_POSTINSTALL
  ; WebView2's sandboxed processes need to read the app-local runtime on Windows 10.
  nsExec::ExecToStack '"$SYSDIR\icacls.exe" "$INSTDIR\runtime\WebView2" /grant "*S-1-15-2-1:(OI)(CI)(RX)" "*S-1-15-2-2:(OI)(CI)(RX)"'
  Pop $0
  Pop $1
  ${If} $0 != 0
    Abort "Could not grant WebView2 read access to its application files."
  ${EndIf}
!macroend
