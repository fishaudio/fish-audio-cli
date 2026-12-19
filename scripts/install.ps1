#Requires -Version 5.1
<#
.SYNOPSIS
    Download, verify, and install the precompiled Fish Audio CLI (fishaudio.exe + fa.exe).
#>
[CmdletBinding()]
param(
    [string]$Version = "",
    [string]$Root = "",
    [string]$BaseUrl = "",
    [switch]$GitHubCli,
    [switch]$Uninstall,
    [switch]$NoPathUpdate
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

$DefaultBaseUrl = "https://github.com/fishaudio/fish-audio-cli/releases"
$DefaultGitHubApi = "https://api.github.com/repos/fishaudio/fish-audio-cli/releases/latest"

if ([string]::IsNullOrWhiteSpace($Root)) {
    if (-not [string]::IsNullOrWhiteSpace($env:FISHAUDIO_INSTALL_ROOT)) {
        $Root = $env:FISHAUDIO_INSTALL_ROOT
    } else {
        $Root = Join-Path $HOME ".local"
    }
}

if ([string]::IsNullOrWhiteSpace($BaseUrl)) {
    if (-not [string]::IsNullOrWhiteSpace($env:FISHAUDIO_RELEASE_BASE_URL)) {
        $BaseUrl = $env:FISHAUDIO_RELEASE_BASE_URL
    } else {
        $BaseUrl = $DefaultBaseUrl
    }
}
$BaseUrl = $BaseUrl.TrimEnd("/")

$BinDir = Join-Path $Root "bin"
$ProgramPath = Join-Path $BinDir "fishaudio.exe"
$AliasPath = Join-Path $BinDir "fa.exe"
$NoticeMarker = Join-Path $BinDir ".fishaudio-notify"

function Remove-NoticeMarker {
    $marker = Get-Item -LiteralPath $NoticeMarker -Force -ErrorAction SilentlyContinue
    if ($marker -is [System.IO.FileInfo] -and $marker.Length -eq 0 -and
        -not ($marker.Attributes -band [System.IO.FileAttributes]::ReparsePoint)) {
        Remove-Item -LiteralPath $NoticeMarker -Force
    }
}

function Normalize-Version {
    param([string]$Raw)
    $ver = $Raw.Trim()
    if ($ver.StartsWith("v")) {
        $ver = $ver.Substring(1)
    }
    if ($ver -notmatch '^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$' -or $ver.Contains("..")) {
        throw "Invalid semantic version: $Raw"
    }
    return $ver
}

function Test-ManagedAlias {
    if (-not (Test-Path -LiteralPath $AliasPath)) {
        return $false
    }
    if (-not (Test-Path -LiteralPath $ProgramPath)) {
        return $false
    }
    $hashAlias = (Get-FileHash -Algorithm SHA256 -LiteralPath $AliasPath).Hash
    $hashProgram = (Get-FileHash -Algorithm SHA256 -LiteralPath $ProgramPath).Hash
    return $hashAlias -eq $hashProgram
}

function Assert-NoForeignAlias {
    if ((Test-Path -LiteralPath $AliasPath) -and -not (Test-ManagedAlias)) {
        throw "$AliasPath already exists and belongs to another installation."
    }
}

if ($Uninstall) {
    Assert-NoForeignAlias
    Remove-NoticeMarker
    if (Test-Path -LiteralPath $AliasPath) {
        Remove-Item -LiteralPath $AliasPath -Force
    }
    if (Test-Path -LiteralPath $ProgramPath) {
        Remove-Item -LiteralPath $ProgramPath -Force
        Write-Host "Removed $ProgramPath"
    } else {
        Write-Host "fishaudio.exe is not installed at $ProgramPath"
    }
    exit 0
}

function Resolve-LatestVersion {
    if ($GitHubCli) {
        $tagName = gh release view --repo fishaudio/fish-audio-cli --json tagName --jq .tagName
        if ($LASTEXITCODE -ne 0) { throw "Could not read the latest release with gh." }
        return Normalize-Version $tagName
    }
    $headers = @{ "User-Agent" = "fish-audio-cli-installer" }
    if ($BaseUrl -eq $DefaultBaseUrl) {
        try {
            $resp = Invoke-RestMethod -Uri $DefaultGitHubApi -Headers $headers
            if ($resp.tag_name) {
                return Normalize-Version $resp.tag_name
            }
        } catch {
            throw "No published release found at $BaseUrl. Pass -Version or set FISHAUDIO_RELEASE_BASE_URL."
        }
        throw "GitHub release metadata did not contain tag_name."
    } else {
        $resp = Invoke-RestMethod -Uri "$BaseUrl/latest.json" -Headers $headers
        if ($resp.tag) {
            return Normalize-Version $resp.tag
        }
        if ($resp.version) {
            return Normalize-Version $resp.version
        }
        if ($resp.tag_name) {
            return Normalize-Version $resp.tag_name
        }
        throw "Could not determine latest version from $BaseUrl/latest.json."
    }
}

function Get-ReleaseAsset {
    param([string]$Name, [string]$Destination)
    if ($GitHubCli) {
        gh release download $Tag --repo fishaudio/fish-audio-cli --pattern $Name --output $Destination
        if ($LASTEXITCODE -ne 0) { throw "Failed to download $Name with gh." }
    } else {
        Invoke-WebRequest -Uri "$BaseUrl/download/$Tag/$Name" -Headers @{ "User-Agent" = "fish-audio-cli-installer" } -OutFile $Destination -UseBasicParsing
    }
}

function Parse-Sha256Sums {
    param([string]$Content)
    $map = @{}
    foreach ($line in ($Content -split "`r?`n")) {
        $trimmed = $line.Trim()
        if ([string]::IsNullOrWhiteSpace($trimmed) -or $trimmed.StartsWith("#")) {
            continue
        }
        if ($trimmed -match '^([0-9a-fA-F]{64})\s+\*?(.+)$') {
            $map[$Matches[2].Trim()] = $Matches[1].ToLowerInvariant()
        }
    }
    return $map
}

Assert-NoForeignAlias

$PinnedOrMirror = -not [string]::IsNullOrWhiteSpace($Version) -or $BaseUrl -ne $DefaultBaseUrl
$Fresh = -not (Test-Path -LiteralPath $ProgramPath) -and -not (Test-Path -LiteralPath $AliasPath)

if ([string]::IsNullOrWhiteSpace($Version)) {
    $Version = Resolve-LatestVersion
} else {
    $Version = Normalize-Version $Version
}

$Tag = "v$Version"
$TempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("fishaudio-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $TempDir | Out-Null

try {
    $SumsPath = Join-Path $TempDir "SHA256SUMS"
    Get-ReleaseAsset "SHA256SUMS" $SumsPath
    $Sums = Parse-Sha256Sums (Get-Content -LiteralPath $SumsPath -Raw)

    $Candidates = @(
        "fishaudio-$Tag-x86_64-pc-windows-msvc.zip",
        "fishaudio-$Tag-x86_64-pc-windows-gnu.zip"
    )
    $ArchiveName = $null
    $ExpectedSha = $null
    foreach ($candidate in $Candidates) {
        if ($Sums.ContainsKey($candidate)) {
            $ArchiveName = $candidate
            $ExpectedSha = $Sums[$candidate]
            break
        }
    }
    if (-not $ArchiveName) {
        throw "SHA256SUMS for $Tag does not contain a Windows x86_64 archive."
    }

    $ArchivePath = Join-Path $TempDir $ArchiveName
    Write-Host "Downloading $ArchiveName..."
    Get-ReleaseAsset $ArchiveName $ArchivePath

    $ActualSha = (Get-FileHash -Algorithm SHA256 -LiteralPath $ArchivePath).Hash.ToLowerInvariant()
    if ($ActualSha -ne $ExpectedSha) {
        throw "SHA-256 checksum mismatch for $ArchiveName (expected $ExpectedSha, got $ActualSha)."
    }

    $ExtractDir = Join-Path $TempDir "extract"
    Expand-Archive -LiteralPath $ArchivePath -DestinationPath $ExtractDir -Force
    $ExtractedExe = Get-ChildItem -Path $ExtractDir -Filter "fishaudio.exe" -Recurse | Select-Object -First 1
    if (-not $ExtractedExe) {
        throw "Archive $ArchiveName did not contain fishaudio.exe."
    }

    $VersionOutput = & $ExtractedExe.FullName --version
    if ($LASTEXITCODE -ne 0) {
        throw "Downloaded fishaudio.exe failed --version check."
    }

    New-Item -ItemType Directory -Path $BinDir -Force | Out-Null

    $BackupProgram = "$ProgramPath.old"
    $BackupAlias = "$AliasPath.old"
    Remove-Item -LiteralPath $BackupProgram -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $BackupAlias -Force -ErrorAction SilentlyContinue

    if (Test-Path -LiteralPath $ProgramPath) {
        Move-Item -LiteralPath $ProgramPath -Destination $BackupProgram -Force
    }
    Copy-Item -LiteralPath $ExtractedExe.FullName -Destination $ProgramPath -Force

    if (Test-Path -LiteralPath $AliasPath) {
        Move-Item -LiteralPath $AliasPath -Destination $BackupAlias -Force
    }
    try {
        New-Item -ItemType HardLink -Path $AliasPath -Target $ProgramPath | Out-Null
    } catch {
        Copy-Item -LiteralPath $ProgramPath -Destination $AliasPath -Force
    }

    Remove-Item -LiteralPath $BackupProgram -Force -ErrorAction SilentlyContinue
    Remove-Item -LiteralPath $BackupAlias -Force -ErrorAction SilentlyContinue

    if (-not $NoPathUpdate) {
        $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
        $Entries = @()
        if (-not [string]::IsNullOrWhiteSpace($UserPath)) {
            $Entries = $UserPath -split ";" | Where-Object { -not [string]::IsNullOrWhiteSpace($_) }
        }
        $AlreadyPresent = $Entries | Where-Object { $_.TrimEnd("\") -ieq $BinDir.TrimEnd("\") }
        if (-not $AlreadyPresent) {
            $NewPath = (@($BinDir) + $Entries) -join ";"
            [Environment]::SetEnvironmentVariable("Path", $NewPath, "User")
            Write-Host "Added $BinDir to your User PATH. Restart your terminal to pick up PATH changes."
        }
    }

    Write-Host "Installed $VersionOutput to $ProgramPath (alias: $AliasPath)"
    if ($PinnedOrMirror) {
        Remove-NoticeMarker
    } elseif ($Fresh -and -not (Test-Path -LiteralPath $NoticeMarker)) {
        try {
            [System.IO.File]::Open($NoticeMarker, [System.IO.FileMode]::CreateNew).Dispose()
            Write-Host "New installs check GitHub daily after interactive online commands. No automatic installs. To disable, run fa update policy off."
        } catch {
            Write-Warning "Update notices could not be enabled. Run fa update policy to inspect the setting."
        }
    }
} finally {
    Remove-Item -LiteralPath $TempDir -Recurse -Force -ErrorAction SilentlyContinue
}
