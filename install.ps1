# Installs the `lobe` command on Windows.
#   irm https://raw.githubusercontent.com/kennethyork/Lobe/main/install.ps1 | iex
# Options: $env:LOBE_VERSION = "v0.3.0" to pin a version (or "nightly").
$ErrorActionPreference = "Stop"

$repo = "kennethyork/Lobe"
$dir = Join-Path $env:LOCALAPPDATA "Lobe\bin"
$asset = "lobe-x86_64-pc-windows-msvc.zip"
$base = if ($env:LOBE_VERSION) { "https://github.com/$repo/releases/download/$($env:LOBE_VERSION)" } else { "https://github.com/$repo/releases/latest/download" }

$tmp = Join-Path ([IO.Path]::GetTempPath()) ("lobe-" + [Guid]::NewGuid())
New-Item -ItemType Directory $tmp | Out-Null
try {
    Write-Host "Downloading $asset"
    try {
        Invoke-WebRequest "$base/$asset" -OutFile (Join-Path $tmp $asset) -UseBasicParsing
    } catch {
        if ($env:LOBE_VERSION) { throw }
        # No release yet: use the nightly, the newest build of main that passed every check.
        $base = "https://github.com/$repo/releases/download/nightly"
        Write-Host "There's no release yet, so this installs the nightly build."
        Invoke-WebRequest "$base/$asset" -OutFile (Join-Path $tmp $asset) -UseBasicParsing
    }
    Invoke-WebRequest "$base/SHA256SUMS" -OutFile (Join-Path $tmp "SHA256SUMS") -UseBasicParsing

    $line = Get-Content (Join-Path $tmp "SHA256SUMS") | Where-Object { $_ -match " $([regex]::Escape($asset))$" }
    $expected = if ($line) { ($line -split ' ')[0].ToLower() } else { "" }
    $actual = (Get-FileHash (Join-Path $tmp $asset) -Algorithm SHA256).Hash.ToLower()
    if (-not $expected -or $expected -ne $actual) { throw "The download doesn't match its checksum, so it wasn't installed." }

    Expand-Archive (Join-Path $tmp $asset) -DestinationPath $tmp -Force
    New-Item -ItemType Directory $dir -Force | Out-Null
    Copy-Item (Join-Path $tmp "lobe.exe") (Join-Path $dir "lobe.exe") -Force
    Write-Host "Installed lobe to $dir\lobe.exe"

    $userPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if (-not ($userPath -split ';' | Where-Object { $_ -eq $dir })) {
        [Environment]::SetEnvironmentVariable("Path", "$userPath;$dir", "User")
        Write-Host "Added $dir to your PATH. Open a new terminal to use it."
    }
    Write-Host "Next: cd into a project and run: lobe setup"
}
finally {
    Remove-Item $tmp -Recurse -Force -ErrorAction SilentlyContinue
}
