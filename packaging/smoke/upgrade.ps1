<#
.SYNOPSIS
  The update a Windows user of each released version makes, with that version's own MSI, and the
  way back the guide gives: the released version, this MSI over it, `lodestar rollback`, the
  released MSI again, and forward again.

  -Msi : this release's MSI, of a higher version than every released one, as a user's update is.
         Needs an elevated shell and a PC without Lodestar.
  -Program : the lodestar.exe that this build packed into it.
  -Tag : the tag of a release: only the versions older than it (released.py).

  Each library is crates/lodestar/tests/fixtures/<name>, which that released version wrote. The
  service crawls and scrapes nothing (config.toml). Every wait is a condition with a deadline.
#>
param([Parameter(Mandatory)][string]$Msi, [Parameter(Mandatory)][string]$Program, [string]$Tag)
$ErrorActionPreference = 'Stop'
$Msi = (Resolve-Path $Msi).ProviderPath
$newExe = (Get-FileHash $Program).Hash
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$url = 'http://127.0.0.1:8090'
$exe = Join-Path $env:ProgramFiles 'Lodestar\lodestar.exe'
$dataDir = Join-Path $env:ProgramData 'Lodestar'
$logs = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }

function Assert($ok, $msg) { if (-not $ok) { throw "UPDATE CHECK FAILED: $msg" } }
$py = Get-Command python -ErrorAction SilentlyContinue
Assert ($null -ne $py) 'python is needed (packaging/smoke/flow.py)'
# The released versions an update must keep working from, each one entry: also upgrade.sh's.
$lines = @(& $py.Source -I (Join-Path $PSScriptRoot 'released.py') @(if ($Tag) { $Tag }))
Assert ($LASTEXITCODE -eq 0 -and $lines.Count -gt 0) 'released.json has no version to update from'
$released = foreach ($line in $lines) {
  $version, $library, $image, $msiSum = $line -split ' '
  [pscustomobject]@{ version = $version; library = $library; msi = $msiSum }
}

function Install([string]$file, [string]$what) {
  $p = Start-Process msiexec.exe -Wait -PassThru -ArgumentList @('/i', "`"$file`"", '/qn', '/norestart', '/l*v', "`"$logs\msi-update-$what.log`"")
  Assert ($p.ExitCode -eq 0 -or $p.ExitCode -eq 3010) "installing $what failed (msiexec exit $($p.ExitCode))"
}
# The service reports how it ended: 0 is a clean stop, 1077 that it hasn't run yet.
function Stop-Lodestar {
  Stop-Service Lodestar -ErrorAction SilentlyContinue
  (Get-Service Lodestar).WaitForStatus('Stopped', [TimeSpan]::FromSeconds(60))
  $end = Get-CimInstance Win32_Service -Filter "Name='Lodestar'"
  Write-Host "the service ended with $($end.ExitCode)"
  Assert ($end.ExitCode -in 0, 1077) "the service ended with $($end.ExitCode) (service code $($end.ServiceSpecificExitCode))"
}
# A start that crashes at once can go unseen here: the service starts itself again after 60
# seconds, and flow.py waits up to 90 for an answer.
# $flow: what to expect of the setting and what to change it to (flow.py).
function Test-Library([string]$what, [string[]]$flow) {
  if ((Get-Service Lodestar).Status -ne 'Running') { Start-Service Lodestar }
  & $py.Source -I (Join-Path $PSScriptRoot 'flow.py') library --library $r.library --url $url @flow
  Assert ($LASTEXITCODE -eq 0) "$what did not serve the library"
  Stop-Lodestar
}
# In @(…) where it's called: PowerShell hands on a list of one as the one.
function Get-Saved { @(Get-ChildItem -LiteralPath $dataDir -Filter 'lodestar.pre-v*.db' | ForEach-Object { $_.Name }) }

function Get-Indexes { (Get-ChildItem -LiteralPath (Join-Path $dataDir 'index') -Directory | ForEach-Object { $_.Name } | Sort-Object) -join ' ' }

$did = @()
foreach ($r in $released) {
  $v = $r.version
  Assert ($null -eq (Get-Service Lodestar -ErrorAction SilentlyContinue)) 'Lodestar is already installed on this PC'
  Assert (-not (Test-Path $dataDir)) "$dataDir already exists"

  $old = Join-Path $logs "lodestar-$v-x86_64.msi"
  # Its checksum pins it, so another try is safe, also after a download that was cut short.
  for ($try = 1; ; $try++) {
    try {
      Invoke-WebRequest -OutFile $old "https://github.com/dvortsis/lodestar-v2/releases/download/v$v/lodestar-$v-x86_64.msi"
      $hash = (Get-FileHash $old -Algorithm SHA256).Hash
      Assert ($hash -eq $r.msi) "the v$v MSI's checksum is $hash"
      break
    } catch {
      if ($try -ge 4) { throw }
      Write-Host "try ${try}: $_"
      Start-Sleep -Seconds ($try * 10)
    }
  }

  Write-Host "--- v$v"
  Install $old "$v-first"
  $oldExe = (Get-FileHash $exe).Hash
  Assert ($oldExe -ne $newExe) "v$v's MSI installed this build's lodestar.exe"
  Stop-Lodestar
  # The library in place of the empty one; the folder's own permissions are inherited.
  Get-ChildItem -LiteralPath $dataDir -Force | Remove-Item -Recurse -Force
  Copy-Item -Recurse (Join-Path $root "crates\lodestar\tests\fixtures\$($r.library)\data\*") $dataDir
  foreach ($line in Get-Content (Join-Path $root "crates\lodestar\tests\fixtures\$($r.library)\SHA256SUMS")) {
    $want, $file = $line -split '\s+', 2
    $file = Join-Path $dataDir $file
    Assert ((Test-Path $file) -and (Get-FileHash $file -Algorithm SHA256).Hash -eq $want) "$file isn't the committed library's"
  }
  $key = Join-Path $dataDir 'seal.key.fixture'
  if (Test-Path $key) { Rename-Item $key 'seal.key' }
  $gz = Join-Path $dataDir 'lodestar.db.gz'
  $in = [IO.Compression.GZipStream]::new([IO.File]::OpenRead($gz), [IO.Compression.CompressionMode]::Decompress)
  $out = [IO.File]::Create((Join-Path $dataDir 'lodestar.db'))
  $in.CopyTo($out); $out.Dispose(); $in.Dispose()
  Remove-Item $gz
  Set-Content -Path (Join-Path $dataDir 'config.toml') -Encoding ascii -Value "[dht]`nenabled = false`n`n[scrape]`nenabled = false"
  Test-Library "v$v" @('--set', '5')
  Assert (@(Get-Saved).Count -eq 0) "the $($r.library) library already holds a saved copy"

  $index = Get-Indexes
  Write-Host "--- this release, installed over v$v"
  Install $Msi "$v-update"
  Assert ((Get-FileHash $exe).Hash -eq $newExe) "lodestar.exe isn't this build's after the update"
  # The setting came along. The copy the way back restores was made before this change.
  Test-Library 'this release' @('--expect', '5', '--set', '6')
  $setting = '5'

  $saved = @(Get-Saved)
  # What this update did, for claims.py.
  $did += "$v $(if ($saved.Count) { 'yes' } else { 'no' }) $(if ((Get-Indexes) -eq $index) { 'no' } else { 'yes' })"
  if ($saved.Count -eq 0) {
    Write-Host "--- the library's format is still v$v's: no way back is needed"
    $setting = '6'
  } else {
    Assert ($saved.Count -eq 1) 'one update saved more than one copy'
    Write-Host "--- the way back, with $($saved[0])"
    & $exe rollback $saved[0] --yes
    Assert ($LASTEXITCODE -eq 0) "rollback exited with $LASTEXITCODE"
  }
  Install $old "$v-back"
  Assert ((Get-FileHash $exe).Hash -eq $oldExe) "lodestar.exe isn't v$v's after going back"
  Test-Library "v$v after going back" @('--expect', $setting)

  Write-Host '--- and forward again'
  Install $Msi "$v-again"
  Assert ((Get-FileHash $exe).Hash -eq $newExe) "lodestar.exe isn't this release's after going forward again"
  Test-Library 'this release, after going back' @('--expect', $setting)

  $p = Start-Process msiexec.exe -Wait -PassThru -ArgumentList @('/x', "`"$Msi`"", '/qn', '/norestart', 'REMOVE_DATA=1', '/l*v', "`"$logs\msi-update-$v-remove.log`"")
  Assert ($p.ExitCode -eq 0 -or $p.ExitCode -eq 3010) "uninstall failed (msiexec exit $($p.ExitCode))"
  Write-Host "update from v$v ok"
}
Write-Host 'from, changed the format, rebuilt the index:'
$did | Write-Host
$file = Join-Path $logs 'update-did.txt'
Set-Content -Path $file -Value $did -Encoding ascii
& $py.Source -I (Join-Path $PSScriptRoot 'claims.py') $file @(if ($Tag) { $Tag })
Assert ($LASTEXITCODE -eq 0) "the release's metadata doesn't say what the update does"
