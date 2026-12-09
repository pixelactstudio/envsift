# Installs the envsift CLI on Windows from GitHub releases.
#
#   irm https://envsift.damnlabs.com/install.ps1 | iex
#
# Environment:
#   ENVSIFT_VERSION        version to install, for example 0.2.0 (default: latest release)
#   ENVSIFT_INSTALL_DIR    where to put envsift.exe (default: %LOCALAPPDATA%\envsift\bin)
#   ENVSIFT_DOWNLOAD_BASE  release download base URL (default: GitHub releases)
#
# The archive is checked against its published SHA-256 checksum before anything is installed.

$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'

function Install-Envsift {
  $repository = 'pixelactstudio/envsift'

  if ([Environment]::OSVersion.Platform -ne [PlatformID]::Win32NT) {
    throw 'install.ps1 is for Windows. On Linux and macOS run: curl -fsSL https://envsift.damnlabs.com/install.sh | sh'
  }

  # Windows on Arm runs the x64 build through emulation.
  $arch = $env:PROCESSOR_ARCHITEW6432
  if (-not $arch) { $arch = $env:PROCESSOR_ARCHITECTURE }
  switch ($arch) {
    'AMD64' { $target = 'x86_64-pc-windows-msvc' }
    'ARM64' { $target = 'x86_64-pc-windows-msvc' }
    default { throw "Unsupported Windows architecture: $arch" }
  }

  # Older Windows PowerShell versions default to TLS 1.0.
  [Net.ServicePointManager]::SecurityProtocol = [Net.ServicePointManager]::SecurityProtocol -bor [Net.SecurityProtocolType]::Tls12

  $version = "$env:ENVSIFT_VERSION".TrimStart('v')
  if (-not $version) {
    $release = Invoke-RestMethod -UseBasicParsing -Uri "https://api.github.com/repos/$repository/releases/latest" -Headers @{ 'User-Agent' = 'envsift-installer' }
    $version = "$($release.tag_name)".TrimStart('v')
    if (-not $version) { throw 'Could not find the latest release; set ENVSIFT_VERSION.' }
  }

  $base = $env:ENVSIFT_DOWNLOAD_BASE
  if (-not $base) { $base = "https://github.com/$repository/releases/download" }
  $base = $base.TrimEnd('/')

  $installDir = $env:ENVSIFT_INSTALL_DIR
  if (-not $installDir) { $installDir = Join-Path $env:LOCALAPPDATA 'envsift\bin' }

  $name = "envsift-$version-$target"
  $archive = "$name.zip"
  $url = "$base/v$version/$archive"

  $tmp = Join-Path ([IO.Path]::GetTempPath()) ("envsift-" + [Guid]::NewGuid().ToString('N'))
  New-Item -ItemType Directory -Path $tmp | Out-Null
  try {
    Write-Host "envsift: downloading envsift $version for $target"
    $archivePath = Join-Path $tmp $archive
    $checksumPath = "$archivePath.sha256"
    Invoke-WebRequest -UseBasicParsing -Uri $url -OutFile $archivePath
    Invoke-WebRequest -UseBasicParsing -Uri "$url.sha256" -OutFile $checksumPath

    $expected = ((Get-Content -Raw $checksumPath).Trim() -split '\s+')[0].ToLowerInvariant()
    $actual = (Get-FileHash -Algorithm SHA256 -Path $archivePath).Hash.ToLowerInvariant()
    if (-not $expected -or $expected -ne $actual) {
      throw "Checksum mismatch for $archive (expected $expected, got $actual)"
    }
    Write-Host 'envsift: checksum verified'

    Expand-Archive -Path $archivePath -DestinationPath $tmp -Force
    $binary = Join-Path (Join-Path $tmp $name) 'envsift.exe'
    if (-not (Test-Path $binary)) { throw "The archive does not contain $name\envsift.exe" }

    New-Item -ItemType Directory -Force -Path $installDir | Out-Null
    $destination = Join-Path $installDir 'envsift.exe'
    Copy-Item -Path $binary -Destination $destination -Force
    Write-Host "envsift: installed $destination"
    # Show the installed version; a failure here must not fail the install.
    try { & $destination --version } catch { Write-Host "envsift: could not run $destination --version" }
  }
  finally {
    Remove-Item -Recurse -Force -Path $tmp -ErrorAction SilentlyContinue
  }

  $userPath = [Environment]::GetEnvironmentVariable('Path', 'User')
  $onPath = ($env:Path -split ';') + ("$userPath" -split ';') | Where-Object { $_.TrimEnd('\') -ieq $installDir.TrimEnd('\') }
  if (-not $onPath) {
    Write-Host "envsift: $installDir is not on your PATH. Add it for your user with:"
    Write-Host ''
    Write-Host "  [Environment]::SetEnvironmentVariable('Path', `"$installDir;`" + [Environment]::GetEnvironmentVariable('Path', 'User'), 'User')"
    Write-Host ''
    Write-Host 'envsift: then open a new terminal.'
  }
}

Install-Envsift
