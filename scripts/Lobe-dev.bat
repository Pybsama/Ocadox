@echo off
setlocal
rem Lobe working on Lobe. Copy this file to your desktop and double-click it.
rem
rem Each time it: updates your copy of Lobe from GitHub, rebuilds the lobe
rem command, refreshes the Lobe-dev copy Lobe edits, and opens Lobe on it.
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

rem Open the desktop app on the dev copy if you have it built or installed.
set "APP="
if exist "%LOBE%\target\release\lobe-app.exe" set "APP=%LOBE%\target\release\lobe-app.exe"
if not defined APP if exist "%LOCALAPPDATA%\Lobe\Lobe.exe" set "APP=%LOCALAPPDATA%\Lobe\Lobe.exe"
if not defined APP if exist "%ProgramFiles%\Lobe\Lobe.exe" set "APP=%ProgramFiles%\Lobe\Lobe.exe"
if defined APP (
    echo Opening the Lobe app on %DEV%
    start "" "%APP%" "--workspace=%DEV%" "--config=%DEV%\lobe.config.json"
    exit /b 0
)

rem No desktop app: run Lobe in the browser instead.
echo.
echo No Lobe desktop app found, so Lobe will run in your browser.
echo Ctrl+click the link below to open it. Close this window to stop Lobe.
echo.
cd /d "%DEV%"
"%LOBE%\target\release\lobe.exe" serve
pause
