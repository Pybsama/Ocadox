# Sets up a second copy of Lobe for Lobe to work on.
#
#   powershell -ExecutionPolicy Bypass -File scripts\self-host.ps1
#   powershell -ExecutionPolicy Bypass -File scripts\self-host.ps1 -Dev D:\Documents\Lobe-dev
#
# Lobe edits the copy (D:\Documents\Lobe-dev by default), never the folder the
# running app was built from. When you're happy with its changes, pull them
# into your main copy: cd D:\Documents\Lobe; git pull ..\Lobe-dev main
param(
    [string]$Dev = (Join-Path (Split-Path (Split-Path $PSScriptRoot -Parent) -Parent) "Lobe-dev")
)
$ErrorActionPreference = "Stop"
$main = Split-Path $PSScriptRoot -Parent
$lobe = Join-Path $main "target\release\lobe.exe"

if (-not (Test-Path $lobe)) {
    Write-Host "Building lobe first (cargo build --release -p lobe-cli)..."
    Push-Location $main
    cargo build --release -p lobe-cli
    Pop-Location
}

if (-not (Test-Path (Join-Path $Dev ".git"))) {
    Write-Host "Making the copy Lobe will work on: $Dev"
    git clone -q $main $Dev
    # Pushes from the copy go to GitHub like your main copy's do.
    $origin = git -C $main remote get-url origin
    git -C $Dev remote set-url origin $origin
    git -C $Dev remote add main $main
} else {
    Write-Host "Updating the copy at $Dev"
    git -C $Dev pull -q $main main
}

Push-Location $Dev
try {
    if (-not (Test-Path "lobe.config.json")) {
        # Reuse the models you already set up, if your main copy has a config.
        $existing = Join-Path $main "lobe.config.json"
        if (Test-Path $existing) {
            Copy-Item $existing "lobe.config.json"
            Write-Host "Using the models from $existing"
        } else {
            & $lobe setup --yes
        }
    }
    # Fast checks: the full suite takes minutes, too slow after every attempt.
    $cfg = Get-Content "lobe.config.json" -Raw | ConvertFrom-Json
    $checker = [pscustomobject]@{ commands = @("cargo check -p lobe-core", "cargo test -p lobe-core --lib") }
    if ($cfg.PSObject.Properties.Name -contains "checker") {
        $cfg.checker | Add-Member -NotePropertyName commands -NotePropertyValue $checker.commands -Force
    } else {
        $cfg | Add-Member -NotePropertyName checker -NotePropertyValue $checker
    }
    # Write UTF-8 without a byte-order mark (Set-Content -Encoding utf8 adds one in Windows PowerShell).
    $json = $cfg | ConvertTo-Json -Depth 32
    [IO.File]::WriteAllText((Join-Path (Get-Location) "lobe.config.json"), $json, (New-Object Text.UTF8Encoding $false))

    # Ollama: flash attention and 8-bit context memory (half the memory per token,
    # which Lobe's model sizes assume), and models stay loaded between tasks.
    $want = [ordered]@{ OLLAMA_FLASH_ATTENTION = "1"; OLLAMA_KV_CACHE_TYPE = "q8_0"; OLLAMA_KEEP_ALIVE = "30m" }
    $changed = $false
    foreach ($k in $want.Keys) {
        if ([Environment]::GetEnvironmentVariable($k, "User") -ne $want[$k]) {
            [Environment]::SetEnvironmentVariable($k, $want[$k], "User")
            $changed = $true
        }
        # Programs started from here (Ollama, below) see them straight away.
        Set-Item "env:$k" $want[$k]
    }
    if ($changed) {
        Write-Host "Set Ollama to use flash attention and 8-bit context memory, so models fit with room to work."
        $running = Get-Process -Name "ollama app", "ollama" -ErrorAction SilentlyContinue
        if ($running) {
            Write-Host "Restarting Ollama so it uses them..."
            $running | Stop-Process -Force
            Start-Sleep -Seconds 2
            $app = Join-Path $env:LOCALAPPDATA "Programs\Ollama\ollama app.exe"
            if (Test-Path $app) { Start-Process $app } else { Write-Host "Start Ollama again so it uses the new settings." }
        }
    }

    Write-Host ""
    Write-Host "Ready. Lobe works on: $Dev"
    Write-Host "Checks after each attempt: cargo check -p lobe-core, cargo test -p lobe-core --lib"
    Write-Host ""
    Write-Host "Try a first task:"
    Write-Host "  cd $Dev"
    Write-Host "  $lobe run `"Add a --quiet flag to 'lobe agents' that prints only the agent names`""
    Write-Host "Or open the app on that folder: $lobe serve"
} finally {
    Pop-Location
}
