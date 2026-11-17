# Runs beside insider.exe in the desktop user's session (started by run.cmd). gui-smoke.sh runs as SYSTEM in
# session 0, where no window of this session is visible, so it asks for the screenshot and the close by
# dropping shot.req / close.req here, and this answers with shot.png|shot.err and close.ok|close.err.
$ErrorActionPreference = 'Stop'
$dir = $PSScriptRoot
$exe = Join-Path $dir 'insider.exe'
$deadline = (Get-Date).AddMinutes(5)

function Here($name) { Join-Path $dir $name }
function Answer($name, $text) {
	Set-Content -LiteralPath (Here "$name.tmp") -Value $text
	Move-Item -Force -LiteralPath (Here "$name.tmp") -Destination (Here $name)
}

$shot = $false
$closed = $false
while ((Get-Date) -lt $deadline -and -not (Test-Path (Here 'rc.txt'))) {
	if (-not $shot -and (Test-Path (Here 'shot.req'))) {
		$shot = $true
		try {
			# a DPI-unaware process sees scaled screen bounds and would capture only part of the desktop
			Add-Type -Namespace InsiderSmoke -Name User32 -MemberDefinition '[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();'
			[InsiderSmoke.User32]::SetProcessDPIAware() | Out-Null
			Add-Type -AssemblyName System.Windows.Forms, System.Drawing
			$b = [System.Windows.Forms.SystemInformation]::VirtualScreen
			$bmp = New-Object System.Drawing.Bitmap $b.Width, $b.Height
			$g = [System.Drawing.Graphics]::FromImage($bmp)
			$g.CopyFromScreen($b.Left, $b.Top, 0, 0, $bmp.Size)
			$bmp.Save((Here 'shot.tmp'), [System.Drawing.Imaging.ImageFormat]::Png)
			$g.Dispose()
			$bmp.Dispose()
			Move-Item -Force -LiteralPath (Here 'shot.tmp') -Destination (Here 'shot.png')
		} catch { Answer 'shot.err' "$_" }
	}
	if (-not $closed -and (Test-Path (Here 'close.req'))) {
		$closed = $true
		try {
			$p = Get-Process -Name insider | Where-Object { $_.Path -ieq $exe } | Select-Object -First 1
			if (-not $p) { throw "no insider.exe is running from $exe" }
			if (-not $p.CloseMainWindow()) { throw "insider.exe pid $($p.Id) has no main window to close" }
			Answer 'close.ok' $p.Id
		} catch { Answer 'close.err' "$_" }
	}
	Start-Sleep -Milliseconds 200
}
