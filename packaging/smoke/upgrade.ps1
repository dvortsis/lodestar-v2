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
. (Join-Path $PSScriptRoot 'shared.ps1')
$Msi = (Resolve-Path $Msi).ProviderPath
$newExe = (Get-FileHash $Program).Hash
$exe = Join-Path $env:ProgramFiles 'Lodestar\lodestar.exe'
$dataDir = Join-Path $env:ProgramData 'Lodestar'
# The released versions an update must keep working from, each one entry: also upgrade.sh's.
$released = @(Get-Released $Tag)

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
function Test-Library([string]$what, [string[]]$flow) {
  if ((Get-Service Lodestar).Status -ne 'Running') { Start-Service Lodestar }
  Test-Served $r.library $what $flow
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

  $old = Get-ReleaseFile $v "lodestar-$v-x86_64.msi" $r.msi

  Write-Host "--- v$v"
  Install $old "$v-first"
  $oldExe = (Get-FileHash $exe).Hash
  Assert ($oldExe -ne $newExe) "v$v's MSI installed this build's lodestar.exe"
  Stop-Lodestar
  # The library in place of the empty one; the folder's own permissions are inherited.
  Get-ChildItem -LiteralPath $dataDir -Force | Remove-Item -Recurse -Force
  Copy-Library $r.library $dataDir
  Test-Library "v$v" @('--set', '5')
  Assert (@(Get-Saved).Count -eq 0) "the $($r.library) library already holds a saved copy"

  $index = Get-Indexes
  Write-Host "--- this release, installed over v$v"
  Install $Msi "$v-update"
  Assert ((Get-FileHash $exe).Hash -eq $newExe) "lodestar.exe isn't this build's after the update"
  # The setting came along. It's changed after the copy the way back restores was made: a rollback
  # keeps the settings you have now.
  Test-Library 'this release' @('--expect', '5', '--set', '6')

  $saved = @(Get-Saved)
  # What this update did, for claims.py.
  $did += "$v $(if ($saved.Count) { 'yes' } else { 'no' }) $(if ((Get-Indexes) -eq $index) { 'no' } else { 'yes' })"
  if ($saved.Count -eq 0) {
    Write-Host "--- the library's format is still v$v's: no way back is needed"
  } else {
    Assert ($saved.Count -eq 1) 'one update saved more than one copy'
    Write-Host "--- the way back, with $($saved[0])"
    & $exe rollback $saved[0] --yes
    Assert ($LASTEXITCODE -eq 0) "rollback exited with $LASTEXITCODE"
  }
  Install $old "$v-back"
  Assert ((Get-FileHash $exe).Hash -eq $oldExe) "lodestar.exe isn't v$v's after going back"
  Test-Library "v$v after going back" @('--expect', '6')

  Write-Host '--- and forward again'
  Install $Msi "$v-again"
  Assert ((Get-FileHash $exe).Hash -eq $newExe) "lodestar.exe isn't this release's after going forward again"
  Test-Library 'this release, after going back' @('--expect', '6')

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
