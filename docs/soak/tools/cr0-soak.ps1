param(
    [Parameter(Mandatory)][string]$Exe,
    [Parameter(Mandatory)][string]$Root,
    [Parameter(Mandatory)][string]$Commit,
    [string]$Bind = '127.0.0.1:8484',
    [int]$WarmupMinutes = 30,
    [int]$BaselineHours = 24,
    [long]$MinFreeBytes = 50GB,
    [long]$WarnFreeBytes = 20GB,
    [long]$StopFreeBytes = 10GB,
    [long]$MaxLogBytes = 1GB,
    [string[]]$AdditionalStoragePaths = @(),
    [Parameter(Mandatory)][ValidateSet('embedded', 'stub')][string]$Ui,
    [string]$BuildRecord = '',
    # Windows 1.0 soak: watch the installed MSI service instead of launching a child.
    # Exe is then the installed lodestar.exe, read only; the service is never stopped.
    [string]$ServiceName = '',
    # A few minutes from start to verdict, to find a fault before the 24 hours do
    # (analyze_cr0.py --dry-run). Recorded as a rehearsal, so it's never gate evidence.
    [switch]$DryRun
)
# Aggregate-only evidence. Raw process logs and the database remain local.
$ErrorActionPreference = 'Stop'
. (Join-Path $PSScriptRoot 'cr0-common.ps1')
[Threading.Thread]::CurrentThread.CurrentCulture = [Globalization.CultureInfo]::InvariantCulture
$Exe = (Resolve-Path -LiteralPath $Exe).Path
$Root = [IO.Path]::GetFullPath($Root)
if (Test-Path -LiteralPath $Root) { throw 'Run already exists; use a fresh directory.' }
$serviceMode = $ServiceName -ne ''
Test-SoakLaunchEnvironment $Bind -Attach $serviceMode
if (-not $DryRun -and ($WarmupMinutes -lt 30 -or $BaselineHours -lt 24)) { throw 'Baseline requires at least 30 minutes warmup and 24 measured hours.' }
$dry = [bool]$DryRun
$warmupSeconds = if ($dry) { 60 } else { $WarmupMinutes * 60 }
$baselineSeconds = if ($dry) { 300 } else { $BaselineHours * 3600 }
$sampleSeconds = if ($dry) { 15 } else { 60 }
$deadlineSeconds = if ($dry) { 1800 } else { (8 + $BaselineHours) * 3600 }
$window = if ($dry) { 'the dry run''s 5 minutes' } else { "$BaselineHours hours" }
if ($StopFreeBytes -le 0 -or $WarnFreeBytes -le $StopFreeBytes -or $MinFreeBytes -lt $WarnFreeBytes -or $MaxLogBytes -le 0) { throw 'Invalid storage guardrails.' }
$originalExeHash = (Get-FileHash -LiteralPath $Exe -Algorithm SHA256).Hash
# Service mode: the running process, the service's file and -Exe must all be one binary.
$attach = $null
if ($serviceMode) { $attach = Assert-SoakAttachBinding $ServiceName $Exe }
# The MSI's executable has no CR-0 build record: service mode records the installed
# version and hash only, and skips the embedded-UI hash check (CI's MSI smoke covers it).
if ($BuildRecord -eq '' -and -not $serviceMode) { throw 'A build record is required outside service mode.' }
$build = $null
if ($BuildRecord -ne '') {
    $BuildRecord = (Resolve-Path -LiteralPath $BuildRecord).Path
    $build = Get-Content -LiteralPath $BuildRecord -Raw | ConvertFrom-Json
    Test-SoakBuildRecord $build $originalExeHash $Commit $Ui
}
$storagePaths = @($Root, [IO.Path]::GetTempPath()) + $AdditionalStoragePaths
# The service's library grows under ProgramData, which needn't be on the run folder's drive.
if ($serviceMode -and $env:ProgramData) { $storagePaths += $env:ProgramData }
$volumes = @($storagePaths | ForEach-Object { [IO.Path]::GetPathRoot([IO.Path]::GetFullPath($_)) } | Sort-Object -Unique)
function Read-Volumes {
    Get-SoakVolumes $volumes
}
foreach ($volume in @(Read-Volumes)) {
    if ($volume.free_bytes -lt $MinFreeBytes) { throw 'Insufficient free disk space for soak launch.' }
}
New-Item -ItemType Directory -Force $Root, (Join-Path $Root 'metrics') | Out-Null
$data = Join-Path $Root 'data'
if (-not $serviceMode) {
    if (Test-Path $data) { throw 'A fresh data directory is required.' }
    New-Item -ItemType Directory $data | Out-Null
}
$events = Join-Path $Root 'events.log'
$statusPath = Join-Path $Root 'status.json'
function Note([string]$message) {
    try { "$((Get-SoakUtcNow).ToString('o')) $message" | Add-Content -LiteralPath $events }
    catch { [Console]::Error.WriteLine('Soak event log write failed; cleanup remains enabled.') }
}
function Save-Json($value, [string]$path) {
    try { Save-SoakJson $value $path }
    catch { $script:reason = 'evidence_write_error'; throw }
}
function Write-Evidence([string]$Path, [string]$Content, [switch]$Append) {
    try {
        Write-SoakText $Path $Content ([bool]$Append)
    } catch { $script:reason = 'evidence_write_error'; throw }
}
# Freeze launch inputs. The launcher itself is already loaded; hashes identify
# both it and its common implementation, which must stay unchanged after launch.
$bin = New-Item -ItemType Directory (Join-Path $Root 'bin')
Copy-Item -LiteralPath $Exe -Destination (Join-Path $bin.FullName 'lodestar-cr0.exe')
$Exe = Join-Path $bin.FullName 'lodestar-cr0.exe'
if ((Get-FileHash -LiteralPath $Exe -Algorithm SHA256).Hash -ne $originalExeHash) { throw 'Executable copy hash mismatch' }
Copy-Item -LiteralPath $PSCommandPath -Destination (Join-Path $Root 'collector.ps1')
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'cr0-common.ps1') -Destination (Join-Path $Root 'cr0-common.ps1')
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'cr0-signal.ps1') -Destination (Join-Path $Root 'cr0-signal.ps1')
if ($null -ne $build) { Copy-Item -LiteralPath $BuildRecord -Destination (Join-Path $Root 'build-record.json') }
function Read-Metric([string]$text, [string]$name) {
    $match = [regex]::Match($text, '(?m)^lodestar_' + [regex]::Escape($name) + ' ([0-9.]+)\r?$')
    if (-not $match.Success) { throw "Missing metric: $name" }
    return [double]::Parse($match.Groups[1].Value, [Globalization.CultureInfo]::InvariantCulture)
}

# Avoid inheriting unrelated overrides. Only the explicit settings below apply.
if (-not $serviceMode) {
    Get-ChildItem Env:LODESTAR_* | ForEach-Object { Remove-Item -LiteralPath "Env:$($_.Name)" }
    $env:LODESTAR_DATA_DIR = $data
    $env:LODESTAR_HTTP_BIND = $Bind
    $env:LODESTAR_DHT_PORT = '6881'
    $env:LODESTAR_INTENSITY = 'balanced'
    $env:LODESTAR_LOG = 'info'
    $env:LODESTAR_UPDATES = 'off'
}
$settings = @{
    data = if ($serviceMode) { 'service default' } else { $data }; http_bind = $Bind; dht_port = 6881; intensity = 'balanced'
    transport = 'commit default'; encryption = 'prefer'; updates = $(if ($serviceMode) { 'set in the service (runbook: off)' } else { 'off' }); fresh_data = (-not $serviceMode); service_mode = $serviceMode
    storage_guardrails = @{ start_free_bytes = $MinFreeBytes; warn_free_bytes = $WarnFreeBytes; stop_free_bytes = $StopFreeBytes; max_redirected_log_bytes = $MaxLogBytes; check_seconds = 10; volumes = $volumes }; query_timeout_seconds = 4; suppression_seconds = 21604; cooldown_floor_seconds = 60
    targets = 'commit default'; warmup_minutes = $warmupSeconds / 60; baseline_hours = $baselineSeconds / 3600
    leg = 'main'; rehearsal = $dry; memory_stop_basis = 'own'
    ui = $Ui; all_other_settings = 'commit defaults'
}
Save-Json $settings (Join-Path $Root 'configuration.json')
$started = Get-SoakUtcNow
$clock = New-SoakClock
$run = [ordered]@{
    schema_version = 2; commit = $Commit; exe = $Exe; sha256 = (Get-FileHash -LiteralPath $Exe -Algorithm SHA256).Hash
    version = Get-SoakExecutableVersion $Exe; started = $started.ToString('o')
    timezone = if ($serviceMode) { 'withheld' } else { (Get-TimeZone).Id }; user_timezone = 'UTC'
    os = [Environment]::OSVersion.VersionString; logical_cpus = [Environment]::ProcessorCount
    collector_sha256 = (Get-FileHash -LiteralPath $PSCommandPath -Algorithm SHA256).Hash
    common_sha256 = (Get-FileHash -LiteralPath (Join-Path $Root 'cr0-common.ps1') -Algorithm SHA256).Hash
    signal_sha256 = (Get-FileHash -LiteralPath (Join-Path $Root 'cr0-signal.ps1') -Algorithm SHA256).Hash
    build_record_sha256 = if ($null -ne $build) { (Get-FileHash -LiteralPath $BuildRecord -Algorithm SHA256).Hash } else { $null }
    toolchain = if ($null -ne $build) { @{ rustc = $build.rustc; cargo = $build.cargo; target = $build.target } } else { $null }
    network = @{ http_bind = $Bind; dht_port = 6881; proxy_configured = [bool]($env:HTTP_PROXY -or $env:HTTPS_PROXY -or $env:ALL_PROXY) }
    ui_verified = $false
    settings = $settings
}
$p = $null
$reason = 'collector_error'
$phase = 'startup'
$baselineStart = $null
$baselineAt = $null
$endAt = $null
$suppressionSeen = $false
$sawFirstMetrics = $false
$suppressionEndAt = $null
$badHealth = 0; $badMetrics = 0; $badBounds = 0; $badMemory = 0; $badStatus = 0
$limits = $null
$baselineElapsed = $null
$lastSampleAt = $null
$lastCompleted = 0; $lastProgressAt = 0.0
$sample = 0
$stopMode = 'not_started'
$identity = $null
$shutdown = $null
$finalizationErrors = 0
$diskFailures = 0
$diskHistory = @{}
$nextDisk = 0.0
$latestVolumes = @()
$lastLogs = 0L
try {
    Enable-SoakChildCtrlC
    try { Enable-SoakKeepAwake } catch { Note 'keep-awake request failed; Windows may sleep by its own settings' }
    if ($serviceMode) {
        $svcId = Get-SoakServiceIdentity $ServiceName; $p = Get-Process -Id $svcId.pid
        # Bind the evidence to the binary the service runs; every sample repeats the hash.
        $img = Get-SoakServiceImage $ServiceName
        # The service must still be the process and file the attach check passed on.
        Assert-SoakAttachUnchanged $attach $svcId $img.sha256 $originalExeHash
        $run.service_image_sha256 = $img.sha256
        $run.service_reported_version = Get-SoakInstalledVersion $Exe  # information only, never compared
    }
    else { $p = Start-Process -FilePath $Exe -ArgumentList 'serve' -WindowStyle Hidden -PassThru `
        -RedirectStandardOutput (Join-Path $Root 'lodestar.out.log') `
        -RedirectStandardError (Join-Path $Root 'lodestar.err.log') }
    $identity = "$($p.Id):$($p.StartTime.ToUniversalTime().Ticks)"
    $run.process_identity = $identity
    $run.process_id = $p.Id
    $run.collector_process_id = $PID
    Save-Json $run (Join-Path $Root 'run.json')
    Note "started pid=$($p.Id) commit=$Commit; waiting for actual sampling suppression to end"
    $nextSample = 5.0
    while ($true) {
        if (Test-Path (Join-Path $Root 'stop.request')) { $reason = 'operator_stop'; break }
        $p.Refresh()
        if ($p.HasExited) { $reason = if ($serviceMode) { 'service_process_exited' } else { "process_exited_$($p.ExitCode)" }; break }
        $elapsed = $clock.Elapsed.TotalSeconds
        if ($elapsed -ge $deadlineSeconds) { $reason = 'overall_deadline_without_complete_baseline'; break }
        if ($elapsed -ge $nextDisk) {
            $nextDisk = $elapsed + 10
            try {
                $latestVolumes = @(Read-Volumes)
                $lastLogs = 0L
                foreach ($name in @(@('lodestar.out.log', 'lodestar.err.log') | Where-Object { -not $serviceMode })) {
                    $file = Get-Item -LiteralPath (Join-Path $Root $name) -ErrorAction Stop
                    if ($null -ne $file) { $lastLogs += $file.Length }
                }
                $diskFailures = 0
            } catch { $diskFailures++; $latestVolumes = @() }
            foreach ($volume in $latestVolumes) {
                if ($volume.free_bytes -lt $WarnFreeBytes) { Note "disk reserve warning volume=$($volume.volume) free=$($volume.free_bytes)" }
                $history = @($diskHistory[$volume.volume]) | Where-Object { $null -ne $_ -and $_.elapsed -ge $elapsed - 600 }
                if ($history.Count -gt 0 -and $elapsed - $history[0].elapsed -ge 60) {
                    $rate = ($history[0].free - $volume.free_bytes) / ($elapsed - $history[0].elapsed)
                    if ($rate -gt 0 -and ($volume.free_bytes - $StopFreeBytes) / $rate -lt 3600) { Note "projected disk reserve within one hour volume=$($volume.volume)" }
                }
                $diskHistory[$volume.volume] = @($history) + @{ elapsed = $elapsed; free = $volume.free_bytes }
            }
            $diskRow = @{ time = (Get-SoakUtcNow).ToString('o'); elapsed_seconds = $elapsed; volumes = $latestVolumes; read_failures = $diskFailures; redirected_log_bytes = $lastLogs }
            Write-Evidence (Join-Path $Root 'disk.jsonl') ($diskRow | ConvertTo-Json -Depth 5 -Compress) -Append
            $guard = Get-SoakGuardReason $latestVolumes $StopFreeBytes $lastLogs $MaxLogBytes $diskFailures
            if ($null -ne $guard) { $reason = $guard; break }
        }
        if ($elapsed -lt $nextSample) { Wait-SoakTick; continue }
        $nextSample = $elapsed + $sampleSeconds
        # Nothing was read for minutes: the PC slept, or was too busy to run this.
        $gap = if ($null -ne $lastSampleAt) { $elapsed - $lastSampleAt } else { 0 }
        if ($gap -gt 180) { Note "no sample for $([math]::Round($gap)) s" }
        if ($null -ne $baselineElapsed -and (Test-SoakGapVoidsMemory $lastSampleAt $elapsed $baselineElapsed)) {
            $reason = 'sampling_gap_voids_memory_window'; break
        }
        $lastSampleAt = $elapsed
        $stamp = Get-SoakUtcNow
        $health = 0
        try { $health = [int](Invoke-WebRequest "http://$Bind/healthz" -TimeoutSec 3).StatusCode } catch {}
        if ($health -eq 200) { $badHealth = 0 } else { $badHealth++ }
        if ($health -eq 200 -and -not $run.ui_verified -and $null -ne $build) {
            # Verify the bytes actually served by this process, not a caller's UI label.
            $page = Invoke-WebRequest "http://$Bind/" -Headers @{ 'Accept-Encoding' = 'identity' } -TimeoutSec 3
            $pageBytes = if ($page.Content -is [byte[]]) { $page.Content } else { [Text.Encoding]::UTF8.GetBytes([string]$page.Content) }
            $pageHash = [Convert]::ToHexString([Security.Cryptography.SHA256]::HashData($pageBytes))
            if ($pageHash -ne $build.index_sha256) { $reason = 'embedded_ui_mismatch'; break }
            $run.ui_verified = $true
            $run.index_sha256 = $pageHash
            Save-Json $run (Join-Path $Root 'run.json')
        }
        $metricsOk = $false
        $values = @{}
        try {
            $metrics = (Invoke-WebRequest "http://$Bind/metrics" -TimeoutSec 3).Content
            foreach ($name in @('start_time_seconds', 'torrents', 'dht_sample_suppression_seconds',
                'dht_sample_cooling', 'dht_sample_inflight', 'dht_sample_frontier',
                'dht_peer_active', 'dht_peer_queued', 'dht_peer_admitted_total',
                'dht_peer_rejected_total', 'dht_peer_cancelled_total', 'dht_lookup_scheduled',
                'dht_lookup_deadlines_total', 'dht_lookups_completed_total', 'dht_outstanding',
                'fetch_lookups', 'fetch_active', 'fetch_pending')) {
                # Absent is unknown (null), not a failed sample: the server leaves torrents out
                # until its start-up count lands (X-healthz-count-async).
                $values[$name] = if ($name -eq 'torrents') { Read-SoakOptionalMetric $metrics $name } else { Read-Metric $metrics $name }
            }
            $now = Get-SoakLimits $metrics
            $metricsOk = $true; $badMetrics = 0
        } catch {
            $badMetrics++
            # Only this script's own texts, which name a metric; any other error stays out of the file.
            $why = $_.Exception.Message
            Note $(if ($why -match '^(Missing|Unreadable) metric: [a-z_]+$') { "metrics: $why" } else { 'metrics unavailable' })
        }
        if ($metricsOk) {
            Write-Evidence (Join-Path $Root ('metrics/{0:D5}.prom' -f $sample)) $metrics
            if ($null -eq $limits -or $limits.peer_requests -ne $now.peer_requests -or $limits.peer_requests_from -ne $now.peer_requests_from -or
                $limits.sample_frontier -ne $now.sample_frontier -or $limits.lookup_slots_said -ne $now.lookup_slots_said) {
                Note "limits: lookups $($now.peer_requests) (from the $($now.peer_requests_from)), sample queue $($now.sample_frontier)"
                if ($now.lookup_slots_said -gt 0 -and $now.lookup_slots_said -ne $now.lookup_slots_preset) {
                    Note "the build says $($now.lookup_slots_said) lookup slots, its preset has $($now.lookup_slots_preset)"
                }
                $run.limits = $now
                Save-Json $run (Join-Path $Root 'run.json')
            }
            $limits = $now
            if ($values.dht_sample_suppression_seconds -gt 0) { $suppressionSeen = $true }
            # A service attached after its start-up pause already ended shows 0 on its first sample.
            if ($serviceMode -and -not $sawFirstMetrics) { $sawFirstMetrics = $true; if ($values.dht_sample_suppression_seconds -eq 0) { $suppressionSeen = $true } }
            if ($suppressionSeen -and $values.dht_sample_suppression_seconds -eq 0 -and $null -eq $baselineAt) {
                $suppressionEndAt = $stamp.ToString('o')
                $baselineAt = $elapsed + $warmupSeconds
                $endAt = $baselineAt + $baselineSeconds
                Note "sampling suppression ended; warming up for $($warmupSeconds / 60) minutes"
            }
            if ($null -ne $baselineAt -and $elapsed -ge $baselineAt -and $null -eq $baselineStart) {
                # Start at an observed sample so the saved baseline spans a full 24 hours.
                $baselineStart = $stamp.ToString('o')
                $baselineElapsed = $elapsed
                $endAt = $elapsed + $baselineSeconds
                Write-Evidence (Join-Path $Root 'baseline-start.prom') $metrics
                Note "baseline started; collecting $window"
            }
            $over = @(Get-SoakOverLimit $values $limits)
            if ($over.Count -gt 0) { $badBounds++; Note "over a limit: $($over -join '; ')" } else { $badBounds = 0 }
            if ($values.dht_lookups_completed_total -ne $lastCompleted -or $values.dht_peer_active -eq 0) {
                $lastCompleted = $values.dht_lookups_completed_total; $lastProgressAt = $elapsed
            }
        }
        if ((Get-SoakOwnMemory $p.WorkingSet64 $p.PrivateMemorySize64) -gt 1GB) { $badMemory++ } else { $badMemory = 0 }
        $phase = if ($null -ne $baselineStart) { 'baseline' } elseif ($null -ne $baselineAt) { 'warmup' } else { 'startup' }
        $row = [ordered]@{
            schema_version = 2; sequence = $sample; process_identity = $identity; time = $stamp.ToString('o'); elapsed_seconds = [math]::Round($elapsed, 1); phase = $phase
            process_id = $p.Id; health = $health; metrics_ok = $metricsOk
            working_set_bytes = $p.WorkingSet64; private_bytes = $p.PrivateMemorySize64
            threads = $p.Threads.Count; handles = $p.HandleCount; cpu_seconds = $p.TotalProcessorTime.TotalSeconds
            volumes = $latestVolumes; redirected_log_bytes = $lastLogs; values = $values
        }
        if ($serviceMode) {
            # A restart shows as a new PID or start time, even between two samples.
            # The verdict needs both in every sample, so one busy moment of Windows gets two more tries.
            for ($try = 1; $try -le 3; $try++) {
                try { $svcNow = Get-SoakServiceIdentity $ServiceName; $row.service_pid = $svcNow.pid; $row.service_start_ticks = $svcNow.start_ticks; $row.image_sha256 = (Get-SoakServiceImage $ServiceName).sha256; break }
                catch { if ($try -eq 3) { Note 'service not running at sample time' } else { Wait-SoakTick } }
            }
        }
        Write-Evidence (Join-Path $Root 'samples.jsonl') ($row | ConvertTo-Json -Depth 6 -Compress) -Append
        $status = @{
            state = 'running'; phase = $phase; sample = $sample; latest = $row
            suppression_ended = $suppressionEndAt; baseline_started = $baselineStart
            expected_end = if ($null -ne $endAt) { $stamp.AddSeconds($endAt - $elapsed).ToString('o') } else { $null }
        }
        # status.json only shows progress, and the runbook has people open it: a program that
        # holds it for a moment must not end the run. Five samples in a row still do.
        try { Save-SoakJson $status $statusPath; $badStatus = 0 }
        catch {
            $badStatus++; Note 'status.json could not be replaced'
            if ($badStatus -ge 5) { $reason = 'evidence_write_error'; throw }
        }
        $sample++
        if ($badHealth -ge 3) { $reason = 'three_consecutive_health_failures'; break }
        if ($badMetrics -ge 3) { $reason = 'three_consecutive_metrics_failures'; break }
        if ($badBounds -ge 3) { $reason = 'three_consecutive_capacity_violations'; break }
        if ($badMemory -ge 5) { $reason = 'process_memory_over_1GiB_for_five_samples'; break }
        if ($metricsOk -and $values.dht_peer_active -gt 0 -and $elapsed - $lastProgressAt -ge 300) {
            $reason = 'active_peer_requests_without_completion_for_five_minutes'; break
        }
        if (Test-SoakEndpoint $elapsed $endAt ($metricsOk -and $health -eq 200) $baselineStart) { $reason = 'baseline_window_complete'; break }
    }
} catch {
    if ($reason -ne 'evidence_write_error') { $reason = 'collector_error' }
    Note 'collector failure; evidence may be incomplete'
    [Console]::Error.WriteLine('Collector failed; starting protected finalization.')
} finally {
    if ($serviceMode) {
        # The service keeps running; the analyzer reads restarts from the samples.
        $stopMode = 'service_left_running'
        $shutdown = @{ stop_mode = $stopMode; exit_confirmed = $false; signal_delivered = $false; exit_code = $null; errors = @() }
    } elseif ($null -ne $p) {
        # No HTTP or evidence writes precede process cleanup.
        try {
            $adapter = New-SoakWindowsProcessAdapter $p $identity (Join-Path $Root 'cr0-signal.ps1')
            $shutdown = Stop-SoakChild $identity $adapter
            $stopMode = $shutdown.stop_mode
        } catch {
            $stopMode = 'unknown'
            $shutdown = @{ stop_mode='unknown'; exit_confirmed=$false; signal_delivered=$false; exit_code=$null; errors=@('cleanup_adapter_failed') }
            [Console]::Error.WriteLine('Process cleanup failed; process state remains uncertain.')
        }
    }
    $result = @{
        schema_version = 2; state = if ($serviceMode) { 'detached' } elseif ($null -ne $shutdown -and $shutdown.exit_confirmed) { 'stopped' } else { 'unknown' }; service_detached = $serviceMode; reason = $reason; stop_mode = $stopMode; samples = $sample
        shutdown = $shutdown; process_identity = $identity
        ended = (Get-SoakUtcNow).ToString('o'); suppression_ended = $suppressionEndAt
        baseline_started = $baselineStart; elapsed_seconds = $clock.Elapsed.TotalSeconds
        assessment = 'Evidence collected; review required before any acceptance or performance claim.'
    }
    $finalizationErrors = Complete-SoakEvidence $result $statusPath (Join-Path $Root 'result.json')
    if ($finalizationErrors -gt 0) { [Console]::Error.WriteLine('Final evidence publication failed; completion remains uncertain.') }
    Note "done: $reason; stop=$stopMode"
}
if ($serviceMode) { if ($reason -ne 'baseline_window_complete' -or $finalizationErrors -gt 0) { exit 1 }; exit 0 }
if ($reason -ne 'baseline_window_complete' -or $stopMode -ne 'exited_0' -or $finalizationErrors -gt 0 -or -not $shutdown.signal_delivered -or $shutdown.errors.Count -gt 0) { exit 1 }
exit 0
