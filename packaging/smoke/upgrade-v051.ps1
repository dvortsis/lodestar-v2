<#
.SYNOPSIS
  The upgrade a v0.5.1 Windows user makes, with the released v0.5.1 MSI, and the way back the
  release notes give: v0.5.1, this MSI over it, `lodestar rollback`, the v0.5.1 MSI again.

  -Msi : this release's MSI. Needs an elevated shell and a PC without Lodestar.

  The library is crates/lodestar/tests/fixtures/v051, which the released v0.5.1 wrote. The
  service crawls and scrapes nothing (config.toml). Every wait is a condition with a deadline.
#>
param([Parameter(Mandatory)][string]$Msi)
$ErrorActionPreference = 'Stop'
$Msi = (Resolve-Path $Msi).ProviderPath
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$url = 'http://127.0.0.1:8090'
$exe = Join-Path $env:ProgramFiles 'Lodestar\lodestar.exe'
$dataDir = Join-Path $env:ProgramData 'Lodestar'
$logs = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }

function Assert($ok, $msg) { if (-not $ok) { throw "UPGRADE CHECK FAILED: $msg" } }
Assert ($null -eq (Get-Service Lodestar -ErrorAction SilentlyContinue)) 'Lodestar is already installed on this PC'
Assert (-not (Test-Path $dataDir)) "$dataDir already exists"
$py = Get-Command python -ErrorAction SilentlyContinue
Assert ($null -ne $py) 'python is needed (packaging/smoke/flow.py)'

function Install([string]$file, [string]$what) {
  $p = Start-Process msiexec.exe -Wait -PassThru -ArgumentList @('/i', "`"$file`"", '/qn', '/norestart', '/l*v', "`"$logs\msi-v051-$what.log`"")
  Assert ($p.ExitCode -eq 0 -or $p.ExitCode -eq 3010) "installing $what failed (msiexec exit $($p.ExitCode))"
}
function Test-Library([string]$what) {
  if ((Get-Service Lodestar).Status -ne 'Running') { Start-Service Lodestar }
  & $py.Source -I (Join-Path $PSScriptRoot 'flow.py') v051 --url $url
  Assert ($LASTEXITCODE -eq 0) "$what did not serve the library"
  Stop-Service Lodestar
  (Get-Service Lodestar).WaitForStatus('Stopped', [TimeSpan]::FromSeconds(60))
}

$old = Join-Path $logs 'lodestar-0.5.1-x86_64.msi'
Invoke-WebRequest -UseBasicParsing -OutFile $old 'https://github.com/dvortsis/lodestar-v2/releases/download/v0.5.1/lodestar-0.5.1-x86_64.msi'
$hash = (Get-FileHash $old -Algorithm SHA256).Hash.ToLower()
Assert ($hash -eq 'a942f6344c0ad8a4189bcbf514ebfd905d4bdf8c51b03750a0ba9bfd8c8c4072') "the v0.5.1 MSI's checksum is $hash"

Write-Host '--- the installer refuses worker mode'
$p = Start-Process msiexec.exe -Wait -PassThru -ArgumentList @('/i', "`"$Msi`"", '/qn', '/norestart', 'LODESTAR_MODE=worker', '/l*v', "`"$logs\msi-v051-worker.log`"")
Assert ($p.ExitCode -eq 1603) "installing in worker mode exited with $($p.ExitCode), not 1603"
Assert ($null -eq (Get-Service Lodestar -ErrorAction SilentlyContinue)) 'the refused install left a service'
Assert ($null -ne (Select-String -LiteralPath "$logs\msi-v051-worker.log" -SimpleMatch 'Workers come with a later version' | Select-Object -First 1)) 'the installer did not say why it refused'

Write-Host '--- v0.5.1'
Install $old 'first'
Stop-Service Lodestar -ErrorAction SilentlyContinue
(Get-Service Lodestar).WaitForStatus('Stopped', [TimeSpan]::FromSeconds(60))
# The fixture in place of the empty library; the folder's own permissions are inherited.
Get-ChildItem -LiteralPath $dataDir -Force | Remove-Item -Recurse -Force
Copy-Item -Recurse (Join-Path $root 'crates\lodestar\tests\fixtures\v051\data\*') $dataDir
$gz = Join-Path $dataDir 'lodestar.db.gz'
$in = [IO.Compression.GZipStream]::new([IO.File]::OpenRead($gz), [IO.Compression.CompressionMode]::Decompress)
$out = [IO.File]::Create((Join-Path $dataDir 'lodestar.db'))
$in.CopyTo($out); $out.Dispose(); $in.Dispose()
Remove-Item $gz
Set-Content -Path (Join-Path $dataDir 'config.toml') -Encoding ascii -Value "[dht]`nenabled = false`n`n[scrape]`nenabled = false"
Test-Library 'v0.5.1'

Write-Host '--- this release, installed over it'
Install $Msi 'upgrade'
Test-Library 'this release'

Write-Host '--- the way back'
& $exe rollback lodestar.pre-v13.db --yes
Assert ($LASTEXITCODE -eq 0) "rollback exited with $LASTEXITCODE"
Install $old 'back'
Test-Library 'v0.5.1 after the rollback'

Write-Host '--- and forward again'
Install $Msi 'again'
Test-Library 'this release, after going back'

Write-Host '--- the service refuses to run as a worker'
$path = (Get-CimInstance Win32_Service -Filter "Name='Lodestar'").PathName
Assert ($path -match ' serve$') "the service's command line is not the one expected"
$reasons = Join-Path $env:SystemRoot 'Temp\lodestar-service.log'
function Get-Refusals { @(Select-String -LiteralPath $reasons -SimpleMatch 'workers come with a later version' -ErrorAction SilentlyContinue).Count }
$before = Get-Refusals
Set-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Services\Lodestar' ImagePath ($path -replace ' serve$', ' worker')
Start-Service Lodestar -ErrorAction SilentlyContinue
$until = (Get-Date).AddSeconds(60)
while ((Get-Refusals) -le $before -and (Get-Date) -lt $until) { Start-Sleep -Milliseconds 500 }
Assert ((Get-Refusals) -gt $before) 'the service did not refuse to run as a worker'
Set-ItemProperty 'HKLM:\SYSTEM\CurrentControlSet\Services\Lodestar' ImagePath $path

$p = Start-Process msiexec.exe -Wait -PassThru -ArgumentList @('/x', "`"$Msi`"", '/qn', '/norestart', 'REMOVE_DATA=1', '/l*v', "`"$logs\msi-v051-remove.log`"")
Assert ($p.ExitCode -eq 0 -or $p.ExitCode -eq 3010) "uninstall failed (msiexec exit $($p.ExitCode))"
Write-Host 'upgrade from v0.5.1 ok'
