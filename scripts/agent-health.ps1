<#
.SYNOPSIS
Autonomous CLI health & latency summary for agents maintaining AgentDictate.
Reads local daemon/copilot logs (timings & counts only; never prints transcripts or secrets).
#>
[CmdletBinding()]
param(
    [int]$Days = 7
)

$ErrorActionPreference = 'Stop'
$dataRoot = Join-Path $env:LOCALAPPDATA 'AgentDictate'
$logsDir = Join-Path $dataRoot 'logs'
$installedCli = Join-Path $env:LOCALAPPDATA 'Programs\AgentDictate\agentdictate.exe'

function Get-Percentile {
    param([double[]]$Values, [double]$Percentile)
    if (-not $Values -or $Values.Count -eq 0) { return $null }
    $sorted = $Values | Sort-Object
    $idx = [math]::Ceiling($Percentile * $sorted.Count) - 1
    $idx = [math]::Max(0, [math]::Min($sorted.Count - 1, $idx))
    return [math]::Round($sorted[$idx], 1)
}

Write-Output '=== AgentDictate Health ==='
if (Test-Path -LiteralPath $installedCli) {
    $previousEap = $ErrorActionPreference
    try {
        $ErrorActionPreference = 'Continue'
        $statusJson = (& $installedCli status 2>&1 | Out-String).Trim()
        $statusExit = $LASTEXITCODE
    } finally {
        $ErrorActionPreference = $previousEap
    }
    if ($statusExit -eq 0 -and $statusJson.StartsWith('{')) {
        $parsed = $statusJson | ConvertFrom-Json
        $desktopFile = Join-Path $dataRoot 'runtime\daemon-desktop.txt'
        $desktop = 'unknown'
        if (Test-Path -LiteralPath $desktopFile) {
            $rawMarker = (Get-Content -LiteralPath $desktopFile -Raw).Trim()
            if ($rawMarker -match "^\d+\t(.+)$") {
                $desktop = $Matches[1].Trim()
            } elseif ($rawMarker) {
                $desktop = $rawMarker
            }
        }
        Write-Output ("Daemon:   running (desktop={0}, phase={1}, hotkey={2}, recoverable={3})" -f `
            $desktop, $parsed.snapshot.workflow.phase.phase, $parsed.snapshot.hotkey.state, $parsed.snapshot.recoverable_count)
    } else {
        Write-Output "Daemon:   unreachable ($statusJson)"
    }
} else {
    Write-Output 'Daemon:   installed CLI not found'
}

$cutoff = (Get-Date).AddDays(-$Days)
$daemonLogs = Get-ChildItem -LiteralPath $logsDir -Filter 'agentdictated.log*' -ErrorAction SilentlyContinue |
    Where-Object { $_.LastWriteTime -ge $cutoff }

$stopToPaste = New-Object System.Collections.Generic.List[double]
$requestMs = New-Object System.Collections.Generic.List[double]
$trayWarns = 0

foreach ($log in $daemonLogs) {
    foreach ($line in Get-Content -LiteralPath $log.FullName -ErrorAction SilentlyContinue) {
        if ($line -match 'stop_to_paste_ms=(\d+)') {
            $stopToPaste.Add([double]$Matches[1])
        }
        if ($line -match 'transcription request completed.*request_ms=(\d+)') {
            $requestMs.Add([double]$Matches[1])
        }
        if ($line -match 'could not add the tray icon') {
            $trayWarns++
        }
    }
}

Write-Output ("Dictation ({0}d): n={1}  stop_to_paste p50={2}ms p95={3}ms  stt_request p50={4}ms p95={5}ms  tray_warns={6}" -f `
    $Days,
    $stopToPaste.Count,
    (Get-Percentile $stopToPaste.ToArray() 0.50),
    (Get-Percentile $stopToPaste.ToArray() 0.95),
    (Get-Percentile $requestMs.ToArray() 0.50),
    (Get-Percentile $requestMs.ToArray() 0.95),
    $trayWarns)

$copilotLogs = Get-ChildItem -LiteralPath $logsDir -Filter 'copilot.log*' -ErrorAction SilentlyContinue |
    Where-Object { $_.LastWriteTime -ge $cutoff }
$copilotEchoDrops = 0
$copilotErrors = 0
foreach ($log in $copilotLogs) {
    foreach ($line in Get-Content -LiteralPath $log.FullName -ErrorAction SilentlyContinue) {
        if ($line -match 'dropped microphone echo') { $copilotEchoDrops++ }
        if ($line -match '\sERROR\s') { $copilotErrors++ }
    }
}
Write-Output ("Copilot   ({0}d): log_files={1}  echo_drops={2}  errors={3}" -f `
    $Days, $copilotLogs.Count, $copilotEchoDrops, $copilotErrors)
