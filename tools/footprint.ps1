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
  At the end it lists the threads by the module their start address is in (islet.exe = ours,
  ntdll.dll = system thread pool / wait threads, a driver DLL = GPU driver threads), and the exe size.
  Exit code 0 = within budget, 1 = over budget, 2 = process not found.
#>
param(
    [int]$Seconds = 120,
    [string]$ProcessName = "islet"
)

$ErrorActionPreference = "Stop"

# Budget (idle, resting pill), ARCHITECTURE.md "Performance budget".
$Budget = @{ CpuPct = 0.0; GpuPct = 0.0; PrivateWsMB = 12; PrivateMB = 40; Threads = 8; ExeMB = 3 }
# Measurement noise that still counts as "0 %".
$Epsilon = 0.05

function Get-Target {
    # The main process only: not the --watchdog companion or a short-lived --xaml-attach helper.
    $main = Get-CimInstance Win32_Process -Filter "Name = '$ProcessName.exe'" |
        Where-Object { $_.CommandLine -notmatch '--watchdog|--xaml-attach' } |
        Sort-Object CreationDate -Descending | Select-Object -First 1
    if ($main) { Get-Process -Id $main.ProcessId -ErrorAction SilentlyContinue }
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

# Where the threads come from: the module holding each thread's start address.
$p = Get-Process -Id $procId -ErrorAction SilentlyContinue
$exeMB = 0
if ($p) {
    $mods = @($p.Modules | ForEach-Object { [pscustomobject]@{ Name = $_.ModuleName; Base = $_.BaseAddress.ToInt64(); End = $_.BaseAddress.ToInt64() + $_.ModuleMemorySize } })
    $byModule = $p.Threads | ForEach-Object {
        $a = try { $_.StartAddress.ToInt64() } catch { 0 }
        $m = $mods | Where-Object { $a -ge $_.Base -and $a -lt $_.End } | Select-Object -First 1
        if ($m) { $m.Name } else { "(unknown)" }
    } | Group-Object | Sort-Object Count -Descending | Select-Object Count, Name
    Write-Host "Threads by start module:"
    $byModule | Format-Table -AutoSize | Out-String | Write-Host
    if ($p.Path) { $exeMB = (Get-Item $p.Path).Length / 1MB }
    Write-Host ("Exe size: {0:N2} MB" -f $exeMB)
}

$over = @()
$cpu = ($table | Where-Object Metric -eq "CpuPct").Average
$gpuAvg = ($table | Where-Object Metric -eq "GpuPct").Average
$ws = ($table | Where-Object Metric -eq "PrivateWsMB").Max
$thr = ($table | Where-Object Metric -eq "Threads").Max
$priv = ($table | Where-Object Metric -eq "PrivateMB").Max
if ($cpu -gt $Budget.CpuPct + $Epsilon) { $over += "CPU {0} % > {1} %" -f $cpu, $Budget.CpuPct }
if ($gpuAvg -gt $Budget.GpuPct + $Epsilon) { $over += "GPU {0} % > {1} %" -f $gpuAvg, $Budget.GpuPct }
if ($ws -gt $Budget.PrivateWsMB) { $over += "private working set {0} MB > {1} MB" -f $ws, $Budget.PrivateWsMB }
if ($thr -gt $Budget.Threads) { $over += "threads {0} > {1}" -f $thr, $Budget.Threads }
if ($priv -gt $Budget.PrivateMB) { $over += "private bytes {0} MB > {1} MB" -f $priv, $Budget.PrivateMB }
if ($exeMB -ge $Budget.ExeMB) { $over += "exe {0:N2} MB >= {1} MB" -f $exeMB, $Budget.ExeMB }

if ($over.Count -eq 0) {
    Write-Host "Within budget." -ForegroundColor Green
    exit 0
}
Write-Host "Over budget:" -ForegroundColor Red
$over | ForEach-Object { Write-Host "  $_" -ForegroundColor Red }
exit 1
