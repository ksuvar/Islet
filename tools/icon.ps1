<#
.SYNOPSIS
  Renders the logo (assets\islet.svg) to assets\png\i<N>.png and assets\social.png with headless Edge, then
  packs assets\islet.ico from the PNGs.

.DESCRIPTION
  Run it again only when the logo changes, then commit the PNGs and the .ico (CI does not run it):
    powershell -ExecutionPolicy Bypass -File tools\icon.ps1
  Every Edge call gets its own temporary profile folder and a time limit. Only Edge processes started with
  that folder are stopped, so normal Edge windows are never touched.
#>
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing
$root = Split-Path $PSScriptRoot -Parent
$edge = @("${env:ProgramFiles(x86)}\Microsoft\Edge\Application\msedge.exe",
          "$env:ProgramFiles\Microsoft\Edge\Application\msedge.exe") | Where-Object { Test-Path $_ } | Select-Object -First 1
if (-not $edge) { throw "Microsoft Edge not found" }
$icoSizes = 16, 20, 24, 32, 40, 48, 64, 256
$pngDir = Join-Path $root "assets\png"
New-Item -ItemType Directory -Force $pngDir | Out-Null
$svg = [Convert]::ToBase64String([IO.File]::ReadAllBytes((Join-Path $root "assets\islet.svg")))
$logo = "data:image/svg+xml;base64,$svg"
$work = Join-Path ([IO.Path]::GetTempPath()) ("islet-icon-" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force $work | Out-Null

# Renders $html at $w x $h into $out with a fresh profile folder; retries if Edge hangs (a fresh profile sometimes stalls on first start) or writes nothing.
function Shoot([string]$html, [int]$w, [int]$h, [string]$out) {
    for ($try = 0; $try -lt 4; $try++) {
        $id = [Guid]::NewGuid().ToString("N")
        $udd = Join-Path $work "p$id"
        $page = Join-Path $work "$id.html"
        [IO.File]::WriteAllText($page, $html)
        if (Test-Path $out) { Remove-Item $out }
        $argv = @("--headless=new", "--user-data-dir=`"$udd`"", "--disable-gpu", "--hide-scrollbars",
                  "--no-first-run", "--no-default-browser-check", "--disable-extensions", "--disable-sync",
                  "--disable-background-networking", "--disable-component-update", "--force-device-scale-factor=1",
                  "--default-background-color=00000000", "--window-size=$w,$h", "--screenshot=`"$out`"",
                  ([Uri]$page).AbsoluteUri)
        $p = Start-Process -FilePath $edge -ArgumentList $argv -PassThru -WindowStyle Hidden
        $done = $p.WaitForExit(20000)
        # Stop only the Edge processes that use this call's profile folder.
        Get-CimInstance Win32_Process -Filter "Name='msedge.exe'" |
            Where-Object { $_.CommandLine -and $_.CommandLine.Contains($udd) } |
            ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }
        if ($done -and (Test-Path $out)) { return }
        Write-Host "retrying $out"
    }
    throw "Edge did not render $out"
}

function Check-Png([string]$path, [int]$w, [int]$h, [bool]$cornersClear) {
    $b = New-Object System.Drawing.Bitmap $path
    try {
        if ($b.Width -ne $w -or $b.Height -ne $h) { throw "$path is $($b.Width)x$($b.Height), want ${w}x$h" }
        if ($cornersClear) {
            foreach ($c in @(@(0, 0), @(($w - 1), 0), @(0, ($h - 1)), @(($w - 1), ($h - 1)))) {
                if ($b.GetPixel($c[0], $c[1]).A -ne 0) { throw "$path corner $c is not transparent" }
            }
            if ($b.GetPixel([int]($w / 2), [int]($h * 0.6)).A -eq 0) { throw "$path is empty" }
        }
    } finally { $b.Dispose() }
}

$page = '<!doctype html><html><body style="margin:0;background:transparent;overflow:hidden">' +
        '<img src="{0}" style="width:{1}px;height:{1}px;display:block"></body></html>'
try {
    foreach ($n in $icoSizes + 1024) {
        $out = Join-Path $pngDir "i$n.png"
        Shoot ($page -f $logo, $n) $n $n $out
        Check-Png $out $n $n $true
        Write-Host "assets\png\i$n.png"
    }
    $social = @"
<!doctype html><html><body style="margin:0;width:1280px;height:640px;overflow:hidden;
background:radial-gradient(circle at 30% 20%,#23243a 0,#0b0b10 60%);color:#fff;
font-family:'Segoe UI Variable Display','Segoe UI',sans-serif;display:flex;align-items:center;justify-content:center;gap:56px">
<img src="$logo" style="width:280px;height:280px">
<div><div style="font-size:96px;font-weight:600;letter-spacing:-1px">Islet Desktop</div>
<div style="font-size:36px;color:#b9bac8;margin-top:12px">A small island at the top of your Windows screen.</div></div>
</body></html>
"@
    $out = Join-Path $root "assets\social.png"
    Shoot $social 1280 640 $out
    Check-Png $out 1280 640 $false
    Write-Host "assets\social.png"
} finally {
    Remove-Item -Recurse -Force $work -ErrorAction SilentlyContinue
}

# ICONDIR, then one ICONDIRENTRY per image (width/height 0 = 256), then the PNG data.
$images = foreach ($n in $icoSizes) { , [IO.File]::ReadAllBytes((Join-Path $pngDir "i$n.png")) }
$ms = New-Object System.IO.MemoryStream
$w = New-Object System.IO.BinaryWriter $ms
$w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$icoSizes.Count)
$offset = 6 + 16 * $icoSizes.Count
for ($i = 0; $i -lt $icoSizes.Count; $i++) {
    $n = $icoSizes[$i]; $len = $images[$i].Length
    $w.Write([byte]($n % 256)); $w.Write([byte]($n % 256)); $w.Write([byte]0); $w.Write([byte]0)
    $w.Write([uint16]1); $w.Write([uint16]32); $w.Write([uint32]$len); $w.Write([uint32]$offset)
    $offset += $len
}
foreach ($img in $images) { $w.Write($img) }
$w.Flush()
[IO.File]::WriteAllBytes((Join-Path $root "assets\islet.ico"), $ms.ToArray())
Write-Host "assets\islet.ico: $($ms.Length) bytes"
