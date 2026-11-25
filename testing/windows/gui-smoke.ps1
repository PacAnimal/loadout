# GUI smoke test of the built loadout.exe, run ON the Windows box (PowerShell 7, as SYSTEM) after lane.ps1.
# SYSTEM's ssh session lives in session 0, which has no visible desktop, so loadout runs in a session of the
# desktop user chosen on purpose: launch.ps1 picks their Active (connected) session if there is one, else
# their most recently disconnected one, and starts run.cmd there as that user (CreateProcessAsUser with their
# session token; no password needed). run.cmd starts loadout.exe with a scratch APPDATA and the
# LOADOUT_GUI_DUMP / LOADOUT_GUI_SHOT seams, and agent.ps1 beside it captures and closes the window on
# request, since only that session can see its windows.
# Three runs: the default one (the GPU renderer), then one with LOADOUT_GUI_FAIL_GPU_AFTER, where the GPU device is
# destroyed after a few frames and the same window must go on with the CPU painter (softbuffer), then one with
# LOADOUT_GUI_RENDERER=cpu, which starts on the CPU painter (a window with a GDI surface, as without DX12).
# Everything lands in test-output\win-gui\ (the others' files in test-output\win-gui-fallback\ and -cpu\).
#   pwsh -File testing/windows/gui-smoke.ps1 <desktop user>
param([string]$User)
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..\..')
$root = (Get-Location).Path
$base = Join-Path $root 'test-output\win-gui'

class SmokeFailure : System.Exception {
    SmokeFailure([string]$m) : base($m) {}
}
function Fail($msg) { throw [SmokeFailure]::new($msg) }

# the user name goes into icacls and launch.ps1; anything else could break out of their quoting
if (-not $User) { Fail 'no desktop user given' }
if ($User -notmatch '^[A-Za-z0-9._ \\-]+$') { Fail "desktop user '$User' has characters this script will not quote" }

# loadout replaces dump.txt and canvas.png by renaming over them, which Windows refuses while a reader holds
# the file without delete sharing; every read here shares read, write and delete (as agent.ps1 and
# check-shot.ps1 do), so these polls never block it. $null when the file is missing or mid-rename
function ReadShared($path) {
    try {
        $share = [IO.FileShare]::ReadWrite -bor [IO.FileShare]::Delete
        $s = [IO.File]::Open($path, [IO.FileMode]::Open, [IO.FileAccess]::Read, $share)
        try { return ([IO.StreamReader]::new($s)).ReadToEnd() } finally { $s.Dispose() }
    } catch {
        return $null
    }
}

# `query user` names sessions by bare user name; its first column carries a '>' on the current session
$bare = ($User -split '\\')[-1]
$sessions = (query user 2>&1 | Out-String)
$has = $sessions -split "`r?`n" | Select-Object -Skip 1 | Where-Object {
    $first = ($_.Trim() -split '\s+')[0]
    $first -and $first.TrimStart('>') -ieq $bare
}
if (-not $has) {
    [Console]::Error.WriteLine($sessions)
    Fail ("'$bare' has no session on this box (query user above), so there is no desktop to open the window on; " +
        'log in (RDP) once and leave the session connected or disconnected')
}

$script:dir = $null
$script:launched = $null

# only what this test started: the copied exe has a path no other loadout has, and the agent and run.cmd
# are ours by their script paths
function StopOurs($dir) {
    $exe = Join-Path $dir 'loadout.exe'
    $pattern = Join-Path $dir 'pattern.exe'
    $agent = Join-Path $dir 'agent.ps1'
    $cmd = Join-Path $dir 'run.cmd'
    Get-CimInstance Win32_Process | Where-Object {
        $_.ProcessId -ne $PID -and ($_.ProcessId -eq $script:launched -or $_.ExecutablePath -ieq $exe -or $_.ExecutablePath -ieq $pattern -or
            $_.CommandLine -like "*$agent*" -or $_.CommandLine -like "*$cmd*")
    } | ForEach-Object {
        Write-Output "   gui smoke: stopping pid $($_.ProcessId) ($($_.Name))"
        Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue
    }
}

# run on every exit; the processes are stopped only if loadout never reported its exit
function Cleanup {
    $d = $script:dir
    if (-not $d -or (Test-Path -LiteralPath (Join-Path $d 'rc.txt'))) { return }
    # agent.ps1's tail tells what it last did (or why it is no longer there)
    $log = ReadShared (Join-Path $d 'agent.log')
    if ($log) {
        [Console]::Error.WriteLine('   gui smoke: agent.log (last lines):')
        $log -split "`r?`n" | Select-Object -Last 15 | ForEach-Object { [Console]::Error.WriteLine("     $_") }
    }
    New-Item -ItemType File -Force -Path (Join-Path $d 'agent.stop') -ErrorAction SilentlyContinue | Out-Null
    StopOurs $d
}

# polls until $Check returns true; past $Secs seconds it shows what it saw and fails. A deadline, not a
# sleep, is what bounds every wait; the 0.2 s is only the polling interval
function WaitFor([int]$Secs, [string]$What, [scriptblock]$Check) {
    $end = [DateTime]::UtcNow.AddSeconds($Secs)
    while (-not (& $Check)) {
        if ([DateTime]::UtcNow -ge $end) {
            if ($script:dir) {
                [Console]::Error.WriteLine("   run.cmd was started as pid $script:launched in session $script:session")
                $dump = ReadShared (Join-Path $script:dir 'dump.txt')
                if ($dump) { [Console]::Error.WriteLine("   last dump:`n$dump") }
            }
            Fail "no $What within ${Secs}s"
        }
        Start-Sleep -Milliseconds 200
    }
}

function Here($name) { Join-Path $script:dir $name }
# a helper script of this lane under Windows PowerShell (what the desktop session runs them with too)
function Helper($name) {
    $path = Join-Path $root "testing\windows\$name"
    & powershell.exe -NoProfile -NonInteractive -ExecutionPolicy Bypass -File $path @args
}
function Exists($name) { Test-Path -LiteralPath (Here $name) }
function Touch($name) { New-Item -ItemType File -Force -Path (Here $name) | Out-Null }
function Text($name) { ((ReadShared (Here $name)) ?? '') -replace "`r", '' }

# an loadout that has already exited ends a wait at once
function Running {
    if (Exists 'rc.txt') {
        Fail "loadout.exe exited (rc $((Text 'rc.txt').Trim())) early; stderr: $(Text 'stderr.txt')"
    }
    $true
}
function DumpLine($pattern) {
    foreach ($l in (Text 'dump.txt') -split "`n") {
        if ($l -match $pattern) { return $Matches }
    }
    $null
}
function Frame {
    $m = DumpLine '^frame: (\d+)$'
    if ($m) { [int]$m[1] } else { $null }
}
function Renderer {
    $m = DumpLine '^renderer: (.*)$'
    if ($m) { $m[1] } else { '' }
}
function ShowsPages {
    $t = Text 'dump.txt'
    $n = Frame
    ($t -split "`n") -contains 'display: win32' -and $t.Contains('PAGES') -and $null -ne $n -and $n -ge 2
}
function LaterFrame($first) {
    $n = Frame
    $null -ne $n -and $n -gt $first
}

# launch.ps1 for $Command in $script:dir, as a one-off SYSTEM scheduled task: the ssh session runs in a job
# that forbids breakaway, and Windows will not start a process in another session from such a job (nor keep it
# once the job closes). Returns launch.ps1's lines
function Launch([string]$Command) {
    $name = 'loadout-gui-smoke-launch'
    $out = Here 'launch.txt'
    $q = { param($v) '"' + $v + '"' }
    $launcher = Join-Path $root 'testing\windows\launch.ps1'
    $arg = "-NoProfile -NonInteractive -ExecutionPolicy Bypass -File $(& $q $launcher) " +
        (($User, $Command, $script:dir, $out | ForEach-Object { & $q $_ }) -join ' ')
    $action = New-ScheduledTaskAction -Execute 'powershell.exe' -Argument $arg -WorkingDirectory $script:dir
    $principal = New-ScheduledTaskPrincipal -UserId 'SYSTEM' -LogonType ServiceAccount -RunLevel Highest
    Register-ScheduledTask -TaskName $name -Action $action -Principal $principal -Force | Out-Null
    try {
        Start-ScheduledTask -TaskName $name
        WaitFor 60 'answer from launch.ps1 (scheduled task)' { Exists 'launch.txt' }
        # written in one go, but give the writer its close
        WaitFor 10 'launch.ps1 to finish' { (Get-ScheduledTask -TaskName $name).State -ne 'Running' }
        Text 'launch.txt'
    } finally {
        Unregister-ScheduledTask -TaskName $name -Confirm:$false -ErrorAction SilentlyContinue
    }
}

# one run of loadout.exe in the desktop session: gpu (the default renderer), fallback (the GPU device destroyed
# after 3 frames), cpu (the CPU painter from the start), settings (the Settings page's step arrows clicked), or
# blur0 / blur5 (--demo --transparency 50 at --blur 0 or 5 over the pattern example, judged by blurcheck after both)
function Smoke([string]$Mode) {
    $script:dir = if ($Mode -eq 'gpu') { $base } else { "$base-$Mode" }
    $script:launched = $null
    if (Test-Path -LiteralPath $script:dir) {
        try {
            Remove-Item -Recurse -Force -LiteralPath $script:dir
        } catch {
            Fail "could not empty $script:dir (a previous run's process may still hold a file in it): $_"
        }
    }
    New-Item -ItemType Directory -Force -Path $script:dir | Out-Null
    # a copy, so a window left open never locks target\debug\loadout.exe against the next build
    try {
        Copy-Item -LiteralPath (Join-Path $root 'target\debug\loadout.exe') -Destination $script:dir
    } catch {
        Fail 'no target\debug\loadout.exe to run'
    }
    Copy-Item -LiteralPath (Join-Path $root 'testing\windows\agent.ps1') -Destination $script:dir
    # cmd.exe misparses some LF-only scripts, so run.cmd goes up with CRLF
    $cmd = (Get-Content -Raw -LiteralPath (Join-Path $root 'testing\windows\run.cmd')) -replace "`r?`n", "`r`n"
    [IO.File]::WriteAllText((Here 'run.cmd'), $cmd)
    if ($Mode -eq 'fallback') { [IO.File]::WriteAllText((Here 'fail-gpu-after.txt'), "3`r`n") }
    if ($Mode -eq 'cpu') { [IO.File]::WriteAllText((Here 'renderer.txt'), "cpu`r`n") }
    # --demo, not --demo=still: the checks below want a window that keeps presenting
    if ($Mode -eq 'settings') { [IO.File]::WriteAllText((Here 'args.txt'), "--demo --page settings`r`n") }
    if ($Mode -like 'blur*') {
        [IO.File]::WriteAllText((Here 'args.txt'), "--demo --transparency 50 --blur $($Mode.Substring(4))`r`n")
        try {
            Copy-Item -LiteralPath (Join-Path $root 'target\debug\examples\pattern.exe') -Destination $script:dir
        } catch {
            Fail 'no target\debug\examples\pattern.exe to run'
        }
    }
    # the desktop user runs loadout and the agent here and must be able to write
    icacls $script:dir /grant "${User}:(OI)(CI)M" /grant 'SYSTEM:(OI)(CI)F' /T /Q | Out-Null
    if ($LASTEXITCODE -ne 0) { Fail "could not grant $User access to $script:dir" }

    # in the session launch.ps1 chooses: the user's Active one, else their latest disconnected one
    $launch = Launch "cmd.exe /c run.cmd"
    if ($launch -notmatch '(?m)^pid ') { Fail "could not start run.cmd in a session of ${User}: $launch" }
    $sm = [regex]::Match($launch, '(?m)^session (\d+) (\w+)\r?$')
    $pm = [regex]::Match($launch, '(?m)^pid (\d+)\r?$')
    if (-not $sm.Success -or -not $pm.Success) { Fail "launch.ps1 did not report the session and pid: $launch" }
    $sid = $sm.Groups[1].Value
    $sstate = $sm.Groups[2].Value
    $script:session = "$sid $sstate"
    $script:launched = [int]$pm.Groups[1].Value

    Write-Output "==> gui smoke $Mode (as $User, run.cmd pid $script:launched)"
    Write-Output "   session $sid ($sstate)"
    WaitFor 90 'dump showing display win32, frame >= 2 and PAGES' { (Running) -and (ShowsPages) }
    $first = Frame
    WaitFor 30 "frame after $first (the window stopped redrawing)" { (Running) -and (LaterFrame $first) }
    Write-Output "   frames $first -> $(Frame)"
    if ($Mode -notin 'fallback', 'cpu') {
        # graphics-accelerated: wgpu on the hardware adapter, or WARP in a session without one
        $r = Renderer
        if (-not $r.StartsWith('gpu ')) {
            Fail "dump says 'renderer: $(if ($r) { $r } else { '<none>' })', expected 'renderer: gpu …'"
        }
        Write-Output "   renderer: $r"
        # windowOpacity shows: DX12 on a DirectComposition swapchain composites the frame's alpha
        $t = DumpLine '^transparent: (.*)$'
        if (-not $t -or $t[1] -ne 'yes') {
            Fail "dump says 'transparent: $(if ($t) { $t[1] } else { '<none>' })', expected 'transparent: yes'"
        }
        Write-Output "   transparent: yes"
        if ($Mode -like 'blur*') {
            # the level set; what is shown follows the focus, which agent.ps1 settles before each copy
            $want = "available, level $($Mode.Substring(4))"
            $b = DumpLine '^blur: (.*)$'
            if (-not $b -or -not $b[1].StartsWith("$want, shown ")) {
                Fail ("dump says 'blur: $(if ($b) { $b[1] } else { '<none>' })', expected 'blur: $want': Windows has " +
                    'transparency effects off in this session (UISettings.AdvancedEffectsEnabled), as over Remote ' +
                    'Desktop or after a Remote Desktop logon; turn on Settings > Personalisation > Colours > ' +
                    'Transparency effects, with no Remote Desktop client attached')
            }
            Write-Output "   blur: $want"
        }
    } elseif ($Mode -eq 'cpu') {
        $r = Renderer
        if ($r -ne 'cpu') { Fail "dump says 'renderer: $(if ($r) { $r } else { '<none>' })', expected 'renderer: cpu'" }
        Write-Output "   renderer: cpu"
    } else {
        # the device was destroyed after 3 frames: the dump reports the CPU painter, and it keeps presenting
        WaitFor 30 "dump switching to 'renderer: cpu' after the GPU device was destroyed" {
            (Running) -and (Renderer) -eq 'cpu'
        }
        $first = Frame
        WaitFor 30 "frame after $first on the CPU painter" { (Running) -and (LaterFrame $first) }
        Write-Output "   renderer: cpu (frames $first -> $(Frame) after the GPU device was destroyed)"
    }

    # evidence that pixels reached the window, not just text: loadout writes its presented canvas on request
    # (LOADOUT_GUI_SHOT), which needs no visible desktop, unlike a screen copy in a disconnected RDP session
    Touch 'canvas.png.req'
    WaitFor 30 'canvas.png written for canvas.png.req' {
        (Running) -and (Exists 'canvas.png') -and -not (Exists 'canvas.png.req')
    }
    # size: <cols>x<rows> <pxw>x<pxh> scale <f>
    $px = DumpLine '^size: \d+x\d+ (\d+)x(\d+) '
    if (-not $px) { Fail "the dump has no 'size: <cols>x<rows> <w>x<h> scale <f>' line to check canvas.png against" }
    Helper 'check-shot.ps1' (Here 'canvas.png') $px[1] $px[2]
    if ($LASTEXITCODE -ne 0) { Fail 'canvas.png failed its check' }

    # the window as the desktop shows it, when it can be observed: a screen copy needs a connected (Active)
    # session; in a disconnected one (the usual case) it is skipped, and said so. A capture whose frames
    # changed too little since the reference (compare-shot.ps1 exits 2) is taken again: on the box about one
    # in four has too few changed blocks, so up to 6 times
    $why = ''
    $cmp = ''
    $crc = 0
    foreach ($attempt in 1..6) {
        foreach ($f in 'capture.ok', 'capture.err', 'window.txt', 'window-clip.txt') {
            Remove-Item -Force -LiteralPath (Here $f) -ErrorAction SilentlyContinue
        }
        Touch 'capture.req'
        WaitFor 60 'capture answer from agent.ps1' { (Running) -and ((Exists 'capture.ok') -or (Exists 'capture.err')) }
        if (Exists 'capture.err') { Fail "could not capture the window: $(Text 'capture.err')" }
        $why = (Text 'window.txt').Trim()
        if (-not $why.StartsWith('captured ')) { break }
        Write-Output "   window capture: $why"
        # loadout's own frames (a reference >= 5 s older, then three around the screen copy), compared with
        # the screen over the clipped region: the screen must show what loadout drew lately, not merely something
        $clip = (Text 'window-clip.txt').Trim() -split '\s+'
        if ($clip.Count -ne 4) { Fail 'agent.ps1 wrote no window-clip.txt' }
        $shots = 'window.png', 'canvas-ref.png', 'canvas-prev.png', 'canvas-before.png', 'canvas-after.png' |
            ForEach-Object { Here $_ }
        # a blurred window does not show the desktop as it is behind it
        # @( ): an if yields a lone path as a string, which splatting refuses
        $backdrop = @(if ($Mode -ne 'blur5') { Here 'backdrop.png' })
        $cmp = (Helper 'compare-shot.ps1' @shots @clip @backdrop 2>&1 | Out-String).Trim()
        $crc = $LASTEXITCODE
        if ($crc -ne 2) { break }
        # the Settings page shows little that changes by itself; the clicks below show the window is live
        if ($Mode -eq 'settings') { $crc = 0; $cmp += '; a still page: liveness is the clicks'; break }
        Write-Output "   capture ${attempt}: $cmp; capturing again"
    }
    if ($why.StartsWith('captured ')) {
        if ($crc -ne 0) { Fail "the window on screen does not match loadout's frame: $cmp" }
        Write-Output "   window matches loadout's frame: $cmp"
        [IO.File]::WriteAllText((Here 'window.txt'), "$why`r`nmatch: $cmp`r`n")
    } elseif ($why -eq 'session disconnected') {
        # launch.ps1 chose this session as Active; a disconnect since then is the only way here
        if ($sstate -ne 'Disconnected') {
            Write-Output "   (session $sid was Active at launch and has since disconnected)"
        }
        Write-Output "   window capture skipped: $why"
    } else {
        Write-Output "   window capture skipped: $why"
    }

    if ($Mode -eq 'settings' -or $Mode -like 'blur*') {
        if (-not $why.StartsWith('captured ')) { Fail "the $Mode run needs the window on screen: $why" }
    }
    if ($Mode -eq 'settings') { SettingsClicks }
    if ($Mode -eq 'blur5') { InactiveCapture }

    Running | Out-Null
    Touch 'close.req'
    WaitFor 30 'close answer from agent.ps1' { (Exists 'close.ok') -or (Exists 'close.err') }
    if (Exists 'close.err') { Fail "could not close the window: $(Text 'close.err')" }
    WaitFor 30 'exit after the window was closed' { Exists 'rc.txt' }
    $rc = (Text 'rc.txt').Trim()
    if ($rc -ne '0') { Fail "loadout.exe exited $rc after a graceful close; stderr: $(Text 'stderr.txt')" }
    $err = (Text 'stderr.txt').TrimEnd("`n")
    $lines = @($err -split "`n")
    if ($Mode -ne 'fallback') {
        if ($err -ne 'loadout: gui display win32') { Fail "stderr is not exactly the display line: $err" }
        Write-Output '   closed gracefully, rc 0, stderr is the display line'
    } else {
        # the display line, then the one line reporting the switch
        if (-not ($lines.Count -eq 2 -and $lines[0] -eq 'loadout: gui display win32' -and
                $lines[1].StartsWith('loadout: gui renderer cpu (gpu device lost'))) {
            Fail "stderr is not the display line and one 'gui renderer cpu (gpu device lost …)' line: $err"
        }
        Write-Output '   closed gracefully, rc 0, stderr reports the switch to the CPU painter'
    }
}

# the Window transparency row of the Settings page, as the dump shows it
function TransparencyRow {
    foreach ($l in (Text 'dump.txt') -split "`n") { if ($l.Contains('Window transparency')) { return $l } }
    ''
}
# a click on GLYPH (a step arrow) of that row, through agent.ps1, in client pixels from the dump's cell grid
function ClickArrow([string]$Glyph) {
    $cell = DumpLine '^cell: (\d+)x(\d+) at (\d+),(\d+)$'
    if (-not $cell) { Fail "the dump has no 'cell: WxH at X,Y' line" }
    $rows = @(((Text 'dump.txt') -split "`n") | Where-Object { $_ -notmatch '^[a-z]+: ' })
    $row = [array]::FindIndex([string[]]$rows, [Predicate[string]] { param($l) $l.Contains('Window transparency') })
    $col = if ($row -ge 0) { $rows[$row].IndexOf($Glyph) } else { -1 }
    if ($col -lt 0) { Fail "no $Glyph on the Window transparency row" }
    $x = [int]$cell[3] + $col * [int]$cell[1] + [int][math]::Floor([int]$cell[1] / 2)
    $y = [int]$cell[4] + $row * [int]$cell[2] + [int][math]::Floor([int]$cell[2] / 2)
    foreach ($f in 'click.ok', 'click.err') { Remove-Item -Force -LiteralPath (Here $f) -ErrorAction SilentlyContinue }
    [IO.File]::WriteAllText((Here 'click.req'), "$x $y")
    WaitFor 30 'click answer from agent.ps1' { (Running) -and ((Exists 'click.ok') -or (Exists 'click.err')) }
    if (Exists 'click.err') { Fail "could not click $Glyph at $x,${y}: $(Text 'click.err')" }
}
# a second screen copy of the blur run with the focus on the pattern window: Windows draws every blur backdrop
# solid behind an inactive window, so loadout must have dropped it. The first copy is kept as window-active.png,
# canvas-active.png and clip-active.txt, the second as window-inactive.png, canvas-inactive.png, clip-inactive.txt
function InactiveCapture {
    Copy-Item -Force -LiteralPath (Here 'window.png') -Destination (Here 'window-active.png')
    Copy-Item -Force -LiteralPath (Here 'canvas-after.png') -Destination (Here 'canvas-active.png')
    Copy-Item -Force -LiteralPath (Here 'window-clip.txt') -Destination (Here 'clip-active.txt')
    foreach ($f in 'capture.ok', 'capture.err', 'window.txt', 'window-clip.txt') {
        Remove-Item -Force -LiteralPath (Here $f) -ErrorAction SilentlyContinue
    }
    [IO.File]::WriteAllText((Here 'capture.req'), 'inactive')
    WaitFor 60 'capture answer from agent.ps1 (focus on the pattern)' {
        (Running) -and ((Exists 'capture.ok') -or (Exists 'capture.err'))
    }
    if (Exists 'capture.err') { Fail "could not capture the window with the focus elsewhere: $(Text 'capture.err')" }
    $why = (Text 'window.txt').Trim()
    if (-not $why.StartsWith('captured ')) { Fail "the window with the focus elsewhere was not captured: $why" }
    Copy-Item -Force -LiteralPath (Here 'window.png') -Destination (Here 'window-inactive.png')
    Copy-Item -Force -LiteralPath (Here 'canvas-after.png') -Destination (Here 'canvas-inactive.png')
    Copy-Item -Force -LiteralPath (Here 'window-clip.txt') -Destination (Here 'clip-inactive.txt')
    Write-Output "   window capture with the focus on the pattern: $why"
}
function SettingsClicks {
    WaitFor 15 "settings page shows 'Window transparency (GUI) ‹ 15 % ›'" { (TransparencyRow).Contains('‹ 15 % ›') }
    ClickArrow '‹'
    WaitFor 10 'a click on ‹ steps the transparency down to 10 %' { (Running) -and (TransparencyRow).Contains('‹ 10 % ›') }
    Write-Output '   a click on ‹ stepped the transparency down to 10 %'
    ClickArrow '›'
    WaitFor 10 'a click on › steps it back up to 15 %' { (Running) -and (TransparencyRow).Contains('‹ 15 % ›') }
    Write-Output '   a click on › stepped it back up to 15 %'
}

# the desktop user's session onto the physical console when it is a Remote Desktop one: Windows draws no blur
# there (transparency effects off), and a remote client gets in the way of the window's input and capture
function ToConsole {
    $line = (query session 2>&1 | Out-String) -split "`r?`n" | Where-Object {
        $f = ($_.Trim() -split '\s+'); $f.Count -ge 2 -and ($f[1] -ieq $bare -or $f[0].TrimStart('>') -ieq $bare)
    } | Select-Object -First 1
    if (-not $line) { Fail "'$bare' has no session to move to the console" }
    $f = $line.Trim().TrimStart('>') -split '\s+'
    $id = if ($f[0] -ieq 'console' -or $f[0] -like 'rdp-tcp*') { $f[2] } else { $f[1] }
    $locked = @(Get-Process LogonUI -ErrorAction SilentlyContinue | Where-Object SessionId -eq ([int]$id)).Count -gt 0
    if ($f[0] -ieq 'console') {
        if ($locked) {
            Fail ("session $id is on the console and locked, where tscon cannot reach it: sign it in once over " +
                'Remote Desktop (run-tests.sh does with LOADOUT_WINDOWS_VIEWER), or unlock it at the box')
        }
        Write-Output "   session $id is on the console"
        return
    }
    tscon $id /dest:console | Out-Null
    if ($LASTEXITCODE -ne 0) { Fail "tscon could not move session $id to the console" }
    # disconnected again when done (finally below): a session the lane moved is not left signed in at the box
    $script:consoleId = $id
    WaitFor 15 "session $id on the console" {
        ((query session 2>&1 | Out-String) -split "`r?`n" | Where-Object { $_ -match "^\s*>?console\s+$bare\s+$id\s" }).Count -gt 0
    }
    Write-Output "   session $id moved to the console from $(if ($f[0] -like 'rdp-tcp*') { $f[0] } else { 'disconnected' })"
}

try {
    # a leftover from an interrupted run would hold files open in either run's directory
    Get-ScheduledTask -TaskName 'loadout-gui-smoke-*' -ErrorAction SilentlyContinue |
        Unregister-ScheduledTask -Confirm:$false
    $modes = 'gpu', 'fallback', 'cpu', 'settings', 'blur0', 'blur5'
    foreach ($m in $modes) { StopOurs $(if ($m -eq 'gpu') { $base } else { "$base-$m" }) | Out-Null }
    ToConsole
    Smoke 'gpu'
    Smoke 'fallback'
    Smoke 'cpu'
    Smoke 'settings'
    Smoke 'blur0'
    Smoke 'blur5'
    # the blur runs' screen copies, each against its own frame where the copy sits in it
    $b0 = "$base-blur0"; $b5 = "$base-blur5"
    $clip = { param($d, $f) (Get-Content -Raw -LiteralPath (Join-Path $d $f)).Trim() }
    $at = { param($d, $f) $c = (& $clip $d $f) -split '\s+'; "$($c[0]),$($c[1])" }
    foreach ($f in 'clip-active.txt', 'clip-inactive.txt') {
        # the same place over the pattern each time, so the copies see the same bands
        if ((& $clip $b0 'window-clip.txt') -ne (& $clip $b5 $f)) {
            Fail "loadout's window moved between the blur runs: $(& $clip $b0 'window-clip.txt'), then $(& $clip $b5 $f)"
        }
    }
    $judge = {
        param($copy, $frame, $clipFile, $more)
        (& (Join-Path $root 'target\debug\examples\blurcheck.exe') compare (Join-Path $b0 'window.png') `
            "$(Join-Path $b0 'canvas-after.png')@$(& $at $b0 'window-clip.txt')" (Join-Path $b5 $copy) `
            "$(Join-Path $b5 $frame)@$(& $at $b5 $clipFile)" @more 2>&1 | Out-String).Trim()
    }
    $verdict = & $judge 'window-active.png' 'canvas-active.png' 'clip-active.txt' @()
    if ($LASTEXITCODE -ne 0) { Fail "blurcheck: $verdict" }
    Write-Output "   blur: $verdict"
    $verdict = & $judge 'window-inactive.png' 'canvas-inactive.png' 'clip-inactive.txt' @('--unblurred')
    if ($LASTEXITCODE -ne 0) { Fail "blurcheck, the focus elsewhere: $verdict" }
    Write-Output "   blur, the focus elsewhere: $verdict"
} catch [SmokeFailure] {
    [Console]::Error.WriteLine("   gui smoke: $($_.Exception.Message)")
    exit 1
} catch {
    [Console]::Error.WriteLine("   gui smoke: $_`n$($_.ScriptStackTrace)")
    exit 1
} finally {
    Cleanup
    # a session the lane moved to the console goes back to disconnected, as it was
    if ($script:consoleId) { tsdiscon $script:consoleId 2>&1 | Out-Null }
}
