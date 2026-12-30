; Shared WebView2 readiness check for the lightweight and offline packages.
!ifndef FUSION_WEBVIEW_INCLUDED
!define FUSION_WEBVIEW_INCLUDED

!ifndef FUSION_WEBVIEW_CHECKER
!define FUSION_WEBVIEW_CHECKER "$PLUGINSDIR\fusion-maintenance.exe"
!endif
!macro FusionCheckWebViewRuntime
  ; The no-database helper asks the actual WebView2 loader, not a potentially stale registry key.
  nsExec::ExecToStack /TIMEOUT=10000 '"${FUSION_WEBVIEW_CHECKER}" --check-webview-runtime'
  Pop $R0
  Pop $R1
!macroend

!macro FusionEnsureWebView2
  !insertmacro FusionCheckWebViewRuntime
  ${If} $R0 != 0
    InitPluginsDir
    ; Unique NSIS private directory, never a predictable shared TEMP executable.
    !if "${INSTALLWEBVIEW2MODE}" == "embedBootstrapper"
      !define FUSION_WEBVIEW_SETUP "MicrosoftEdgeWebview2Setup.exe"
      File "/oname=$PLUGINSDIR\${FUSION_WEBVIEW_SETUP}" "${WEBVIEW2BOOTSTRAPPERPATH}"
      DetailPrint "正在联网补齐 WebView2 运行环境（可能需要几分钟）…"
    !else if "${INSTALLWEBVIEW2MODE}" == "offlineInstaller"
      !define FUSION_WEBVIEW_SETUP "MicrosoftEdgeWebView2RuntimeInstaller.exe"
      File "/oname=$PLUGINSDIR\${FUSION_WEBVIEW_SETUP}" "${WEBVIEW2INSTALLERPATH}"
      DetailPrint "正在离线补齐 WebView2 运行环境（可能需要几分钟）…"
    !else
      !error "Unsupported Fusion WebView2 installation mode"
    !endif
    ClearErrors
    ExecWait '"$PLUGINSDIR\${FUSION_WEBVIEW_SETUP}" /silent /install' $1
    !undef FUSION_WEBVIEW_SETUP
    ${If} ${Errors}
      StrCpy $1 "无法启动安装程序"
      Goto fusion_webview_failed
    ${EndIf}
    ${If} $1 = 3010
      SetRebootFlag true
    ; Known WebView2 installer statuses still require the Loader check below.
    ${ElseIf} $1 == -2147219416
    ${OrIf} $1 == -2147219187
      DetailPrint "WebView2 返回可接受状态，正在重新检查可用性…"
    ${ElseIf} $1 != 0
      Goto fusion_webview_failed
    ${EndIf}
    !insertmacro FusionCheckWebViewRuntime
    ${If} $R0 != 0
      StrCpy $1 "安装后仍未检测到所需版本；若系统要求重启，请重启后重试"
      Goto fusion_webview_failed
    ${EndIf}
  ${Else}
    DetailPrint "已检测到可用的 WebView2，跳过依赖安装"
  ${EndIf}
  Goto fusion_webview_ready
  fusion_webview_failed:
    IfSilent +2
    !if "${INSTALLWEBVIEW2MODE}" == "embedBootstrapper"
      MessageBox MB_OK|MB_ICONSTOP "WebView2 运行环境未就绪（$1）。请确认已联网，或从微软安装 WebView2 Runtime 后重试。"
    !else
      MessageBox MB_OK|MB_ICONSTOP "WebView2 离线安装未完成（$1）。请处理依赖后重试。"
    !endif
    SetErrorLevel 3
    Abort
  fusion_webview_ready:
!macroend
!endif
