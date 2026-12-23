# Hold the plain log of an apply to its last line: exit 0 where the run
# ended `run succeeded: no changes`, and 1 with the line it ended on where
# it ended any other way. A second apply of a description that holds is
# such a run. `examples/macos/ended-unchanged.sh` is the same check for
# `sh`.
#
#   powershell -NoProfile -ExecutionPolicy Bypass -File ended-unchanged.ps1 <log>
$ErrorActionPreference = 'Stop'

if ($args.Count -ne 1) {
  [Console]::Error.WriteLine('usage: ended-unchanged.ps1 <log>: the plain log of an apply, as `lusid --no-tui` writes it on stderr')
  exit 2
}

# Read by its byte order mark, and as UTF-8 where it has none: Windows
# PowerShell's `Tee-Object` writes UTF-16.
$lines = [System.IO.File]::ReadAllLines((Resolve-Path -LiteralPath $args[0]).ProviderPath)
if ($lines.Count -eq 0) { $last = '' } else { $last = $lines[$lines.Count - 1] }
if ($last -ceq 'run succeeded: no changes') {
  exit 0
}

[Console]::Error.WriteLine("ended-unchanged.ps1: the second apply changed something, or did not succeed. Its log, $($args[0]), ends:")
[Console]::Error.WriteLine($last)
exit 1
