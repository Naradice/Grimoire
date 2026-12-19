# Records the Core start time and idle working set for the A2A Phase 1 baseline.
#
# It starts the release executable against a throwaway database under
# %LOCALAPPDATA%\Grimoire-next-dev\db (the only place Core accepts), waits for
# /health/live, samples the working set after an idle period, stops the process
# it started, and removes the database it created. Run it from any folder:
#
#   pwsh scripts/a2a-core-baseline.ps1 -Exe core/target/release/grimoire-core.exe -Runs 10
param(
  [Parameter(Mandatory = $true)][string]$Exe,
  [int]$Runs = 10,
  [int]$IdleSeconds = 30,
  [int]$Port = 49333,
  # Rows written into durable_events before the measured start (S0 with history).
  [int]$SeedEvents = 0
)

$ErrorActionPreference = 'Stop'
$exePath = (Resolve-Path $Exe).Path
$dbDir = Join-Path $env:LOCALAPPDATA 'Grimoire-next-dev\db'
New-Item -ItemType Directory -Force $dbDir | Out-Null
$token = -join ((1..64) | ForEach-Object { '{0:x}' -f (Get-Random -Maximum 16) })
$results = @()

for ($i = 1; $i -le $Runs; $i++) {
  $db = Join-Path $dbDir "a2a-baseline-$PID-$i.sqlite"
  $psi = [System.Diagnostics.ProcessStartInfo]::new($exePath, "127.0.0.1:$Port")
  $psi.UseShellExecute = $false
  $psi.CreateNoWindow = $true
  $psi.Environment['GRIMOIRE_CORE_TOKEN'] = $token
  $psi.Environment['GRIMOIRE_CORE_DB_PATH'] = $db
  $watch = [System.Diagnostics.Stopwatch]::StartNew()
  $proc = [System.Diagnostics.Process]::Start($psi)
  try {
    $ready = $false
    while ($watch.ElapsedMilliseconds -lt 15000) {
      try {
        $null = Invoke-RestMethod -Uri "http://127.0.0.1:$Port/health/live" -Headers @{ Authorization = "Bearer $token" } -TimeoutSec 1
        $ready = $true
        break
      } catch { Start-Sleep -Milliseconds 5 }
    }
    if (-not $ready) { throw 'Core did not answer /health/live within 15 s.' }
    $startMs = $watch.ElapsedMilliseconds
    Start-Sleep -Seconds $IdleSeconds
    $proc.Refresh()
    $results += [pscustomobject]@{
      Run = $i
      StartMs = $startMs
      IdleWorkingSetMiB = [math]::Round($proc.WorkingSet64 / 1MB, 1)
      PrivateMiB = [math]::Round($proc.PrivateMemorySize64 / 1MB, 1)
    }
  } finally {
    if (-not $proc.HasExited) { $proc.Kill() }
    $proc.WaitForExit()
    Start-Sleep -Milliseconds 200
    Get-ChildItem $dbDir -Filter "a2a-baseline-$PID-$i.sqlite*" -ErrorAction SilentlyContinue | Remove-Item -Force -ErrorAction SilentlyContinue
  }
}

# The first run is cold (file cache, antivirus scan) and is reported but not counted.
$counted = $results | Select-Object -Skip 1
function Get-Median($values) {
  $sorted = @($values | Sort-Object)
  if ($sorted.Count -eq 0) { return $null }
  $sorted[[int][math]::Floor(($sorted.Count - 1) / 2)]
}
$results | Format-Table -AutoSize
[pscustomobject]@{
  Exe = $exePath
  Runs = $Runs
  CountedRuns = $counted.Count
  StartMsMedian = Get-Median ($counted.StartMs)
  StartMsMax = ($counted.StartMs | Measure-Object -Maximum).Maximum
  IdleWorkingSetMiBMedian = Get-Median ($counted.IdleWorkingSetMiB)
  PrivateMiBMedian = Get-Median ($counted.PrivateMiB)
  Machine = "$([Environment]::MachineName) / $((Get-CimInstance Win32_Processor | Select-Object -First 1).Name)"
} | Format-List
