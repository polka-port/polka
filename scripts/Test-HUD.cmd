@echo off
setlocal
set "POLKA_HUD_NATIVE=1"
start "" /D "%~dp0." "%~dp0Polka.exe"
endlocal
