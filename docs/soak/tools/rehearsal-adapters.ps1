# TEST ONLY. Appended to a private copy of cr0-common.ps1 by the rehearsal runner.
# No executable is launched and no HTTP request leaves this process.
$script:scenario = $env:CR0_REHEARSAL_SCENARIO
$script:seconds = 0.0
$script:epoch = [DateTimeOffset]::Parse('2026-01-01T00:00:00Z')
$script:realSave = ${function:Save-SoakJson}
$script:realWrite = ${function:Write-SoakText}
$script:signalCalls = 0
$script:killCalls = 0

function New-SoakClock {
    $fake = [pscustomobject]@{}
    $fake | Add-Member ScriptProperty Elapsed { [TimeSpan]::FromSeconds($script:seconds) }
    return $fake
}
function Get-SoakUtcNow { $script:epoch.AddSeconds($script:seconds) }
$script:sleeps = @()
# Two sleeps of the PC: 11 hours that end before baseline hour 12, then 400 s inside hours 12 to 24.
if ($script:scenario -eq 'service_sleep') { $script:sleeps = @(@(3600, 39600), @(45200, 400)) }
function Wait-SoakTick {
    $script:seconds += 10
    if ($script:sleeps.Count -gt 0 -and $script:seconds -ge $script:sleeps[0][0]) {
        $script:seconds += $script:sleeps[0][1]
        $script:sleeps = @($script:sleeps | Select-Object -Skip 1)
    }
}
function Get-SoakExecutableVersion { 'rehearsal: not an application executable' }
function Enable-SoakChildCtrlC { }
function Enable-SoakKeepAwake { }
function New-FakeProcess {
    $fake = [pscustomobject]@{
        Id=424242; StartTime=$script:epoch.UtcDateTime; HasExited=$false; ExitCode=0
        WorkingSet64=1MB; PrivateMemorySize64=1MB; Threads=@(1); HandleCount=10
        TotalProcessorTime=[TimeSpan]::Zero
    }
    # Mapped index files fill the working set of one; the other's own memory is over 1 GiB.
    if ($script:scenario -in @('service_mapped_files','service_own_memory')) { $fake.WorkingSet64 = 1536MB }
    if ($script:scenario -eq 'service_own_memory') { $fake.PrivateMemorySize64 = 1536MB }
    $fake | Add-Member ScriptMethod Refresh {
        if ($script:scenario -eq 'child_exit' -and $script:seconds -ge 20) {
            $this.HasExited=$true; $this.ExitCode=7
        }
    }
    return $fake
}
function Get-Process { param($Name, $ErrorAction, $Id) if ($null -ne $Id) { New-FakeProcess } }
# Service mode. The service, its process and its program file are never looked up for real.
$script:serviceReads = 0
function Assert-SoakAttachBinding { param($Name, $Exe) @{ pid=424242; start_ticks=99; sha256=(Get-FileHash -LiteralPath $Exe).Hash } }
function Get-SoakServiceIdentity {
    param($Name)
    $script:serviceReads++
    # Every other question fails once, as a busy Windows Management service does.
    if ($script:scenario -eq 'service_crcomb' -and $script:serviceReads % 2 -eq 0) { throw 'injected service query failure' }
    @{ pid=424242; start_ticks=99 }
}
function Get-SoakServiceImage { param($Name) @{ sha256=(Get-FileHash -LiteralPath $Exe).Hash } }
function Test-SoakLaunchEnvironment { param($Bind) }
function Get-SoakVolumes {
    param($Volumes)
    if ($script:scenario -eq 'disk_read_failure' -and $script:seconds -ge 20) { throw 'injected capacity failure' }
    $free = 60GB
    if ($script:scenario -eq 'preflight_disk') { $free = 49GB }
    # Suppression ends at sample 70; warmup ends at sample 1870.
    if (($script:scenario -eq 'disk_startup' -and $script:seconds -ge 20) -or
        ($script:scenario -eq 'disk_warmup' -and $script:seconds -ge 80) -or
        ($script:scenario -eq 'disk_baseline' -and $script:seconds -ge 1880)) { $free = 9GB }
    foreach ($volume in $Volumes) { @{ volume=$volume; free_bytes=$free; total_bytes=100GB } }
}
function Start-Process {
    param($FilePath, $ArgumentList, $WindowStyle, [switch]$PassThru, $RedirectStandardOutput, $RedirectStandardError)
    [IO.File]::WriteAllText($RedirectStandardOutput, '')
    [IO.File]::WriteAllText($RedirectStandardError, '')
    [IO.File]::WriteAllText((Join-Path $Root 'fake-child-started'), 'fixture only')
    $script:child = New-FakeProcess
    return $script:child
}
function Invoke-WebRequest {
    param($Uri, $TimeoutSec, $Headers)
    if ($Uri.EndsWith('/healthz')) {
        return @{StatusCode=$(if ($script:scenario -eq 'health_failure' -or
            ($script:scenario -eq 'unhealthy_endpoint' -and $script:seconds -eq 88270)) {503} else {200})}
    }
    if ($Uri.EndsWith('/metrics')) {
        if ($script:scenario -eq 'metrics_failure') { throw 'metrics unavailable' }
        if ($script:scenario -eq 'bad_endpoint' -and $script:seconds -eq 88270) { throw 'endpoint unavailable' }
        $names = @('start_time_seconds', 'torrents', 'dht_sample_suppression_seconds',
            'dht_sample_cooling', 'dht_sample_inflight', 'dht_sample_frontier',
            'dht_peer_active', 'dht_peer_queued', 'dht_peer_admitted_total',
            'dht_peer_rejected_total', 'dht_peer_cancelled_total', 'dht_lookup_scheduled',
            'dht_lookup_deadlines_total', 'dht_lookups_completed_total', 'dht_outstanding',
            'fetch_lookups', 'fetch_active', 'fetch_pending')
        $lines = foreach ($name in $names) {
            $value = if ($name -eq 'dht_sample_suppression_seconds' -and $script:seconds -lt 70) { 1 } else { 0 }
            if ($script:scenario.StartsWith('service_')) { $value = Get-FakeServiceMetric $name }
            "lodestar_$name $value"
        }
        if ($script:scenario.StartsWith('service_')) { $lines = @($lines) + (Get-FakeBuildSeries) }
        return @{Content=($lines -join "`n")}
    }
    if ($Uri -eq "http://$Bind/") { return @{Content='fixture index'} }
    throw 'Unexpected HTTP destination in rehearsal'
}
# A crawler at its own limits: main's today, or the ones CR-COMB makes the default. The faults:
# a slot count that is wrong and used, one that is wrong but unused, and Aggressive's.
function Test-FakeCrComb { $script:scenario -notin @('service_old_defaults','service_over_slots','service_no_gauges') }
function Get-FakeServiceMetric($Name) {
    switch ($Name) {
        'start_time_seconds' { 1000 }
        'torrents' { 500 + $script:seconds }
        'dht_lookups_completed_total' { 1 + $script:seconds }
        'dht_peer_active' { if ($script:scenario -in @('service_wrong_slots','service_aggressive') -and $script:seconds -lt 60) { 0 } elseif ($script:scenario -eq 'service_over_slots') { 33 } elseif ($script:scenario -eq 'service_wrong_slots') { 4000 } elseif ($script:scenario -eq 'service_aggressive') { 256 } elseif (Test-FakeCrComb) { 128 } else { 32 } }
        'dht_sample_frontier' { if ($script:scenario -eq 'service_over_queue') { 40001 } elseif (Test-FakeCrComb) { 40000 } else { 20000 } }
        default { 0 }
    }
}
function Get-FakeBuildSeries {
    if ($script:scenario -eq 'service_no_gauges') { return }
    $on = [int](Test-FakeCrComb)
    $slots = if ($script:scenario -in @('service_wrong_slots','service_wrong_gauge')) { 5000 } elseif ($script:scenario -eq 'service_aggressive') { 256 } elseif ($on) { 128 } else { 32 }
    # The gauge reads 0 until the DHT has started (docs/decisions/2026-12-28-X-qual-dry-run.md).
    "lodestar_dht_lookup_slots_capacity $(if ($script:seconds -lt 60) { 0 } else { $slots })"
    "lodestar_dht_switch{switch=`"preset_slots`"} $on"
    "lodestar_dht_switch{switch=`"sample_backoff_escalate`"} $on"
}
function Write-SoakText {
    param($Path, $Content, $Append)
    if ($script:scenario -eq 'evidence_write' -and $Path.EndsWith('.prom')) { throw 'injected disk write failure' }
    & $script:realWrite $Path $Content $Append
}
function Save-SoakJson {
    param($Value, $Path)
    if ($script:scenario -eq 'result_write' -and $Path.EndsWith('result.json')) { throw 'injected result write failure' }
    if ($script:scenario -eq 'status_write' -and $Path.EndsWith('status.json')) { throw 'injected status write failure' }
    & $script:realSave $Value $Path
}
function Add-Content {
    param($LiteralPath, [Parameter(ValueFromPipeline)]$Value)
    process {
        if ($script:scenario -eq 'event_write') { throw 'injected event logging failure' }
        Microsoft.PowerShell.Management\Add-Content -LiteralPath $LiteralPath -Value $Value
    }
}
function Get-Item {
    param($LiteralPath, $ErrorAction)
    if ($script:scenario -eq 'log_growth' -and $script:seconds -ge 20 -and $LiteralPath.EndsWith('.log')) {
        return @{Length=1GB}
    }
    Microsoft.PowerShell.Management\Get-Item -LiteralPath $LiteralPath -ErrorAction Stop
}
function Test-Path {
    param($LiteralPath)
    if ($LiteralPath.EndsWith('stop.request') -and $script:seconds -ge 20 -and
        $script:scenario -in @('event_write','result_write','signal_failure','forced_stop','stale_identity','adapter_failure')) { return $true }
    Microsoft.PowerShell.Management\Test-Path -LiteralPath $LiteralPath
}
function New-SoakWindowsProcessAdapter {
    param($Process, $Identity, $SignalScript)
    if ($script:scenario -eq 'adapter_failure') { throw 'injected cleanup adapter failure' }
    $scenario = $script:scenario
    return @{
        State = {
            @{ identity=if ($scenario -eq 'stale_identity') { '424242:reused' } else { $Identity }
               exited=$Process.HasExited; exit_code=$Process.ExitCode }
        }.GetNewClosure()
        Signal = {
            $script:signalCalls++
            [IO.File]::WriteAllText((Join-Path $Root 'fake-signal'), 'fixture only')
            if ($scenario -eq 'signal_failure') { throw 'signal failed' }
            if ($scenario -ne 'forced_stop') { $Process.HasExited=$true }
            return $true
        }.GetNewClosure()
        Wait = { param($ms) return $Process.HasExited }.GetNewClosure()
        Kill = {
            $script:killCalls++
            [IO.File]::WriteAllText((Join-Path $Root 'fake-kill'), 'fixture only')
            $Process.HasExited=$true; $Process.ExitCode=9
        }.GetNewClosure()
    }
}
