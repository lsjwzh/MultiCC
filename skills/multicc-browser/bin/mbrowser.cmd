@echo off
setlocal DisableDelayedExpansion
if defined MULTICC_GATEWAY_BIN goto override
if defined MULTICC_RUST_ADDON for %%I in ("%MULTICC_RUST_ADDON%") do if exist "%%~dpImulticc-gateway.exe" set "MULTICC_GATEWAY_BIN=%%~dpImulticc-gateway.exe"
if defined MULTICC_GATEWAY_BIN goto override

set "MBROWSER_ROOT=%~dp0..\..\.."
if exist "%MBROWSER_ROOT%\bin\multicc-gateway.exe" (
    set "MULTICC_GATEWAY_BIN=%MBROWSER_ROOT%\bin\multicc-gateway.exe"
    goto override
)
set "MBROWSER_TARGET=%CARGO_TARGET_DIR%"
if not defined MBROWSER_TARGET set "MBROWSER_TARGET=%MBROWSER_ROOT%\native\target"
if exist "%MBROWSER_TARGET%\release\multicc-gateway.exe" (
    set "MULTICC_GATEWAY_BIN=%MBROWSER_TARGET%\release\multicc-gateway.exe"
    goto override
)
if exist "%MBROWSER_TARGET%\debug\multicc-gateway.exe" (
    set "MULTICC_GATEWAY_BIN=%MBROWSER_TARGET%\debug\multicc-gateway.exe"
    goto override
)
where multicc-gateway.exe >nul 2>nul
if errorlevel 1 (
    echo mbrowser: multicc-gateway.exe missing. Set MULTICC_GATEWAY_BIN to the gateway executable. 1>&2
    exit /b 127
)
set "MULTICC_GATEWAY_BIN=multicc-gateway.exe"

:override
"%MULTICC_GATEWAY_BIN%" mbrowser %*
exit /b %errorlevel%
