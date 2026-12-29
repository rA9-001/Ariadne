# Draws res/ariadne.ico: a labyrinth, and the red thread that leads through it.
Add-Type -AssemblyName System.Drawing

function New-Pen($r, $g, $b, $width) {
    $pen = New-Object Drawing.Pen ([Drawing.Color]::FromArgb($r, $g, $b)), $width
    $pen.StartCap = $pen.EndCap = $pen.LineJoin = 'Round'
    $pen
}

$images = foreach ($size in 16, 20, 24, 32, 48, 256) {
    $bitmap = New-Object Drawing.Bitmap $size, $size
    $g = [Drawing.Graphics]::FromImage($bitmap)
    $g.SmoothingMode = 'AntiAlias'
    $g.PixelOffsetMode = 'HighQuality'

    # A dark tile, so that the walls stand out on every background.
    $corner = 0.4 * $size
    $edge = $size - $corner
    $tile = New-Object Drawing.Drawing2D.GraphicsPath
    $tile.AddArc(0, 0, $corner, $corner, 180, 90)
    $tile.AddArc($edge, 0, $corner, $corner, 270, 90)
    $tile.AddArc($edge, $edge, $corner, $corner, 0, 90)
    $tile.AddArc(0, $edge, $corner, $corner, 90, 90)
    $tile.CloseFigure()
    $g.FillPath((New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb(30, 30, 38))), $tile)

    # Two round walls. The outer one is open at the bottom, the inner one at the top.
    $wall = New-Pen 236 234 240 (0.085 * $size)
    foreach ($ring in @(0.37, 122), @(0.19, 302)) {
        $radius = $ring[0] * $size
        $g.DrawArc($wall, $size / 2 - $radius, $size / 2 - $radius, 2 * $radius, 2 * $radius, $ring[1], 296)
    }

    # The thread comes in at the bottom, goes around the inner wall and ends in the middle.
    $thread = New-Pen 224 58 72 (0.085 * $size)
    $way = New-Object Drawing.Drawing2D.GraphicsPath
    $radius = 0.28 * $size
    $way.AddLine(0.5 * $size, 0.97 * $size, 0.5 * $size, 0.78 * $size)
    $way.AddArc($size / 2 - $radius, $size / 2 - $radius, 2 * $radius, 2 * $radius, 90, 180)
    $way.AddLine(0.5 * $size, 0.22 * $size, 0.5 * $size, 0.5 * $size)
    $g.DrawPath($thread, $way)
    $knot = 0.17 * $size
    $red = New-Object Drawing.SolidBrush ([Drawing.Color]::FromArgb(224, 58, 72))
    $g.FillEllipse($red, ($size - $knot) / 2, ($size - $knot) / 2, $knot, $knot)

    $stream = New-Object IO.MemoryStream
    $bitmap.Save($stream, [Drawing.Imaging.ImageFormat]::Png)
    $g.Dispose(); $bitmap.Dispose()
    , @($size, $stream.ToArray())
}

$out = New-Object IO.BinaryWriter ([IO.File]::Create("$PSScriptRoot\ariadne.ico"))
$out.Write([uint16]0); $out.Write([uint16]1); $out.Write([uint16]$images.Count)
$offset = 6 + 16 * $images.Count
foreach ($image in $images) {
    $size, $png = $image
    $out.Write([byte]($size % 256)); $out.Write([byte]($size % 256))
    $out.Write([byte]0); $out.Write([byte]0)
    $out.Write([uint16]1); $out.Write([uint16]32)
    $out.Write([uint32]$png.Length); $out.Write([uint32]$offset)
    $offset += $png.Length
}
foreach ($image in $images) { $out.Write([byte[]]$image[1]) }
$out.Close()
