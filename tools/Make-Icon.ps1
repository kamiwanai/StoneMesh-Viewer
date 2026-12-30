# Repack the source logo at standard Windows shell and taskbar sizes.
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
        $bitmap = [Drawing.Bitmap]::new($size,$size)
        $g = [Drawing.Graphics]::FromImage($bitmap)
        $png = [IO.MemoryStream]::new()
        try {
            $g.InterpolationMode = [Drawing.Drawing2D.InterpolationMode]::HighQualityBicubic
            $g.PixelOffsetMode = [Drawing.Drawing2D.PixelOffsetMode]::HighQuality
            # A 1120px square around the logo keeps the full 1028px-wide eye.
            $g.Clear([Drawing.Color]::FromArgb(9,9,10))
            $scale = $size / 1120.0
            $dest = [Drawing.RectangleF]::new(-198*$scale,60*$scale,$src.Width*$scale,$src.Height*$scale)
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
