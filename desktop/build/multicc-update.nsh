# Wait for Electron to finish draining its gateway before electron-builder's
# CHECK_APP_RUNNING can force-close processes or replace locked files.
!macro customInit
  Push $0
  Push $1
  Push $2
  ${GetParameters} $0
  ${GetOptions} $0 "--multicc-wait-pid=" $1
  ${IfNot} ${Errors}
    # SYNCHRONIZE only. If the parent has exited already there is no handle.
    System::Call 'kernel32::OpenProcess(i 0x00100000, i 0, i r1) p.r2'
    ${If} $2 != 0
      System::Call 'kernel32::WaitForSingleObject(p r2, i 60000) i.r0'
      System::Call 'kernel32::CloseHandle(p r2)'
      ${If} $0 != 0
        SetErrorLevel 1
        Quit
      ${EndIf}
    ${EndIf}
  ${EndIf}
  ClearErrors
  Pop $2
  Pop $1
  Pop $0
!macroend
