@echo off
setlocal
set "POLKA_HUD_NATIVE=1"
set "POLKA_SHADOW_KEEP=backed"
start "" /D "%~dp0." "%~dp0Polka.exe"
endlocal
