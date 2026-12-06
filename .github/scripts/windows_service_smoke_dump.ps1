<#
.SYNOPSIS
  What the Windows service smoke (X-win-service-smoke) leaves behind, for the job's log.

  Run by ci.yml's windows-service-smoke job after every smoke, red or green, as the runner's
  administrator: on a green run it shows the state the smoke left, and that this dump works.
  It reads and prints only. It never fails the step: a file that isn't there is reported as
  missing. Each part is in its own ::group:: block:
  - the service (sc queryex, sc qc) and the update helper's scheduled task;
  - the helper's files: result.json and request.json in the data folder's updates\, the journal,
    handled.json and the kept MSIs' pins in staging (Program Files\Lodestar\updates\), and
    skipped and rollback.json in the data folder's bin\;
  - the tail of every msiexec log (the helper's, in staging, and the smoke's own install log);
  - Application events from Lodestar and Windows Installer, and System events from the Service
    Control Manager about the Lodestar service (a crash, a restart, a state change).
#>
param(
  [string]$SmokeDir = $env:LODESTAR_SMOKE_DIR
)
$ErrorActionPreference = 'Continue'

$install = Join-Path $env:ProgramFiles 'Lodestar'
$data = Join-Path $env:ProgramData 'Lodestar'
$staging = Join-Path $install 'updates'

# Not `Group` or `Show`: an alias wins over a function of the same name, and `group` is
# Group-Object's (X-win-service-smoke's broken run).
function Write-Section([string]$title, [scriptblock]$body) {
  Write-Output "::group::$title"
  try { & $body } catch { Write-Output "(failed: $_)" }
  Write-Output '::endgroup::'
}

function Write-File([string]$path, [int]$tail = 0) {
  if (-not (Test-Path -LiteralPath $path -PathType Leaf)) { Write-Output "(missing: $path)"; return }
  Write-Output "--- $path"
  if ($tail -gt 0) { Get-Content -LiteralPath $path -Tail $tail } else { Get-Content -LiteralPath $path }
}

Write-Section 'service' {
  sc.exe queryex Lodestar
  sc.exe qc Lodestar
  sc.exe qfailure Lodestar
}

Write-Section 'update helper task' {
  schtasks.exe /query /tn 'Lodestar update helper' /v /fo list
}

Write-Section 'the helper''s files' {
  Write-File (Join-Path $data 'updates\result.json')
  Write-File (Join-Path $data 'updates\request.json')
  Write-File (Join-Path $staging 'journal.json')
  Write-File (Join-Path $staging 'handled.json')
  Write-File (Join-Path $staging 'current\pins.json')
  Write-File (Join-Path $staging 'previous\pins.json')
  Write-File (Join-Path $data 'bin\skipped')
  Write-File (Join-Path $data 'bin\rollback.json')
  foreach ($dir in (Join-Path $data 'updates'), $staging, (Join-Path $data 'bin')) {
    Write-Output "--- $dir"
    Get-ChildItem -LiteralPath $dir -Force -ErrorAction SilentlyContinue | Format-Table -AutoSize Mode, Length, LastWriteTime, Name | Out-String -Width 200
  }
}

Write-Section 'msiexec logs (tail)' {
  $logs = @(Get-ChildItem -LiteralPath $staging -Filter *.log -ErrorAction SilentlyContinue)
  if ($SmokeDir) { $logs += @(Get-ChildItem -LiteralPath $SmokeDir -Filter *.log -ErrorAction SilentlyContinue) }
  if (-not $logs) { Write-Output '(no msiexec logs)' }
  foreach ($log in $logs) {
    Write-File $log.FullName 80
    Write-Output "--- $($log.Name): errors and service lines"
    Select-String -LiteralPath $log.FullName -Pattern 'Return value 3|Error [0-9]{4}|ervice' |
      Select-Object -First 40 | ForEach-Object { $_.Line }
  }
}

Write-Section 'Application events (Lodestar, Windows Installer)' {
  Get-WinEvent -FilterHashtable @{ LogName = 'Application'; StartTime = (Get-Date).AddHours(-3) } -ErrorAction SilentlyContinue |
    Where-Object { $_.ProviderName -match 'Lodestar|MsiInstaller' } |
    Select-Object -First 60 |
    Format-List TimeCreated, ProviderName, Id, LevelDisplayName, Message | Out-String -Width 200
}

Write-Section 'System events (Service Control Manager, Lodestar)' {
  Get-WinEvent -FilterHashtable @{ LogName = 'System'; ProviderName = 'Service Control Manager'; StartTime = (Get-Date).AddHours(-3) } -ErrorAction SilentlyContinue |
    Where-Object { $_.Message -match 'Lodestar' } |
    Select-Object -First 60 |
    Format-List TimeCreated, Id, Message | Out-String -Width 200
}

exit 0
