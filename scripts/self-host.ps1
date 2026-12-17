# Sets up a second copy of Ocadox for Ocadox to work on.
#
#   powershell -ExecutionPolicy Bypass -File scripts\self-host.ps1
#   powershell -ExecutionPolicy Bypass -File scripts\self-host.ps1 -Dev D:\Documents\Ocadox-dev
#
# Ocadox edits the copy (D:\Documents\Ocadox-dev by default), never the folder the
# running app was built from. When you're happy with its changes, pull them
# into your main copy: cd D:\Documents\Ocadox; git pull ..\Ocadox-dev main
param(
    [string]$Dev = (Join-Path (Split-Path (Split-Path $PSScriptRoot -Parent) -Parent) "Ocadox-dev")
)
$ErrorActionPreference = "Stop"
$main = Split-Path $PSScriptRoot -Parent
$ocadox = Join-Path $main "target\release\ocadox.exe"

if (-not (Test-Path $ocadox)) {
    Write-Host "Building ocadox first (cargo build --release -p ocadox-cli)..."
    Push-Location $main
    cargo build --release -p ocadox-cli
    Pop-Location
}

if (-not (Test-Path (Join-Path $Dev ".git"))) {
    Write-Host "Making the copy Ocadox will work on: $Dev"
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
    if (-not (Test-Path "ocadox.config.json")) {
        # Reuse the models you already set up, if your main copy has a config.
        $existing = Join-Path $main "ocadox.config.json"
        if (Test-Path $existing) {
            Copy-Item $existing "ocadox.config.json"
            Write-Host "Using the models from $existing"
        } else {
            & $ocadox setup --yes
        }
    }
    # Fast checks: the full suite takes minutes, too slow after every attempt.
    $cfg = Get-Content "ocadox.config.json" -Raw | ConvertFrom-Json
    $checker = [pscustomobject]@{ commands = @("cargo check -p ocadox-core", "cargo test -p ocadox-core --lib") }
    if ($cfg.PSObject.Properties.Name -contains "checker") {
        $cfg.checker | Add-Member -NotePropertyName commands -NotePropertyValue $checker.commands -Force
    } else {
        $cfg | Add-Member -NotePropertyName checker -NotePropertyValue $checker
    }
    # Write UTF-8 without a byte-order mark (Set-Content -Encoding utf8 adds one in Windows PowerShell).
    $json = $cfg | ConvertTo-Json -Depth 32
    [IO.File]::WriteAllText((Join-Path (Get-Location) "ocadox.config.json"), $json, (New-Object Text.UTF8Encoding $false))

    # Ollama: flash attention and 8-bit context memory (half the memory per token,
    # which Ocadox's model sizes assume), and models stay loaded between tasks.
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
    Write-Host "Ready. Ocadox works on: $Dev"
    Write-Host "Checks after each attempt: cargo check -p ocadox-core, cargo test -p ocadox-core --lib"
    Write-Host ""
    Write-Host "Try a first task:"
    Write-Host "  cd $Dev"
    Write-Host "  $ocadox run `"Add a --quiet flag to 'ocadox agents' that prints only the agent names`""
    Write-Host "Or open the app on that folder: $ocadox serve"
} finally {
    Pop-Location
}
