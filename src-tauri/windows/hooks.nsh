; 装完后放行 Windows 防火墙（会请求一次管理员确认），第一次打开就不会再弹防火墙窗口。
; 用户点「否」也能用：软件的「开始之前」里有同样的「允许」按钮。
!macro NSIS_HOOK_POSTINSTALL
  nsExec::Exec '"$INSTDIR\ultralinking.exe" firewall setup'
  Pop $0
!macroend

; 卸载时去掉开机自动运行（程序里默认打开的那一项）
!macro NSIS_HOOK_POSTUNINSTALL
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "UltraLinking Multi PC"
!macroend
