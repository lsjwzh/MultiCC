@echo off
setlocal DisableDelayedExpansion
if defined MULTICC_GATEWAY_BIN goto override
if defined MULTICC_RUST_ADDON for %%I in ("%MULTICC_RUST_ADDON%") do if exist "%%~dpImulticc-gateway.exe" set "MULTICC_GATEWAY_BIN=%%~dpImulticc-gateway.exe"
if defined MULTICC_GATEWAY_BIN goto override

set "ARTIFACT_ROOT=%~dp0..\..\.."
if exist "%ARTIFACT_ROOT%\bin\multicc-gateway.exe" (
    set "MULTICC_GATEWAY_BIN=%ARTIFACT_ROOT%\bin\multicc-gateway.exe"
    goto override
)
set "ARTIFACT_TARGET=%CARGO_TARGET_DIR%"
if not defined ARTIFACT_TARGET set "ARTIFACT_TARGET=%ARTIFACT_ROOT%\native\target"
if exist "%ARTIFACT_TARGET%\release\multicc-gateway.exe" (
    set "MULTICC_GATEWAY_BIN=%ARTIFACT_TARGET%\release\multicc-gateway.exe"
    goto override
)
if exist "%ARTIFACT_TARGET%\debug\multicc-gateway.exe" (
    set "MULTICC_GATEWAY_BIN=%ARTIFACT_TARGET%\debug\multicc-gateway.exe"
    goto override
)
where multicc-gateway.exe >nul 2>nul
if errorlevel 1 (
    echo artifact: multicc-gateway.exe missing. Set MULTICC_GATEWAY_BIN to the gateway executable. 1>&2
    exit /b 127
)
set "MULTICC_GATEWAY_BIN=multicc-gateway.exe"

:override
"%MULTICC_GATEWAY_BIN%" artifact %*
exit /b %errorlevel%
