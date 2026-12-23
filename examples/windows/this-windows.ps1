# Write `this-windows.toml` beside this script: the entries of
# `lusid.toml`, with this machine's hostname, arch, Windows release and
# user in the place of the example's. lusid holds an entry with no
# `remote` to the machine it runs on, and none of the four is known before
# the machine is.
#
# It reads the machine with `hostname`, the system's version and three
# variables of the session, and writes that one file.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File this-windows.ps1
$ErrorActionPreference = 'Stop'

$here = Split-Path -Parent $MyInvocation.MyCommand.Path

function Stop-Saying([string]$words) {
  [Console]::Error.WriteLine("this-windows.ps1: $words")
  exit 1
}

switch ($env:PROCESSOR_ARCHITECTURE) {
  'AMD64' { $arch = 'x86-64' }
  'ARM64' { $arch = 'aarch64' }
  default { Stop-Saying "PROCESSOR_ARCHITECTURE says $env:PROCESSOR_ARCHITECTURE, which is no arch lusid names" }
}

# The release as lusid's worker reads it: 11 from build 22000 on, and 10
# before it. A Windows Server has no such release, and the worker refuses
# one by name.
$version = [Environment]::OSVersion.Version
if ($version.Major -ne 10) {
  Stop-Saying "this machine's version is $version, which is no Windows 10 or 11"
}
if ($version.Build -ge 22000) { $release = 11 } else { $release = 10 }

# The name the machine's own `hostname` prints, which lusid holds an
# entry to letter for letter. `COMPUTERNAME` may hold it in capitals.
$machine = (& hostname.exe | Select-Object -First 1)
$user = $env:USERNAME
$profile_dir = $env:USERPROFILE

# Each value goes into a TOML literal string, between two `'`, as it is.
foreach ($value in $machine, $user, $profile_dir) {
  if ([string]::IsNullOrEmpty($value) -or $value -match "['\x00-\x1f\x7f]") {
    Stop-Saying "`"$value`" is empty, or holds a `'` or a control character, which this script cannot write into an entry: write examples\windows\this-windows.toml by hand, from lusid.toml"
  }
}

$entries = foreach ($line in [System.IO.File]::ReadAllLines((Join-Path $here 'lusid.toml'))) {
  if ($line.StartsWith('hostname = ')) { "hostname = '$machine'" }
  elseif ($line.StartsWith('arch = ')) { "arch = `"$arch`"" }
  elseif ($line.StartsWith('os = ')) { "os = { type = `"windows`", windows = $release }" }
  elseif ($line.StartsWith('user = ')) { "user = { name = '$user', home = '$profile_dir' }" }
  else { $line }
}

# UTF-8 with no byte order mark: Windows PowerShell's `Set-Content -Encoding UTF8` writes one.
$written = Join-Path $here 'this-windows.toml'
[System.IO.File]::WriteAllLines($written, [string[]]$entries, (New-Object System.Text.UTF8Encoding $false))

[Console]::Error.WriteLine("this-windows.ps1: wrote $written for $machine, $arch, Windows $release, as $user")
