param(
    [string]$OutputDirectory = '',
    [string]$ReferenceImage = '',
    [switch]$SkipBuild
)
$ErrorActionPreference = 'Stop'
$projectRoot = Split-Path -Parent $PSScriptRoot
if (-not $OutputDirectory) {
    $OutputDirectory = Join-Path $projectRoot 'artifacts/status-bar-panda'
}
$OutputDirectory = [IO.Path]::GetFullPath($OutputDirectory)
if (-not $SkipBuild) {
    Push-Location $projectRoot
    try {
        & cargo build --offline --release -p ime-host-windows --bin cnime-status-bar-preview
        if ($LASTEXITCODE -ne 0) { throw 'Native preview build failed.' }
    } finally { Pop-Location }
}
$preview = Join-Path $projectRoot 'target/release/cnime-status-bar-preview.exe'
& $preview --export $OutputDirectory
if ($LASTEXITCODE -ne 0) { throw 'Native render or interaction check failed.' }
Add-Type -AssemblyName System.Drawing
$manifest = Get-Content -LiteralPath (Join-Path $OutputDirectory 'native-render-manifest.json') -Raw | ConvertFrom-Json
foreach ($capture in $manifest.captures) {
    $bitmap = [Drawing.Bitmap]::new((Join-Path $OutputDirectory $capture.file))
    try {
        if ($bitmap.Width -ne $capture.width -or $bitmap.Height -ne $capture.height) {
            throw "Unexpected native capture size: $($capture.file)"
        }
        $bitmap.Save((Join-Path $OutputDirectory ([IO.Path]::ChangeExtension($capture.file, '.png'))), [Drawing.Imaging.ImageFormat]::Png)
    } finally { $bitmap.Dispose() }
}

# Assemble evidence only: every UI image is copied at its original pixel size.
# This script never redraws or beautifies the toolbar.
$sheet = [Drawing.Bitmap]::new(1120, 740)
$graphics = [Drawing.Graphics]::FromImage($sheet)
$font = [Drawing.Font]::new('Segoe UI', 11, [Drawing.FontStyle]::Regular, [Drawing.GraphicsUnit]::Pixel)
$titleFont = [Drawing.Font]::new('Segoe UI', 19, [Drawing.FontStyle]::Bold, [Drawing.GraphicsUnit]::Pixel)
$ink = [Drawing.SolidBrush]::new([Drawing.Color]::FromArgb(40,40,40))
try {
    $graphics.Clear([Drawing.Color]::FromArgb(244,243,241))
    $graphics.DrawString('Native toolbar / actual pixels', $titleFont, $ink, 24, 18)
    $graphics.DrawString('Production Win32 rendering. Each capture is shown 1:1; compositor shadow is excluded.', $font, $ink, 24, 48)
    $graphics.DrawString('LIGHT', $font, $ink, 24, 79)
    $graphics.DrawString('DARK', $font, $ink, 584, 79)
    $row = 0
    foreach ($dpi in @(96,120,144,168,192)) {
        $rowTop = 102 + $row * 91
        foreach ($theme in @('light','dark')) {
            $left = if ($theme -eq 'light') { 24 } else { 584 }
            $bitmap = [Drawing.Bitmap]::new((Join-Path $OutputDirectory "$theme-chinese-${dpi}dpi.png"))
            try {
                $graphics.DrawString("$([int]($dpi*100/96))% - $($bitmap.Width) x $($bitmap.Height) px", $font, $ink, $left, $rowTop)
                $graphics.DrawImageUnscaled($bitmap, $left, $rowTop + 16)
            } finally { $bitmap.Dispose() }
        }
        $row++
    }
    $graphics.DrawString('100% / interaction states', $font, $ink, 24, 591)
    $column = 0
    foreach ($variant in @('english','hover-settings','pressed-mode','collapsed-chinese')) {
        $left = 24 + 270 * $column
        $bitmap = [Drawing.Bitmap]::new((Join-Path $OutputDirectory "light-$variant-96dpi.png"))
        try {
            $graphics.DrawString($variant, $font, $ink, $left, 618)
            $graphics.DrawImageUnscaled($bitmap, $left, 638)
        } finally { $bitmap.Dispose() }
        $column++
    }
    $sheet.Save((Join-Path $OutputDirectory 'native-contact-sheet.png'), [Drawing.Imaging.ImageFormat]::Png)
} finally {
    $ink.Dispose(); $titleFont.Dispose(); $font.Dispose(); $graphics.Dispose(); $sheet.Dispose()
}
if ($ReferenceImage) {
    # Comparison uses the selected concept's toolbar region, explicitly normalized
    # to the native logical width. Keep actual-scale evidence separate above.
    $reference = [Drawing.Bitmap]::new([IO.Path]::GetFullPath($ReferenceImage))
    $native = [Drawing.Bitmap]::new((Join-Path $OutputDirectory 'light-chinese-96dpi.png'))
    $compare = [Drawing.Bitmap]::new(600,260)
    $graphics = [Drawing.Graphics]::FromImage($compare)
    $font = [Drawing.Font]::new('Segoe UI',12,[Drawing.FontStyle]::Regular,[Drawing.GraphicsUnit]::Pixel)
    try {
        $graphics.Clear([Drawing.Color]::FromArgb(244,243,241))
        $graphics.DrawString('Selected concept (normalized to 248 px width)', $font, [Drawing.Brushes]::Black, 24, 18)
        $graphics.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
        $graphics.DrawImage($reference, [Drawing.Rectangle]::new(24,46,248,43), 588,128,884,154,[Drawing.GraphicsUnit]::Pixel)
        $graphics.DrawString('Native implementation (248 x 40 actual pixels)', $font, [Drawing.Brushes]::Black,24,117)
        $graphics.DrawImageUnscaled($native,24,145)
        $graphics.DrawString('Concept texture/shadow is not reproduced as an image.', $font, [Drawing.Brushes]::Black,24,218)
        $compare.Save((Join-Path $OutputDirectory 'concept-vs-native.png'),[Drawing.Imaging.ImageFormat]::Png)
    } finally {
        $font.Dispose(); $graphics.Dispose(); $compare.Dispose(); $native.Dispose(); $reference.Dispose()
    }
}
Write-Output "Native evidence: $OutputDirectory"
