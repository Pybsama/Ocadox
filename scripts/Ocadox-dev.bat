@echo off
setlocal
rem Ocadox working on Ocadox. Copy this file to your desktop and double-click it.
rem
rem Each time it: updates your copy of Ocadox from GitHub, rebuilds the ocadox
rem command and the desktop app, refreshes the Ocadox-dev copy Ocadox edits, and
rem opens the Ocadox app on it.
rem
rem If your copy of Ocadox isn't in D:\Documents\Ocadox, change the next line.
set "OCADOX=D:\Documents\Ocadox"

title Ocadox working on Ocadox
if not exist "%OCADOX%\Cargo.toml" (
    echo Ocadox isn't at %OCADOX%.
    echo Right-click this file, choose Edit, and change the OCADOX line to where your copy is.
    pause
    exit /b 1
)
for %%I in ("%OCADOX%\..") do set "DEV=%%~fI\Ocadox-dev"

echo Updating %OCADOX% from GitHub...
git -C "%OCADOX%" pull -q
if errorlevel 1 echo Couldn't update: you may have changes there that aren't committed. Carrying on with what you have.

echo Building the ocadox command (quick when nothing changed)...
pushd "%OCADOX%"
cargo build --release -q -p ocadox-cli
if errorlevel 1 (
    popd
    echo The build failed. The errors are above.
    pause
    exit /b 1
)
popd

powershell -NoProfile -ExecutionPolicy Bypass -File "%OCADOX%\scripts\self-host.ps1" -Dev "%DEV%"
if errorlevel 1 (
    echo Setting up %DEV% failed. The message is above.
    pause
    exit /b 1
)

rem Build the desktop app. The first time takes several minutes; after that it's quick.
echo Building the Ocadox desktop app (the first time takes several minutes)...
pushd "%OCADOX%"
cargo build --release -q -p ocadox-app --features tauri/custom-protocol
set "BUILT=%errorlevel%"
popd

set "APP="
if "%BUILT%"=="0" if exist "%OCADOX%\target\release\ocadox-app.exe" set "APP=%OCADOX%\target\release\ocadox-app.exe"
if not defined APP if exist "%LOCALAPPDATA%\Ocadox\Ocadox.exe" set "APP=%LOCALAPPDATA%\Ocadox\Ocadox.exe"
if not defined APP if exist "%ProgramFiles%\Ocadox\Ocadox.exe" set "APP=%ProgramFiles%\Ocadox\Ocadox.exe"
if defined APP (
    echo Opening the Ocadox app on %DEV%
    start "" "%APP%" "--workspace=%DEV%" "--config=%DEV%\ocadox.config.json"
    exit /b 0
)

rem No desktop app: run Ocadox in the browser instead.
echo.
echo The desktop app didn't build. The errors are above. Ocadox will run in your browser instead.
echo Ctrl+click the link below to open it. Close this window to stop Ocadox.
echo.
cd /d "%DEV%"
"%OCADOX%\target\release\ocadox.exe" serve
pause
