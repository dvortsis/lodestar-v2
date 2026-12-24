<#
.SYNOPSIS
  Smoke-test the Windows packages on a clean runner (needs an elevated shell).

  -Msi : install silently, check files, service, firewall rules and the Start-menu
         shortcut, run the installed binary and check /healthz, uninstall (data
         stays), then install with the Defender box ticked, uninstall with
         REMOVE_DATA=1 (data goes).
  -Zip : unpack the portable zip, run it with a temporary data folder, check /healthz.
  Both also run the M6 exit flow on the binary with its own temporary data folder: setup by
  token, the crawler out of its setup hold, an imported fixture found by a search
  (packaging/smoke/flow.py, which needs python).

  The installed service is started for real: Start-Service, /healthz on 8090, Restart now
  (the SCM starts it again after 60 s), Stop-Service.
#>
param(
  [string]$Msi,
  [string]$UpgradeMsi,   # the same product at a higher version, for the upgrade check
  [string]$Zip,
  [int]$Port = 18090
)
$ErrorActionPreference = 'Stop'
if (-not $Msi -and -not $Zip) { throw 'pass -Msi <file> and/or -Zip <file>' }
# msiexec rejects paths that mix / and \ (error 1619), so use full Windows paths.
if ($Msi) { $Msi = (Resolve-Path $Msi).ProviderPath }
if ($UpgradeMsi) { $UpgradeMsi = (Resolve-Path $UpgradeMsi).ProviderPath }
if ($Zip) { $Zip = (Resolve-Path $Zip).ProviderPath }

function Assert($ok, $msg) { if (-not $ok) { throw "SMOKE FAILED: $msg" } }

# Windows can hold a killed process's files for a moment; the temp folder is only scratch
# space, so retry and then give up with a warning rather than fail the smoke test.
function Remove-Scratch([string]$path) {
  for ($i = 0; $i -lt 10; $i++) {
    try { Remove-Item -LiteralPath $path -Recurse -Force -ErrorAction Stop; return } catch { Start-Sleep -Seconds 1 }
  }
  Write-Host "::warning::could not remove $path"
}

# The first-run setup token is only ever printed redacted.
function Hide-Token($lines) { $lines -replace 'setup token \S+', 'setup token [redacted]' }

function Test-Serve([string]$exe, [string]$dataDir) {
  # Releases are built without the `fixture` feature (`serve --fixture` test data).
  # The flag always exists; a build without the feature refuses it with exactly
  # this line and exit status 2 (crates/lodestar/src/fixture.rs). Any other
  # failure (a bad argument, a missing folder) must not pass for the refusal.
  $refusal = 'lodestar serve --fixture: this build has no fixture backend (feature `fixture`)'
  # Each stderr line arrives as an ErrorRecord; its string is the line itself.
  $fxLines = @(& $exe serve --fixture (Join-Path ([IO.Path]::GetTempPath()) 'lodestar-fixture-check') 2>&1 |
    ForEach-Object { "$_".TrimEnd() })
  $fxStatus = $LASTEXITCODE
  if ($fxStatus -ne 2 -or $fxLines -cnotcontains $refusal) { $fxLines | ForEach-Object { Write-Host $_ } }
  Assert ($fxStatus -eq 2 -and $fxLines -ccontains $refusal) "serve --fixture didn't refuse with the no-fixture line and exit status 2 (got $fxStatus); release builds must leave out the fixture feature"
  # Releases leave out workers and companions (crates/lodestar/src/later.rs).
  foreach ($later in @(@('worker', '--join', '127.0.0.1:8091'), @('companion', 'list'))) {
    $laterText = (@(& $exe @later 2>&1 | ForEach-Object { "$_" }) -join "`n")
    Assert ($LASTEXITCODE -eq 3 -and $laterText.Contains("come with a later version, Lodestar 1.0. This version doesn't have them")) "lodestar $later didn't refuse with exit status 3 (got $LASTEXITCODE): $laterText"
  }
  New-Item -ItemType Directory -Force $dataDir | Out-Null
  $env:LODESTAR_DATA_DIR = $dataDir
  $env:LODESTAR_HTTP_BIND = "127.0.0.1:$Port"
  $env:LODESTAR_DHT_ENABLED = 'false'
  $log = Join-Path $dataDir 'smoke.log'
  $p = Start-Process -FilePath $exe -ArgumentList 'serve' -PassThru -WindowStyle Hidden `
        -RedirectStandardOutput $log -RedirectStandardError "$log.err"
  try {
    $ok = $false
    for ($i = 0; $i -lt 60 -and -not $ok; $i++) {
      if ($p.HasExited) { throw "lodestar exited early ($($p.ExitCode)): $(Hide-Token (Get-Content $log, "$log.err" -Raw))" }
      try {
        $r = Invoke-WebRequest -UseBasicParsing -TimeoutSec 2 "http://127.0.0.1:$Port/healthz"
        $ok = ($r.StatusCode -eq 200)
      } catch { Start-Sleep -Seconds 1 }
    }
    Assert $ok '/healthz never answered'
    Write-Host "healthz: $((Invoke-WebRequest -UseBasicParsing "http://127.0.0.1:$Port/healthz").Content)"
    $index = (Invoke-WebRequest -UseBasicParsing "http://127.0.0.1:$Port/").Content
    Assert ($index -notmatch 'UI not built') '/ served the stub page: the web UI was not embedded'
    Assert ($index -match '_app/') '/ is not the SvelteKit index.html'
  } finally {
    # Windows has no SIGTERM; stop it hard (the graceful path is the service's job).
    if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force; $p.WaitForExit(15000) | Out-Null }
    Remove-Item Env:LODESTAR_DATA_DIR, Env:LODESTAR_HTTP_BIND, Env:LODESTAR_DHT_ENABLED -ErrorAction SilentlyContinue
  }
}

# Setup by token, the crawler out of its setup hold, an imported fixture found by a search:
# the steps in packaging/smoke/flow.py, around a lodestar.exe run directly (no service) with
# its own data folder. The server is stopped hard (Windows has no SIGTERM) before the import,
# which needs the store to itself. DHT is on, on a port of its own, so "crawling" includes the
# DHT socket being bound (plan Q1); the server itself may reach the public DHT.
function Test-Flow([string]$exe, [string]$dataDir) {
  $flow = Join-Path $PSScriptRoot '..\smoke\flow.py'
  $py = (Get-Command python -ErrorAction SilentlyContinue)
  if ($null -eq $py) { $py = (Get-Command python3 -ErrorAction SilentlyContinue) }
  Assert ($null -ne $py) 'python is needed for the setup, crawler and search steps (packaging/smoke/flow.py)'
  $url = "http://127.0.0.1:$Port"
  $state = Join-Path $dataDir 'smoke-state'
  New-Item -ItemType Directory -Force $dataDir | Out-Null
  $env:LODESTAR_DATA_DIR = $dataDir
  $env:LODESTAR_HTTP_BIND = "127.0.0.1:$Port"
  $env:LODESTAR_DHT_ENABLED = 'true'
  $env:LODESTAR_DHT_PORT = '16881'
  $procs = @()
  try {
    foreach ($run in 1, 2) {
      $log = Join-Path $dataDir "flow$run.log"
      $p = Start-Process -FilePath $exe -ArgumentList 'serve' -PassThru -WindowStyle Hidden `
            -RedirectStandardOutput $log -RedirectStandardError "$log.err"
      $procs += $p
      $ok = $false
      $deadline = (Get-Date).AddSeconds(60)
      while (-not $ok -and (Get-Date) -lt $deadline) {
        if ($p.HasExited) { throw "lodestar exited early ($($p.ExitCode)): $(Hide-Token (Get-Content $log, "$log.err" -ErrorAction SilentlyContinue))" }
        try { $ok = ((Invoke-WebRequest -UseBasicParsing -TimeoutSec 2 "$url/healthz").StatusCode -eq 200) } catch { Start-Sleep -Seconds 1 }
      }
      Assert $ok "/healthz never answered (run $run)"
      if ($run -eq 1) {
        & $py.Source -I $flow setup --url $url --log $log --log "$log.err" --state $state
        Assert ($LASTEXITCODE -eq 0) 'setup by token failed'
        & $py.Source -I $flow crawler --url $url --state $state --dht
        Assert ($LASTEXITCODE -eq 0) 'the crawler did not leave the setup hold'
        & $py.Source -I $flow later --url $url --state $state
        Assert ($LASTEXITCODE -eq 0) 'the release did not leave out workers and companions'
        # The import needs the store to itself, so the server stops first.
        Stop-Process -Id $p.Id -Force
        $p.WaitForExit(30000) | Out-Null
        Assert $p.HasExited 'lodestar did not exit before the import'
        $fixture = Join-Path $dataDir 'fixture.sqlite3'
        & $py.Source -I $flow fixture $fixture
        Assert ($LASTEXITCODE -eq 0) 'could not make the fixture database'
        & $exe import start --source magnetico --path $fixture
        Assert ($LASTEXITCODE -eq 0) "lodestar import failed (exit $LASTEXITCODE)"
      } else {
        & $py.Source -I $flow search --url $url --state $state
        Assert ($LASTEXITCODE -eq 0) 'the imported fixture was not found by a search'
      }
    }
  } catch {
    # The server's own log, with the setup token redacted, then the failure.
    foreach ($f in Get-ChildItem $dataDir -Filter 'flow*.log*' -ErrorAction SilentlyContinue) {
      Write-Host "--- $($f.Name) (tail, redacted)"
      Hide-Token (Get-Content $f.FullName -Tail 40)
    }
    throw
  } finally {
    foreach ($p in $procs) { if (-not $p.HasExited) { Stop-Process -Id $p.Id -Force; $p.WaitForExit(15000) | Out-Null } }
    Remove-Item Env:LODESTAR_DATA_DIR, Env:LODESTAR_HTTP_BIND, Env:LODESTAR_DHT_ENABLED, Env:LODESTAR_DHT_PORT -ErrorAction SilentlyContinue
  }
}

function Invoke-Msiexec([string[]]$msiArgs, [string]$what) {
  $p = Start-Process msiexec.exe -ArgumentList $msiArgs -Wait -PassThru
  Assert ($p.ExitCode -eq 0 -or $p.ExitCode -eq 3010) "$what failed (msiexec exit $($p.ExitCode)); see the log"
}

if ($Zip) {
  $work = Join-Path ([IO.Path]::GetTempPath()) ("lodestar-zip-" + [guid]::NewGuid())
  Expand-Archive -Path $Zip -DestinationPath $work
  $dir = (Get-ChildItem $work -Directory | Select-Object -First 1).FullName
  foreach ($f in 'lodestar.exe', 'LICENSE', 'README.txt', 'Start Lodestar.cmd') {
    Assert (Test-Path (Join-Path $dir $f)) "zip is missing $f"
  }
  Test-Serve (Join-Path $dir 'lodestar.exe') (Join-Path $work 'data')
  Test-Flow (Join-Path $dir 'lodestar.exe') (Join-Path $work 'flow-data')
  Remove-Scratch $work
  Write-Host "portable zip ok: $Zip"
}

if ($Msi) {
  $installDir = Join-Path $env:ProgramFiles 'Lodestar'
  $dataDir = Join-Path $env:ProgramData 'Lodestar'
  $logs = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }
  Assert (-not (Test-Path $installDir)) 'Lodestar is already installed on this machine'

  # --- a different install folder is refused ---
  $other = Start-Process msiexec.exe -ArgumentList @('/i', "`"$Msi`"", '/qn', '/norestart', 'INSTALLFOLDER=C:\LodestarElsewhere\', '/l*v', "`"$logs\msi-refused-folder.log`"") -Wait -PassThru
  Assert ($other.ExitCode -ne 0) 'an install into another folder went ahead'
  Assert (-not (Test-Path 'C:\LodestarElsewhere')) 'an install into another folder left files behind'

  # --- install (Defender box left off) ---
  Invoke-Msiexec @('/i', "`"$Msi`"", '/qn', '/norestart', '/l*v', "`"$logs\msi-install.log`"") 'install'
  Assert (Test-Path "$installDir\lodestar.exe") 'lodestar.exe not in Program Files'
  Assert (Test-Path $dataDir) 'data folder not created in ProgramData'
  $svc = Get-CimInstance Win32_Service -Filter "Name='Lodestar'"
  if ($null -eq $svc) {
    Write-Host '--- sc query Lodestar'; sc.exe query Lodestar
    Write-Host '--- sc qc Lodestar'; sc.exe qc Lodestar
    Write-Host '--- services named like Lodestar'; Get-CimInstance Win32_Service | Where-Object { $_.Name -like '*odestar*' -or $_.PathName -like '*odestar*' } | Format-List Name, PathName, StartName
  }
  Assert ($null -ne $svc) 'service Lodestar is not registered'
  Assert ($svc.PathName -match 'lodestar\.exe') "service points at $($svc.PathName)"
  Assert ($svc.StartName -eq 'NT SERVICE\Lodestar') "service runs as $($svc.StartName)"
  Assert ($null -eq (Get-NetFirewallRule -DisplayName 'Lodestar web UI*' -ErrorAction SilentlyContinue)) 'the web firewall rule was added without being asked'
  $dht = Get-NetFirewallRule -DisplayName 'Lodestar DHT*' -ErrorAction SilentlyContinue
  Assert ($null -ne $dht) 'DHT firewall rule missing'
  Assert ($dht.Profile -eq 'Private') "DHT firewall rule profile is $($dht.Profile), expected Private only"
  $acl = Get-Acl $dataDir
  Assert $acl.AreAccessRulesProtected 'data folder still inherits permissions from ProgramData'
  $broad = @($acl.Access | Where-Object { $_.IdentityReference.Value -match '(Users|Everyone|Authenticated Users)$' })
  Assert ($broad.Count -eq 0) "data folder grants access to $($broad.IdentityReference -join ', ')"
  $shortcut = Get-ChildItem "$env:ProgramData\Microsoft\Windows\Start Menu\Programs\Lodestar\*" -Include '*.lnk', '*.url' -ErrorAction SilentlyContinue
  Assert ($null -ne $shortcut) 'Start-menu shortcut missing'
  if (Get-Command Get-MpPreference -ErrorAction SilentlyContinue) {
    # Read first, assert outside the try (see the uninstall check below).
    $ex = $null
    try { $ex = @((Get-MpPreference).ExclusionPath) } catch { Write-Host "::warning::could not read Defender settings after install: $_" }
    if ($null -ne $ex) { Assert (-not ($ex -like "$dataDir*")) 'Defender exclusion was added without being asked' }
  }

  # --- the service itself: delayed automatic start, restart on failure, then really start it ---
  $svcKey = Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Services\Lodestar'
  Assert ($svcKey.Start -eq 2) "service start type is $($svcKey.Start), expected 2 (automatic)"
  Assert ($svcKey.DelayedAutostart -eq 1) 'service is not set to delayed start'
  Assert ($null -ne $svcKey.FailureActions) 'service has no failure (recovery) actions'
  Assert ($svcKey.PreshutdownTimeout -eq 60000) "pre-shutdown timeout is $($svcKey.PreshutdownTimeout), expected 60000"
  $failureFlag = (sc.exe qfailure Lodestar | Out-String)
  Assert ($failureFlag -match 'RESTART') 'recovery actions are not restart'
  $privs = (sc.exe qprivs Lodestar | Out-String)
  Assert ($privs -match 'SeChangeNotifyPrivilege') 'service lost SeChangeNotifyPrivilege'
  Assert ($privs -notmatch 'SeImpersonatePrivilege|SeCreateGlobalPrivilege') 'service still holds SeImpersonate or SeCreateGlobal'
  # The installer starts the service (Start="install"): it must be up without anyone starting it.
  $up = $false
  for ($i = 0; $i -lt 90 -and -not $up; $i++) {
    try { $up = ((Invoke-WebRequest -UseBasicParsing -TimeoutSec 2 'http://127.0.0.1:8090/healthz').StatusCode -eq 200) } catch { Start-Sleep -Seconds 1 }
  }
  Assert $up 'the installer did not leave the service running (no /healthz on 8090)'
  Stop-Service Lodestar
  # DHT off so the runner's network is left alone; the service reads this at start.
  Set-Content -LiteralPath "$dataDir\config.toml" -Value "[dht]`nenabled = false`n" -Encoding ascii
  Start-Service Lodestar
  $up = $false
  for ($i = 0; $i -lt 90 -and -not $up; $i++) {
    try { $up = ((Invoke-WebRequest -UseBasicParsing -TimeoutSec 2 'http://127.0.0.1:8090/healthz').StatusCode -eq 200) } catch { Start-Sleep -Seconds 1 }
  }
  if (-not $up) {
    Write-Host '--- service log'
    Get-ChildItem "$dataDir\logs" -ErrorAction SilentlyContinue | ForEach-Object { Write-Host $_.FullName; Hide-Token (Get-Content $_.FullName -Tail 60) }
    Write-Host '--- sc query'; sc.exe query Lodestar
    Write-Host '--- event log'; Get-WinEvent -FilterHashtable @{ LogName = 'System'; ProviderName = 'Service Control Manager' } -MaxEvents 8 -ErrorAction SilentlyContinue | Format-List TimeCreated, Message
  }
  Assert $up 'the service never answered /healthz on 8090'
  Write-Host "service healthz: $((Invoke-WebRequest -UseBasicParsing 'http://127.0.0.1:8090/healthz').Content)"
  $index = (Invoke-WebRequest -UseBasicParsing 'http://127.0.0.1:8090/').Content
  Assert ($index -notmatch 'UI not built') '/ served the stub page: the web UI was not embedded'
  Assert (Test-Path "$dataDir\.lodestar-secured") 'the service did not write its .lodestar-secured marker'
  Assert (Test-Path "$dataDir\logs\lodestar.log") 'the service did not write logs\lodestar.log'

  # --- Restart now: a clean stop with code 0x20000050, then the SCM's recovery action starts it
  # again after 60 s (main.wxs), and /healthz returns. Every wait has a deadline. ---
  $api = 'http://127.0.0.1:8090/api/v1'
  $tokenLine = Select-String -LiteralPath "$dataDir\logs\lodestar.log" -Pattern 'setup token (\S+)' | Select-Object -Last 1
  Assert ($null -ne $tokenLine) 'no setup token in the service log'
  $notice = (Invoke-RestMethod -UseBasicParsing "$api/legal/notice").version
  $claim = @{ token = $tokenLine.Matches[0].Groups[1].Value; password = 'smoke test password'; notice_version = $notice } | ConvertTo-Json -Compress
  $claimed = Invoke-RestMethod -UseBasicParsing -Method Post -Uri "$api/setup" -ContentType 'application/json' -Body $claim -SessionVariable session
  # A session needs the cookie, which $session keeps, and the value setup answered with.
  $session.Headers['X-Lodestar-Page'] = $claimed.page_value
  $restart = (Invoke-RestMethod -UseBasicParsing -Uri "$api/system" -WebSession $session).restart
  Assert ($restart.available -and $restart.method -eq 'service') "Restart now is not offered on the service: $($restart | ConvertTo-Json -Compress)"
  Assert ($restart.estimated_seconds -gt 60) "Restart now says $($restart.estimated_seconds) s; the SCM waits 60 s before starting it again"
  $r = Invoke-WebRequest -UseBasicParsing -Method Post -Uri "$api/system/restart" -ContentType 'application/json' -Body '{}' -WebSession $session
  Assert ($r.StatusCode -eq 202) "POST /system/restart answered $($r.StatusCode)"
  $deadline = (Get-Date).AddSeconds(90)
  do {
    $svc = Get-CimInstance Win32_Service -Filter "Name='Lodestar'"
    if ($svc.State -eq 'Stopped') { break }
    Start-Sleep -Milliseconds 500
  } while ((Get-Date) -lt $deadline)
  Assert ($svc.State -eq 'Stopped') "the service is $($svc.State) after Restart now; it must stop first"
  Assert ($svc.ServiceSpecificExitCode -eq 536870992) "Restart now's service-specific code is $($svc.ServiceSpecificExitCode), expected 536870992 (0x20000050)"
  $up = $false
  $deadline = (Get-Date).AddSeconds(180)
  do {
    try { $up = ((Invoke-WebRequest -UseBasicParsing -TimeoutSec 2 'http://127.0.0.1:8090/healthz').StatusCode -eq 200) } catch { Start-Sleep -Seconds 1 }
  } while (-not $up -and (Get-Date) -lt $deadline)
  if (-not $up) {
    Write-Host '--- sc query'; sc.exe query Lodestar
    Write-Host '--- event log'; Get-WinEvent -FilterHashtable @{ LogName = 'System'; ProviderName = 'Service Control Manager' } -MaxEvents 8 -ErrorAction SilentlyContinue | Format-List TimeCreated, Message
  }
  Assert $up 'the SCM did not start the service again after Restart now (no /healthz on 8090 within 180 s)'
  # Within the day a second one would leave a crash without a recovery: paused, with the hint.
  $restart = (Invoke-RestMethod -UseBasicParsing -Uri "$api/system" -WebSession $session).restart
  Assert (-not $restart.available -and $restart.method -eq 'manual' -and $restart.hint -match 'Windows Services') "after Restart now, /system says $($restart | ConvertTo-Json -Compress); expected it paused"
  Write-Host 'restart now on the service ok'
  Stop-Service Lodestar
  $svc = Get-CimInstance Win32_Service -Filter "Name='Lodestar'"
  Assert ($svc.State -eq 'Stopped') "service is $($svc.State) after Stop-Service"
  Assert ($svc.ExitCode -eq 0) "service stopped with exit code $($svc.ExitCode)"

  # --- setup by token, the crawler out of its setup hold, an import and a search, with the
  # installed binary on its own temporary data folder (the service's folder and its ACL checks
  # below stay as they are) ---
  $flowData = Join-Path $logs 'flow-data-msi'
  Test-Flow "$installDir\lodestar.exe" $flowData
  Remove-Scratch $flowData
  Write-Host 'setup, crawler, import and search on the installed binary ok'

  # --- owner 2.52: the admin's own Explorer entry is refused with the fix, and Repair fixes it ---
  # What Explorer's "Continue" does: an explicit Allow for the clicking administrator, on
  # the folder and everything in it.
  $me = [Security.Principal.WindowsIdentity]::GetCurrent().User.Value
  $icacls = Join-Path $env:SystemRoot 'System32\icacls.exe'
  & $icacls $dataDir /grant "*${me}:(OI)(CI)F" /T /C /Q | Out-Null
  Assert ($LASTEXITCODE -eq 0) 'could not add the administrator entry for the test'
  # A little before the start, so a clock step can't hide the refusal's note.
  $refusedSince = (Get-Date).AddSeconds(-5)
  Start-Service Lodestar -ErrorAction SilentlyContinue
  $deadline = (Get-Date).AddSeconds(60)
  do {
    $svc = Get-CimInstance Win32_Service -Filter "Name='Lodestar'"
    if ($svc.State -eq 'Stopped') { break }
    Start-Sleep -Milliseconds 500
  } while ((Get-Date) -lt $deadline)
  Assert ($svc.State -eq 'Stopped') "the service is $($svc.State) with the administrator's entry on the folder; it must refuse"
  Assert ($svc.ServiceSpecificExitCode -eq 536870915) "the refusal's service-specific code is $($svc.ServiceSpecificExitCode), expected 536870915 (0x20000003)"
  # The reason, with the account and the fix, goes beside the installer's log.
  $reason = Get-Content -LiteralPath (Join-Path $env:SystemRoot 'Temp\lodestar-service.log') -Tail 1
  Assert ($reason -match [regex]::Escape($me)) "the refusal doesn't name the extra account's SID: $reason"
  Assert ($reason -match [regex]::Escape("/remove:g *$me /T /C")) "the refusal doesn't give the icacls fix: $reason"
  # The Application log has the refusal's note (Legal Notice section 5), written by the
  # service's own account, NT SERVICE\Lodestar: the folder and the fix, never the
  # account. A bounded wait: the service writes it as it stops.
  $svcSid = ((& sc.exe showsid Lodestar) | Select-String -Pattern 'S-1-5-80-[0-9-]+').Matches.Value | Select-Object -First 1
  Assert ($svcSid) 'sc showsid gave no service SID for Lodestar'
  $note = $null
  $deadline = (Get-Date).AddSeconds(30)
  do {
    $note = Get-WinEvent -FilterHashtable @{ LogName = 'Application'; ProviderName = 'Lodestar'; Id = 3; StartTime = $refusedSince } -MaxEvents 1 -ErrorAction SilentlyContinue
    if ($note) { break }
    Start-Sleep -Milliseconds 500
  } while ((Get-Date) -lt $deadline)
  Assert ($null -ne $note) 'no Application log event from the source Lodestar (ID 3) within 30 s of the refused start'
  Assert ($note.UserId -and $note.UserId.Value -eq $svcSid) "the refusal's Event Log note was written by '$($note.UserId)', expected the service account NT SERVICE\Lodestar ($svcSid)"
  Assert ($note.Message -match 'Repair') "the refusal's Event Log note doesn't give the fix: $($note.Message)"
  Assert ($note.Message -notmatch [regex]::Escape($me)) "the refusal's Event Log note names the extra account; section 5 allows the folder and the fix only: $($note.Message)"
  # Another account beside it: Repair must still refuse.
  $other = 'S-1-5-32-545'   # Users: an account icacls can name
  & $icacls $dataDir /grant "*${other}:(OI)(CI)R" /C /Q | Out-Null
  Assert ($LASTEXITCODE -eq 0) 'could not add the second account for the test'
  $p = Start-Process msiexec.exe -ArgumentList @('/fa', "`"$Msi`"", '/qn', '/norestart', '/l*v', "`"$logs\msi-repair-refused.log`"") -Wait -PassThru
  Assert ($p.ExitCode -eq 1603) "Repair with another account's entry on the folder ended with msiexec exit $($p.ExitCode), expected 1603 (the install stopped)"
  Assert (Select-String -LiteralPath "$logs\msi-repair-refused.log" -SimpleMatch 'LODESTAR INSTALL STOPPED' -Quiet) "the refused Repair didn't stop in secure-datadir.ps1; see msi-repair-refused.log"
  Assert ((Get-Acl $dataDir).GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]).IdentityReference.Value -contains $other) 'the refused Repair changed the folder'
  & $icacls $dataDir /remove:g "*$other" /C /Q | Out-Null
  # Only the administrator's own entry: Repair removes it everywhere and the service starts.
  Invoke-Msiexec @('/fa', "`"$Msi`"", '/qn', '/norestart', '/l*v', "`"$logs\msi-repair.log`"") 'Repair of the administrator entry'
  # Repair can start the service, which opens and closes SQLite's -shm,
  # -wal and -journal files while the walk below reads their ACLs (a file
  # can vanish and come back between the two reads). Stop it so the folder
  # holds still; it is started again after the check.
  # -NoWait, so the 60 s loop below is the real bound: without it
  # Stop-Service waits as long as the service reports StopPending.
  Stop-Service Lodestar -NoWait -ErrorAction SilentlyContinue
  $deadline = (Get-Date).AddSeconds(60)
  do {
    $svc = Get-CimInstance Win32_Service -Filter "Name='Lodestar'"
    if ($svc.State -eq 'Stopped') { break }
    Start-Sleep -Milliseconds 500
  } while ((Get-Date) -lt $deadline)
  Assert ($svc.State -eq 'Stopped') "the service is $($svc.State) 60 s after asking it to stop for the ACL check"
  # SQLite's -shm, -wal and -journal files can go away between the listing
  # and the ACL read. Skip an item only when the error says it's missing and
  # it is still gone; any other error (access denied included) still fails.
  $left = @(Get-ChildItem -LiteralPath $dataDir -Force -Recurse | Where-Object {
    $item = $_.FullName
    try {
      (Get-Acl -LiteralPath $item -ErrorAction Stop).GetAccessRules($true, $false, [Security.Principal.SecurityIdentifier]).IdentityReference.Value -contains $me
    } catch {
      $gone = $false
      for ($e = $_.Exception; $e; $e = $e.InnerException) {
        if ($e -is [System.Management.Automation.ItemNotFoundException] -or $e -is [System.IO.FileNotFoundException] -or $e -is [System.IO.DirectoryNotFoundException]) { $gone = $true }
      }
      if (-not $gone -or (Test-Path -LiteralPath $item)) { throw }
      $false
    }
  })
  $top = (Get-Acl $dataDir).GetAccessRules($true, $true, [Security.Principal.SecurityIdentifier]).IdentityReference.Value -contains $me
  Assert (-not $top -and $left.Count -eq 0) "Repair left the administrator's entry on $(if ($top) { $dataDir } else { $left[0].FullName })"
  Assert (Test-Path "$dataDir\config.toml") 'Repair lost the data'
  Start-Service Lodestar -ErrorAction SilentlyContinue
  $up = $false
  for ($i = 0; $i -lt 90 -and -not $up; $i++) {
    try { $up = ((Invoke-WebRequest -UseBasicParsing -TimeoutSec 2 'http://127.0.0.1:8090/healthz').StatusCode -eq 200) } catch { Start-Sleep -Seconds 1 }
  }
  Assert $up 'the service did not start after Repair re-secured the folder'
  Stop-Service Lodestar
  Write-Host 'repair of the administrator entry ok'

  # --- upgrade: the next version installed over this one keeps the service, data and ACL ---
  if ($UpgradeMsi) {
    # Start from an install that chose the web rule, so the upgrade (without the option) must keep it.
    Invoke-Msiexec @('/x', "`"$Msi`"", '/qn', '/norestart', '/l*v', "`"$logs\msi-upgrade-prep-uninstall.log`"") 'uninstall before the upgrade check'
    Invoke-Msiexec @('/i', "`"$Msi`"", '/qn', '/norestart', 'WEB_FIREWALL=1', '/l*v', "`"$logs\msi-upgrade-prep.log`"") 'install with the web rule'
    Assert ($null -ne (Get-NetFirewallRule -DisplayName 'Lodestar web UI*' -ErrorAction SilentlyContinue)) 'the web rule is missing right after installing with WEB_FIREWALL=1'
    Set-Content -Path "$dataDir\upgrade-check.txt" -Value 'kept across the upgrade'
    Invoke-Msiexec @('/i', "`"$UpgradeMsi`"", '/qn', '/norestart', '/l*v', "`"$logs\msi-upgrade.log`"") 'upgrade'
    $svc = Get-CimInstance Win32_Service -Filter "Name='Lodestar'"
    Assert ($null -ne $svc) 'the upgrade left no Lodestar service'
    Assert ($svc.StartName -eq 'NT SERVICE\Lodestar') "after the upgrade the service runs as $($svc.StartName)"
    Assert (Test-Path "$installDir\lodestar.exe") 'the upgrade left no lodestar.exe'
    Assert (Test-Path "$dataDir\upgrade-check.txt") 'the upgrade lost data'
    Assert ($null -ne (Get-NetFirewallRule -DisplayName 'Lodestar web UI*' -ErrorAction SilentlyContinue)) 'the upgrade dropped the web firewall rule chosen before'
    $acl = Get-Acl $dataDir
    Assert $acl.AreAccessRulesProtected 'after the upgrade the data folder inherits permissions'
    $broad = @($acl.Access | Where-Object { $_.IdentityReference.Value -match '(Users|Everyone|Authenticated Users)$' })
    Assert ($broad.Count -eq 0) "after the upgrade the data folder grants access to $($broad.IdentityReference -join ', ')"
    Assert ((Get-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Services\Lodestar').DelayedAutostart -eq 1) 'after the upgrade the service is not delayed-start'
    # The upgrade starts the service itself.
    $up = $false
    for ($i = 0; $i -lt 90 -and -not $up; $i++) {
      try { $up = ((Invoke-WebRequest -UseBasicParsing -TimeoutSec 2 'http://127.0.0.1:8090/healthz').StatusCode -eq 200) } catch { Start-Sleep -Seconds 1 }
    }
    Assert $up 'after the upgrade the service was not running (no /healthz on 8090)'
    Stop-Service Lodestar
    Remove-Item "$dataDir\upgrade-check.txt"
    # An explicit WEB_FIREWALL=0 on an upgrade beats the remembered choice.
    Invoke-Msiexec @('/x', "`"$UpgradeMsi`"", '/qn', '/norestart', '/l*v', "`"$logs\msi-untick-uninstall.log`"") 'uninstall before the untick check'
    Invoke-Msiexec @('/i', "`"$Msi`"", '/qn', '/norestart', 'WEB_FIREWALL=1', '/l*v', "`"$logs\msi-untick-install.log`"") 'install with the web rule (untick check)'
    Assert ($null -ne (Get-NetFirewallRule -DisplayName 'Lodestar web UI*' -ErrorAction SilentlyContinue)) 'the web rule is missing before the untick check'
    Invoke-Msiexec @('/i', "`"$UpgradeMsi`"", '/qn', '/norestart', 'WEB_FIREWALL=0', '/l*v', "`"$logs\msi-untick-upgrade.log`"") 'upgrade with WEB_FIREWALL=0'
    Assert ($null -eq (Get-NetFirewallRule -DisplayName 'Lodestar web UI*' -ErrorAction SilentlyContinue)) 'the remembered web rule survived an upgrade with WEB_FIREWALL=0'
    # Back to the first version for the rest of the checks.
    Invoke-Msiexec @('/x', "`"$UpgradeMsi`"", '/qn', '/norestart', '/l*v', "`"$logs\msi-upgrade-uninstall.log`"") 'uninstall of the upgraded product'
    Invoke-Msiexec @('/i', "`"$Msi`"", '/qn', '/norestart', '/l*v', "`"$logs\msi-install-again.log`"") 'install again after the upgrade check'
    Write-Host 'upgrade ok'
  }

  # --- uninstall keeps data ---
  # What the service leaves behind once it has run: its marker plus data.
  Set-Content -Path "$dataDir\.lodestar-secured" -Value 'secured'
  Set-Content -Path "$dataDir\keep-me.txt" -Value 'user data'
  Invoke-Msiexec @('/x', "`"$Msi`"", '/qn', '/norestart', '/l*v', "`"$logs\msi-uninstall.log`"") 'uninstall'
  Assert (-not (Test-Path "$installDir\lodestar.exe")) 'lodestar.exe left behind after uninstall'
  Assert ($null -eq (Get-CimInstance Win32_Service -Filter "Name='Lodestar'")) 'service left behind after uninstall'
  Assert ($null -eq (Get-NetFirewallRule -DisplayName 'Lodestar*' -ErrorAction SilentlyContinue)) 'firewall rules left behind'
  Assert (Test-Path "$dataDir\keep-me.txt") 'uninstall deleted the data folder; it must keep it'

  # --- a non-empty folder Lodestar did not secure must stop the install ---
  Rename-Item "$dataDir\.lodestar-secured" 'marker.off'
  $p = Start-Process msiexec.exe -ArgumentList @('/i', "`"$Msi`"", '/qn', '/norestart', '/l*v', "`"$logs\msi-refused.log`"") -Wait -PassThru
  Assert ($p.ExitCode -ne 0) 'install went ahead on a non-empty folder that was never secured'
  Assert (-not (Test-Path "$installDir\lodestar.exe")) 'refused install left files behind'
  Rename-Item "$dataDir\marker.off" '.lodestar-secured'

  # --- the marker alone is not trusted: inherited ACL, or a foreign-owned entry, must stop it ---
  $icacls = Join-Path $env:SystemRoot 'System32\icacls.exe'
  & $icacls $dataDir /inheritance:e | Out-Null
  Assert ($LASTEXITCODE -eq 0) 'could not re-enable inheritance for the test'
  $p = Start-Process msiexec.exe -ArgumentList @('/i', "`"$Msi`"", '/qn', '/norestart', '/l*v', "`"$logs\msi-refused2.log`"") -Wait -PassThru
  Assert ($p.ExitCode -ne 0) 'install went ahead on a folder with inherited permissions'
  & $icacls $dataDir /inheritance:r | Out-Null
  & $icacls "$dataDir\keep-me.txt" /setowner '*S-1-5-32-545' | Out-Null
  Assert ($LASTEXITCODE -eq 0) 'could not set a foreign owner for the test'
  $p = Start-Process msiexec.exe -ArgumentList @('/i', "`"$Msi`"", '/qn', '/norestart', '/l*v', "`"$logs\msi-refused3.log`"") -Wait -PassThru
  Assert ($p.ExitCode -ne 0) 'install went ahead with a file owned by Users'
  & $icacls "$dataDir\keep-me.txt" /setowner '*S-1-5-32-544' | Out-Null

  # --- an empty folder that inherits ProgramData's permissions is replaced, not trusted ---
  Get-ChildItem -LiteralPath $dataDir -Force | Remove-Item -Recurse -Force
  & $icacls $dataDir /inheritance:e | Out-Null
  Assert ($LASTEXITCODE -eq 0) 'could not re-enable inheritance for the test'
  Assert (-not (Get-Acl $dataDir).AreAccessRulesProtected) 'test setup: the folder should inherit permissions now'

  # --- reinstall with the Defender box ticked, uninstall with REMOVE_DATA=1 ---
  Invoke-Msiexec @('/i', "`"$Msi`"", '/qn', '/norestart', 'DEFENDER_EXCLUSION=1', 'WEB_FIREWALL=1', '/l*v', "`"$logs\msi-install2.log`"") 'reinstall'
  $web = Get-NetFirewallRule -DisplayName 'Lodestar web UI*' -ErrorAction SilentlyContinue
  Assert ($null -ne $web) 'web firewall rule missing when asked for'
  Assert ($web.Profile -eq 'Private') "web firewall rule profile is $($web.Profile), expected Private only"
  $acl = Get-Acl $dataDir
  Assert $acl.AreAccessRulesProtected 'the empty inherited folder was not replaced by a private one'
  $broad = @($acl.Access | Where-Object { $_.IdentityReference.Value -match '(Users|Everyone|Authenticated Users)$' })
  Assert ($broad.Count -eq 0) "the replaced folder grants access to $($broad.IdentityReference -join ', ')"
  if (Get-Command Get-MpPreference -ErrorAction SilentlyContinue) {
    try {
      $ex = @((Get-MpPreference).ExclusionPath)
      if ($ex -like "$dataDir*") { Write-Host 'defender exclusion added when asked: ok' }
      else { Write-Host '::warning::Defender exclusion not visible (Defender may be off or managed on this runner)' }
    } catch { Write-Host "::warning::could not read Defender settings: $_" }
  }
  Invoke-Msiexec @('/x', "`"$Msi`"", '/qn', '/norestart', 'REMOVE_DATA=1', '/l*v', "`"$logs\msi-uninstall2.log`"") 'uninstall with REMOVE_DATA'
  $left = Test-Path $dataDir
  if ($left) {
    # Show why (the diagnostics must not decide the result): run the repository copy of the script here.
    Write-Host '--- data folder contents'
    Get-ChildItem -LiteralPath $dataDir -Force -Recurse -ErrorAction SilentlyContinue | Select-Object -First 40 | ForEach-Object { Write-Host ("{0} {1}" -f $_.Attributes, $_.FullName) }
    Write-Host '--- remove-datadir.ps1 run by hand'
    & (Join-Path $env:SystemRoot 'System32\WindowsPowerShell\v1.0\powershell.exe') -NoProfile -NonInteractive -ExecutionPolicy Bypass -File (Join-Path $PSScriptRoot 'remove-datadir.ps1') -Path "$dataDir\."
    Write-Host "exit code: $LASTEXITCODE"
  }
  Assert (-not $left) 'REMOVE_DATA=1 left the data folder behind'
  if (Get-Command Get-MpPreference -ErrorAction SilentlyContinue) {
    # Read first, assert outside the try: under Stop an unreadable Defender
    # (0x800106ba, the service is off on some runners) is a terminating error
    # that the old catch-by-type rethrew, failing the smoke on a runner
    # condition. Only a setting that was read can fail the assert.
    $ex = $null
    try { $ex = @((Get-MpPreference).ExclusionPath) } catch { Write-Host "::warning::could not read Defender settings after uninstall: $_" }
    if ($null -ne $ex) { Assert (-not ($ex -like "$dataDir*")) 'Defender exclusion left behind after uninstall' }
  }
  Write-Host "msi ok: $Msi"
}
