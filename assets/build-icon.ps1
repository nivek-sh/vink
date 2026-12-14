# Run on Windows after changing vink.svg. Only solid path fills are supported.
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName PresentationCore
[xml]$source = Get-Content -Raw -LiteralPath "$PSScriptRoot/vink.svg"

function New-VinkIconFrame([int]$Size) {
    $visual = [Windows.Media.DrawingVisual]::new()
    $context = $visual.RenderOpen()
    $scale = $Size / 512
    $context.PushTransform([Windows.Media.ScaleTransform]::new($scale, $scale))
    foreach ($path in $source.svg.path) {
        $shape = $path.d
        if ($Size -le 24 -and $path.fill -eq '#FFFFFF') {
            # Broader pointer and stem for the notification area.
            $shape = 'M288 160 L416 272 H352 L384 320 L336 340 L312 288 L272 320 Z'
        }
        $brush = [Windows.Media.BrushConverter]::new().ConvertFromString($path.fill)
        $context.DrawGeometry($brush, $null, [Windows.Media.Geometry]::Parse($shape))
    }
    $context.Pop()
    $context.Close()
    $bitmap = [Windows.Media.Imaging.RenderTargetBitmap]::new(
        $Size, $Size, 96, 96, [Windows.Media.PixelFormats]::Pbgra32)
    $bitmap.Render($visual)
    $encoder = [Windows.Media.Imaging.PngBitmapEncoder]::new()
    $encoder.Frames.Add([Windows.Media.Imaging.BitmapFrame]::Create($bitmap))
    $stream = [IO.MemoryStream]::new()
    try {
        $encoder.Save($stream)
        return ,$stream.ToArray()
    } finally { $stream.Dispose() }
}

[IO.File]::WriteAllBytes("$PSScriptRoot/vink.png", (New-VinkIconFrame 512))
$sizes = 16, 20, 24, 28, 32, 40, 48, 64, 96, 128, 256
$frames = foreach ($size in $sizes) { New-VinkIconFrame $size }
# ICONDIR followed by one ICONDIRENTRY per size, then the PNG payloads.
$stream = [IO.MemoryStream]::new()
$writer = [IO.BinaryWriter]::new($stream)
try {
    $writer.Write([uint16]0)
    $writer.Write([uint16]1)
    $writer.Write([uint16]$sizes.Count)
    $offset = 6 + 16 * $sizes.Count
    for ($i = 0; $i -lt $sizes.Count; $i++) {
        $dimension = [byte]($sizes[$i] % 256)
        $writer.Write($dimension)
        $writer.Write($dimension)
        $writer.Write([uint16]0)
        $writer.Write([uint16]1)
        $writer.Write([uint16]32)
        $writer.Write([uint32]$frames[$i].Length)
        $writer.Write([uint32]$offset)
        $offset += $frames[$i].Length
    }
    foreach ($frame in $frames) { $writer.Write([byte[]]$frame) }
    [IO.File]::WriteAllBytes("$PSScriptRoot/vink.ico", $stream.ToArray())
} finally { $writer.Dispose() }
