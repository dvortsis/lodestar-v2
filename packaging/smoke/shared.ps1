# What upgrade.ps1 and upgrade-portable.ps1 share: each dot-sources this file.
$ErrorActionPreference = 'Stop'
$root = (Resolve-Path (Join-Path $PSScriptRoot '..\..')).Path
$logs = if ($env:RUNNER_TEMP) { $env:RUNNER_TEMP } else { [IO.Path]::GetTempPath() }

function Assert($ok, $msg) { if (-not $ok) { throw "UPDATE CHECK FAILED: $msg" } }
$py = Get-Command python -ErrorAction SilentlyContinue
Assert ($null -ne $py) 'python is needed (packaging/smoke/flow.py)'

# The released versions an update must keep working from, oldest first (released.py).
function Get-Released([string]$tag) {
  $lines = @(& $py.Source -I (Join-Path $PSScriptRoot 'released.py') @(if ($tag) { $tag }))
  Assert ($LASTEXITCODE -eq 0 -and $lines.Count -gt 0) 'released.json has no version to update from'
  foreach ($line in $lines) {
    $version, $library, $image, $msi, $tarball, $zip = $line -split ' '
    [pscustomobject]@{ version = $version; library = $library; msi = $msi; zip = $zip }
  }
}

# A file of a release, into $logs. Its checksum pins it, so another try is safe, also after a
# download that was cut short.
function Get-ReleaseFile([string]$version, [string]$name, [string]$sum) {
  $file = Join-Path $logs $name
  for ($try = 1; ; $try++) {
    try {
      Invoke-WebRequest -OutFile $file "https://github.com/dvortsis/lodestar-v2/releases/download/v$version/$name"
      $hash = (Get-FileHash $file -Algorithm SHA256).Hash
      Assert ($hash -eq $sum) "the checksum of $name is $hash"
      return $file
    } catch {
      if ($try -ge 4) { throw }
      Write-Host "try ${try}: $_"
      Start-Sleep -Seconds ($try * 10)
    }
  }
}

# A released version's library in $dataDir, which must exist and be empty, with the crawler off.
function Copy-Library([string]$library, [string]$dataDir) {
  $fixture = Join-Path $root "crates\lodestar\tests\fixtures\$library"
  Copy-Item -Recurse (Join-Path $fixture 'data\*') $dataDir
  foreach ($line in Get-Content (Join-Path $fixture 'SHA256SUMS')) {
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
}

# $flow: what to expect of the setting and what to change it to (flow.py).
function Test-Served([string]$library, [string]$what, [string[]]$flow) {
  & $py.Source -I (Join-Path $PSScriptRoot 'flow.py') library --library $library --url 'http://127.0.0.1:8090' @flow
  Assert ($LASTEXITCODE -eq 0) "$what did not serve the library"
}
