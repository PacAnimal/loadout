# Checks loadout's own canvas screenshot (LOADOUT_GUI_SHOT) as SYSTEM; reading a PNG needs no desktop.
#   powershell.exe -File check-shot.ps1 <png> <width> <height>
# Fails unless the PNG is exactly the dump's pixel size and is not blank: on a grid of every 4th pixel, at
# least 2% of samples differ from the most common colour (the background) and at least 16 colours occur.
param([string]$Png, [int]$Width, [int]$Height)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

# read into memory through a stream that shares read, write and delete, and is closed at once: a Bitmap
# opened on the path keeps the file open without delete sharing, which would make loadout's next rename over
# it (a re-served screenshot) fail
$f = [System.IO.File]::Open($Png, 'Open', 'Read', 'ReadWrite, Delete')
try {
	$mem = New-Object System.IO.MemoryStream
	$f.CopyTo($mem)
} finally { $f.Dispose() }
$mem.Position = 0
$bmp = New-Object System.Drawing.Bitmap $mem
try {
	if ($bmp.Width -ne $Width -or $bmp.Height -ne $Height) {
		throw "canvas.png is $($bmp.Width)x$($bmp.Height), the dump says ${Width}x${Height}"
	}
	# one copy of the pixels, not a GetPixel call per sample
	$rect = New-Object System.Drawing.Rectangle 0, 0, $bmp.Width, $bmp.Height
	$data = $bmp.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly,
		[System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
	try {
		$bytes = New-Object byte[] ($data.Stride * $bmp.Height)
		[System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $bytes, 0, $bytes.Length)
		$stride = $data.Stride
	} finally { $bmp.UnlockBits($data) }
} finally { $bmp.Dispose(); $mem.Dispose() }

$counts = @{}
$samples = 0
for ($y = 0; $y -lt $Height; $y += 4) {
	$row = $y * $stride
	for ($x = 0; $x -lt $Width; $x += 4) {
		$c = [BitConverter]::ToInt32($bytes, $row + 4 * $x) -band 0xFFFFFF
		$counts[$c] = 1 + [int]$counts[$c]
		$samples++
	}
}
$background = ($counts.GetEnumerator() | Sort-Object Value -Descending | Select-Object -First 1)
$other = $samples - $background.Value
$pct = [math]::Round(100.0 * $other / [math]::Max($samples, 1), 2)
Write-Host ("   canvas {0}x{1}: {2} samples, {3} non-background ({4}%, background #{5:X6}), {6} distinct colours" -f
	$Width, $Height, $samples, $other, $pct, $background.Key, $counts.Count)
if ($pct -lt 2) { throw "canvas.png is nearly blank: only $pct% of samples differ from the background" }
if ($counts.Count -lt 16) { throw "canvas.png has only $($counts.Count) colours, so it is close to a solid fill" }
