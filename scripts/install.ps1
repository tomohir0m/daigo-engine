# Installs a prebuilt DaigoEngine bundle (daigo + clingo + z3) for Windows x64.
# Usage:
#   irm https://raw.githubusercontent.com/tomohir0m/daigo-engine/main/scripts/install.ps1 | iex
# Optional environment variables:
#   DAIGO_VERSION      Release tag to install (default: latest)
#   DAIGO_INSTALL_DIR  Installation directory (default: %LOCALAPPDATA%\daigo\bin)

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

$Repo = 'tomohir0m/daigo-engine'
$Target = 'x86_64-pc-windows-msvc'
$InstallDir = if ($env:DAIGO_INSTALL_DIR) { $env:DAIGO_INSTALL_DIR } else { Join-Path $env:LOCALAPPDATA 'daigo\bin' }

if ($env:DAIGO_VERSION) {
    $Tag = $env:DAIGO_VERSION
} else {
    $Release = Invoke-RestMethod -Headers @{ 'User-Agent' = 'daigo-installer' } "https://api.github.com/repos/$Repo/releases/latest"
    $Tag = $Release.tag_name
    if (-not $Tag) {
        throw 'Could not determine latest release tag from GitHub.'
    }
}

$Asset = "daigo-$Tag-$Target.zip"
$BaseUrl = "https://github.com/$Repo/releases/download/$Tag"
$TmpDir = Join-Path ([System.IO.Path]::GetTempPath()) ("daigo-install-" + [System.Guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null

try {
    $ArchivePath = Join-Path $TmpDir $Asset
    $SumsPath = Join-Path $TmpDir 'SHA256SUMS.txt'

    Write-Host "Downloading $Asset..."
    Invoke-WebRequest -UseBasicParsing -Uri "$BaseUrl/$Asset" -OutFile $ArchivePath
    Invoke-WebRequest -UseBasicParsing -Uri "$BaseUrl/SHA256SUMS.txt" -OutFile $SumsPath

    $Expected = $null
    foreach ($Line in Get-Content $SumsPath) {
        if ($Line -match '^\s*([0-9a-fA-F]{64})\s+\*?(.+?)\s*$') {
            if ($Matches[2] -eq $Asset) {
                $Expected = $Matches[1].ToLowerInvariant()
                break
            }
        }
    }
    if (-not $Expected) {
        throw "$Asset not listed in SHA256SUMS.txt."
    }

    $Actual = (Get-FileHash -Algorithm SHA256 -Path $ArchivePath).Hash.ToLowerInvariant()
    if ($Actual -ne $Expected) {
        throw "Checksum mismatch for $Asset (expected $Expected, got $Actual)."
    }

    $ExtractDir = Join-Path $TmpDir 'extract'
    Expand-Archive -Path $ArchivePath -DestinationPath $ExtractDir -Force
    $Root = Join-Path $ExtractDir "daigo-$Tag-$Target"
    if (-not (Test-Path (Join-Path $Root 'daigo.exe'))) {
        throw 'Unexpected archive layout.'
    }

    if (Test-Path $InstallDir) {
        Remove-Item -Recurse -Force $InstallDir
    }
    New-Item -ItemType Directory -Force -Path $InstallDir | Out-Null
    Copy-Item -Recurse -Force (Join-Path $Root '*') $InstallDir

    $UserPath = [Environment]::GetEnvironmentVariable('Path', 'User')
    $Entries = @()
    if ($UserPath) {
        $Entries = $UserPath.Split(';') | Where-Object { $_ -ne '' }
    }
    $Normalized = $InstallDir.TrimEnd('\')
    if (-not ($Entries | Where-Object { $_.TrimEnd('\') -ieq $Normalized })) {
        $NewUserPath = if ($UserPath) { "$UserPath;$InstallDir" } else { $InstallDir }
        [Environment]::SetEnvironmentVariable('Path', $NewUserPath, 'User')
        $PathAdded = $true
    } else {
        $PathAdded = $false
    }

    if (-not (($env:PATH -split ';') | Where-Object { $_.TrimEnd('\') -ieq $Normalized })) {
        $env:PATH = "$InstallDir;$env:PATH"
    }

    $Ver = & (Join-Path $InstallDir 'daigo.exe') --version
    Write-Host "Installed: $Ver"
    Write-Host "Directory: $InstallDir (daigo.exe, clingo.exe, z3.exe)"
    if ($PathAdded) {
        Write-Host 'Added to user PATH. Open a new terminal if another shell does not see daigo yet.'
    }
} finally {
    if (Test-Path $TmpDir) {
        Remove-Item -Recurse -Force $TmpDir
    }
}
