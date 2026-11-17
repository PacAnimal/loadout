# Runs beside insider.exe in the desktop user's session (started by run.cmd). gui-smoke.sh runs as SYSTEM in
# session 0, where no window of this session is visible, so it asks for things by dropping request files here:
#   capture.req  a real screen copy of insider's window: window.png when this session is connected (Active),
#                unlocked, and insider's window is in front, else window.txt saying why it was skipped;
#                answered with capture.ok, or capture.err when the window could not be shown in front
#   close.req    close the window: answered with close.ok or close.err
$ErrorActionPreference = 'Stop'
$dir = $PSScriptRoot
$exe = Join-Path $dir 'insider.exe'
$deadline = (Get-Date).AddMinutes(5)

function Here($name) { Join-Path $dir $name }
function Answer($name, $text) {
	Set-Content -LiteralPath (Here "$name.tmp") -Value $text
	Move-Item -Force -LiteralPath (Here "$name.tmp") -Destination (Here $name)
}
# The `frame:` count of insider's dump (run.cmd points INSIDER_GUI_DUMP here); -1 while it has none.
# Opened sharing read, write AND delete, and closed at once: insider replaces dump.txt by renaming over it,
# which Windows refuses while any reader holds it open without delete sharing (Get-Content's default). A
# file that cannot be opened right now (mid-replace) counts as "no frame yet".
function Frame {
	try {
		$f = [System.IO.File]::Open((Here 'dump.txt'), 'Open', 'Read', 'ReadWrite, Delete')
	} catch { return -1 }
	# the reader owns the stream: disposing it closes the file too
	$r = New-Object System.IO.StreamReader $f
	try {
		while ($null -ne ($line = $r.ReadLine())) {
			if ($line -match '^frame: (\d+)') { return [long]$Matches[1] }
		}
		return -1
	} finally { $r.Dispose() }
}

function Insider {
	$p = Get-Process -Name insider | Where-Object { $_.Path -ieq $exe } | Select-Object -First 1
	if (-not $p) { throw "no insider.exe is running from $exe" }
	$p
}

Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class InsiderWin {
	[StructLayout(LayoutKind.Sequential)] public struct RECT { public int Left, Top, Right, Bottom; }
	[StructLayout(LayoutKind.Sequential)] public struct POINT { public int X, Y; }
	[DllImport("user32.dll")] public static extern bool GetClientRect(IntPtr h, out RECT r);
	[DllImport("user32.dll")] public static extern bool ClientToScreen(IntPtr h, ref POINT p);
	[DllImport("user32.dll")] public static extern bool IsIconic(IntPtr h);
	[DllImport("user32.dll")] public static extern bool ShowWindow(IntPtr h, int cmd);
	[DllImport("user32.dll")] public static extern bool SetForegroundWindow(IntPtr h);
	[DllImport("user32.dll")] public static extern bool SetWindowPos(IntPtr h, IntPtr after, int x, int y, int cx, int cy, uint flags);
	[DllImport("user32.dll")] public static extern IntPtr WindowFromPoint(POINT p);
	[DllImport("user32.dll")] public static extern IntPtr GetAncestor(IntPtr h, uint flags);
	[DllImport("user32.dll")] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
	[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
	[DllImport("user32.dll", SetLastError = true)] public static extern IntPtr OpenInputDesktop(uint flags, bool inherit, uint access);
	[DllImport("user32.dll")] public static extern bool SwitchDesktop(IntPtr desk);
	[DllImport("user32.dll")] public static extern bool CloseDesktop(IntPtr desk);
	[DllImport("user32.dll")] public static extern bool SetProcessDpiAwarenessContext(IntPtr ctx);
	[DllImport("user32.dll")] public static extern bool SetProcessDPIAware();
	[DllImport("wtsapi32.dll")] public static extern bool WTSQuerySessionInformation(IntPtr server, int session,
		int infoClass, out IntPtr buffer, out int bytes);
	[DllImport("wtsapi32.dll")] public static extern void WTSFreeMemory(IntPtr p);

	// WTS_CONNECTSTATE_CLASS of a session: 0 = WTSActive (a connected desktop)
	public static int State(int session) {
		IntPtr buf; int n;
		if (!WTSQuerySessionInformation(IntPtr.Zero, session, 14 /* WTSConnectState */, out buf, out n)) return -1;
		try { return Marshal.ReadInt32(buf); } finally { WTSFreeMemory(buf); }
	}

	// The input desktop is this session's own only while it is unlocked: locked, the input desktop is
	// Winlogon's secure desktop, which a user process cannot open or switch to. Any other failure to open
	// or switch to it is reported as locked too: a skipped capture, the safe side
	public static bool Locked() {
		IntPtr d = OpenInputDesktop(0, false, 0x0100 /* DESKTOP_SWITCHDESKTOP */);
		if (d == IntPtr.Zero) return true;
		try { return !SwitchDesktop(d); } finally { CloseDesktop(d); }
	}

	public static string Describe(IntPtr h) {
		var s = new StringBuilder(256);
		GetWindowText(h, s, s.Capacity);
		uint pid;
		GetWindowThreadProcessId(h, out pid);
		return "'" + s + "' (pid " + pid + ")";
	}
}
'@

# window coordinates and the screen copy in physical pixels: powershell.exe is DPI-unaware, which on a scaled
# display (RDP from a Retina Mac is usually 200 %) would give logical coordinates and a logical-size copy
if (-not [InsiderWin]::SetProcessDpiAwarenessContext([IntPtr](-4))) { [void][InsiderWin]::SetProcessDPIAware() }

# A screen copy of insider's client area into window.png, or the reason it was not taken in window.txt.
# CopyFromScreen copies what the desktop shows, so a window that presents nothing visible is caught, which
# insider's own canvas screenshot cannot do; it needs a connected, unlocked session with the window in front.
function Capture {
	$p = Insider
	$session = [System.Diagnostics.Process]::GetCurrentProcess().SessionId
	if ([InsiderWin]::State($session) -ne 0) { Answer 'window.txt' 'session disconnected'; return }
	$logonui = Get-Process -Name LogonUI -ErrorAction SilentlyContinue | Where-Object { $_.SessionId -eq $session }
	if ([InsiderWin]::Locked() -or $logonui) { Answer 'window.txt' 'session locked'; return }
	$h = $p.MainWindowHandle
	if ($h -eq [IntPtr]::Zero) { throw "insider.exe pid $($p.Id) has no main window" }
	# in front: restored, raised (a topmost round trip raises it even when the foreground lock refuses
	# SetForegroundWindow to a background process); then a frame presented after the raise is awaited
	$before = Frame
	[void][InsiderWin]::ShowWindow($h, $(if ([InsiderWin]::IsIconic($h)) { 9 } else { 5 }))  # SW_RESTORE / SW_SHOW
	[void][InsiderWin]::SetForegroundWindow($h)
	$flags = 0x0001 -bor 0x0002 -bor 0x0040  # SWP_NOSIZE | SWP_NOMOVE | SWP_SHOWWINDOW
	[void][InsiderWin]::SetWindowPos($h, [IntPtr](-1), 0, 0, 0, 0, $flags)  # HWND_TOPMOST
	[void][InsiderWin]::SetWindowPos($h, [IntPtr](-2), 0, 0, 0, 0, $flags)  # HWND_NOTOPMOST
	# a deadline poll of the real condition, not a sleep: the dump's frame count moves past $before
	$until = (Get-Date).AddSeconds(5)
	while ((Frame) -le $before) {
		if ((Get-Date) -ge $until) {
			throw "no frame presented within 5 s after raising the window (dump frame still $before)"
		}
		Start-Sleep -Milliseconds 50
	}
	$r = New-Object InsiderWin+RECT
	if (-not [InsiderWin]::GetClientRect($h, [ref]$r)) { throw 'GetClientRect failed' }
	$pt = New-Object InsiderWin+POINT
	if (-not [InsiderWin]::ClientToScreen($h, [ref]$pt)) { throw 'ClientToScreen failed' }
	$w = $r.Right - $r.Left; $hgt = $r.Bottom - $r.Top
	if ($w -le 0 -or $hgt -le 0) { throw "the window's client area is ${w}x${hgt}" }
	# a covered window cannot be evidence: the window under the client centre must be insider's
	$centre = New-Object InsiderWin+POINT
	$centre.X = $pt.X + [int]($w / 2); $centre.Y = $pt.Y + [int]($hgt / 2)
	$top = [InsiderWin]::GetAncestor([InsiderWin]::WindowFromPoint($centre), 2)  # GA_ROOT
	if ($top -ne $h) {
		$what = "covered: the window at the client centre is $([InsiderWin]::Describe($top)), not insider's"
		Answer 'window.txt' $what
		throw "insider's window could not be brought to the front ($what)"
	}
	$bmp = New-Object System.Drawing.Bitmap $w, $hgt
	try {
		$g = [System.Drawing.Graphics]::FromImage($bmp)
		try { $g.CopyFromScreen($pt.X, $pt.Y, 0, 0, $bmp.Size) } finally { $g.Dispose() }
		$bmp.Save((Here 'window.tmp.png'), [System.Drawing.Imaging.ImageFormat]::Png)
	} finally { $bmp.Dispose() }
	Move-Item -Force -LiteralPath (Here 'window.tmp.png') -Destination (Here 'window.png')
	Answer 'window.txt' "captured ${w}x${hgt} (window raised to the front, input focus moved to it)"
}

while ((Get-Date) -lt $deadline -and -not (Test-Path (Here 'rc.txt'))) {
	if (Test-Path (Here 'capture.req')) {
		Remove-Item -Force -LiteralPath (Here 'capture.req')
		try { Capture; Answer 'capture.ok' 'done' } catch { Answer 'capture.err' "$_" }
	}
	if (Test-Path (Here 'close.req')) {
		try {
			$p = Insider
			if (-not $p.CloseMainWindow()) { throw "insider.exe pid $($p.Id) has no main window to close" }
			Answer 'close.ok' $p.Id
		} catch { Answer 'close.err' "$_" }
		break
	}
	Start-Sleep -Milliseconds 200
}
