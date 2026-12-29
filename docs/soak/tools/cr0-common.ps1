# Pure decisions and injectable cleanup used by the production collector and tests.
function New-SoakClock { [Diagnostics.Stopwatch]::StartNew() }
function Get-SoakUtcNow { [DateTimeOffset]::UtcNow }
function Wait-SoakTick { Start-Sleep -Seconds 1 }
function Get-SoakExecutableVersion([string]$Path) { (& $Path --version | Out-String).Trim() }
function Get-SoakVolumes([string[]]$Volumes) {
    foreach ($volume in $Volumes) {
        $drive = [IO.DriveInfo]::new($volume)
        if (-not $drive.IsReady) { throw 'Storage volume unavailable' }
        @{ volume = $volume; free_bytes = $drive.AvailableFreeSpace; total_bytes = $drive.TotalSize }
    }
}
function Test-SoakFileInUse($ErrorRecord) {
    # Another program has the file open: Windows' sharing (32) and lock (33) violations, and
    # "access denied" when an open file is replaced. The open or the replacement itself failed,
    # so nothing was written yet and a new try can't write a line twice.
    $cause = $ErrorRecord.Exception.GetBaseException()
    return ($cause -is [UnauthorizedAccessException]) -or
        (($cause -is [IO.IOException]) -and (($cause.HResult -band 0xFFFF) -in @(32, 33)))
}
function Write-SoakText([string]$Path, [string]$Content, [bool]$Append) {
    # A virus scanner or a viewer can hold a file for a moment: that must not end a 24-hour run.
    for ($attempt = 0; $true; $attempt++) {
        try {
            if ($Append) { [IO.File]::AppendAllText($Path, $Content + [Environment]::NewLine, [Text.UTF8Encoding]::new($false)) }
            else { [IO.File]::WriteAllText($Path, $Content, [Text.UTF8Encoding]::new($false)) }
            return
        } catch {
            if ($attempt -ge 20 -or -not (Test-SoakFileInUse $_)) { throw }
            Start-Sleep -Milliseconds 250
        }
    }
}

# ---- The crawler's limits, from its preset and the build's switches (X-win-soak-limits) ----
# As linux/collect.py's round1_bounds, which doesn't read the slots gauge; test_win_soak_limits.py
# holds the numbers to the product's code (crates/dht/src/node/mod.rs and node/sampler.rs).
$SoakPresetSlots = @{ low = 32; balanced = 128; aggressive = 256 }
$SoakBaseSlots = 32       # dht.preset_slots off
$SoakMaxFrontier = 20000  # one queue; dht.sample_backoff_escalate on adds a second
function Read-SoakSwitch([string]$Text, [string]$Name) {
    # lodestar_dht_switch{switch="..."}: $true, $false, or $null when the build doesn't say.
    $match = [regex]::Match($Text, '(?m)^lodestar_dht_switch\{switch="' + [regex]::Escape($Name) + '"\} ([01])(?:\.0+)?\r?$')
    if (-not $match.Success) { return $null }
    return $match.Groups[1].Value -eq '1'
}
function Get-SoakLimits([string]$Text, [string]$Preset = 'balanced') {
    # The preset is the ceiling: a build that says more slots than its preset has is held to the
    # preset's, or a wrong slot count would raise the very limit that has to catch it.
    # The gauge is missing, or 0, until the DHT has started: the preset counts then, and the
    # higher queue without its switch, so that a build that hasn't said it yet never stops a
    # run (docs/decisions/2026-12-28-X-qual-dry-run.md). A build that says none of the three is
    # older than them and has the old limits. analyze_cr0.py's sample_limits is the same rule.
    $said = Read-SoakOptionalMetric $Text 'dht_lookup_slots_capacity'
    $presetSlots = Read-SoakSwitch $Text 'preset_slots'
    $escalate = Read-SoakSwitch $Text 'sample_backoff_escalate'
    $older = $null -eq $said -and $null -eq $presetSlots -and $null -eq $escalate
    $most = if ($older -or $presetSlots -eq $false) { $SoakBaseSlots } else { $SoakPresetSlots[$Preset] }
    $fits = $null -ne $said -and $said -gt 0 -and $said -le $most
    return [ordered]@{
        peer_requests = [long]$(if ($fits) { $said } else { $most })
        peer_requests_from = if ($older) { 'old limits' } elseif ($fits) { 'build' } else { 'preset' }
        lookup_slots_said = $said; lookup_slots_preset = $most
        sampler_states = 200000
        sample_frontier = if ($older -or $escalate -eq $false) { $SoakMaxFrontier } else { 2 * $SoakMaxFrontier }
        sample_frontier_from = if ($older) { 'old limits' } elseif ($null -ne $escalate) { 'build' } else { 'higher' }
        outstanding_rpcs = 1024; pool_lookups = 256
    }
}
function Get-SoakOverLimit($Values, $Limits) {
    # What is above its limit, as short texts for events.log. Equal is backpressure, not a fault.
    $seen = [ordered]@{
        peer_requests = $Values.dht_peer_active + $Values.dht_peer_queued
        sampler_states = $Values.dht_sample_cooling + $Values.dht_sample_inflight
        sample_frontier = $Values.dht_sample_frontier
        outstanding_rpcs = $Values.dht_outstanding
        pool_lookups = $Values.fetch_lookups
    }
    foreach ($name in $seen.Keys) {
        if ($seen[$name] -gt $Limits[$name]) { "$name $($seen[$name]) over $($Limits[$name])" }
    }
}
function Get-SoakOwnMemory([long]$WorkingSet, [long]$Private) {
    # Lodestar's own memory in RAM is at most the smaller of the two. The working set also has
    # the library and index files Windows keeps loaded, which don't count (owner-decisions 2.146).
    return [math]::Min($WorkingSet, $Private)
}
function Test-SoakGapVoidsMemory([double]$Last, [double]$Now, [double]$BaselineElapsed, [double]$FromHour = 12, [double]$ToHour = 24, [double]$MaxGap = 180) {
    # analyze_cr0.py doesn't judge memory with a gap over 180 s in baseline hours 12-24, so
    # after one (the PC slept) the rest of the run can't pass. An earlier gap doesn't end the
    # run, but the report then says "Gate evidence: no: coverage_below_required".
    $from = [math]::Max($Last, $BaselineElapsed + $FromHour * 3600)
    $to = [math]::Min($Now, $BaselineElapsed + $ToHour * 3600)
    return ($to - $from) -gt $MaxGap
}

function Test-SoakLaunchEnvironment([string]$Bind,
    [scriptblock]$Processes = { @(Get-Process -ErrorAction Stop | Select-Object -ExpandProperty ProcessName) },
    [scriptblock]$Listeners = {
        $net = [Net.NetworkInformation.IPGlobalProperties]::GetIPGlobalProperties()
        @{ tcp=@($net.GetActiveTcpListeners()); udp=@($net.GetActiveUdpListeners()) }
    },
    [bool]$Attach = $false) {
    $uri = $null
    if (-not [Uri]::TryCreate("http://$Bind", [UriKind]::Absolute, [ref]$uri) -or
        $uri.Host -ne '127.0.0.1' -or $uri.Port -lt 1024 -or $uri.Port -gt 65535 -or
        $uri.AbsolutePath -ne '/' -or $uri.Query -or $uri.Fragment -or $uri.UserInfo) {
        throw 'Use an explicit unprivileged IPv4 loopback HTTP bind.'
    }
    $names = @(& $Processes)
    # Service mode attaches to the installed service, which owns the process and ports.
    if (-not $Attach -and ($names | Where-Object { $_ -like 'lodestar*' })) { throw 'Another Lodestar process is running.' }
    if ($names | Where-Object { $_ -in @('Docker Desktop', 'com.docker.backend', 'dockerd', 'docker-proxy') }) {
        throw 'Docker must remain stopped for the native baseline.'
    }
    if ($Attach) { return }
    $ports = & $Listeners
    if ($ports.tcp | Where-Object Port -eq $uri.Port) { throw 'HTTP port is already owned.' }
    if ($ports.udp | Where-Object Port -eq 6881) { throw 'DHT port is already owned.' }
}

function Test-SoakBuildRecord($Record, [string]$ExeHash, [string]$Commit, [string]$Ui) {
    if ($Record.schema_version -ne 1 -or $Record.exe_sha256 -ne $ExeHash -or
        $Record.source_commit -ne $Commit -or $Record.ui -ne $Ui -or
        $Record.exe_sha256 -notmatch '^[0-9a-fA-F]{64}$' -or
        $Record.index_sha256 -notmatch '^[0-9a-fA-F]{64}$' -or
        $Record.source_commit -notmatch '^[0-9a-fA-F]{40}$' -or
        [string]::IsNullOrWhiteSpace($Record.rustc) -or
        [string]::IsNullOrWhiteSpace($Record.cargo) -or
        [string]::IsNullOrWhiteSpace($Record.target)) {
        throw 'Build record is incomplete or does not match the candidate.'
    }
}

function Save-SoakJson($Value, [string]$Path, [scriptblock]$Replace = { param($a, $b) [IO.File]::Move($a, $b, $true) }) {
    $temp = "$Path.$([Guid]::NewGuid().ToString('N')).tmp"
    try {
        [IO.File]::WriteAllText($temp, ($Value | ConvertTo-Json -Depth 12), [Text.UTF8Encoding]::new($false))
        for ($attempt = 0; $true; $attempt++) {
            try { & $Replace $temp $Path; return } catch {
                # A file held by another program gets 5 s, any other failure three tries.
                $inUse = Test-SoakFileInUse $_
                if ($attempt -ge $(if ($inUse) { 20 } else { 2 })) { throw }
                Start-Sleep -Milliseconds $(if ($inUse) { 250 } else { 50 })
            }
        }
    } finally {
        if ([IO.File]::Exists($temp)) { [IO.File]::Delete($temp) }
    }
}

function Get-SoakGuardReason($Volumes, [long]$StopBytes, [long]$LogBytes, [long]$MaxLogBytes, [int]$ReadFailures) {
    if ($ReadFailures -ge 3) { return 'disk_monitor_failed' }
    foreach ($volume in $Volumes) {
        if ($volume.free_bytes -lt $StopBytes) { return 'disk_reserve_reached' }
    }
    if ($LogBytes -gt $MaxLogBytes) { return 'redirected_logs_limit' }
    return $null
}

function Test-SoakEndpoint([double]$Elapsed, $EndAt, [bool]$MetricsOk, $BaselineStart) {
    return $MetricsOk -and $null -ne $BaselineStart -and $null -ne $EndAt -and $Elapsed -ge $EndAt
}

function Enable-SoakKeepAwake {
    # Windows doesn't go to sleep by itself while this PowerShell runs. Closing a lid still
    # can, and an ended collector asks for nothing any more.
    if (-not ('Cr0Soak.Power' -as [type])) {
        Add-Type -Namespace Cr0Soak -Name Power -MemberDefinition @'
[DllImport("kernel32.dll", SetLastError=true)] public static extern uint SetThreadExecutionState(uint flags);
'@
    }
    # ES_CONTINUOUS (0x80000000) with ES_SYSTEM_REQUIRED (0x1); 0 means it was refused.
    if ([Cr0Soak.Power]::SetThreadExecutionState([uint32]2147483649) -eq 0) { throw 'Windows refused the keep-awake request.' }
}

function Enable-SoakChildCtrlC {
    # Automation hosts can start PowerShell with the inheritable ignore-Ctrl+C
    # flag set. Installing an application handler does not clear that flag.
    if (-not ('Cr0Soak.Inheritance' -as [type])) {
        Add-Type -Namespace Cr0Soak -Name Inheritance -MemberDefinition @'
[DllImport("kernel32.dll", SetLastError=true)] public static extern bool SetConsoleCtrlHandler(IntPtr handler, bool add);
'@
    }
    if (-not [Cr0Soak.Inheritance]::SetConsoleCtrlHandler([IntPtr]::Zero, $false)) {
        throw 'Cannot enable Ctrl+C handling for the child.'
    }
}

function New-SoakWindowsProcessAdapter($Process, [string]$Identity, [string]$SignalScript = (Join-Path $PSScriptRoot 'cr0-signal.ps1')) {
    # Console attachment resets handlers, and CTRL_C delivery is asynchronous.
    # Keep the supervisor outside the target console throughout signaling. Any
    # helper compilation/attachment failure is caught by Stop-SoakChild, which
    # still waits and uses its identity-checked forced-stop fallback.
    return @{
        State = {
            $Process.Refresh()
            @{ identity = if ($Process.HasExited) { $Identity } else { "$($Process.Id):$($Process.StartTime.ToUniversalTime().Ticks)" }; exited = $Process.HasExited; exit_code = if ($Process.HasExited) { $Process.ExitCode } else { $null } }
        }.GetNewClosure()
        Signal = {
            $helper = Start-Process -FilePath (Join-Path $PSHOME 'pwsh.exe') -ArgumentList @(
                '-NoProfile', '-NonInteractive', '-File', ('"' + $signalScript + '"'),
                '-ProcessId', $Process.Id, '-StartTicks', $Process.StartTime.ToUniversalTime().Ticks
            ) -PassThru -WindowStyle Hidden
            try {
                if (-not $helper.WaitForExit(15000)) { $helper.Kill(); [void]$helper.WaitForExit(5000); return $false }
                return $helper.ExitCode -eq 0
            } finally {
                $helper.Dispose()
            }
        }.GetNewClosure()
        Wait = { param($ms) $Process.WaitForExit($ms) }.GetNewClosure()
        Kill = { $Process.Kill() }.GetNewClosure()
    }
}

function Stop-SoakChild([string]$ExpectedIdentity, [hashtable]$Adapter) {
    $outcome = [ordered]@{ stop_mode = 'unknown'; exit_confirmed = $false; signal_delivered = $false; exit_code = $null; errors = @() }
    $watch = [Diagnostics.Stopwatch]::StartNew()
    try {
        $state = & $Adapter.State
        if ($state.identity -ne $ExpectedIdentity) { throw 'process_identity_mismatch' }
        if ($state.exited) {
            $outcome.exit_confirmed = $true
            $outcome.exit_code = $state.exit_code
            $outcome.stop_mode = "already_exited_$($state.exit_code)"
        } else {
            try { $outcome.signal_delivered = [bool](& $Adapter.Signal) }
            catch { $outcome.errors += 'signal_failed' }
            $gracefulExit = $false
            try { $gracefulExit = [bool](& $Adapter.Wait 60000) }
            catch { $outcome.errors += 'graceful_wait_failed' }
            if ($gracefulExit) {
                $state = & $Adapter.State
                if ($state.identity -ne $ExpectedIdentity -or -not $state.exited) { throw 'exit_identity_mismatch' }
                $outcome.exit_code = $state.exit_code
                $outcome.exit_confirmed = $true
                $outcome.stop_mode = "exited_$($state.exit_code)"
            } else {
                $state = & $Adapter.State
                if ($state.identity -ne $ExpectedIdentity) { throw 'kill_identity_mismatch' }
                if (-not $state.exited) { & $Adapter.Kill }
                $outcome.stop_mode = 'kill_unconfirmed'
                if (& $Adapter.Wait 30000) {
                    $state = & $Adapter.State
                    if ($state.identity -ne $ExpectedIdentity -or -not $state.exited) { throw 'kill_exit_identity_mismatch' }
                    $outcome.exit_confirmed = $true
                    $outcome.exit_code = $state.exit_code
                    $outcome.stop_mode = 'forced_kill'
                }
            }
        }
    } catch { $outcome.errors += 'process_cleanup_failed' }
    $outcome.shutdown_seconds = $watch.Elapsed.TotalSeconds
    return $outcome
}

function Complete-SoakEvidence($Result, [string]$StatusPath, [string]$ResultPath,
    [scriptblock]$Save = { param($v, $p) Save-SoakJson $v $p }) {
    $failures = 0
    $Result.publication_failures = @()
    $Result.finalization_complete = $false
    # Status failure must not suppress result publication (or vice versa).
    foreach ($path in @($StatusPath, $ResultPath)) {
        # The result is the last publication; it includes earlier status failure.
        $Result.finalization_complete = $path -eq $ResultPath -and $failures -eq 0
        try { & $Save $Result $path } catch {
            $failures++
            $Result.publication_failures += if ($path -eq $StatusPath) { 'status' } else { 'result' }
            $Result.finalization_complete = $false
        }
    }
    # If result publication fails, mark the earlier status incomplete if possible.
    if ($Result.publication_failures -contains 'result') {
        try { & $Save $Result $StatusPath } catch { }
    }
    return $failures
}

# ---- Windows 1.0 soak: service identity and lifecycle records (M8-WIN-1) ----
# Aggregate-only: versions, booleans and counts. No paths, user names or addresses.
function Get-SoakServiceIdentity([string]$Name,
    [scriptblock]$Query = { param($n) $svc = Get-CimInstance Win32_Service -Filter "Name='$n'"
        if ($svc -and $svc.ProcessId) { $proc = Get-Process -Id $svc.ProcessId
            @{ pid = [int]$svc.ProcessId; start_ticks = $proc.StartTime.ToUniversalTime().Ticks } } }) {
    $found = & $Query $Name
    if ($null -eq $found) { throw 'Service is not running.' }
    return $found
}

function Get-SoakImagePath([string]$PathName) {
    # The executable in a service's ImagePath: quoted, or up to the first ".exe".
    if ($PathName -match '^\s*"([^"]+)"') { return $Matches[1] }
    if ($PathName -match '^\s*(.+?\.exe)(\s|$)') { return $Matches[1] }
    throw 'Cannot read the service image path.'
}

function Get-SoakServiceImage([string]$Name,
    [scriptblock]$Query = { param($n) (Get-CimInstance Win32_Service -Filter "Name='$n'").PathName }) {
    # SHA-256 of the binary the service is registered to run; the path is not recorded.
    # lodestar.exe has no file-version resource, so the hash is the only binding.
    $path = Get-SoakImagePath (& $Query $Name)
    @{ sha256 = (Get-FileHash -LiteralPath $path -Algorithm SHA256).Hash }
}

function Assert-SoakAttachBinding([string]$Name, [string]$Exe, [hashtable]$Probe = @{}) {
    # At attach, the file the soak hashes must be the file the service process runs.
    # An MSI upgrade can replace the file and leave the old process running (files in use,
    # reboot pending). Refuse then, so run.sha256 and the samples describe the process measured.
    # Only hashes are compared and reported; no path leaves this function. $Probe replaces the Windows calls in tests.
    $p = @{
        Identity = { param($n) Get-SoakServiceIdentity $n }
        ProcessImage = { param($procId) (Get-Process -Id $procId).Path }
        Hash = { param($f) (Get-FileHash -LiteralPath $f -Algorithm SHA256).Hash }
        ServiceImage = { param($n) (Get-SoakServiceImage $n).sha256 }
    }
    foreach ($key in $Probe.Keys) { $p[$key] = $Probe[$key] }
    $registered = & $p.ServiceImage $Name
    $id = & $p.Identity $Name
    $running = & $p.ProcessImage $id.pid
    if ([string]::IsNullOrEmpty($running)) { throw 'Cannot read the running service program file. Run this from an elevated PowerShell.' }
    if ((& $p.Hash $running) -ne $registered) {
        throw 'The running service is not the installed program file (an upgrade may be waiting on a restart). Restart the service, or reboot if Windows says a restart is pending, then start the soak again.'
    }
    if ((& $p.Hash $Exe) -ne $registered) {
        throw '-Exe is not the file the service is installed from. Point -Exe at the installed lodestar.exe.'
    }
    # The identity and hash the check passed on; the collector must see the same ones when it binds.
    return @{ pid = $id.pid; start_ticks = $id.start_ticks; sha256 = $registered }
}

function Assert-SoakAttachUnchanged($Attach, $Identity, [string]$ImageSha256, [string]$ExeSha256) {
    # The service the collector binds must be the process and file Assert-SoakAttachBinding passed on.
    if ($Identity.pid -ne $Attach.pid -or $Identity.start_ticks -ne $Attach.start_ticks) { throw 'The service restarted while the soak was starting. Start the soak again.' }
    if ($ImageSha256 -ne $Attach.sha256 -or $ImageSha256 -ne $ExeSha256) { throw 'The service program file changed while the soak was starting. Start the soak again.' }
}

function Save-SoakLifecycle([string]$Path, [string]$Step, [hashtable]$Fields) {
    # Merge one step ('upgrade' or 'uninstall') into lifecycle.json.
    $record = if ([IO.File]::Exists($Path)) { Get-Content -LiteralPath $Path -Raw | ConvertFrom-Json -AsHashtable } else { @{ schema_version = 1 } }
    $record[$Step] = $Fields
    Save-SoakJson $record $Path
}

function Read-SoakOptionalMetric([string]$Text, [string]$Name) {
    # A sample value that may be absent: $null when the series isn't there (unknown, never 0);
    # a series that's there but unreadable still throws, as a required one does.
    if (-not [regex]::IsMatch($Text, '(?m)^lodestar_' + [regex]::Escape($Name) + ' ')) { return $null }
    $match = [regex]::Match($Text, '(?m)^lodestar_' + [regex]::Escape($Name) + ' ([0-9.]+)\r?$')
    if (-not $match.Success) { throw "Unreadable metric: $Name" }
    return [double]::Parse($match.Groups[1].Value, [Globalization.CultureInfo]::InvariantCulture)
}

function Get-SoakTorrentCount([string]$Bind,
    [scriptblock]$Fetch = { param($url) (Invoke-WebRequest $url -TimeoutSec 5).Content },
    [double]$DeadlineSeconds = 120, [int]$PollMilliseconds = 1000) {
    # The server leaves lodestar_torrents out until its start-up count lands, seconds after
    # a start (X-healthz-count-async): poll until it's there, up to the deadline.
    $watch = [Diagnostics.Stopwatch]::StartNew()
    while ($true) {
        $text = & $Fetch "http://$Bind/metrics"
        $match = [regex]::Match([string]$text, '(?m)^lodestar_torrents ([0-9.]+)\r?$')
        if ($match.Success) {
            return [long][double]::Parse($match.Groups[1].Value, [Globalization.CultureInfo]::InvariantCulture)
        }
        if ($watch.Elapsed.TotalSeconds -ge $DeadlineSeconds) {
            throw "Missing metric: torrents (the start-up torrent count didn't land within $DeadlineSeconds s)"
        }
        Start-Sleep -Milliseconds $PollMilliseconds
    }
}

function Get-SoakInstalledVersion([string]$Exe = (Join-Path $env:ProgramFiles 'Lodestar\lodestar.exe'),
    [scriptblock]$Version = { param($path) Get-SoakExecutableVersion $path }) {
    # Information only: --version prints Cargo.toml's base version, so two RCs look alike.
    (& $Version $Exe) -replace '^\S+\s+', ''
}

function Save-SoakUpgrade([Parameter(Mandatory)][string]$Path, [string]$FromVersion,
    [Parameter(Mandatory)][ValidatePattern('^[0-9A-Fa-f]{64}$')][string]$FromImageSha256,
    [Parameter(Mandatory)][ValidateRange(1, [long]::MaxValue)][long]$TorrentsBefore,
    [Parameter(Mandatory)][ValidateRange(1, [long]::MaxValue)][long]$PreviousStartTicks,
    [string]$Bind = '127.0.0.1:8090', [string]$Service = 'Lodestar', [string]$DataDir = (Join-Path $env:ProgramData 'Lodestar'),
    [string]$Exe = (Join-Path $env:ProgramFiles 'Lodestar\lodestar.exe'), [hashtable]$Probe = @{}) {
    # Run after the MSI upgrade finished. FromVersion, FromImageSha256 and PreviousStartTicks
    # are measured before it. $Probe replaces the Windows calls in tests.
    $p = @{
        Identity = { param($n) Get-SoakServiceIdentity $n }
        Status = { param($n) (Get-Service $n).Status }
        ProcessImage = { param($procId) (Get-Process -Id $procId).Path }
        Hash = { param($f) (Get-FileHash -LiteralPath $f -Algorithm SHA256).Hash }
        Data = { param($d) [bool](Get-ChildItem -LiteralPath $d -ErrorAction SilentlyContinue | Select-Object -First 1) }
        Torrents = { param($b) Get-SoakTorrentCount $b }
        Version = { param($e) Get-SoakInstalledVersion $e }
        ServiceImage = { param($n) (Get-SoakServiceImage $n).sha256 }
    }
    foreach ($key in $Probe.Keys) { $p[$key] = $Probe[$key] }
    $now = & $p.Identity $Service
    $image = & $p.ProcessImage $now.pid
    Save-SoakLifecycle $Path 'upgrade' @{
        from_version = $FromVersion; to_version = (& $p.Version $Exe)
        from_image_sha256 = $FromImageSha256; to_image_sha256 = (& $p.ServiceImage $Service)
        service_running = ((& $p.Status $Service) -eq 'Running')
        service_restarted = ($now.start_ticks -gt $PreviousStartTicks)
        image_matches_installed = ((& $p.Hash $image) -eq (& $p.Hash $Exe))
        data_present = [bool](& $p.Data $DataDir)
        torrents_before = $TorrentsBefore; torrents_after = (& $p.Torrents $Bind)
    }
}

function Save-SoakUninstall([string]$Path, [ValidateSet('kept', 'removed')][string]$DataPolicy,
    [string]$Service = 'Lodestar', [string]$DataDir = (Join-Path $env:ProgramData 'Lodestar'),
    [string]$ProgramDir = (Join-Path $env:ProgramFiles 'Lodestar'), [hashtable]$Probe = @{}) {
    $p = @{
        ServicePresent = { param($n) [bool](Get-Service $n -ErrorAction SilentlyContinue) }
        Exists = { param($d) [bool](Test-Path -LiteralPath $d) }
    }
    foreach ($key in $Probe.Keys) { $p[$key] = $Probe[$key] }
    Save-SoakLifecycle $Path 'uninstall' @{
        service_present = (& $p.ServicePresent $Service)
        program_files_present = (& $p.Exists $ProgramDir)
        data_present = (& $p.Exists $DataDir); data_policy = $DataPolicy
    }
}
