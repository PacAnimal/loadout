# Runs beside insider.exe in the desktop user's session (started by run.cmd). gui-smoke.sh runs as SYSTEM in
# session 0, where no window of this session is visible, so it asks for the close by dropping close.req here,
# and this answers with close.ok or close.err.
$ErrorActionPreference = 'Stop'
$dir = $PSScriptRoot
$exe = Join-Path $dir 'insider.exe'
$deadline = (Get-Date).AddMinutes(5)

function Here($name) { Join-Path $dir $name }
function Answer($name, $text) {
	Set-Content -LiteralPath (Here "$name.tmp") -Value $text
	Move-Item -Force -LiteralPath (Here "$name.tmp") -Destination (Here $name)
}

while ((Get-Date) -lt $deadline -and -not (Test-Path (Here 'rc.txt'))) {
	if (Test-Path (Here 'close.req')) {
		try {
			$p = Get-Process -Name insider | Where-Object { $_.Path -ieq $exe } | Select-Object -First 1
			if (-not $p) { throw "no insider.exe is running from $exe" }
			if (-not $p.CloseMainWindow()) { throw "insider.exe pid $($p.Id) has no main window to close" }
			Answer 'close.ok' $p.Id
		} catch { Answer 'close.err' "$_" }
		break
	}
	Start-Sleep -Milliseconds 200
}
