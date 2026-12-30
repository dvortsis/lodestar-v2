# -ServiceOnly runs just the attached service's cases, most a few simulated minutes each: CI does.
param([string]$OutputRoot = (Join-Path ([IO.Path]::GetTempPath()) ('cr0-rehearsal-' + [guid]::NewGuid().ToString('N'))), [switch]$ServiceOnly)
$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $false  # a nonzero exit is read here, not thrown
. (Join-Path $PSScriptRoot 'cr0-common.ps1')
function Assert($Condition, $Message) { if (-not $Condition) { throw $Message } }
$OutputRoot = [IO.Path]::GetFullPath($OutputRoot)
if (Test-Path -LiteralPath $OutputRoot) { throw 'Use a new disposable rehearsal directory.' }
[void][IO.Directory]::CreateDirectory($OutputRoot)
# The production collector is copied unchanged. Only external effects in its
# common dependency are replaced. The fake executable is deliberately invalid.
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'cr0-soak.ps1') -Destination (Join-Path $OutputRoot 'collector.ps1')
Copy-Item -LiteralPath (Join-Path $PSScriptRoot 'cr0-signal.ps1') -Destination $OutputRoot
$common = (Get-Content -LiteralPath (Join-Path $PSScriptRoot 'cr0-common.ps1') -Raw) + "`n" +
    (Get-Content -LiteralPath (Join-Path $PSScriptRoot 'rehearsal-adapters.ps1') -Raw)
[IO.File]::WriteAllText((Join-Path $OutputRoot 'cr0-common.ps1'), $common)
$exe = Join-Path $OutputRoot 'never-executable.exe'
[IO.File]::WriteAllText($exe, 'TEST FIXTURE; NOT EXECUTABLE')
$build = @{
    schema_version=1; exe_sha256=(Get-FileHash -LiteralPath $exe).Hash; source_commit=('b'*40)
    ui='stub'; index_sha256=[Convert]::ToHexString([Security.Cryptography.SHA256]::HashData([Text.Encoding]::UTF8.GetBytes('fixture index')))
    rustc='fixture'; cargo='fixture'; target='fixture'
}
$buildPath = Join-Path $OutputRoot 'build.json'
$build | ConvertTo-Json | Set-Content -LiteralPath $buildPath
$cases = [ordered]@{
    preflight_disk='preflight'; disk_startup='disk_reserve_reached'; disk_warmup='disk_reserve_reached'
    disk_baseline='disk_reserve_reached'; disk_read_failure='disk_monitor_failed'; log_growth='redirected_logs_limit'
    evidence_write='evidence_write_error'; status_write='evidence_write_error'; event_write='operator_stop'
    result_write='operator_stop'; child_exit='process_exited_7'; signal_failure='operator_stop'
    forced_stop='operator_stop'; stale_identity='operator_stop'
    health_failure='three_consecutive_health_failures'; metrics_failure='three_consecutive_metrics_failures'; adapter_failure='operator_stop'
    exact_endpoint='baseline_window_complete'; bad_endpoint='baseline_window_complete'
    unhealthy_endpoint='baseline_window_complete'
}
# The attached service (X-win-soak-limits), each as a dry run from start to verdict:
# reason, and whether analyze_cr0.py --dry-run passes it.
$serviceCases = [ordered]@{
    service_crcomb=@('baseline_window_complete', 0); service_old_defaults=@('baseline_window_complete', 0)
    service_mapped_files=@('baseline_window_complete', 0)
    service_over_slots=@('three_consecutive_capacity_violations', 1)
    service_wrong_slots=@('three_consecutive_capacity_violations', 1)
    service_aggressive=@('three_consecutive_capacity_violations', 1)
    service_wrong_gauge=@('baseline_window_complete', 1); service_no_gauges=@('baseline_window_complete', 1)
    service_over_queue=@('three_consecutive_capacity_violations', 1)
    service_own_memory=@('process_memory_over_1GiB_for_five_samples', 1)
    service_sleep=@('sampling_gap_voids_memory_window', 2)
}
# The memory window is hours 12 to 24, so this one is a full run (the analyzer's dry run then exits
# with 2, not judged). The replaced clock jumps to just before hour 12.
$fullRuns = @('service_sleep')
$outcomes = @()
$previousScenario = $env:CR0_REHEARSAL_SCENARIO
try {
    $exeHash = (Get-FileHash -LiteralPath $exe).Hash
    foreach ($case in $serviceCases.GetEnumerator()) {
        $env:CR0_REHEARSAL_SCENARIO = $case.Key
        $root = Join-Path $OutputRoot $case.Key
        $log = Join-Path $OutputRoot "$($case.Key).log"
        $dry = $case.Key -notin $fullRuns
        & (Join-Path $PSHOME 'pwsh.exe') -NoProfile -NonInteractive -File (Join-Path $OutputRoot 'collector.ps1') `
            -Exe $exe -Root $root -Commit ('b'*40) -Ui embedded -ServiceName Lodestar -DryRun:$dry *> $log
        $code = $LASTEXITCODE
        $resultPath = Join-Path $root 'result.json'
        Assert (Test-Path -LiteralPath $resultPath) "$($case.Key): no result: $(Get-Content -LiteralPath $log -Raw)"
        $result = Get-Content -LiteralPath $resultPath -Raw | ConvertFrom-Json
        $events = Get-Content -LiteralPath (Join-Path $root 'events.log') -Raw
        Assert ($result.reason -eq $case.Value[0]) "$($case.Key): reason $($result.reason): $events"
        Assert (($code -eq 0) -eq ($case.Value[0] -eq 'baseline_window_complete')) "$($case.Key): wrong collector exit $code"
        Save-SoakLifecycle (Join-Path $root 'lifecycle.json') 'upgrade' @{
            from_version='0.6.1'; to_version='1.0.0'; from_image_sha256=('A'*64); to_image_sha256=$exeHash
            service_running=$true; service_restarted=$true; image_matches_installed=$true; data_present=$true
            torrents_before=500; torrents_after=500
        }
        $verdict = & python (Join-Path $PSScriptRoot 'analyze_cr0.py') $root --dry-run 2>&1 | Out-String
        Assert ($LASTEXITCODE -eq $case.Value[1]) "$($case.Key): dry-run verdict exit $LASTEXITCODE`: $verdict"
        if ($case.Key -eq 'service_crcomb') {
            $run = Get-Content -LiteralPath (Join-Path $root 'run.json') -Raw | ConvertFrom-Json
            Assert ($run.limits.peer_requests -eq 128 -and $run.limits.peer_requests_from -eq 'build' -and $run.limits.sample_frontier -eq 40000) 'limits recorded from the build'
            Assert ($run.settings.rehearsal -eq $true) 'a dry run is recorded as a rehearsal'
        }
        if ($case.Key -in @('service_wrong_slots','service_wrong_gauge')) {
            Assert ($events -like '*the build says 5000 lookup slots, its preset has 128*') "$($case.Key): the wrong number isn't named: $events"
            Assert ($verdict -like '*FAIL balanced: 5000 lookup slots; Balanced has 128*') "$($case.Key): $verdict"
        }
        if ($case.Key -eq 'service_sleep') {
            Assert ($events -like '*no sample for 396?? s*') "an earlier gap is noted, and doesn't end the run: $events"
            $rows = @(Get-Content -LiteralPath (Join-Path $root 'samples.jsonl') | ConvertFrom-Json)
            Assert ($rows[-1].phase -eq 'baseline' -and $rows[-1].elapsed_seconds -gt 45100 -and $rows[-1].elapsed_seconds -lt 45400) "the run ends at the gap: $($rows[-1].elapsed_seconds)"
        }
        if ($case.Key -eq 'service_no_gauges') {
            $run = Get-Content -LiteralPath (Join-Path $root 'run.json') -Raw | ConvertFrom-Json
            Assert ($run.limits.peer_requests -eq 32 -and $run.limits.sample_frontier -eq 20000) 'a build without the gauges has the old limits'
        }
        $outcomes += @{scenario=$case.Key; exit_code=$code; checks_passed=$true}
        Write-Output "$($case.Key): passed"
    }
    if ($ServiceOnly) { Write-Output "$($outcomes.Count) attached-service rehearsals passed; no application or network started."; return }
    foreach ($case in $cases.GetEnumerator()) {
        $env:CR0_REHEARSAL_SCENARIO = $case.Key
        $root = Join-Path $OutputRoot $case.Key
        & (Join-Path $PSHOME 'pwsh.exe') -NoProfile -NonInteractive -File (Join-Path $OutputRoot 'collector.ps1') `
            -Exe $exe -Root $root -Commit ('b'*40) -Ui stub -BuildRecord $buildPath *> (Join-Path $OutputRoot "$($case.Key).log")
        $code = $LASTEXITCODE
        if ($case.Key -eq 'preflight_disk') {
            Assert ($code -ne 0 -and -not (Test-Path -LiteralPath $root)) 'preflight must reject before child or run directory'
        } else {
            $resultPath = Join-Path $root 'result.json'
            if ($case.Key -eq 'result_write') {
                Assert (-not (Test-Path -LiteralPath $resultPath)) 'injected final result must be absent'
                $resultPath = Join-Path $root 'status.json'
            }
            Assert (Test-Path -LiteralPath $resultPath) "$($case.Key): missing termination evidence (see private fixture log)"
            $result = Get-Content -LiteralPath $resultPath -Raw | ConvertFrom-Json
            Assert ($result.reason -eq $case.Value) "$($case.Key): reason $($result.reason)"
            $complete = $case.Key -in @('exact_endpoint','bad_endpoint','unhealthy_endpoint')
            Assert (($code -eq 0) -eq $complete) "$($case.Key): wrong collector exit $code"
            if ($case.Key -in @('stale_identity','adapter_failure')) {
                Assert (-not $result.shutdown.exit_confirmed -and -not (Test-Path (Join-Path $root 'fake-signal')) -and -not (Test-Path (Join-Path $root 'fake-kill'))) 'stale identity must never be signalled or killed'
            } else { Assert $result.shutdown.exit_confirmed "$($case.Key): cleanup not confirmed" }
            if ($case.Key -in @('signal_failure','forced_stop')) {
                Assert ($result.stop_mode -eq 'forced_kill') "$($case.Key): expected bounded forced stop"
            }
            if ($case.Key -in @('result_write','status_write')) {
                Assert (-not $result.finalization_complete) "$($case.Key): publication failure hidden"
            }
            if ($case.Key -in @('disk_startup','disk_warmup','disk_baseline')) {
                $last = Get-Content -LiteralPath (Join-Path $root 'samples.jsonl') -Tail 1 | ConvertFrom-Json
                Assert ($last.phase -eq $case.Key.Substring(5)) "$($case.Key): wrong phase exercised"
            }
            if ($complete) {
                $rows = @(Get-Content -LiteralPath (Join-Path $root 'samples.jsonl') | ConvertFrom-Json)
                $baseline = @($rows | Where-Object phase -eq 'baseline')
                $span = $baseline[-1].elapsed_seconds - $baseline[0].elapsed_seconds
                Assert ($span -eq $(if ($case.Key -eq 'exact_endpoint') {86400} else {86460})) "$($case.Key): invalid endpoint span $span"
                Assert $baseline[-1].metrics_ok 'completion endpoint must be valid'
                if ($case.Key -eq 'bad_endpoint') { Assert (-not $baseline[-2].metrics_ok) 'failed endpoint must remain in evidence' }
                if ($case.Key -eq 'unhealthy_endpoint') { Assert ($baseline[-2].health -eq 503 -and $baseline[-2].metrics_ok) 'unhealthy endpoint with valid metrics must remain in evidence' }
            }
        }
        $outcomes += @{scenario=$case.Key; exit_code=$code; checks_passed=$true}
        Write-Output "$($case.Key): passed"
    }
    # Collector restarts must refuse existing evidence before any mutation.
    $root = Join-Path $OutputRoot 'exact_endpoint'
    $before = (Get-FileHash -LiteralPath (Join-Path $root 'result.json')).Hash
    & (Join-Path $PSHOME 'pwsh.exe') -NoProfile -NonInteractive -File (Join-Path $OutputRoot 'collector.ps1') `
        -Exe $exe -Root $root -Commit ('b'*40) -Ui stub -BuildRecord $buildPath *> (Join-Path $OutputRoot 'restart.log')
    Assert ($LASTEXITCODE -ne 0 -and (Get-FileHash -LiteralPath (Join-Path $root 'result.json')).Hash -eq $before) 'restart must preserve evidence'
    $outcomes += @{scenario='restart'; checks_passed=$true}
    $outcomes | ConvertTo-Json | Set-Content -LiteralPath (Join-Path $OutputRoot 'checks.json')
    Write-Output "$($outcomes.Count) integrated collector rehearsals passed; no application or network started."
} finally { $env:CR0_REHEARSAL_SCENARIO = $previousScenario }
