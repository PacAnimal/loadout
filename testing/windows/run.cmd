@echo off
rem Started by gui-smoke.ps1 (through launch.ps1) in the desktop user's session, from test-output\win-gui\.
rem Scratch APPDATA/LOCALAPPDATA keep the user's own settings out of it; agent.ps1 closes the window when
rem gui-smoke.ps1 asks. rc.txt appears only once loadout.exe has exited.
setlocal
cd /d "%~dp0"
set "LOADOUT_GUI_DUMP=%~dp0dump.txt"
set "LOADOUT_GUI_SHOT=%~dp0canvas.png"
rem the fallback run: gui-smoke.ps1 writes the frame count after which the GPU device is destroyed
if exist "%~dp0fail-gpu-after.txt" set /p LOADOUT_GUI_FAIL_GPU_AFTER=<"%~dp0fail-gpu-after.txt"
rem the cpu run: gui-smoke.ps1 writes the renderer to force
if exist "%~dp0renderer.txt" set /p LOADOUT_GUI_RENDERER=<"%~dp0renderer.txt"
set "APPDATA=%~dp0appdata\Roaming"
set "LOCALAPPDATA=%~dp0appdata\Local"
mkdir "%APPDATA%" "%LOCALAPPDATA%" 2>nul
start "" /b powershell.exe -NoProfile -NonInteractive -WindowStyle Hidden -ExecutionPolicy Bypass -File "%~dp0agent.ps1"
rem the settings and blur runs: gui-smoke.ps1 writes loadout's arguments; the blur runs want the pattern behind it
set "LOADOUT_ARGS="
if exist "%~dp0args.txt" set /p LOADOUT_ARGS=<"%~dp0args.txt"
if exist "%~dp0pattern.exe" (
  start "" "%~dp0pattern.exe"
  powershell.exe -NoProfile -NonInteractive -Command "$t = (Get-Date).AddSeconds(30); while (-not (Get-Process pattern -ErrorAction SilentlyContinue | Where-Object MainWindowHandle -ne 0)) { if ((Get-Date) -gt $t) { exit 1 }; Start-Sleep -Milliseconds 100 }"
)
"%~dp0loadout.exe" %LOADOUT_ARGS% 2>"%~dp0stderr.txt"
rem redirection first: `echo 0>file` would redirect handle 0 instead of writing 0
>"%~dp0rc.tmp" echo %ERRORLEVEL%
if exist "%~dp0pattern.exe" powershell.exe -NoProfile -NonInteractive -Command "Get-Process pattern -ErrorAction SilentlyContinue | Where-Object Path -eq '%~dp0pattern.exe' | Stop-Process -Force"
move /y "%~dp0rc.tmp" "%~dp0rc.txt" >nul
