#Requires -Version 5.1
<#
.SYNOPSIS
    Official Windows user-level installer for ROrchestrator (RO.exe and rorch.exe).
.DESCRIPTION
    Downloads the latest stable ROrchestrator release from GitHub, verifies its
    SHA-256 checksum against SHA256SUMS, extracts RO.exe and rorch.exe, installs
    them under %LOCALAPPDATA%\Programs\ROrchestrator\bin by default, and adds
    that directory to the current user's PATH (no Administrator required).
.PARAMETER Version
    Specific release tag to install (e.g. "v0.7.0"). Defaults to the latest stable release.
.PARAMETER InstallDir
    Destination directory for RO.exe and rorch.exe.
    Defaults to "$env:LOCALAPPDATA\Programs\ROrchestrator\bin".
.PARAMETER Repo
    GitHub repository in owner/name format. Defaults to "RidTheWann/ROrchestrator".
.PARAMETER NoPathModify
    Skip adding InstallDir to the current user's PATH.
.EXAMPLE
    irm https://raw.githubusercontent.com/RidTheWann/ROrchestrator/main/install.ps1 | iex
#>
[CmdletBinding()]
param(
    [string]$Version = "",
    [string]$InstallDir = "",
    [string]$Repo = "RidTheWann/ROrchestrator",
    [switch]$NoPathModify
)

Set-StrictMode -Version Latest
$ErrorActionPreference = "Stop"

function Write-Step([string]$Message) {
    Write-Host "==> $Message" -ForegroundColor Cyan
}

function Write-Ok([string]$Message) {
    Write-Host "    $Message" -ForegroundColor Green
}

function Write-Warn([string]$Message) {
    Write-Host "    Warning: $Message" -ForegroundColor Yellow
}

function Get-WindowsArch {
    # Prefer .NET RuntimeInformation when available (PS 5.1+ / PS 7+).
    try {
        $arch = [System.Runtime.InteropServices.RuntimeInformation]::OSArchitecture.ToString().ToLowerInvariant()
        switch ($arch) {
            "x64"   { return "amd64" }
            "arm64" { return "arm64" }
        }
    } catch {
        # Fall back to environment variables below.
    }
    $envArch = $env:PROCESSOR_ARCHITEW6432
    if ([string]::IsNullOrWhiteSpace($envArch)) {
        $envArch = $env:PROCESSOR_ARCHITECTURE
    }
    switch ($envArch.ToUpperInvariant()) {
        "AMD64" { return "amd64" }
        "ARM64" { return "arm64" }
        default {
            throw "Unsupported Windows architecture: '$envArch'. Supported architectures: amd64, arm64."
        }
    }
}

function Invoke-GitHubJson([string]$Uri) {
    $headers = @{
        "Accept"     = "application/vnd.github+json"
        "User-Agent" = "ROrchestrator-Installer"
    }
    try {
        return Invoke-RestMethod -Uri $Uri -Headers $headers -Method Get
    } catch {
        $err = $_
        # Under Set-StrictMode, reading a property an exception does not have
        # throws: only HTTP errors carry a Response (and only some a StatusCode).
        $statusCode = $null
        $response = $null
        if ($err.Exception -and $err.Exception.PSObject.Properties['Response']) {
            $response = $err.Exception.Response
        }
        if ($response -and $response.PSObject.Properties['StatusCode'] -and $response.StatusCode) {
            try { $statusCode = [int]$response.StatusCode } catch { $statusCode = $null }
        }
        if ($statusCode -eq 404) {
            throw ("No stable GitHub release was found for $Repo ($Uri). " +
                   "A stable release tag (for example v0.7.0) must be published on GitHub before this public installer can download prebuilt binaries. " +
                   "To install from source instead, run: git clone https://github.com/$Repo.git && go build -o RO.exe ./cmd/RO")
        }
        throw "Failed to query GitHub release metadata ($Uri): $($err.Exception.Message)"
    }
}

function Add-UserPathEntry([string]$Dir) {
    $normalized = $Dir.TrimEnd('\')
    $currentUserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    # @() keeps a single PATH entry an array: otherwise it is a string, whose
    # .Count fails under StrictMode on PowerShell 5.1 and whose "+" would
    # concatenate without a ';' separator.
    [string[]]$entries = @()
    if (-not [string]::IsNullOrWhiteSpace($currentUserPath)) {
        $entries = @($currentUserPath -split ';' | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    }
    $alreadyPresent = $false
    foreach ($entry in $entries) {
        if ($entry.TrimEnd('\').Equals($normalized, [System.StringComparison]::OrdinalIgnoreCase)) {
            $alreadyPresent = $true
            break
        }
    }
    if (-not $alreadyPresent) {
        $newPath = (@($entries) + @($normalized)) -join ';'
        [Environment]::SetEnvironmentVariable("Path", $newPath, "User")
        Write-Ok "Added '$normalized' to your user PATH."
    } else {
        Write-Ok "'$normalized' is already present in your user PATH."
    }

    # Also update the current PowerShell process PATH if missing.
    $procEntries = @(($env:Path -split ';') | Where-Object { -not [string]::IsNullOrWhiteSpace($_) })
    $inProc = $false
    foreach ($entry in $procEntries) {
        if ($entry.TrimEnd('\').Equals($normalized, [System.StringComparison]::OrdinalIgnoreCase)) {
            $inProc = $true
            break
        }
    }
    if (-not $inProc) {
        $env:Path = "$normalized;$env:Path"
    }
}

# Enforce TLS 1.2 for PowerShell 5.1 compatibility.
try {
    [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12
} catch {
    # PowerShell 7+ manages TLS automatically.
}

if ([string]::IsNullOrWhiteSpace($InstallDir)) {
    if ([string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
        throw "LOCALAPPDATA environment variable is not set; specify -InstallDir explicitly."
    }
    $InstallDir = Join-Path $env:LOCALAPPDATA "Programs\ROrchestrator\bin"
}

$arch = Get-WindowsArch
Write-Step "Detected platform: windows/$arch"

# Initialized up front: Set-StrictMode -Version Latest fails on reading an
# unset variable, and the rate-limit fallbacks below never assign $release.
$release = $null
$tag = ""
$archiveDownloadUrl = ""
$checksumDownloadUrl = ""

if ([string]::IsNullOrWhiteSpace($Version)) {
    Write-Step "Fetching latest stable release from github.com/$Repo"
    try {
        $release = Invoke-GitHubJson "https://api.github.com/repos/$Repo/releases/latest"
        if ($release -and $release.PSObject.Properties['tag_name']) {
            $tag = [string]$release.tag_name
        }
    } catch {
        $apiError = $_
        $release = $null
        # Fall back to GitHub's web redirect (not subject to API 60 req/hr IP rate limits).
        try {
            $req = [System.Net.HttpWebRequest]::Create("https://github.com/$Repo/releases/latest")
            $req.Method = "HEAD"
            $req.AllowAutoRedirect = $false
            $req.UserAgent = "ROrchestrator-Installer"
            $resp = $req.GetResponse()
            $loc = $resp.Headers["Location"]
            $resp.Close()
            if ($loc -and $loc -match '/releases/tag/([^/\s]+)$') {
                $tag = $Matches[1]
            }
        } catch {
            # Re-throw original API error below if redirect resolution also failed.
        }
        if ([string]::IsNullOrWhiteSpace($tag)) {
            throw $apiError
        }
    }
} else {
    $tag = if ($Version.StartsWith("v")) { $Version } else { "v$Version" }
    Write-Step "Fetching release $tag from github.com/$Repo"
    try {
        $release = Invoke-GitHubJson "https://api.github.com/repos/$Repo/releases/tags/$tag"
    } catch {
        # Deterministic GitHub release download URL fallback on API rate limit.
        $release = $null
    }
}

if ([string]::IsNullOrWhiteSpace($tag)) {
    throw "Could not determine release tag from GitHub response."
}
if ($tag -notmatch '^v[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?(\+[0-9A-Za-z.-]+)?$') {
    throw "Unexpected release tag '$tag' (expected vMAJOR.MINOR.PATCH)."
}

$verNoV = $tag.TrimStart('v')
$archiveName = "ROrchestrator_${verNoV}_windows_${arch}.zip"
$checksumName = "SHA256SUMS"

if ($release -and $release.PSObject.Properties['assets'] -and $release.assets) {
    $archiveAsset = @($release.assets) | Where-Object { $_.name -eq $archiveName } | Select-Object -First 1
    $checksumAsset = @($release.assets) | Where-Object { $_.name -eq $checksumName } | Select-Object -First 1
    if ($archiveAsset) { $archiveDownloadUrl = $archiveAsset.browser_download_url }
    if ($checksumAsset) { $checksumDownloadUrl = $checksumAsset.browser_download_url }
}
if ([string]::IsNullOrWhiteSpace($archiveDownloadUrl)) {
    $archiveDownloadUrl = "https://github.com/$Repo/releases/download/$tag/$archiveName"
}
if ([string]::IsNullOrWhiteSpace($checksumDownloadUrl)) {
    $checksumDownloadUrl = "https://github.com/$Repo/releases/download/$tag/$checksumName"
}

$tempDir = Join-Path ([System.IO.Path]::GetTempPath()) ("rorch-install-" + [System.Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Path $tempDir -Force | Out-Null

try {
    $archivePath = Join-Path $tempDir $archiveName
    $checksumPath = Join-Path $tempDir $checksumName
    $extractDir = Join-Path $tempDir "extract"

    Write-Step "Downloading $archiveName"
    Invoke-WebRequest -Uri $archiveDownloadUrl -OutFile $archivePath -UseBasicParsing

    Write-Step "Downloading $checksumName"
    Invoke-WebRequest -Uri $checksumDownloadUrl -OutFile $checksumPath -UseBasicParsing

    Write-Step "Verifying SHA-256 checksum"
    $expectedHash = $null
    foreach ($line in (Get-Content -Path $checksumPath)) {
        $trimmed = $line.Trim()
        if ([string]::IsNullOrWhiteSpace($trimmed)) { continue }
        if ($trimmed -match '^([0-9a-fA-F]{64})\s+\*?(.+)$') {
            $hashCandidate = $Matches[1].ToLowerInvariant()
            $fileCandidate = $Matches[2].Trim()
            if ($fileCandidate -eq $archiveName) {
                $expectedHash = $hashCandidate
                break
            }
        }
    }
    if (-not $expectedHash) {
        throw "No SHA-256 entry found for '$archiveName' in $checksumName. Aborting."
    }

    $actualHash = (Get-FileHash -Path $archivePath -Algorithm SHA256).Hash.ToLowerInvariant()
    if ($actualHash -ne $expectedHash) {
        throw "SHA-256 checksum mismatch for $archiveName! Expected $expectedHash, got $actualHash. Aborting."
    }
    Write-Ok "Checksum verified ($actualHash)"

    Write-Step "Extracting verified archive"
    Expand-Archive -Path $archivePath -DestinationPath $extractDir -Force

    $roSrc = Get-ChildItem -Path $extractDir -Filter "RO.exe" -Recurse -File | Select-Object -First 1
    $rorchSrc = Get-ChildItem -Path $extractDir -Filter "rorch.exe" -Recurse -File | Select-Object -First 1
    if (-not $roSrc -or -not $rorchSrc) {
        throw "Archive '$archiveName' is incomplete (missing RO.exe or rorch.exe). Existing installation was not modified."
    }

    Write-Step "Installing into $InstallDir"
    New-Item -ItemType Directory -Path $InstallDir -Force | Out-Null

    # Stage into temp files in destination directory before replacing existing executables.
    foreach ($pair in @(
        @{ Src = $roSrc.FullName;    Dst = (Join-Path $InstallDir "RO.exe") },
        @{ Src = $rorchSrc.FullName; Dst = (Join-Path $InstallDir "rorch.exe") }
    )) {
        $staged = "$($pair.Dst).new"
        Copy-Item -Path $pair.Src -Destination $staged -Force
        Move-Item -Path $staged -Destination $pair.Dst -Force
    }
    Write-Ok "Installed RO.exe and rorch.exe ($tag)"

    if (-not $NoPathModify) {
        Add-UserPathEntry $InstallDir
    } else {
        Write-Warn "Skipped PATH modification (-NoPathModify). Add '$InstallDir' to your PATH manually."
    }

    Write-Host ""
    Write-Host "ROrchestrator $tag installed successfully!" -ForegroundColor Green
    Write-Host "  Primary command : RO"
    Write-Host "  Legacy command  : rorch"
    Write-Host "  Location        : $InstallDir"
    Write-Host ""
    Write-Host "Next steps:"
    Write-Host "  1. Open a new PowerShell or Windows Terminal window (if PATH was just updated)."
    Write-Host "  2. Run 'RO doctor' to verify Claude Code / Antigravity CLI availability."
    Write-Host "  3. Run 'RO' inside any project directory to start the interactive assistant."
} finally {
    if (Test-Path $tempDir) {
        Remove-Item -Path $tempDir -Recurse -Force -ErrorAction SilentlyContinue
    }
}
