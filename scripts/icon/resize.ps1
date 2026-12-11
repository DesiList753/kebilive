param($Dir)
Add-Type -AssemblyName System.Drawing
foreach ($s in 16,20,24,32,40,48,64,128,256) {
  # Hasta 32 px, solo la cabeza (el anillo no se lee); desde 48, Kebi con su anillo.
  $src = if ($s -le 40) { 'head' } else { 'ring' }
  $img = [System.Drawing.Image]::FromFile("$Dir\$src.png")
  $bmp = New-Object System.Drawing.Bitmap($s, $s, [System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
  $g = [System.Drawing.Graphics]::FromImage($bmp)
  $g.InterpolationMode = 'HighQualityBicubic'; $g.SmoothingMode = 'HighQuality'; $g.PixelOffsetMode = 'HighQuality'; $g.CompositingQuality = 'HighQuality'
  $g.DrawImage($img, 0, 0, $s, $s)
  $bmp.Save("$Dir\icon-$s.png", [System.Drawing.Imaging.ImageFormat]::Png)
  $g.Dispose(); $bmp.Dispose(); $img.Dispose()
}
