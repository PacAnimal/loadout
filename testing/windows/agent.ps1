# Runs beside loadout.exe in the desktop user's session (started by run.cmd). gui-smoke.ps1 runs as SYSTEM in
# session 0, where no window of this session is visible, so it asks for things by dropping request files here:
#   capture.req  a real screen copy of loadout's window: window.png (and backdrop.png, the same region with the
#                window hidden) when this session is connected (Active); "inactive" in it: with the focus on
#                the pattern window instead, loadout still in front of it,
#                unlocked, and loadout's window is in front, else window.txt saying why it was skipped;
#                answered with capture.ok, or capture.err when the window could not be shown in front
#   click.req    "X Y": a left click at client pixel X, Y of loadout's window, raised first: click.ok or click.err
#   close.req    close the window: answered with close.ok or close.err
#   agent.stop   stop at once (gui-smoke.ps1's cleanup)
# It runs until loadout has exited (run.cmd writes rc.txt), loadout.exe is gone for a grace period, or
# agent.stop appears, and logs what it did, every error with its stack, and why it stopped to agent.log.
$ErrorActionPreference = 'Stop'
$dir = $PSScriptRoot
$exe = Join-Path $dir 'loadout.exe'

function Here($name) { Join-Path $dir $name }
function Log($msg) {
	[System.IO.File]::AppendAllText((Here 'agent.log'), "$((Get-Date).ToString('yyyy-MM-dd HH:mm:ss.fff')) $msg`r`n")
}
function Fault($what, $err) {
	Log "$what failed: $err`r`n$($err.ScriptStackTrace)"
}
function Answer($name, $text) {
	Set-Content -LiteralPath (Here "$name.tmp") -Value $text
	Move-Item -Force -LiteralPath (Here "$name.tmp") -Destination (Here $name)
}
# Loadout's next frame as `name` (LOADOUT_GUI_SHOT writes canvas.png on request; run.cmd points it here),
# waited for by a deadline poll, not a sleep: the frame loadout presents right after the request.
function Shot($name) {
	$shot = Here 'canvas.png'
	Remove-Item -Force -LiteralPath $shot -ErrorAction SilentlyContinue
	Answer 'canvas.png.req' 'agent'
	$until = (Get-Date).AddSeconds(10)
	while (-not (Test-Path -LiteralPath $shot) -or (Test-Path -LiteralPath (Here 'canvas.png.req'))) {
		if ((Get-Date) -ge $until) { throw "loadout served no screenshot within 10 s (for $name)" }
		Start-Sleep -Milliseconds 20
	}
	Move-Item -Force -LiteralPath $shot -Destination (Here $name)
}

# The `frame:` count of loadout's dump (run.cmd points LOADOUT_GUI_DUMP here); -1 while it has none.
# Opened sharing read, write AND delete, and closed at once: loadout replaces dump.txt by renaming over it,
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

# loadout.exe running from this directory, or $null
function Running {
	Get-Process -Name loadout -ErrorAction SilentlyContinue | Where-Object { $_.Path -ieq $exe } | Select-Object -First 1
}
function Loadout {
	$p = Running
	if (-not $p) { throw "no loadout.exe is running from $exe" }
	$p
}

# Loadout's window: its process's one visible, unowned top-level window, found by enumerating them, not by
# Process.MainWindowHandle, which is cached and goes stale when loadout replaces its window (on the switch
# to the CPU painter). While a replaced window is still there (two of them), or before the first one is,
# it polls until a deadline; never a sleep standing in for the condition.
function Window($p) {
	$until = (Get-Date).AddSeconds(10)
	while ($true) {
		$found = @([LoadoutWin]::TopWindows([uint32]$p.Id))
		if ($found.Count -eq 1) { return $found[0] }
		if ((Get-Date) -ge $until) {
			$all = ($found | ForEach-Object { "$_ $([LoadoutWin]::Describe($_))" }) -join '; '
			throw "loadout.exe pid $($p.Id) has $($found.Count) visible top-level windows after 10 s, not one: $all"
		}
		Start-Sleep -Milliseconds 50
	}
}

Add-Type -AssemblyName System.Drawing
Add-Type @'
using System;
using System.Runtime.InteropServices;
using System.Text;
public static class LoadoutWin {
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
	[StructLayout(LayoutKind.Sequential)] public struct MONITORINFO { public int cbSize; public RECT rcMonitor, rcWork; public uint dwFlags; }
	[DllImport("user32.dll")] public static extern IntPtr MonitorFromWindow(IntPtr h, uint flags);
	[DllImport("user32.dll")] public static extern bool GetMonitorInfo(IntPtr m, ref MONITORINFO mi);
	[DllImport("user32.dll")] public static extern int GetWindowText(IntPtr h, StringBuilder s, int n);
	[DllImport("user32.dll")] public static extern uint GetWindowThreadProcessId(IntPtr h, out uint pid);
	public delegate bool EnumProc(IntPtr h, IntPtr arg);
	[DllImport("user32.dll")] public static extern bool EnumWindows(EnumProc f, IntPtr arg);
	[DllImport("user32.dll")] public static extern bool IsWindowVisible(IntPtr h);
	[DllImport("user32.dll")] public static extern IntPtr GetWindow(IntPtr h, uint cmd);
	[DllImport("user32.dll", SetLastError = true)] public static extern bool PostMessage(IntPtr h, uint msg, IntPtr w, IntPtr l);
	[DllImport("user32.dll")] public static extern int GetClassName(IntPtr h, StringBuilder s, int n);

	[DllImport("user32.dll")] public static extern int GetWindowLong(IntPtr h, int index);
	[DllImport("dwmapi.dll")] public static extern int DwmSetWindowAttribute(IntPtr h, int attr, ref int value, int size);
	[DllImport("dwmapi.dll")] public static extern int DwmFlush();
	[DllImport("user32.dll")] public static extern bool SetCursorPos(int x, int y);
	[DllImport("user32.dll")] public static extern IntPtr GetForegroundWindow();
	[DllImport("user32.dll")] public static extern void keybd_event(byte vk, byte scan, uint flags, UIntPtr extra);
	[DllImport("user32.dll")] public static extern void mouse_event(uint flags, int dx, int dy, uint data, UIntPtr extra);

	// the visible top-level windows of process pid that no other window owns, that are not tool windows
	// and have a client area: an app window, not a helper (winit's own "Winit Thread Event Target" is
	// visible, but has no client area)
	public static IntPtr[] TopWindows(uint pid) {
		var found = new System.Collections.Generic.List<IntPtr>();
		EnumWindows((h, arg) => {
			uint owner;
			GetWindowThreadProcessId(h, out owner);
			if (owner != pid || !IsWindowVisible(h) || GetWindow(h, 4 /* GW_OWNER */) != IntPtr.Zero) return true;
			if ((GetWindowLong(h, -20 /* GWL_EXSTYLE */) & 0x80 /* WS_EX_TOOLWINDOW */) != 0) return true;
			RECT r;
			if (GetClientRect(h, out r) && r.Right > r.Left && r.Bottom > r.Top) found.Add(h);
			return true;
		}, IntPtr.Zero);
		return found.ToArray();
	}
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
		if (!WTSQuerySessionInformation(IntPtr.Zero, session, 8 /* WTSConnectState */, out buf, out n)) return -1;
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
		var c = new StringBuilder(256);
		GetClassName(h, c, c.Capacity);
		return "'" + s + "' (class " + c + ", pid " + pid + ")";
	}
}
'@

# window coordinates and the screen copy in physical pixels: powershell.exe is DPI-unaware, which on a scaled
# display (RDP from a Retina Mac is usually 200 %) would give logical coordinates and a logical-size copy
if (-not [LoadoutWin]::SetProcessDpiAwarenessContext([IntPtr](-4))) { [void][LoadoutWin]::SetProcessDPIAware() }

# Window $h in front: restored, raised (a topmost round trip raises it even when the foreground lock refuses
# SetForegroundWindow to a background process)
function Raise($h) {
	[void][LoadoutWin]::ShowWindow($h, $(if ([LoadoutWin]::IsIconic($h)) { 9 } else { 5 }))  # SW_RESTORE / SW_SHOW
	[void][LoadoutWin]::SetForegroundWindow($h)
	if ([LoadoutWin]::GetForegroundWindow() -ne $h) {
		# refused (the foreground lock): an Alt tap lets this background process hand the foreground on; only
		# then, as a lone Alt can put a window in menu mode
		[LoadoutWin]::keybd_event(0x12, 0, 0, [UIntPtr]::Zero); [LoadoutWin]::keybd_event(0x12, 0, 2, [UIntPtr]::Zero)
		[void][LoadoutWin]::SetForegroundWindow($h)
	}
	$flags = 0x0001 -bor 0x0002 -bor 0x0040  # SWP_NOSIZE | SWP_NOMOVE | SWP_SHOWWINDOW
	[void][LoadoutWin]::SetWindowPos($h, [IntPtr](-1), 0, 0, 0, 0, $flags)  # HWND_TOPMOST
	[void][LoadoutWin]::SetWindowPos($h, [IntPtr](-2), 0, 0, 0, 0, $flags)  # HWND_NOTOPMOST
}

# A screen copy of loadout's client area into window.png, or the reason it was not taken in window.txt.
# CopyFromScreen copies what the desktop shows, so a window that presents nothing visible is caught, which
# loadout's own canvas screenshot cannot do; it needs a connected, unlocked session with the window in front.
function Capture([bool]$Inactive) {
	$p = Loadout
	$session = [System.Diagnostics.Process]::GetCurrentProcess().SessionId
	if ([LoadoutWin]::State($session) -ne 0) { Answer 'window.txt' 'session disconnected'; return }
	$logonui = Get-Process -Name LogonUI -ErrorAction SilentlyContinue | Where-Object { $_.SessionId -eq $session }
	if ([LoadoutWin]::Locked() -or $logonui) { Answer 'window.txt' 'session locked'; return }
	$h = Window $p
	Log "capture: loadout pid $($p.Id), window $h"
	# in front, then a frame presented after the raise is awaited
	$before = Frame
	Raise $h
	# a window larger than the work area (its default size on a small or high-scale screen) is maximised: the
	# copy must show all of the client area
	$cr = New-Object LoadoutWin+RECT
	$wmi = New-Object LoadoutWin+MONITORINFO
	$wmi.cbSize = [System.Runtime.InteropServices.Marshal]::SizeOf($wmi)
	if ([LoadoutWin]::GetClientRect($h, [ref]$cr) -and
		[LoadoutWin]::GetMonitorInfo([LoadoutWin]::MonitorFromWindow($h, 2), [ref]$wmi) -and
		(($cr.Right - $cr.Left) -gt ($wmi.rcWork.Right - $wmi.rcWork.Left) -or
			($cr.Bottom - $cr.Top) -gt ($wmi.rcWork.Bottom - $wmi.rcWork.Top))) {
		Log 'capture: the window is larger than the work area, maximising it'
		[void][LoadoutWin]::ShowWindow($h, 3)  # SW_MAXIMIZE
	}
	if ($Inactive) {
		# the foreground to the pattern window (testing/windows/run.cmd's), loadout still above it
		$pat = Get-Process pattern -ErrorAction SilentlyContinue | Where-Object Path -eq (Here 'pattern.exe') |
			Select-Object -First 1
		if (-not $pat -or $pat.MainWindowHandle -eq [IntPtr]::Zero) { throw 'no pattern window to give the focus to' }
		[LoadoutWin]::keybd_event(0x12, 0, 0, [UIntPtr]::Zero); [LoadoutWin]::keybd_event(0x12, 0, 2, [UIntPtr]::Zero)
		[void][LoadoutWin]::SetForegroundWindow($pat.MainWindowHandle)
		$flags = 0x0001 -bor 0x0002 -bor 0x0010 -bor 0x0040  # SWP_NOSIZE | SWP_NOMOVE | SWP_NOACTIVATE | SWP_SHOWWINDOW
		[void][LoadoutWin]::SetWindowPos($h, [IntPtr](-1), 0, 0, 0, 0, $flags)  # HWND_TOPMOST
		[void][LoadoutWin]::SetWindowPos($h, [IntPtr](-2), 0, 0, 0, 0, $flags)  # HWND_NOTOPMOST
		if ([LoadoutWin]::GetForegroundWindow() -eq $h) { throw 'loadout kept the focus' }
	}
	# with blur set, the copy waits for loadout to have shown it for this focus (Windows blurs only behind the
	# focused window): the level set when focused, none when not, as the dump reports it after its present
	$until = (Get-Date).AddSeconds(10)
	while ($null -eq ($set = Blur)) {
		if ((Get-Date) -ge $until) { throw 'the dump could not be read within 10 s' }
		Start-Sleep -Milliseconds 50
	}
	if ($set.Count -eq 2 -and $set[0] -gt 0) {
		if (-not $Inactive -and [LoadoutWin]::GetForegroundWindow() -ne $h) { throw 'loadout did not get the focus' }
		$want = if ($Inactive) { 0 } else { $set[0] }
		$until = (Get-Date).AddSeconds(10)
		# $null: the read met loadout's rename of the dump, so not yet
		while (-not ($b = Blur) -or $b[1] -ne $want) {
			if ((Get-Date) -ge $until) {
				throw "the dump does not show blur $want for this focus within 10 s: $(if ($b) { $b -join ', ' } else { '<none>' })"
			}
			Start-Sleep -Milliseconds 50
		}
	}
	# a deadline poll of the real condition, not a sleep: the dump's frame count moves past $before
	$until = (Get-Date).AddSeconds(5)
	while ((Frame) -le $before) {
		if ((Get-Date) -ge $until) {
			throw "no frame presented within 5 s after raising the window (dump frame still $before)"
		}
		Start-Sleep -Milliseconds 50
	}
	$r = New-Object LoadoutWin+RECT
	if (-not [LoadoutWin]::GetClientRect($h, [ref]$r)) { throw 'GetClientRect failed' }
	$pt = New-Object LoadoutWin+POINT
	if (-not [LoadoutWin]::ClientToScreen($h, [ref]$pt)) { throw 'ClientToScreen failed' }
	$w = $r.Right - $r.Left; $hgt = $r.Bottom - $r.Top
	if ($w -le 0 -or $hgt -le 0) { throw "the window's client area is ${w}x${hgt}" }
	# only what the desktop really shows of the client area: on the monitor and clear of the taskbar
	# (its work area); off-screen parts would read black and the taskbar would read as content
	$mi = New-Object LoadoutWin+MONITORINFO
	$mi.cbSize = [System.Runtime.InteropServices.Marshal]::SizeOf($mi)
	$mon = [LoadoutWin]::MonitorFromWindow($h, 2)  # MONITOR_DEFAULTTONEAREST
	if (-not [LoadoutWin]::GetMonitorInfo($mon, [ref]$mi)) { throw 'GetMonitorInfo failed' }
	$work = $mi.rcWork
	$x0 = [math]::Max($pt.X, $work.Left); $y0 = [math]::Max($pt.Y, $work.Top)
	$x1 = [math]::Min($pt.X + $w, $work.Right); $y1 = [math]::Min($pt.Y + $hgt, $work.Bottom)
	$cw = $x1 - $x0; $ch = $y1 - $y0
	$share = if ($cw -gt 0 -and $ch -gt 0) { [math]::Round(100.0 * $cw * $ch / ($w * $hgt), 1) } else { 0 }
	$clip = "client ${w}x${hgt} at $($pt.X),$($pt.Y); work area $($work.Left),$($work.Top)-$($work.Right),$($work.Bottom); visible ${cw}x${ch} at client $($x0 - $pt.X),$($y0 - $pt.Y) ($share %)"
	if ($share -lt 50) {
		Answer 'window.txt' "too little on screen: $clip"
		throw "under half of loadout's client area is on screen clear of the taskbar ($clip)"
	}
	# a covered window cannot be evidence: loadout's window must be the one under the centre and under
	# each corner of the visible part (inset a few pixels from its edges)
	$inset = 8
	# each coordinate in parentheses: in a list the comma binds tighter than + and -
	$probes = @(
		@([int](($x0 + $x1) / 2), [int](($y0 + $y1) / 2)),
		@(($x0 + $inset), ($y0 + $inset)), @(($x1 - 1 - $inset), ($y0 + $inset)),
		@(($x0 + $inset), ($y1 - 1 - $inset)), @(($x1 - 1 - $inset), ($y1 - 1 - $inset)))
	foreach ($q in $probes) {
		$at = New-Object LoadoutWin+POINT
		$at.X = $q[0]; $at.Y = $q[1]
		$top = [LoadoutWin]::GetAncestor([LoadoutWin]::WindowFromPoint($at), 2)  # GA_ROOT
		if ($top -ne $h) {
			$what = "covered: the window at $($at.X),$($at.Y) is $([LoadoutWin]::Describe($top)), not loadout's"
			Answer 'window.txt' $what
			throw "loadout's window could not be brought to the front ($what)"
		}
	}
	# loadout's own frames around the screen copy: the live values (percentages, meters, process rows)
	# change between frames, and the desktop may lag the latest present by a frame. So three shots, prev,
	# before and after, with the copy between before and after. Loadout writes the dump (its present count)
	# before it serves a shot, so the count read after each shot is that shot's frame. The copy counts only
	# when prev, before and after are at most one present apart each: then no other frame was presented in
	# between, and the screen shows one of the three. Otherwise it is taken again, until a deadline (a poll,
	# not a sleep).
	# First a reference frame at least 5 s older than the copy: the sampler changes values every ~500 ms,
	# so the screen must differ from it where loadout's frames do (a frozen window would not). 2 s often
	# left fewer changed blocks than compare-shot.ps1 asks for (a capture again then); waited for
	# by a poll on the clock and on the dump's frame count (frames presented since), up to a deadline.
	Shot 'canvas-ref.png'
	$refFrame = Frame
	$refAt = Get-Date
	$until = $refAt.AddSeconds(15)
	while (((Get-Date) - $refAt).TotalSeconds -lt 5 -or (Frame) -le $refFrame) {
		if ((Get-Date) -ge $until) { throw "loadout presented no frame in 15 s after the reference frame $refFrame" }
		Start-Sleep -Milliseconds 50
	}
	$until = (Get-Date).AddSeconds(30)
	$tries = 0
	# loadout holds its frame meanwhile (canvas.png.hold, LOADOUT_GUI_SHOT's seam), so the copy and the shots
	# around it show one frame whatever loadout's frame rate; DWM composes it twice before the copy
	Answer 'canvas.png.hold' 'agent'
	[void][LoadoutWin]::DwmFlush(); [void][LoadoutWin]::DwmFlush()
	try {
		while ($true) {
			$tries++
			Shot 'canvas-prev.png'
			$prev = Frame
			Shot 'canvas-before.png'
			$shown = Frame
			$bmp = New-Object System.Drawing.Bitmap $cw, $ch
			try {
				$g = [System.Drawing.Graphics]::FromImage($bmp)
				try { $g.CopyFromScreen($x0, $y0, 0, 0, $bmp.Size) } finally { $g.Dispose() }
				Shot 'canvas-after.png'
				$now = Frame
				if ($prev -ge 0 -and ($shown - $prev) -le 1 -and ($now - $shown) -le 1) {
					$bmp.Save((Here 'window.tmp.png'), [System.Drawing.Imaging.ImageFormat]::Png)
					break
				}
			} finally { $bmp.Dispose() }
			if ((Get-Date) -ge $until) {
				throw "no clean screen copy in $tries tries in 30 s (last: frames $prev, $shown, $now)"
			}
		}
	} finally {
		Remove-Item -Force -LiteralPath (Here 'canvas.png.hold') -ErrorAction SilentlyContinue
	}
	# what shows through the translucent window: the same region with the window hidden, without DWM's hide
	# animation, once DWM has composed the desktop without it (two composition passes)
	$off = 1
	[void][LoadoutWin]::DwmSetWindowAttribute($h, 3, [ref]$off, 4)  # DWMWA_TRANSITIONS_FORCEDISABLED
	[void][LoadoutWin]::ShowWindow($h, 0)  # SW_HIDE
	try {
		[void][LoadoutWin]::DwmFlush(); [void][LoadoutWin]::DwmFlush()
		$bmp = New-Object System.Drawing.Bitmap $cw, $ch
		try {
			$g = [System.Drawing.Graphics]::FromImage($bmp)
			try { $g.CopyFromScreen($x0, $y0, 0, 0, $bmp.Size) } finally { $g.Dispose() }
			$bmp.Save((Here 'backdrop.png'), [System.Drawing.Imaging.ImageFormat]::Png)
		} finally { $bmp.Dispose() }
	} finally {
		[void][LoadoutWin]::ShowWindow($h, 5)  # SW_SHOW
		[void][LoadoutWin]::SetForegroundWindow($h)
	}
	# where window.png sits in those frames
	Answer 'window-clip.txt' "$($x0 - $pt.X) $($y0 - $pt.Y) $cw $ch"
	Move-Item -Force -LiteralPath (Here 'window.tmp.png') -Destination (Here 'window.png')
	Answer 'window.txt' "captured ${cw}x${ch} ($clip; window raised to the front, input focus moved to it; frames $prev, $shown, $now, try $tries; reference frame $refFrame, $([math]::Round(((Get-Date) - $refAt).TotalSeconds, 1)) s before)"
}

# The dump's `blur: available, level <set>, shown <shown>` as (set, shown); an empty array without blur, $null
# when the dump could not be read (loadout's rename of it in between)
function Blur {
	try {
		$f = [System.IO.File]::Open((Here 'dump.txt'), 'Open', 'Read', 'ReadWrite, Delete')
	} catch { return $null }
	$r = New-Object System.IO.StreamReader $f
	try {
		while ($null -ne ($line = $r.ReadLine())) {
			if ($line -match '^blur: available, level (\d+), shown (\d+)') { return @([int]$Matches[1], [int]$Matches[2]) }
		}
		return , @()
	} finally { $r.Dispose() }
}

# loadout.exe is gone for good when it has not been seen for this long: at the start (run.cmd starts it
# after this script) a cold start may take a while; once it ran, a moment covers a process lookup that
# missed it
$startGrace = 60
$grace = 5
$seen = $false
$lastSeen = Get-Date
Log "agent pid $PID started in session $([System.Diagnostics.Process]::GetCurrentProcess().SessionId) for $exe"
try {
	while ($true) {
		if (Test-Path (Here 'rc.txt')) { Log "stopping: loadout exited (rc.txt: $((Get-Content -Raw (Here 'rc.txt')).Trim()))"; break }
		if (Test-Path (Here 'agent.stop')) { Log 'stopping: agent.stop'; break }
		if (Running) {
			if (-not $seen) { Log 'loadout.exe is running' }
			$seen = $true; $lastSeen = Get-Date
		} elseif (((Get-Date) - $lastSeen).TotalSeconds -ge $(if ($seen) { $grace } else { $startGrace })) {
			Log "stopping: loadout.exe $(if ($seen) { "gone for $grace s" } else { "not started within $startGrace s" })"
			break
		}
		if (Test-Path (Here 'capture.req')) {
			# an empty request reads as $null
			$inactive = "$(Get-Content -Raw -LiteralPath (Here 'capture.req'))".Trim() -eq 'inactive'
			Remove-Item -Force -LiteralPath (Here 'capture.req')
			Log 'capture.req'
			try { Capture $inactive; Answer 'capture.ok' 'done'; Log 'capture.ok' } catch { Fault 'capture' $_; Answer 'capture.err' "$_" }
		}
		if (Test-Path (Here 'click.req')) {
			$at = (Get-Content -Raw -LiteralPath (Here 'click.req')).Trim() -split '\s+'
			Remove-Item -Force -LiteralPath (Here 'click.req')
			Log "click.req $at"
			try {
				$h = Window (Loadout)
				Raise $h
				$pt = New-Object LoadoutWin+POINT
				$pt.X = [int]$at[0]; $pt.Y = [int]$at[1]
				if (-not [LoadoutWin]::ClientToScreen($h, [ref]$pt)) { throw 'ClientToScreen failed' }
				[void][LoadoutWin]::SetCursorPos($pt.X, $pt.Y)
				[LoadoutWin]::mouse_event(0x0002, 0, 0, 0, [UIntPtr]::Zero)  # MOUSEEVENTF_LEFTDOWN
				[LoadoutWin]::mouse_event(0x0004, 0, 0, 0, [UIntPtr]::Zero)  # MOUSEEVENTF_LEFTUP
				Answer 'click.ok' "$($pt.X) $($pt.Y)"
				Log "click.ok at screen $($pt.X),$($pt.Y)"
			} catch { Fault 'click' $_; Answer 'click.err' "$_" }
		}
		if (Test-Path (Here 'close.req')) {
			Remove-Item -Force -LiteralPath (Here 'close.req')
			Log 'close.req'
			try {
				$p = Loadout
				$h = Window $p
				# WM_CLOSE to the window itself: what its close button sends
				if (-not [LoadoutWin]::PostMessage($h, 0x0010, [IntPtr]::Zero, [IntPtr]::Zero)) {
					throw "PostMessage(WM_CLOSE) to window $h failed (error $([System.Runtime.InteropServices.Marshal]::GetLastWin32Error()))"
				}
				Answer 'close.ok' $p.Id
				Log "close.ok: WM_CLOSE posted to window $h of pid $($p.Id)"
			} catch { Fault 'close' $_; Answer 'close.err' "$_" }
		}
		Start-Sleep -Milliseconds 200
	}
} catch {
	Fault 'agent' $_
	throw
}
