param([string]$MakeNSIS = 'makensis.exe')

$ErrorActionPreference = 'Stop'
$root = (Resolve-Path "$PSScriptRoot\..\..").Path
$dist = Join-Path $root 'target\dist'
New-Item -ItemType Directory -Force -Path $dist | Out-Null
$app = Join-Path $root 'target\release\beamsen.exe'
if (!(Test-Path -LiteralPath $app)) { throw 'Run cargo build --release --locked first.' }
$version = (& $app --version) -replace '^beamsen ', ''
if ($version -notmatch '^\d+\.\d+\.\d+$') { throw "Expected a release version, got $version" }

# Modern UI uses a 164 x 314 bitmap on the welcome and finish pages.
Add-Type -AssemblyName System.Drawing
$image = [Drawing.Image]::FromFile("$root\assets\beamsen.png")
$banner = [Drawing.Bitmap]::new(164, 314, [Drawing.Imaging.PixelFormat]::Format24bppRgb)
$graphics = [Drawing.Graphics]::FromImage($banner)
$orange = [Drawing.SolidBrush]::new([Drawing.Color]::FromArgb(255, 79, 0))
$cream = [Drawing.SolidBrush]::new([Drawing.Color]::FromArgb(244, 242, 236))
$font = [Drawing.Font]::new('Segoe UI', 24, [Drawing.FontStyle]::Bold, [Drawing.GraphicsUnit]::Pixel)
$header = [Drawing.Bitmap]::new(150, 57, [Drawing.Imaging.PixelFormat]::Format24bppRgb)
$headerGraphics = [Drawing.Graphics]::FromImage($header)
try {
    $graphics.Clear([Drawing.Color]::FromArgb(28, 29, 32))
    $graphics.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $graphics.DrawImage($image, 31, 75, 102, 102)
    $graphics.TextRenderingHint = [Drawing.Text.TextRenderingHint]::AntiAliasGridFit
    $width = $graphics.MeasureString('beamsen', $font).Width
    $graphics.DrawString('beamsen', $font, $cream, [single]((164 - $width) / 2), [single]181)
    $graphics.FillRectangle($orange, 0, 308, 164, 6)
    $banner.Save("$root\target\welcome.bmp", [Drawing.Imaging.ImageFormat]::Bmp)
    $headerGraphics.Clear($cream.Color)
    $headerGraphics.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
    $headerGraphics.DrawImage($image, 94, 7, 43, 43)
    $header.Save("$root\target\header.bmp", [Drawing.Imaging.ImageFormat]::Bmp)
} finally {
    $headerGraphics.Dispose()
    $header.Dispose()
    $font.Dispose()
    $cream.Dispose()
    $orange.Dispose()
    $graphics.Dispose()
    $banner.Dispose()
    $image.Dispose()
}
& $MakeNSIS /V2 "/DVERSION=$version" "$PSScriptRoot\beamsen.nsi"
if ($LASTEXITCODE -ne 0) { throw "NSIS failed with exit code $LASTEXITCODE" }
Copy-Item -LiteralPath $app -Destination "$dist\Beamsen-$version-windows-x64-portable.exe"
Get-Item "$dist\Beamsen-windows-x64-setup.exe", "$dist\Beamsen-$version-windows-x64-portable.exe"
