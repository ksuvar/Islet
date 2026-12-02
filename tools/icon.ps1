<#
.SYNOPSIS
  Renders assets\islet.ico: the island pill that shell.rs `app_icon` draws, at 16, 20, 24, 32, 40, 48, 64
  and 256 px (PNG images inside the .ico).

.DESCRIPTION
  Same math as `app_icon` (signed distance to a rounded rect, 1 px anti-aliased edge, light rim 1.5 px inside
  the edge), with the geometry scaled from its 32 px grid. Run it again only when the shape changes, then
  commit the new .ico:
    powershell -ExecutionPolicy Bypass -File tools\icon.ps1
#>
$ErrorActionPreference = "Stop"
Add-Type -AssemblyName System.Drawing
$root = Split-Path $PSScriptRoot -Parent
$sizes = 16, 20, 24, 32, 40, 48, 64, 256

function Render([int]$n) {
    $s = $n / 32.0
    $hw = 14.0 * $s; $hh = 7.5 * $s; $r = 7.5 * $s
    $rimAt = 1.5 * $s; $rimW = [math]::Max(1.0, $s)
    $c = $n / 2.0
    $bmp = New-Object System.Drawing.Bitmap $n, $n, ([System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
    for ($y = 0; $y -lt $n; $y++) {
        for ($x = 0; $x -lt $n; $x++) {
            $dx = [math]::Abs($x + 0.5 - $c) - ($hw - $r)
            $dy = [math]::Abs($y + 0.5 - $c) - ($hh - $r)
            $ox = [math]::Max($dx, 0.0); $oy = [math]::Max($dy, 0.0)
            $d = [math]::Sqrt($ox * $ox + $oy * $oy) + [math]::Min([math]::Max($dx, $dy), 0.0) - $r
            $cover = [math]::Min([math]::Max(0.5 - $d, 0.0), 1.0)
            if ($cover -le 0) { continue }
            $rim = [math]::Min([math]::Max(1.0 - [math]::Abs($d + $rimAt) / $rimW, 0.0), 1.0)
            $v = [int](0x10 + (0xf0 - 0x10) * $rim)
            $bmp.SetPixel($x, $y, [System.Drawing.Color]::FromArgb([int]($cover * 255), $v, $v, $v))
        }
    }
    $ms = New-Object System.IO.MemoryStream
    $bmp.Save($ms, [System.Drawing.Imaging.ImageFormat]::Png)
    $bmp.Dispose()
    return , $ms.ToArray()
}

$images = foreach ($n in $sizes) { , (Render $n) }
$out = New-Object System.IO.MemoryStream
$w = New-Object System.IO.BinaryWriter $out
# ICONDIR, then one ICONDIRENTRY per image (width/height 0 = 256), then the PNG data.
$w.Write([uint16]0); $w.Write([uint16]1); $w.Write([uint16]$sizes.Count)
$offset = 6 + 16 * $sizes.Count
for ($i = 0; $i -lt $sizes.Count; $i++) {
    $n = $sizes[$i]; $len = $images[$i].Length
    $w.Write([byte]($n % 256)); $w.Write([byte]($n % 256)); $w.Write([byte]0); $w.Write([byte]0)
    $w.Write([uint16]1); $w.Write([uint16]32); $w.Write([uint32]$len); $w.Write([uint32]$offset)
    $offset += $len
}
foreach ($img in $images) { $w.Write($img) }
$w.Flush()
New-Item -ItemType Directory -Force "$root\assets" | Out-Null
[System.IO.File]::WriteAllBytes("$root\assets\islet.ico", $out.ToArray())
Write-Host "assets\islet.ico: $($out.Length) bytes"
