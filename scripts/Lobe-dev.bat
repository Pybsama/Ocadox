@echo off
setlocal
rem Lobe working on Lobe. Copy this file to your desktop and double-click it.
rem
rem Each time it: updates your copy of Lobe from GitHub, rebuilds the lobe
rem command and the desktop app, refreshes the Lobe-dev copy Lobe edits, and
rem opens the Lobe app on it.
rem
rem If your copy of Lobe isn't in D:\Documents\Lobe, change the next line.
set "LOBE=D:\Documents\Lobe"

title Lobe working on Lobe
if not exist "%LOBE%\Cargo.toml" (
    echo Lobe isn't at %LOBE%.
    echo Right-click this file, choose Edit, and change the LOBE line to where your copy is.
    pause
    exit /b 1
)
for %%I in ("%LOBE%\..") do set "DEV=%%~fI\Lobe-dev"

echo Updating %LOBE% from GitHub...
git -C "%LOBE%" pull -q
if errorlevel 1 echo Couldn't update: you may have changes there that aren't committed. Carrying on with what you have.

echo Building the lobe command (quick when nothing changed)...
pushd "%LOBE%"
cargo build --release -q -p lobe-cli
if errorlevel 1 (
    popd
    echo The build failed. The errors are above.
    pause
    exit /b 1
)
popd

powershell -NoProfile -ExecutionPolicy Bypass -File "%LOBE%\scripts\self-host.ps1" -Dev "%DEV%"
if errorlevel 1 (
    echo Setting up %DEV% failed. The message is above.
    pause
    exit /b 1
)

rem Build the desktop app. The first time takes several minutes; after that it's quick.
echo Building the Lobe desktop app (the first time takes several minutes)...
pushd "%LOBE%"
cargo build --release -q -p lobe-app --features tauri/custom-protocol
set "BUILT=%errorlevel%"
popd

set "APP="
if "%BUILT%"=="0" if exist "%LOBE%\target\release\lobe-app.exe" set "APP=%LOBE%\target\release\lobe-app.exe"
if not defined APP if exist "%LOCALAPPDATA%\Lobe\Lobe.exe" set "APP=%LOCALAPPDATA%\Lobe\Lobe.exe"
if not defined APP if exist "%ProgramFiles%\Lobe\Lobe.exe" set "APP=%ProgramFiles%\Lobe\Lobe.exe"
if defined APP (
    echo Opening the Lobe app on %DEV%
    start "" "%APP%" "--workspace=%DEV%" "--config=%DEV%\lobe.config.json"
    exit /b 0
)

rem No desktop app: run Lobe in the browser instead.
echo.
echo The desktop app didn't build. The errors are above. Lobe will run in your browser instead.
echo Ctrl+click the link below to open it. Close this window to stop Lobe.
echo.
cd /d "%DEV%"
"%LOBE%\target\release\lobe.exe" serve
pause
