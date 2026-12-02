<#
.SYNOPSIS
  Samples Islet's idle footprint and checks it against the performance budget in ARCHITECTURE.md.

.DESCRIPTION
  Run against the release build with the settings window closed and nothing playing:
    powershell -ExecutionPolicy Bypass -File tools\footprint.ps1 [-Seconds 120] [-ProcessName islet]
  Every second it reads, for the newest process with that name:
    CPU %            from TotalProcessorTime deltas, normalised to all logical processors
    Private WS       Task Manager's "Memory" column (Win32_PerfFormattedData_PerfProc_Process.WorkingSetPrivate)
    Private bytes    committed private memory (PrivateMemorySize64)
    Threads, handles
    GPU %            sum of the process's "GPU Engine" utilisation (Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine)
  WMI class names are used instead of perf counter paths so it also works on non-English Windows.
  Exit code 0 = within budget, 1 = over budget, 2 = process not found.
#>
param(
    [int]$Seconds = 120,
    [string]$ProcessName = "islet"
)

$ErrorActionPreference = "Stop"

# Budget (idle, resting pill), ARCHITECTURE.md "Performance budget".
$Budget = @{ CpuPct = 0.0; GpuPct = 0.0; PrivateWsMB = 12; Threads = 8 }
# Measurement noise that still counts as "0 %".
$Epsilon = 0.05

function Get-Target {
    Get-Process -Name $ProcessName -ErrorAction SilentlyContinue | Sort-Object StartTime -Descending | Select-Object -First 1
}

$proc = Get-Target
if (-not $proc) {
    Write-Host "No '$ProcessName' process is running. Start the release build first." -ForegroundColor Red
    exit 2
}
$procId = $proc.Id
$cores = [Environment]::ProcessorCount
Write-Host ("Sampling {0} (pid {1}) for {2} s on {3} logical processors..." -f $ProcessName, $procId, $Seconds, $cores)

$samples = New-Object System.Collections.Generic.List[object]
$prevCpu = $proc.TotalProcessorTime.TotalMilliseconds
$prevAt = [Diagnostics.Stopwatch]::StartNew()

for ($i = 0; $i -lt $Seconds; $i++) {
    Start-Sleep -Seconds 1
    $p = Get-Process -Id $procId -ErrorAction SilentlyContinue
    if (-not $p) {
        Write-Host "The process exited during the sample." -ForegroundColor Red
        exit 2
    }
    $cpuMs = $p.TotalProcessorTime.TotalMilliseconds
    $wallMs = $prevAt.Elapsed.TotalMilliseconds
    $prevAt.Restart()
    $cpuPct = if ($wallMs -gt 0) { 100.0 * ($cpuMs - $prevCpu) / ($wallMs * $cores) } else { 0 }
    $prevCpu = $cpuMs

    $perf = Get-CimInstance -ClassName Win32_PerfFormattedData_PerfProc_Process -Filter "IDProcess = $procId" -ErrorAction SilentlyContinue | Select-Object -First 1
    $privateWs = if ($perf) { [double]$perf.WorkingSetPrivate } else { [double]$p.WorkingSet64 }

    $gpu = 0.0
    $engines = Get-CimInstance -ClassName Win32_PerfFormattedData_GPUPerformanceCounters_GPUEngine -ErrorAction SilentlyContinue |
        Where-Object { $_.Name -like "pid_$($procId)_*" }
    foreach ($e in $engines) { $gpu += [double]$e.UtilizationPercentage }

    $samples.Add([pscustomobject]@{
        CpuPct       = $cpuPct
        PrivateWsMB  = $privateWs / 1MB
        PrivateMB    = $p.PrivateMemorySize64 / 1MB
        Threads      = $p.Threads.Count
        Handles      = $p.HandleCount
        GpuPct       = $gpu
    })
    Write-Progress -Activity "Islet footprint" -Status ("{0}/{1} s  CPU {2:N2} %  WS {3:N1} MB  threads {4}" -f ($i + 1), $Seconds, $cpuPct, ($privateWs / 1MB), $p.Threads.Count) -PercentComplete (100 * ($i + 1) / $Seconds)
}
Write-Progress -Activity "Islet footprint" -Completed

function Stat($name) {
    $m = $samples | Measure-Object -Property $name -Average -Maximum
    [pscustomobject]@{ Metric = $name; Average = [math]::Round($m.Average, 3); Max = [math]::Round($m.Maximum, 3) }
}
$table = "CpuPct", "GpuPct", "PrivateWsMB", "PrivateMB", "Threads", "Handles" | ForEach-Object { Stat $_ }
$table | Format-Table -AutoSize | Out-String | Write-Host

$over = @()
$cpu = ($table | Where-Object Metric -eq "CpuPct").Average
$gpuAvg = ($table | Where-Object Metric -eq "GpuPct").Average
$ws = ($table | Where-Object Metric -eq "PrivateWsMB").Max
$thr = ($table | Where-Object Metric -eq "Threads").Max
if ($cpu -gt $Budget.CpuPct + $Epsilon) { $over += "CPU {0} % > {1} %" -f $cpu, $Budget.CpuPct }
if ($gpuAvg -gt $Budget.GpuPct + $Epsilon) { $over += "GPU {0} % > {1} %" -f $gpuAvg, $Budget.GpuPct }
if ($ws -gt $Budget.PrivateWsMB) { $over += "private working set {0} MB > {1} MB" -f $ws, $Budget.PrivateWsMB }
if ($thr -gt $Budget.Threads) { $over += "threads {0} > {1}" -f $thr, $Budget.Threads }

if ($over.Count -eq 0) {
    Write-Host "Within budget." -ForegroundColor Green
    exit 0
}
Write-Host "Over budget:" -ForegroundColor Red
$over | ForEach-Object { Write-Host "  $_" -ForegroundColor Red }
exit 1
