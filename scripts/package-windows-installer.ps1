# @author kongweiguang

<#
.SYNOPSIS
Builds the GhostDesk Windows x64 administrator installer (Inno Setup 6). Pass -DriverSourceDir to include a checked virtual display driver.
.DESCRIPTION
#>

[CmdletBinding()]
param(
    [Parameter(Mandatory = $true)]
    [string]$Version,
    [Parameter(Mandatory = $true)]
    [string]$OutputDirectory,
    [string]$Target = 'x86_64-pc-windows-msvc',
    [string]$IsccPath = '',
    [string]$DriverSourceDir = '',
    [string]$DriverSha256File = '',
    [switch]$SmokeBuild
)

$ErrorActionPreference = 'Stop'
Set-StrictMode -Version Latest

function Resolve-SafeDirectory {
    param([Parameter(Mandatory = $true)][string]$Path)

    $resolved = [IO.Path]::GetFullPath($Path)
    if ([string]::IsNullOrWhiteSpace($resolved) -or [IO.Path]::GetPathRoot($resolved) -eq $resolved) {
        throw "Unsafe directory path: $resolved"
    }
    return $resolved
}

function Resolve-IsccExecutable {
    param([string]$ExplicitPath)

    if (-not [string]::IsNullOrWhiteSpace($ExplicitPath)) {
        $candidate = [IO.Path]::GetFullPath($ExplicitPath)
        if (-not (Test-Path -LiteralPath $candidate -PathType Leaf)) {
            throw "ISCC.exe does not exist at explicit path: $candidate"
        }
        return $candidate
    }

    $command = Get-Command ISCC.exe -ErrorAction SilentlyContinue
    if ($null -ne $command) {
        return $command.Source
    }

    $candidates = @(
        'C:\Program Files (x86)\Inno Setup 6\ISCC.exe',
        'C:\Program Files\Inno Setup 6\ISCC.exe',
        'C:\ProgramData\chocolatey\bin\ISCC.exe'
    )
    if (-not [string]::IsNullOrWhiteSpace($env:LOCALAPPDATA)) {
        $candidates += (Join-Path $env:LOCALAPPDATA 'UniGetUI\Chocolatey\bin\ISCC.exe')
    }
    foreach ($candidate in $candidates) {
        if (Test-Path -LiteralPath $candidate -PathType Leaf) {
            return $candidate
        }
    }

    throw 'Inno Setup 6 compiler (ISCC.exe) was not found; install innosetup or pass -IsccPath'
}

function Resolve-VddDriverDirectory {
    param([Parameter(Mandatory = $true)][string]$SourceRoot)

    $resolvedRoot = [IO.Path]::GetFullPath($SourceRoot)
    if (-not (Test-Path -LiteralPath $resolvedRoot -PathType Container)) {
        throw "DriverSourceDir does not exist: $resolvedRoot"
    }
    if (((Get-Item -LiteralPath $resolvedRoot -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
        throw "Refusing to use symbolic link / reparse point as DriverSourceDir: $resolvedRoot"
    }

    $candidates = @(
        $resolvedRoot,
        (Join-Path $resolvedRoot 'VirtualDisplayDriver')
    )
    $selected = $null
    foreach ($candidate in $candidates) {
        if (-not (Test-Path -LiteralPath $candidate -PathType Container)) {
            continue
        }
        if (((Get-Item -LiteralPath $candidate -Force).Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "Refusing to traverse symbolic link / reparse point inside DriverSourceDir: $candidate"
        }
        $infs = @(Get-ChildItem -LiteralPath $candidate -Filter '*.inf' -File -ErrorAction SilentlyContinue)
        if ($infs.Count -gt 0) {
            $selected = $candidate
            break
        }
    }
    if ($null -eq $selected) {
        throw "No virtual display driver .inf file found under DriverSourceDir (checked root and VirtualDisplayDriver subfolder): $resolvedRoot"
    }

    $allItems = @(Get-ChildItem -LiteralPath $selected -Recurse -Force)
    foreach ($item in $allItems) {
        if (($item.Attributes -band [IO.FileAttributes]::ReparsePoint) -ne 0) {
            throw "Refusing to bundle symbolic link / reparse point inside DriverSourceDir: $($item.FullName)"
        }
    }

    $files = @($allItems | Where-Object { -not $_.PSIsContainer })
    $hasCat = @($files | Where-Object { $_.Extension -ieq '.cat' }).Count -gt 0
    $hasBin = @($files | Where-Object { $_.Extension -ieq '.dll' -or $_.Extension -ieq '.sys' }).Count -gt 0
    if (-not $hasCat -or -not $hasBin) {
        throw "DriverSourceDir is incomplete (requires signed .inf, .cat, and .dll/.sys payload): $selected"
    }

    return $selected
}

function Assert-DriverSha256Manifest {
    param(
        [Parameter(Mandatory = $true)][string]$DriverDir,
        [Parameter(Mandatory = $true)][string]$ManifestPath
    )

    $resolvedManifest = [IO.Path]::GetFullPath($ManifestPath)
    if (-not (Test-Path -LiteralPath $resolvedManifest -PathType Leaf)) {
        throw "Driver SHA-256 manifest file does not exist: $resolvedManifest"
    }

    $driverPrefix = $DriverDir.TrimEnd('\') + '\'
    $verifiedFiles = New-Object 'System.Collections.Generic.HashSet[string]' ([StringComparer]::OrdinalIgnoreCase)
    $lines = Get-Content -LiteralPath $resolvedManifest -Encoding UTF8
    foreach ($rawLine in $lines) {
        $line = $rawLine.Trim()
        if ([string]::IsNullOrWhiteSpace($line) -or $line.StartsWith('#')) {
            continue
        }
        if ($line -notmatch '^([0-9a-fA-F]{64})\s+\*?(.+)$') {
            throw "Invalid SHA-256 manifest line in ${resolvedManifest}: $line"
        }
        $expectedHash = $Matches[1].ToLowerInvariant()
        $relPath = $Matches[2].Trim()
        if ([IO.Path]::IsPathRooted($relPath) -or $relPath.Contains('..')) {
            throw "Unsafe relative path in driver SHA-256 manifest: $relPath"
        }

        $targetFile = [IO.Path]::GetFullPath((Join-Path $DriverDir $relPath))
        if (-not $targetFile.StartsWith($driverPrefix, [StringComparison]::OrdinalIgnoreCase)) {
            throw "Driver manifest path escapes DriverSourceDir: $relPath"
        }
        if (-not (Test-Path -LiteralPath $targetFile -PathType Leaf)) {
            throw "Driver file declared in SHA-256 manifest is missing: $targetFile"
        }

        $actualHash = (Get-FileHash -LiteralPath $targetFile -Algorithm SHA256).Hash.ToLowerInvariant()
        if ($actualHash -ne $expectedHash) {
            throw "Driver SHA-256 mismatch for ${relPath}: expected=$expectedHash, actual=$actualHash"
        }
        [void]$verifiedFiles.Add($targetFile)
    }

    if ($verifiedFiles.Count -eq 0) {
        throw "Driver SHA-256 manifest contains no verifiable entries: $resolvedManifest"
    }

    $allFiles = @(Get-ChildItem -LiteralPath $DriverDir -Recurse -File)
    foreach ($file in $allFiles) {
        $fullPath = [IO.Path]::GetFullPath($file.FullName)
        if ($fullPath.Equals($resolvedManifest, [StringComparison]::OrdinalIgnoreCase)) {
            continue
        }
        if (-not $verifiedFiles.Contains($fullPath)) {
            $rel = $fullPath.Substring($driverPrefix.Length)
            throw "Unlisted extra file in DriverSourceDir is not covered by SHA-256 manifest: $rel"
        }
    }

    Write-Host "Verified $($verifiedFiles.Count) bundled driver file(s) with complete coverage against SHA-256 manifest: $resolvedManifest"
}

function Copy-VerifiedVddDriverPayload {
    param(
        [Parameter(Mandatory = $true)][string]$DriverDir,
        [Parameter(Mandatory = $true)][string]$StageDir,
        [string]$ExplicitManifestPath
    )

    $manifestToVerify = $ExplicitManifestPath
    if ([string]::IsNullOrWhiteSpace($manifestToVerify)) {
        $defaultManifest = Join-Path $DriverDir 'SHA256SUMS.txt'
        if (Test-Path -LiteralPath $defaultManifest -PathType Leaf) {
            $manifestToVerify = $defaultManifest
        }
    }
    if (-not [string]::IsNullOrWhiteSpace($manifestToVerify)) {
        Assert-DriverSha256Manifest -DriverDir $DriverDir -ManifestPath $manifestToVerify
    }

    $destVddDir = Join-Path $StageDir 'drivers\vdd'
    New-Item -ItemType Directory -Path $destVddDir -Force | Out-Null

    $driverFiles = @(Get-ChildItem -LiteralPath $DriverDir -Recurse -File | Where-Object { $_.Name -ine 'SHA256SUMS.txt' })
    $driverPrefix = $DriverDir.TrimEnd('\') + '\'
    foreach ($file in $driverFiles) {
        $rel = $file.FullName.Substring($driverPrefix.Length)
        $target = Join-Path $destVddDir $rel
        $targetParent = Split-Path -Parent $target
        if (-not (Test-Path -LiteralPath $targetParent -PathType Container)) {
            New-Item -ItemType Directory -Path $targetParent -Force | Out-Null
        }
        Copy-Item -LiteralPath $file.FullName -Destination $target -Force
        $digest = (Get-FileHash -LiteralPath $target -Algorithm SHA256).Hash.ToLowerInvariant()
        Write-Host "  [vdd] $rel (sha256=$digest)"
    }
}

if ($Version -notmatch '^[0-9]+\.[0-9]+\.[0-9]+(?:-[0-9A-Za-z.-]+)?$') {
    throw "Version must be exact SemVer: $Version"
}

$repository = Resolve-SafeDirectory (Join-Path $PSScriptRoot '..')
$output = Resolve-SafeDirectory $OutputDirectory
$stage = Resolve-SafeDirectory (Join-Path $output 'windows-inno-stage')
$iscc = Resolve-IsccExecutable $IsccPath

$releaseDir = Join-Path $repository "target\$Target\release"
if (-not (Test-Path -LiteralPath (Join-Path $releaseDir 'ghostdesk-desktop.exe') -PathType Leaf)) {
    $fallbackDir = Join-Path $repository 'target\release'
    if (Test-Path -LiteralPath (Join-Path $fallbackDir 'ghostdesk-desktop.exe') -PathType Leaf) {
        $releaseDir = $fallbackDir
    }
}

$desktopBin = Join-Path $releaseDir 'ghostdesk-desktop.exe'
$hostBin = Join-Path $releaseDir 'ghostdesk-host.exe'
$iconFile = Join-Path $repository 'resources\icons\ghostdesk.ico'
$licenseFile = Join-Path $repository 'LICENSE'
$readmeFile = Join-Path $repository 'README.md'
$issScript = Join-Path $repository 'resources\windows\ghostdesk.iss'

foreach ($required in @($desktopBin, $hostBin, $iconFile, $licenseFile, $readmeFile, $issScript)) {
    if (-not (Test-Path -LiteralPath $required -PathType Leaf)) {
        throw "Required packaging input is missing: $required"
    }
}

if (Test-Path -LiteralPath $stage) {
    Remove-Item -LiteralPath $stage -Recurse -Force
}
New-Item -ItemType Directory -Path $stage, $output -Force | Out-Null

Copy-Item -LiteralPath $desktopBin -Destination (Join-Path $stage 'GhostDesk.exe') -Force
Copy-Item -LiteralPath $hostBin -Destination (Join-Path $stage 'ghostdesk-host.exe') -Force
Copy-Item -LiteralPath $licenseFile -Destination (Join-Path $stage 'LICENSE.txt') -Force
Copy-Item -LiteralPath $readmeFile -Destination (Join-Path $stage 'README.md') -Force
Copy-Item -LiteralPath $iconFile -Destination (Join-Path $stage 'ghostdesk.ico') -Force

$hasBundledVdd = $false
if (-not [string]::IsNullOrWhiteSpace($DriverSourceDir)) {
    $resolvedVddDir = Resolve-VddDriverDirectory -SourceRoot $DriverSourceDir
    Copy-VerifiedVddDriverPayload -DriverDir $resolvedVddDir -StageDir $stage -ExplicitManifestPath $DriverSha256File
    $hasBundledVdd = $true
}
elseif ($SmokeBuild) {
    Write-Host 'SmokeBuild enabled without -DriverSourceDir: skipping bundled drivers\vdd payload.'
}
else {
    Write-Warning 'Packaging installer without -DriverSourceDir: drivers\vdd payload will not be bundled.'
}

$fileVersion = $Version.Split('-')[0]
$arguments = @(
    "/DMyAppVersion=$Version"
    "/DMyAppFileVersion=$fileVersion"
    "/DSourceDir=$stage"
    "/DOutputDir=$output"
)
if ($hasBundledVdd) {
    $arguments += '/DHasBundledVdd'
}
if ($SmokeBuild) {
    $arguments += '/DSmokeBuild'
}
$arguments += $issScript

& $iscc @arguments
if ($LASTEXITCODE -ne 0) {
    throw "ISCC failed with exit code $LASTEXITCODE"
}

$installerPath = Join-Path $output "GhostDesk-v$Version-windows-x86_64-setup.exe"
if (-not (Test-Path -LiteralPath $installerPath -PathType Leaf)) {
    throw "Expected Windows installer was not produced: $installerPath"
}

Remove-Item -LiteralPath $stage -Recurse -Force -ErrorAction SilentlyContinue
Write-Host "Windows admin Inno Setup installer created: $installerPath"
