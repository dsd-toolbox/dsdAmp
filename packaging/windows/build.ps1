#Requires -Version 7
<#
.SYNOPSIS
  Build the unsigned dsdamp MSI and portable zip (dsdamp.exe and dsdamp-cli.exe).

.DESCRIPTION
  Run from any directory on Windows, with WiX 4.0.5 on PATH and Rust
  already selected. A tag build (GITHUB_REF_TYPE=tag, name vMAJOR.MINOR.PATCH or
  vMAJOR.MINOR.PATCH-PRERELEASE) uses that version and requires it to match
  Cargo.toml. The MSI product version is the numeric MAJOR.MINOR.PATCH part,
  because Windows Installer accepts numbers only. Every other build
  uses the Cargo.toml version plus the git commit, for example
  0.0.0-g0123456789ab. File names end in -unsigned.

  The workflow .github/workflows/windows-packaging.yml calls this script.
#>
param(
    [Parameter(Mandatory = $true)]
    [string] $OutDir,
    [string] $WixVersion = "4.0.5"
)

$ErrorActionPreference = "Stop"
$PSNativeCommandUseErrorActionPreference = $true

function Get-WorkspaceVersion {
    param([string] $Manifest)
    $inPackage = $false
    foreach ($line in Get-Content -LiteralPath $Manifest) {
        if ($line -match '^\[workspace\.package\]') {
            $inPackage = $true
            continue
        }
        if ($inPackage -and $line -match '^\[') {
            break
        }
        if ($inPackage -and $line -match '^\s*version\s*=\s*"([^"]+)"') {
            return $Matches[1]
        }
    }
    throw "workspace.package version not found in $Manifest"
}

function Get-TagVersion {
    param([string] $CargoVersion)
    $tag = $null
    if ($env:GITHUB_REF_TYPE -eq "tag") {
        $tag = $env:GITHUB_REF_NAME
    } elseif ($env:GITHUB_REF -match '^refs/tags/(.+)$') {
        $tag = $Matches[1]
    }
    if (-not $tag) {
        return $null
    }
    if ($tag -notmatch '^v(\d+\.\d+\.\d+(-[0-9A-Za-z.]+)?)$') {
        throw "Windows packaging tags must be vMAJOR.MINOR.PATCH[-PRERELEASE], got $tag"
    }
    $version = $Matches[1]
    if ($version -ne $CargoVersion) {
        throw "tag $tag does not match Cargo.toml version $CargoVersion"
    }
    return $version
}

$root = (Resolve-Path (Join-Path $PSScriptRoot "..\..")).Path
Set-Location -LiteralPath $root

if ($OutDir -notmatch '^[A-Za-z0-9][A-Za-z0-9._-]*$') {
    throw "OutDir must be a single relative directory name, got $OutDir"
}
$reserved = @(".github", "crates", "docs", "fuzz", "packaging", "target")
if ($reserved -contains $OutDir) {
    throw "OutDir must be a new output directory, not $OutDir"
}
$resolvedOut = [System.IO.Path]::GetFullPath((Join-Path $root $OutDir))
$rootFull = [System.IO.Path]::GetFullPath($root)
if (-not $resolvedOut.StartsWith($rootFull + [System.IO.Path]::DirectorySeparatorChar)) {
    throw "OutDir must be inside the repository"
}

$wix = (& wix --version).Trim()
if ($wix -notlike "$WixVersion*") {
    throw "wix $WixVersion required, found $wix"
}

$cargoVersion = Get-WorkspaceVersion (Join-Path $root "Cargo.toml")
if ($cargoVersion -notmatch '^(\d+\.\d+\.\d+)(-[0-9A-Za-z.]+)?$') {
    throw "Cargo.toml version must be MAJOR.MINOR.PATCH[-PRERELEASE], got $cargoVersion"
}
# Windows Installer versions are numeric: a pre-release keeps its numeric part.
$numericVersion = $Matches[1]

$fullSha = (& git rev-parse HEAD).Trim().ToLowerInvariant()
if ($fullSha -notmatch '^[0-9a-f]{40}$') {
    throw "unexpected git commit: $fullSha"
}

$tagVersion = Get-TagVersion $cargoVersion
if ($tagVersion) {
    # Windows Installer does not upgrade a 0.0.0 product reliably.
    if ($numericVersion -eq "0.0.0") {
        throw "MSI product version must be at least 0.0.1 (Cargo.toml is 0.0.0)"
    }
    $productVersion = $numericVersion
    $dist = $tagVersion
} else {
    $dist = "$cargoVersion-g$($fullSha.Substring(0, 12))"
    # File names keep the Cargo.toml version. The MSI version is 0.0.1 until the crate leaves 0.0.0.
    if ($numericVersion -eq "0.0.0") {
        $productVersion = "0.0.1"
    } else {
        $productVersion = $numericVersion
    }
}
if ($dist -notmatch '^[0-9A-Za-z.-]+$') {
    throw "unexpected distribution id: $dist"
}

Write-Host "building dsdamp and dsdamp-cli $dist (MSI version $productVersion)"
& cargo build --release --locked -p dsdamp-cli -p dsdamp

$targetRoot = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { Join-Path $root "target" }
$cliExe = Join-Path $targetRoot "release\dsdamp-cli.exe"
$guiExe = Join-Path $targetRoot "release\dsdamp.exe"
if (-not (Test-Path -LiteralPath $cliExe)) {
    throw "missing $cliExe"
}
if (-not (Test-Path -LiteralPath $guiExe)) {
    throw "missing $guiExe"
}

$work = Join-Path ([System.IO.Path]::GetTempPath()) ("dsdamp-windows-" + [guid]::NewGuid().ToString("n"))
New-Item -ItemType Directory -Path $work | Out-Null
try {
    $sourceNote = Join-Path $work "SOURCE.txt"
    $sourceText = @(
        "dsdamp $dist (dsdamp.exe and dsdamp-cli.exe)"
        "Source: https://github.com/dsd-toolbox/dsdAmp"
        "Commit: $fullSha"
        "This build is unsigned."
        "Licence: GPL-3.0-or-later (see COPYING)."
    ) -join "`r`n"
    [System.IO.File]::WriteAllText($sourceNote, $sourceText + "`r`n")

    if (Test-Path -LiteralPath $resolvedOut) {
        Remove-Item -LiteralPath $resolvedOut -Recurse -Force
    }
    New-Item -ItemType Directory -Path $resolvedOut | Out-Null

    $msiName = "dsdamp-$dist-x86_64-windows-unsigned.msi"
    $zipName = "dsdamp-$dist-x86_64-windows-unsigned.zip"
    $msi = Join-Path $resolvedOut $msiName
    $zip = Join-Path $resolvedOut $zipName

    & wix @(
        "build", (Join-Path $root "packaging\windows\dsdamp.wxs"),
        "-arch", "x64",
        "-d", "Version=$productVersion",
        "-d", "Exe=$cliExe",
        "-d", "GuiExe=$guiExe",
        "-d", "Copying=$(Join-Path $root 'COPYING')",
        "-d", "Notice=$(Join-Path $root 'NOTICE')",
        "-d", "SourceNote=$sourceNote",
        "-o", $msi
    )

    $stage = Join-Path $work "stage"
    New-Item -ItemType Directory -Path $stage | Out-Null
    Copy-Item -LiteralPath $guiExe -Destination (Join-Path $stage "dsdamp.exe")
    Copy-Item -LiteralPath $cliExe -Destination (Join-Path $stage "dsdamp-cli.exe")
    Copy-Item -LiteralPath (Join-Path $root "COPYING") -Destination (Join-Path $stage "COPYING")
    Copy-Item -LiteralPath (Join-Path $root "NOTICE") -Destination (Join-Path $stage "NOTICE")
    Copy-Item -LiteralPath $sourceNote -Destination (Join-Path $stage "SOURCE.txt")
    $zipItems = @(Get-ChildItem -LiteralPath $stage -File | ForEach-Object { $_.FullName })
    Compress-Archive -Path $zipItems -DestinationPath $zip

    Add-Type -AssemblyName System.IO.Compression.FileSystem
    $archive = [System.IO.Compression.ZipFile]::OpenRead($zip)
    try {
        $entries = @($archive.Entries | ForEach-Object { $_.FullName })
    } finally {
        $archive.Dispose()
    }
    foreach ($required in @("dsdamp.exe", "dsdamp-cli.exe")) {
        if ($entries -notcontains $required) {
            throw "$zipName is missing $required"
        }
    }

    $lines = foreach ($file in @($msi, $zip)) {
        $hash = (Get-FileHash -Algorithm SHA256 -LiteralPath $file).Hash.ToLowerInvariant()
        "{0}  {1}" -f $hash, (Split-Path -Leaf $file)
    }
    $sums = ($lines -join "`n") + "`n"
    [System.IO.File]::WriteAllText((Join-Path $resolvedOut "SHA256SUMS"), $sums)

    Get-ChildItem -LiteralPath $resolvedOut | ForEach-Object { Write-Host $_.Name }
} finally {
    if (Test-Path -LiteralPath $work) {
        Remove-Item -LiteralPath $work -Recurse -Force
    }
}
