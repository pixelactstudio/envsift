# Runs apps/web/public/install.ps1 against fake releases served from a local directory.
$ErrorActionPreference = 'Stop'

$root = (git rev-parse --show-toplevel).Trim()
$installer = Join-Path $root 'apps/web/public/install.ps1'
$port = if ($env:INSTALL_TEST_PORT) { $env:INSTALL_TEST_PORT } else { '8766' }
$work = Join-Path ([IO.Path]::GetTempPath()) ("envsift-install-test-" + [Guid]::NewGuid().ToString('N'))
$target = 'x86_64-pc-windows-msvc'
$failures = 0

function New-FakeRelease([string]$Version, [bool]$BadChecksum) {
  $name = "envsift-$Version-$target"
  $stage = Join-Path $work "stage/$name"
  $release = Join-Path $work "releases/v$Version"
  New-Item -ItemType Directory -Force -Path $stage, $release | Out-Null
  # Any executable works as a stand-in; the installer only runs it for --version.
  Copy-Item -Path (Join-Path $env:SystemRoot 'System32/where.exe') -Destination (Join-Path $stage 'envsift.exe')
  $zip = Join-Path $release "$name.zip"
  Compress-Archive -Path $stage -DestinationPath $zip -Force
  $hash = (Get-FileHash -Algorithm SHA256 -Path $zip).Hash.ToLowerInvariant()
  if ($BadChecksum) { $hash = '0' * 64 }
  Set-Content -Path "$zip.sha256" -Value "$hash  $name.zip" -NoNewline
}

function Invoke-Installer([string]$Version, [string]$InstallDir) {
  $env:ENVSIFT_VERSION = $Version
  $env:ENVSIFT_DOWNLOAD_BASE = "http://127.0.0.1:$port"
  $env:ENVSIFT_INSTALL_DIR = $InstallDir
  try {
    # Windows PowerShell 5.1 wraps Out-String at the console width, so widen it and collapse
    # whitespace before matching messages.
    $output = (& { . $installer } *>&1 | Out-String -Width 4096) -replace '\s+', ' '
    $global:LASTEXITCODE = 0
    return @{ Ok = $true; Output = $output }
  }
  catch {
    # Expected failures can leave a non-zero native exit code behind.
    $global:LASTEXITCODE = 0
    return @{ Ok = $false; Output = "$_" }
  }
}

function Test-Case([string]$Name, [bool]$Passed, [string]$Output) {
  if ($Passed) {
    Write-Host "ok - $Name"
  }
  else {
    Write-Host "not ok - $Name"
    Write-Host $Output
    $script:failures++
  }
}

New-FakeRelease -Version '9.9.9' -BadChecksum $false
New-FakeRelease -Version '8.8.8' -BadChecksum $true

$server = Start-Process -FilePath python -ArgumentList @('-m', 'http.server', $port, '--bind', '127.0.0.1', '--directory', (Join-Path $work 'releases')) -PassThru -WindowStyle Hidden
try {
  for ($i = 0; $i -lt 50; $i++) {
    try {
      Invoke-WebRequest -UseBasicParsing -Uri "http://127.0.0.1:$port/v9.9.9/" | Out-Null
      break
    }
    catch { Start-Sleep -Milliseconds 200 }
  }

  $good = Join-Path $work 'bin'
  $result = Invoke-Installer -Version '9.9.9' -InstallDir $good
  $installed = Join-Path $good 'envsift.exe'
  $source = Join-Path $work "stage/envsift-9.9.9-$target/envsift.exe"
  $same = (Test-Path $installed) -and ((Get-FileHash $installed).Hash -eq (Get-FileHash $source).Hash)
  Test-Case 'installs a release and verifies its checksum' ($result.Ok -and $same -and $result.Output -match 'checksum verified') $result.Output
  Test-Case 'prints a PATH hint' ($result.Output -match 'is not on your PATH') $result.Output

  $result = Invoke-Installer -Version 'v9.9.9' -InstallDir $good
  Test-Case 'accepts a v-prefixed version and reinstalls' $result.Ok $result.Output

  $bad = Join-Path $work 'bad'
  $result = Invoke-Installer -Version '8.8.8' -InstallDir $bad
  Test-Case 'refuses an archive with a wrong checksum' ((-not $result.Ok) -and $result.Output -match 'Checksum mismatch' -and -not (Test-Path (Join-Path $bad 'envsift.exe'))) $result.Output

  $missing = Join-Path $work 'missing'
  $result = Invoke-Installer -Version '7.7.7' -InstallDir $missing
  Test-Case 'fails when the release does not exist' ((-not $result.Ok) -and -not (Test-Path (Join-Path $missing 'envsift.exe'))) $result.Output
}
finally {
  Stop-Process -Id $server.Id -Force -ErrorAction SilentlyContinue
  Remove-Item -Recurse -Force -Path $work -ErrorAction SilentlyContinue
}

if ($failures -gt 0) {
  Write-Host "$failures install.ps1 test(s) failed"
  exit 1
}
Write-Host "All install.ps1 tests passed on PowerShell $($PSVersionTable.PSVersion)"
exit 0
