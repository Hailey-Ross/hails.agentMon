<#
Rebuilds agentMon and reinstalls it into %LOCALAPPDATA%\agentMon, then restarts it.
The build goes through agentMon's own build gate when agentmon-run is installed (it waits for a slot);
otherwise it waits (up to -WaitMinutes) until no build or game in -Heavy runs. Builds at Idle priority with
-j 4, closes the running widget gracefully (its window position is saved), installs agentMon.exe and
agentmon-run.exe, puts the install folder on the user PATH, and starts the widget again.
#>
param(
    [int]$WaitMinutes = 30,
    [string[]]$Heavy = @('cargo', 'rustc', 'skate3rust*'),
    [string]$TargetDir = '',
    # The gate session name; pass the caller's when it holds a slot (a hold covers only its own name).
    [string]$Session = 'agentMon-rebuild',
    # Run the tests first, in the same queue entry; nothing is installed when one fails.
    [switch]$Test
)

$root = Split-Path -Parent $PSScriptRoot
# Build output: -TargetDir, else K:\VS-Code Output\agentMon\main when that drive folder exists, else .\target.
$target = if ($TargetDir) { $TargetDir } elseif (Test-Path 'K:\VS-Code Output') { 'K:\VS-Code Output\agentMon\main' } else { Join-Path $root 'target' }
$inst = Join-Path $env:LOCALAPPDATA 'agentMon'
$gateExe = Join-Path $inst 'agentmon-run.exe'
$useGate = Test-Path $gateExe
if (-not $useGate) {
    $deadline = (Get-Date).AddMinutes($WaitMinutes)
    $clear = 0
    while ($clear -lt 2) {
        if ((Get-Date) -gt $deadline) { 'gave up: other builds or a game still running'; exit 2 }
        if (Get-Process $Heavy -ErrorAction SilentlyContinue) { $clear = 0 } else { $clear++ }
        Start-Sleep -Seconds 10
    }
}

$env:CARGO_TARGET_DIR = $target
# Build number: the newest CI run's (so this build keeps itself until a newer stable release exists, then
# updates to it), or 1 when GitHub cannot be asked.
if (-not $env:AGENTMON_BUILD) {
    $n = $null
    if (Get-Command gh -ErrorAction SilentlyContinue) {
        $n = gh api 'repos/Hailey-Ross/hails.agentMon/actions/runs?per_page=1' --jq '.workflow_runs[0].run_number' 2>$null
    }
    $env:AGENTMON_BUILD = if ("$n" -match '^\d+$') { "$n" } else { '1' }
}
$log = Join-Path (Split-Path $target) 'build.log'
# The gate tools first; the widget embeds them (build.rs), so its self-updates bring them along.
$steps = @(
    'cargo build --release -j 4 --bin agentmon-run --bin agentmon-mcp'
    'set AGENTMON_EMBED_RUN=1&& cargo build --release -j 4 --bin agentmon'
)
if ($Test) { $steps = @('cargo test --locked -j 4') + $steps }
$quoted = $steps | ForEach-Object { "`"$_`"" }
# One queue entry for the whole series. Without the gate the steps run one after the other the same way.
$p = if ($useGate) {
    Start-Process $gateExe -ArgumentList (@('batch', '--session', "`"$Session`"", '--takes', '3m', '--wait-max', "$WaitMinutes", '--') + $quoted) -WorkingDirectory $root -NoNewWindow -PassThru -RedirectStandardError $log
} else {
    Start-Process cmd -ArgumentList "/c $($steps -join ' && ')" -WorkingDirectory $root -NoNewWindow -PassThru -RedirectStandardError $log
}
$null = $p.Handle  # keeps the exit code readable
Start-Sleep -Milliseconds 300
# Idle priority; the build's processes inherit it.
try { $p.PriorityClass = 'Idle' } catch {}
$p.WaitForExit()
Get-Content $log -Tail 3
if ($p.ExitCode -ne 0) { "build or tests failed, or gave up waiting for a slot (exit $($p.ExitCode)); see $log"; exit 1 }
Remove-Item $log -ErrorAction SilentlyContinue

$running = Get-Process agentMon -ErrorAction SilentlyContinue
foreach ($r in $running) { [void]$r.CloseMainWindow() }
foreach ($r in $running) { if (-not $r.WaitForExit(5000)) { Stop-Process -Id $r.Id; [void]$r.WaitForExit(5000) } }
[void](New-Item -ItemType Directory -Force -Path $inst)
# Windows can hold the file for a moment after the widget has closed. The old widget would put its own copies of the
# other tools back when it starts, so without this copy nothing is installed.
$copied = $false
for ($i = 0; $i -lt 20 -and -not $copied; $i++) {
    try { Copy-Item (Join-Path $target 'release\agentmon.exe') (Join-Path $inst 'agentMon.exe') -Force -ErrorAction Stop; $copied = $true } catch { Start-Sleep -Milliseconds 500 }
}
if (-not $copied) {
    if ($running) { Start-Process (Join-Path $inst 'agentMon.exe') -WorkingDirectory $inst }
    'NOT installed: agentMon.exe is still in use'
    exit 1
}
# agentmon-run may be running (an agent's build waiting in the queue); a running exe can be renamed, not replaced.
$runNew = Join-Path $target 'release\agentmon-run.exe'
if (Test-Path $runNew) {
    try { Copy-Item $runNew $gateExe -Force -ErrorAction Stop } catch {
        # An older .old may still be running too: then step aside under a fresh name (the widget clears *.old).
        Remove-Item "$gateExe.old" -Force -ErrorAction SilentlyContinue
        $aside = if (Test-Path "$gateExe.old") { $gateExe -replace '\.exe$', ".$(Get-Date -Format HHmmss).exe.old" } else { "$gateExe.old" }
        Rename-Item $gateExe $aside -ErrorAction SilentlyContinue
        Copy-Item $runNew $gateExe -Force
    }
}
# The mailbox bridge: a client may hold it open, so it is renamed aside the same way.
$mcpNew = Join-Path $target 'release\agentmon-mcp.exe'
$mcpExe = Join-Path $inst 'agentmon-mcp.exe'
if (Test-Path $mcpNew) {
    try { Copy-Item $mcpNew $mcpExe -Force -ErrorAction Stop } catch {
        # An older .old may still be running too: then step aside under a fresh name (the widget clears *.old).
        Remove-Item "$mcpExe.old" -Force -ErrorAction SilentlyContinue
        $aside = if (Test-Path "$mcpExe.old") { $mcpExe -replace '\.exe$', ".$(Get-Date -Format HHmmss).exe.old" } else { "$mcpExe.old" }
        Rename-Item $mcpExe $aside -ErrorAction SilentlyContinue
        Copy-Item $mcpNew $mcpExe -Force
    }
}
# The install folder on the user PATH, so every terminal and agent can call agentmon-run.
$userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
if (($userPath -split ';') -notcontains $inst) {
    [Environment]::SetEnvironmentVariable('Path', ($userPath.TrimEnd(';') + ';' + $inst), 'User')
    'added to the user PATH: ' + $inst + ' (new terminals see it)'
}
$lnk = Join-Path $env:APPDATA 'Microsoft\Windows\Start Menu\Programs\agentMon.lnk'
if (-not (Test-Path $lnk)) {
    $sc = (New-Object -ComObject WScript.Shell).CreateShortcut($lnk)
    $sc.TargetPath = Join-Path $inst 'agentMon.exe'
    $sc.WorkingDirectory = $inst
    $sc.Description = 'Hive monitor for Claude Code sessions'
    $sc.Save()
}
if ($running) { Start-Process (Join-Path $inst 'agentMon.exe') -WorkingDirectory $inst }
'installed' + $(if ($running) { ' and restarted' } else { '' })
