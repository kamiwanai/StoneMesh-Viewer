# Repack the transparent source logo at standard Windows shell and taskbar sizes.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing
$assets = Join-Path (Split-Path -Parent $PSScriptRoot) 'assets'
$src = [Drawing.Image]::FromFile((Join-Path $assets '232.png'))
$ico = [IO.MemoryStream]::new()
$out = [IO.BinaryWriter]::new($ico)
$sizes = 16,20,24,32,40,48,64,96,128,256
$images = [Collections.Generic.List[byte[]]]::new()
try {
    $out.Write([uint16]0)
    $out.Write([uint16]1)
    $out.Write([uint16]$sizes.Count)
    $offset = 6 + 16 * $sizes.Count
    foreach ($size in $sizes) {
        $bitmap = [Drawing.Bitmap]::new($size,$size,[Drawing.Imaging.PixelFormat]::Format32bppArgb)
        $g = [Drawing.Graphics]::FromImage($bitmap)
        $png = [IO.MemoryStream]::new()
        try {
            $g.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
            $g.PixelOffsetMode = [Drawing.Drawing2D.PixelOffsetMode]::HighQuality
            $g.Clear([Drawing.Color]::Transparent)
            # The eye spans x 246..1274, y 220..785 in the 1536x1024 source.
            # Fill 90% of the square and center the eye in the icon.
            $scale = $size * 0.90 / 1028.0
            $dest = [Drawing.RectangleF]::new(
                $size/2.0 - 760*$scale, $size/2.0 - 502.5*$scale,
                $src.Width*$scale, $src.Height*$scale)
            $g.DrawImage($src,$dest)
            $bitmap.Save($png,[Drawing.Imaging.ImageFormat]::Png)
            $bytes = $png.ToArray()
            $images.Add($bytes)
            $out.Write([byte]($size % 256))
            $out.Write([byte]($size % 256))
            $out.Write([uint16]0)
            $out.Write([uint16]1)
            $out.Write([uint16]32)
            $out.Write([uint32]$bytes.Length)
            $out.Write([uint32]$offset)
            $offset += $bytes.Length
        } finally {
            $png.Dispose()
            $g.Dispose()
            $bitmap.Dispose()
        }
    }
    foreach ($bytes in $images) { $out.Write($bytes) }
    [IO.File]::WriteAllBytes((Join-Path $assets 'StoneMeshViewer.ico'),$ico.ToArray())
} finally {
    $out.Dispose()
    $ico.Dispose()
    $src.Dispose()
}
