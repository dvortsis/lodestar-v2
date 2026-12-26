<#
.SYNOPSIS
  The update that someone with the portable ZIP makes, and their way back, step by step as the user
  guide gives them (docs/user/03, section 3.5 and "Go back"): the newest released version's ZIP on
  its library, a copy of its data folder, this ZIP's files over it, the copy put back under the
  released version. All of it twice: the second way back must end with the second copy. Before that,
  this ZIP alone: once it's stopped, its folder can be deleted, as the guide says it's removed.

  -Zip : this release's portable ZIP. Port 8090 must be free.
  -Tag : the tag of a release: the newest version older than it (released.py).

  Lodestar is started with "Start Lodestar.cmd" in a window of its own and stopped with Ctrl+C there
  (portable.py). It crawls and scrapes nothing (config.toml). Every wait has a deadline.
#>
param([Parameter(Mandatory)][string]$Zip, [string]$Tag)
. (Join-Path $PSScriptRoot 'shared.ps1')
$Zip = (Resolve-Path $Zip).ProviderPath
$r = @(Get-Released $Tag)[-1]
$v = $r.version
$old = Get-ReleaseFile $v "lodestar-$v-x86_64-windows-portable.zip" $r.zip

$work = Join-Path $logs ('lodestar-portable-' + [guid]::NewGuid())
$helper = Join-Path $PSScriptRoot 'portable.py'

function Use-Folder([string]$name) {
  $script:dir = Join-Path $work $name
  $script:data = Join-Path $dir 'data'
  $script:exe = Join-Path $dir 'lodestar.exe'
  New-Item -ItemType Directory $data | Out-Null
}
# Whether $path is gone within 30 seconds: Windows can hold a file for a moment after a program ended.
function Remove-Folder([string]$path) {
  $until = (Get-Date).AddSeconds(30)
  while (Test-Path -LiteralPath $path) {
    if ((Get-Date) -gt $until) { return $false }
    Remove-Item -LiteralPath $path -Recurse -Force -ErrorAction SilentlyContinue
    Start-Sleep -Milliseconds 500
  }
  return $true
}
# The launcher waits 3 seconds in a window of its own, then opens the page: until that's done.
function Wait-PageOpened {
  $until = (Get-Date).AddSeconds(60)
  while (Get-CimInstance Win32_Process -Filter "Name='cmd.exe'" | Where-Object CommandLine -Like '*//127.0.0.1:8090/*') {
    Assert ((Get-Date) -lt $until) "the launcher's window that opens the page is still there"
    Start-Sleep -Milliseconds 200
  }
}

# "Replace everything in its folder except data": the files lie in the ZIP's one folder.
function Install-Zip([string]$file) {
  $unpacked = Join-Path $work ([guid]::NewGuid())
  Expand-Archive -Path $file -DestinationPath $unpacked
  Get-ChildItem -LiteralPath $dir -Force | Where-Object Name -ne 'data' | Remove-Item -Recurse -Force
  Get-ChildItem -LiteralPath @(Get-ChildItem $unpacked -Directory)[0].FullName -Force | Copy-Item -Destination $dir -Recurse
  $program = @(Get-ChildItem $unpacked -Recurse -Filter lodestar.exe)
  Assert ($program.Count -eq 1 -and (Get-FileHash $exe).Hash -eq (Get-FileHash $program[0].FullName).Hash) "$file didn't replace lodestar.exe"
}
# Started, looked at, and stopped with Ctrl+C.
function Test-Copy([string]$what, [string[]]$flow) {
  $window = & $py.Source -I $helper start $dir
  Assert ($LASTEXITCODE -eq 0) "$what didn't start"
  try {
    Test-Served $r.library $what $flow
  } catch {
    Get-ChildItem (Join-Path $data 'logs') -Filter *.jsonl -ErrorAction SilentlyContinue | ForEach-Object {
      (Get-Content $_.FullName -Tail 40) -replace '(setup token )[0-9A-Fa-f-]+', '$1XXXX' | Write-Host
    }
    throw
  }
  & $py.Source -I $helper stop $window $exe
  Assert ($LASTEXITCODE -eq 0) "$what didn't stop cleanly"
}

Write-Host '--- this ZIP alone: used, stopped, and its folder deleted'
Use-Folder 'Alone'
$began = Get-Date
Install-Zip $Zip
Copy-Library $r.library $data
Test-Copy 'this release' @()
Wait-PageOpened
if (-not (Remove-Folder $dir)) {
  Write-Host 'what was started meanwhile, and still runs:'
  Get-CimInstance Win32_Process | Where-Object CreationDate -GT $began | ForEach-Object { "$($_.Name) (parent $($_.ParentProcessId))" } | Write-Host
  Assert $false "the folder can't be deleted after Lodestar was stopped"
}

Write-Host "--- v$v, on its library"
Use-Folder 'Lodestar'
Install-Zip $old
$oldExe = (Get-FileHash $exe).Hash
Copy-Library $r.library $data
Test-Copy "v$v" @('--set', '5')

$setting = 5
foreach ($round in 1, 2) {
  Write-Host "--- round ${round}: a copy of the data folder, then this release over v$v"
  $backup = Join-Path $work "copy-$round"
  Copy-Item -LiteralPath $data -Destination $backup -Recurse
  Install-Zip $Zip
  Assert ((Get-FileHash $exe).Hash -ne $oldExe) "this ZIP holds v$v's own program"
  Test-Copy 'this release' @('--expect', "$setting", '--set', "$($setting + 1)")

  Write-Host "--- the way back: that copy under v$v"
  Rename-Item -LiteralPath $data "data-updated-$round"
  Move-Item -LiteralPath (Join-Path $dir "data-updated-$round") -Destination $work
  Copy-Item -LiteralPath $backup -Destination $data -Recurse
  Install-Zip $old
  # Another setting for the next round, so its copy can't be taken for this one.
  Test-Copy "v$v after going back" @('--expect', "$setting", '--set', "$($setting + 2)")
  $setting += 2
}
# Up to v0.6.1 the launcher opened the page from its own folder, so a browser can still hold this one.
if (-not (Remove-Folder $work)) { Write-Host "::warning::v$v's folder is still in use: $dir" }
Write-Host "the portable ZIP's update from v$v ok"
