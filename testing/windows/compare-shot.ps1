# Compares a screen copy of loadout's window (agent.ps1's window.png: the visible part of the client
# area) with the same region of the frames loadout wrote itself (LOADOUT_GUI_SHOT), as SYSTEM.
#   powershell.exe -File compare-shot.ps1 <window.png> <ref.png> <prev.png> <before.png> <after.png> <x> <y> <w> <h> <backdrop.png>
# ref: loadout's frame from at least 5 s before the screen copy (agent.ps1 takes it first);
# prev / before / after: loadout's frames around the screen copy (agent.ps1 asks for all three; the copy
# is taken while before's frame is the latest presented, so the desktop shows it or, lagging, prev's);
# x, y, w, h: where window.png sits in them (agent.ps1's window-clip.txt); backdrop (optional): the same screen
# region with the window hidden (agent.ps1), what a translucent window shows through; without it (a blurred
# window, which shows the desktop changed) the translucent part is not checked.
#
# Live values (percentages, meters, process rows) change
# from frame to frame and graphs scroll a pixel or so, so pixels are not compared one by one: all three
# are reduced to 8x8-pixel block means, over the pixels loadout's frame (before) has opaque: in a translucent
# window (windowOpacity) the desktop shows through the rest. A block with fewer than 8 of them is not
# compared. A block is content where either frame's mean differs from the
# background (the most common colour) by more than the tolerance. A content block is stable when the
# three frames' means agree within the tolerance: only those are well defined at the moment of the
# screen copy; volatile ones (a value changed in between) are skipped and counted. A stable block matches
# when the screen's mean is within the tolerance of the frames'. Passes when at least 2 % of all blocks
# are stable content (the frames show something), stable blocks are at least half of the content (the
# skipped part cannot hide much), and at least 98 % of the stable blocks match. A window that shows
# nothing, or shows the taskbar or another window, matches the background, not the content: it fails.
#
# Most stable blocks are static chrome (labels, borders), which a frozen window (one stuck on an older
# frame) shows as well. So the live blocks count apart: stable blocks whose mean differs from ref's by
# more than the tolerance, i.e. what changed in the last 5 s or more. At least max(40, 0.2 % of all
# blocks) must be live, and at least 98 % of them must match the screen. Exit code 2 (not 1) when only
# the live count is short: nothing changed lately, and the caller may capture again.
#
# The translucent part counts apart: blocks where loadout's frame has no opaque pixel and the three frames
# agree. Each frame pixel composited (straight alpha, as DWM blends) over the backdrop gives the block mean the
# screen must show; at least 98 % of those blocks must match. A surface under the window's content that is
# not the desktop (a stale GDI surface) shows there.
param([string]$Window, [string]$Ref, [string]$Prev, [string]$Before, [string]$After, [int]$X, [int]$Y, [int]$W, [int]$H,
	[string]$Backdrop)
$ErrorActionPreference = 'Stop'
Add-Type -AssemblyName System.Drawing

$Block = 8
$Tolerance = 24

# 32bpp pixels of a PNG read through a stream shared for read, write and delete, closed at once (loadout
# replaces canvas.png by renaming over it, which a reader without delete sharing would block)
function Pixels($path) {
	$f = [System.IO.File]::Open($path, 'Open', 'Read', 'ReadWrite, Delete')
	try {
		$mem = New-Object System.IO.MemoryStream
		$f.CopyTo($mem)
	} finally { $f.Dispose() }
	$mem.Position = 0
	$bmp = New-Object System.Drawing.Bitmap $mem
	try {
		$rect = New-Object System.Drawing.Rectangle 0, 0, $bmp.Width, $bmp.Height
		$data = $bmp.LockBits($rect, [System.Drawing.Imaging.ImageLockMode]::ReadOnly,
			[System.Drawing.Imaging.PixelFormat]::Format32bppArgb)
		try {
			$bytes = New-Object byte[] ($data.Stride * $bmp.Height)
			[System.Runtime.InteropServices.Marshal]::Copy($data.Scan0, $bytes, 0, $bytes.Length)
			@{ Bytes = $bytes; Stride = $data.Stride; Width = $bmp.Width; Height = $bmp.Height }
		} finally { $bmp.UnlockBits($data) }
	} finally { $bmp.Dispose(); $mem.Dispose() }
}

# The pixel work in C# (interpreted PowerShell loops took minutes over a 2560x1600 clip). Kept to C# 5,
# what Windows PowerShell's Add-Type compiles.
Add-Type @'
using System;
using System.Collections.Generic;
public static class BlockCompare {
	// mean B, G, R of the size x size block at (bx, by) of the 32bpp image bytes/stride, offset by (ox, oy),
	// over the pixels mask (a frame, offset by (mx, my)) has opaque (callers make sure there are some)
	static double[] Mean(byte[] bytes, int stride, int ox, int oy, int bx, int by, int size,
			byte[] mask, int mstride, int mx, int my) {
		long b = 0, g = 0, r = 0, n = 0;
		for (int y = by; y < by + size; y++) {
			int i = (oy + y) * stride + 4 * (ox + bx);
			int m = (my + y) * mstride + 4 * (mx + bx) + 3;
			for (int x = 0; x < size; x++, i += 4, m += 4) {
				if (mask[m] != 255) continue;
				b += bytes[i]; g += bytes[i + 1]; r += bytes[i + 2]; n++;
			}
		}
		return new double[] { b / (double)n, g / (double)n, r / (double)n };
	}

	// the opaque pixels of the block at (bx, by) of the frame can, offset by (ox, oy)
	static int Opaque(byte[] can, int stride, int ox, int oy, int bx, int by, int size) {
		int n = 0;
		for (int y = by; y < by + size; y++) {
			int m = (oy + y) * stride + 4 * (ox + bx) + 3;
			for (int x = 0; x < size; x++, m += 4) if (can[m] == 255) n++;
		}
		return n;
	}

	// mean B, G, R of the block at (bx, by) of frame can (offset by (ox, oy)) composited over back (at 0, 0)
	static double[] Over(byte[] can, int stride, int ox, int oy, byte[] back, int bstride, int bx, int by, int size) {
		double b = 0, g = 0, r = 0;
		for (int y = by; y < by + size; y++) {
			int i = (oy + y) * stride + 4 * (ox + bx);
			int j = y * bstride + 4 * bx;
			for (int x = 0; x < size; x++, i += 4, j += 4) {
				int a = can[i + 3];
				b += (can[i] * a + back[j] * (255 - a)) / 255.0;
				g += (can[i + 1] * a + back[j + 1] * (255 - a)) / 255.0;
				r += (can[i + 2] * a + back[j + 2] * (255 - a)) / 255.0;
			}
		}
		int n = size * size;
		return new double[] { b / n, g / n, r / n };
	}

	// mean B, G, R of the block at (bx, by) of the 32bpp image bytes/stride
	static double[] Plain(byte[] bytes, int stride, int bx, int by, int size) {
		long b = 0, g = 0, r = 0;
		for (int y = by; y < by + size; y++) {
			int i = y * stride + 4 * bx;
			for (int x = 0; x < size; x++, i += 4) { b += bytes[i]; g += bytes[i + 1]; r += bytes[i + 2]; }
		}
		double n = size * size;
		return new double[] { b / n, g / n, r / n };
	}

	// translucent blocks and those the screen shows as the frame over the backdrop: see compare-shot.ps1
	public static int[] Translucent(byte[] win, int winStride, byte[] back, int backStride, byte[] pre, byte[] can,
			byte[] aft, int stride, int x, int y, int w, int h, int size, double tol) {
		int blocks = 0, matched = 0;
		for (int by = 0; by + size <= h; by += size) {
			for (int bx = 0; bx + size <= w; bx += size) {
				if (Opaque(can, stride, x, y, bx, by, size) > 0) continue;
				var c = Over(can, stride, x, y, back, backStride, bx, by, size);
				if (!Near(c, Over(aft, stride, x, y, back, backStride, bx, by, size), tol) ||
					!Near(c, Over(pre, stride, x, y, back, backStride, bx, by, size), tol)) continue;
				blocks++;
				if (Near(Plain(win, winStride, bx, by, size), c, tol)) matched++;
			}
		}
		return new int[] { blocks, matched };
	}

	static bool Near(double[] p, double[] q, double tol) {
		return Math.Abs(p[0] - q[0]) <= tol && Math.Abs(p[1] - q[1]) <= tol && Math.Abs(p[2] - q[2]) <= tol;
	}

	// the most common colour (B, G, R) of the w x h region at (x, y) on a grid of every 4th pixel
	public static int[] Background(byte[] bytes, int stride, int x, int y, int w, int h) {
		var counts = new Dictionary<int, int>();
		int best = 0, bestCount = 0;
		for (int yy = 0; yy < h; yy += 4) {
			for (int xx = 0; xx < w; xx += 4) {
				int c = BitConverter.ToInt32(bytes, (y + yy) * stride + 4 * (x + xx)) & 0xFFFFFF;
				int n;
				counts.TryGetValue(c, out n);
				counts[c] = ++n;
				if (n > bestCount) { best = c; bestCount = n; }
			}
		}
		return new int[] { best & 0xFF, (best >> 8) & 0xFF, (best >> 16) & 0xFF };
	}

	// a block with fewer opaque pixels in the frame is not compared: the desktop shows through it
	const int MinOpaque = 8;

	// blocks, content, stable, matched: see the header of compare-shot.ps1
	public static int[] Count(byte[] win, int winStride, byte[] refb, byte[] pre, byte[] can, byte[] aft, int stride,
			int x, int y, int w, int h, int size, double tol, int[] bg) {
		var bgc = new double[] { bg[0], bg[1], bg[2] };
		int blocks = 0, content = 0, stable = 0, matched = 0, live = 0, liveMatched = 0;
		for (int by = 0; by + size <= h; by += size) {
			for (int bx = 0; bx + size <= w; bx += size) {
				blocks++;
				if (Opaque(can, stride, x, y, bx, by, size) < MinOpaque) continue;
				var c = Mean(can, stride, x, y, bx, by, size, can, stride, x, y);
				var a = Mean(aft, stride, x, y, bx, by, size, can, stride, x, y);
				if (Near(c, bgc, tol) && Near(a, bgc, tol)) continue;
				content++;
				if (!Near(c, a, tol) || !Near(c, Mean(pre, stride, x, y, bx, by, size, can, stride, x, y), tol)) continue;
				stable++;
				bool match = Near(Mean(win, winStride, 0, 0, bx, by, size, can, stride, x, y), c, tol);
				if (match) matched++;
				if (Near(c, Mean(refb, stride, x, y, bx, by, size, can, stride, x, y), tol)) continue;
				live++;
				if (match) liveMatched++;
			}
		}
		return new int[] { blocks, content, stable, matched, live, liveMatched };
	}
}
'@

# (PowerShell names are case-insensitive: $ref would be the [string] parameter $Ref, which turns an
# image assigned to it into a string)
$win = Pixels $Window
$refImg = Pixels $Ref
$pre = Pixels $Prev
$can = Pixels $Before
$aft = Pixels $After
if ($win.Width -ne $W -or $win.Height -ne $H) {
	throw "window.png is $($win.Width)x$($win.Height), the clip says ${W}x${H}"
}
foreach ($f in @($refImg, $pre, $can, $aft)) {
	if ($X -lt 0 -or $Y -lt 0 -or ($X + $W) -gt $f.Width -or ($Y + $H) -gt $f.Height) {
		throw "the clip ${W}x${H}+${X}+${Y} is outside loadout's frame ($($f.Width)x$($f.Height))"
	}
}

foreach ($f in @($refImg, $pre, $aft)) {
	if ($f.Stride -ne $can.Stride) { throw "loadout's frames differ in size ($($f.Width)x$($f.Height), $($can.Width)x$($can.Height))" }
}
# the canvas region's background: its most common colour on a sparse grid
$bg = [BlockCompare]::Background($can.Bytes, $can.Stride, $X, $Y, $W, $H)
$n = [BlockCompare]::Count($win.Bytes, $win.Stride, $refImg.Bytes, $pre.Bytes, $can.Bytes, $aft.Bytes, $can.Stride,
	$X, $Y, $W, $H, $Block, $Tolerance, $bg)
$blocks = $n[0]; $content = $n[1]; $stable = $n[2]; $matched = $n[3]; $live = $n[4]; $liveMatched = $n[5]
$liveMin = [math]::Max(40, [math]::Ceiling(0.002 * $blocks))
$livePct = [math]::Round(100.0 * $liveMatched / [math]::Max($live, 1), 1)
$volatile = $content - $stable
$stablePct = [math]::Round(100.0 * $stable / [math]::Max($blocks, 1), 1)
$stableShare = [math]::Round(100.0 * $stable / [math]::Max($content, 1), 1)
$matchPct = [math]::Round(100.0 * $matched / [math]::Max($stable, 1), 1)
Write-Output ("{0} blocks of {1}px, {2} content, {3} of them stable ({4} % of content, {5} % of all blocks), {6} volatile skipped; {7} stable match the screen ({8} %); {10} live (changed since the reference, at least {11} needed), {12} of them match ({13} %), tolerance {9}" -f
	$blocks, $Block, $content, $stable, $stableShare, $stablePct, $volatile, $matched, $matchPct, $Tolerance,
	$live, $liveMin, $liveMatched, $livePct)
if ($stablePct -lt 2) { throw "loadout's frames show almost no stable content in the compared region ($stablePct % of blocks)" }
if ($stableShare -lt 50) { throw "loadout's frames changed too much around the screen copy: only $stableShare % of content blocks are stable" }
if ($matchPct -lt 98) { throw "the screen does not show loadout's frame: only $matchPct % of stable content blocks match" }
if ($live -lt $liveMin) {
	Write-Output "too few live blocks: $live changed since the reference frame, $liveMin needed"
	exit 2
}
if ($livePct -lt 98) { throw "the screen does not show loadout's current frame (stale?): only $livePct % of live blocks match" }
if (-not $Backdrop) { exit 0 }
$back = Pixels $Backdrop
if ($back.Width -ne $W -or $back.Height -ne $H) { throw "backdrop.png is $($back.Width)x$($back.Height), the clip says ${W}x${H}" }
$t = [BlockCompare]::Translucent($win.Bytes, $win.Stride, $back.Bytes, $back.Stride, $pre.Bytes, $can.Bytes, $aft.Bytes,
	$can.Stride, $X, $Y, $W, $H, $Block, $Tolerance)
if ($t[0] -eq 0) {
	Write-Output 'no translucent blocks: an opaque frame'
	exit 0
}
$overPct = [math]::Round(100.0 * $t[1] / $t[0], 1)
Write-Output ("{0} translucent blocks, {1} of them show the frame over the backdrop ({2} %)" -f $t[0], $t[1], $overPct)
if ($overPct -lt 98) { throw "the translucent window does not show loadout's frame over the desktop: only $overPct % of translucent blocks match" }
