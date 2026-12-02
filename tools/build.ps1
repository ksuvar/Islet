<#
.SYNOPSIS
  Release build of Islet: the styler DLL, islet.exe with the DLL inside, the setup, and the release files in dist\.

.DESCRIPTION
  islet_styler.dll is its own Cargo workspace (it needs panic = "unwind"), so it is built first. The app is then
  built with ISLET_EMBED_STYLER pointing at it, so islet.exe runs alone (the portable download) and writes the DLL
  to %LOCALAPPDATA%\Islet\bin only when panel styling is on. The setup (setup/, also its own workspace) is built
  last with ISLET_PAYLOAD_DIR pointing at the app; it installs islet.exe and the DLL next to it.
  Nothing is packed or obfuscated. The C runtime is linked statically (.cargo/config.toml); when dumpbin is found
  the script checks that only Windows system DLLs are imported.
    powershell -ExecutionPolicy Bypass -File tools\build.ps1 [-TargetDir target] [-NoSetup] [-Zip]
    powershell -ExecutionPolicy Bypass -File tools\build.ps1 -HashOnly   # rewrite the checksums (after signing)

  Output in dist\: IsletSetup-<v>.exe, Islet-<v>-portable.exe, with -Zip Islet-<v>-portable.zip, one .sha256 per
  file ("<hash>  <name>", the update checker reads the setup's) and SHA256SUMS.txt with all of them.
#>
param([string]$TargetDir = "target", [switch]$NoSetup, [switch]$Zip, [switch]$HashOnly)
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$dist = "$root\dist"

function Write-Sums {
    Remove-Item "$dist\*.sha256", "$dist\SHA256SUMS.txt" -ErrorAction SilentlyContinue
    $lines = foreach ($f in Get-ChildItem $dist -File | Sort-Object Name) {
        $line = "$((Get-FileHash $f.FullName -Algorithm SHA256).Hash.ToLower())  $($f.Name)"
        Set-Content -Path "$($f.FullName).sha256" -Value $line -Encoding ascii -NoNewline
        $line
    }
    # LF endings so "sha256sum -c SHA256SUMS.txt" works too.
    [IO.File]::WriteAllText("$dist\SHA256SUMS.txt", (($lines -join "`n") + "`n"))
    $lines | ForEach-Object { Write-Host $_ }
}

if ($HashOnly) { Write-Sums; exit 0 }

# Cargo reads .cargo/config.toml (static CRT) from the current folder upwards.
Push-Location $root
try {
    $out = "$root\$TargetDir\release"
    $version = (Select-String -Path "$root\Cargo.toml" -Pattern '^version\s*=\s*"([^"]+)"' | Select-Object -First 1).Matches[0].Groups[1].Value

    cargo build --release --manifest-path "$root\styler\Cargo.toml"
    if ($LASTEXITCODE) { exit $LASTEXITCODE }
    $dll = "$root\styler\target\release\islet_styler.dll"
    $env:ISLET_EMBED_STYLER = $dll
    cargo build --release --manifest-path "$root\Cargo.toml" --target-dir "$root\$TargetDir"
    $code = $LASTEXITCODE
    Remove-Item Env:ISLET_EMBED_STYLER
    if ($code) { exit $code }
    Copy-Item $dll $out -Force

    if (Test-Path $dist) { Remove-Item "$dist\*" -Force }
    New-Item -ItemType Directory -Force $dist | Out-Null
    Copy-Item "$out\islet.exe" "$dist\Islet-$version-portable.exe"
    $bins = @("$out\islet.exe", "$out\islet_styler.dll")
    if (-not $NoSetup) {
        $env:ISLET_PAYLOAD_DIR = $out
        cargo build --release --manifest-path "$root\setup\Cargo.toml"
        $code = $LASTEXITCODE
        Remove-Item Env:ISLET_PAYLOAD_DIR
        if ($code) { exit $code }
        $setup = "$dist\IsletSetup-$version.exe"
        Copy-Item "$root\setup\target\release\islet-setup.exe" $setup -Force
        $bins += $setup
    }
    if ($Zip) {
        $tmp = "$root\$TargetDir\portable\Islet-$version"
        if (Test-Path $tmp) { Remove-Item $tmp -Recurse -Force }
        New-Item -ItemType Directory -Force $tmp | Out-Null
        Copy-Item "$out\islet.exe" "$tmp\islet.exe"
        Copy-Item "$root\LICENSE" "$tmp\LICENSE.txt"
        Compress-Archive -Path "$tmp\*" -DestinationPath "$dist\Islet-$version-portable.zip" -Force
    }

    # Only Windows system DLLs may be imported (no VCRUNTIME140.dll, no api-ms-win-crt-*).
    $vswhere = "${env:ProgramFiles(x86)}\Microsoft Visual Studio\Installer\vswhere.exe"
    $dumpbin = $null
    if (Test-Path $vswhere) {
        $vs = & $vswhere -latest -products * -requires Microsoft.VisualStudio.Component.VC.Tools.x86.x64 -property installationPath
        if ($vs) { $dumpbin = Get-ChildItem "$vs\VC\Tools\MSVC\*\bin\Hostx64\x64\dumpbin.exe" -ErrorAction SilentlyContinue | Select-Object -Last 1 }
    }
    if ($dumpbin) {
        foreach ($b in $bins) {
            $deps = & $dumpbin.FullName /nologo /dependents $b | Where-Object { $_ -match '^\s+\S+\.dll$' } | ForEach-Object { $_.Trim() }
            $bad = $deps | Where-Object { $_ -match '^(vcruntime|msvcp|api-ms-win-crt-|ucrtbase)' }
            if ($bad) { throw "$b needs the Visual C++ runtime: $($bad -join ', ')" }
        }
        Write-Host "Imports checked: system DLLs only."
    } else {
        Write-Host "dumpbin not found; import check skipped."
    }

    Write-Sums
    foreach ($f in Get-ChildItem "$dist\*" -File -Exclude *.sha256, *.txt) {
        Write-Host ("{0}: {1:N2} MB" -f $f.Name, ($f.Length / 1MB))
    }
} finally {
    Pop-Location
}
