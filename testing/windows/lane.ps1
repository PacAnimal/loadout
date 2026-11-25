# The Windows lane's steps, run ON the Windows box (PowerShell 7, as SYSTEM) from the synced tree.
# run-tests.sh syncs the tree and starts this; it is not meant to be run from the Mac.
#   pwsh -File testing/windows/lane.ps1
$ErrorActionPreference = 'Stop'
Set-Location (Join-Path $PSScriptRoot '..\..')

# an ssh session gets no login PATH, so the toolchain is named outright. C:\rust holds the MSVC toolchain;
# C:\tools\cargo is another project's GNU toolchain and must not be picked up
$env:RUSTUP_HOME = 'C:\rust\rustup'
$env:CARGO_HOME = 'C:\rust\cargo'
$env:PATH = "C:\rust\cargo\bin;$env:PATH"

# in order; each fails the lane with its exit status
$steps = [ordered]@{
    clippy = { cargo clippy --workspace --all-targets -- -D warnings }
    test = { cargo test --workspace }
    build = { cargo build -p loadout }
    # the window blur run's backdrop and judge (gui-smoke.ps1)
    examples = { cargo build -p loadout --example pattern --example blurcheck }
    # the real binary on the real OS: a non-zero exit fails the lane. Piped, because PowerShell neither waits
    # for a GUI-subsystem exe whose output goes to the console nor sets $LASTEXITCODE from it
    dump = { & .\target\debug\loadout.exe --dump 2>&1 | Out-Default }
}

cargo --version
if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
foreach ($s in $steps.GetEnumerator()) {
    Write-Output "==> $($s.Key)"
    & $s.Value
    if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }
}
